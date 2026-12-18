//! The agent loop: ask the model, run the tools it calls, repeat.
//!
//! A turn starts from whatever conversation is stored for the session and
//! ends when the model calls `done` (benchmark), answers without calling a
//! tool, hits a limit, or is cancelled. Every request, tool call, shader
//! version and screenshot along the way is written to the database.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::llm::{self, Delta, ToolCall};
use super::renderer::{self, Rendered};
use super::store::{self, Session};
use super::Bench;
use crate::render::FrameStats;

/// Default instructions given to the model before the user's prompt.
pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You write GLSL fragment shaders. A harness compiles and renders what you write; you work through its tools.

The shader is a single GLSL ES 3.00 fragment shader body. It must define:

    void mainImage(out vec4 fragColor, in vec2 fragCoord)

fragCoord is the pixel coordinate, from (0,0) at the bottom left to iResolution.xy at the top right. Write the pixel's colour to fragColor; alpha is ignored.

These uniforms are already declared. Do not declare them, and do not write a #version line, precision statements or a main() function:

    uniform vec3  iResolution;  // viewport size in pixels; z is 1.0
    uniform float iTime;        // seconds since the start
    uniform float iTimeDelta;   // seconds per frame
    uniform float iFrameRate;   // frames per second
    uniform int   iFrame;       // frame number
    uniform vec4  iMouse;       // always zero here
    uniform vec4  iDate;

There are no textures, no input channels and no multi-pass buffers: everything is computed in this one shader. Each frame is rendered independently from iTime, so nothing carries over between frames.

Tools:
- set_shader replaces the whole shader source and reports whether it compiled. Always send the complete source, never a fragment or a diff.
- screenshot renders the current shader at a given iTime and shows you the frame. Use it to check how the picture looks.
- filmstrip renders several moments (either the exact times you list, or evenly spaced between two times) and shows them side by side in one image, each frame labelled with its time. Use it to check motion: a single frame cannot show which way something moves or whether it moves at all.

The frame must render in a few seconds, so keep loop and ray-march step counts reasonable.";

const BENCHMARK_SUFFIX: &str = "

You are working on your own: nobody will answer questions. Decide for yourself, write the shader, look at screenshots, and improve it until it does what was asked. When you are satisfied, call the done tool with a short summary. Calling done ends the session, and the shader set at that moment is your result.";

/// Sampling and limits for a session. Stored as JSON on the session row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Params {
    /// None leaves the server's own default in force.
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    /// Cap on tokens generated per request.
    pub max_tokens: Option<u32>,
    /// Requests the model may make in one turn.
    pub max_steps: u32,
    /// Wall-clock limit for one turn.
    pub timeout_secs: u64,
    /// Screenshot size.
    pub width: u32,
    pub height: u32,
    /// Offer the edit_shader tool, so a change does not need the whole
    /// source written out again.
    pub edit_tool: bool,
    /// Sent as `reasoning_effort` when set; None leaves the server's
    /// default. Some cloud models refuse tools unless this is "none".
    pub reasoning_effort: Option<String>,
    /// `chat` or `responses`: the API of the session's server, copied
    /// from it when the session starts.
    pub api: String,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            temperature: None,
            top_p: None,
            max_tokens: None,
            max_steps: 40,
            timeout_secs: 1800,
            width: 640,
            height: 360,
            edit_tool: false,
            reasoning_effort: None,
            api: "chat".to_string(),
        }
    }
}

const EDIT_TOOL_NOTE: &str = "

There is also edit_shader, which changes parts of the current shader by replacing exact pieces of its text. Prefer it for small changes: it is much quicker than sending the whole source again. Use set_shader for the first version and for large rewrites.";

pub fn system_prompt_for(kind: &str, edit_tool: bool) -> String {
    let mut prompt = DEFAULT_SYSTEM_PROMPT.to_string();
    if edit_tool {
        prompt.push_str(EDIT_TOOL_NOTE);
    }
    if kind == "benchmark" {
        prompt.push_str(BENCHMARK_SUFFIX);
    }
    prompt
}

/// One replacement asked for by edit_shader.
#[derive(Debug, Deserialize)]
struct Edit {
    old_text: String,
    new_text: String,
}

/// Applies replacements in order. Each `old_text` must occur exactly once
/// in the source as it stands when its turn comes; otherwise nothing is
/// changed and the Err says which edit failed and why.
fn apply_edits(source: &str, edits: &[Edit]) -> std::result::Result<String, String> {
    let mut text = source.to_string();
    for (i, edit) in edits.iter().enumerate() {
        let which = if edits.len() == 1 { "The edit".to_string() } else { format!("Edit {} of {}", i + 1, edits.len()) };
        if edit.old_text.is_empty() {
            return Err(format!("{which} has an empty old_text. Nothing was changed."));
        }
        match text.matches(edit.old_text.as_str()).count() {
            1 => text = text.replacen(edit.old_text.as_str(), &edit.new_text, 1),
            0 => {
                return Err(format!(
                    "{which} was not applied: its old_text does not occur in the current shader. It must match \
                     the source exactly, including spaces, indentation and line breaks. Nothing was changed."
                ));
            }
            n => {
                return Err(format!(
                    "{which} was not applied: its old_text occurs {n} times in the current shader. Include more of \
                     the surrounding lines so it matches one place only. Nothing was changed."
                ));
            }
        }
    }
    Ok(text)
}

fn tools(benchmark: bool, edit_tool: bool) -> Value {
    let mut tools = vec![
        json!({
            "type": "function",
            "function": {
                "name": "set_shader",
                "description": "Replace the whole shader with this source and compile it. Returns 'compiled' or the compiler's error log.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "description": "Complete GLSL source defining mainImage." }
                    },
                    "required": ["source"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "screenshot",
                "description": "Render the current shader at one moment and return the frame.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "time": { "type": "number", "description": "Value of iTime in seconds, 0 or more." }
                    },
                    "required": ["time"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "filmstrip",
                "description": "Render the current shader at several moments and return them as one image, left to right then top to bottom, each frame labelled with its time. Frames are half the size of a screenshot. Give either 'times' (the exact moments you want) or 'start' and 'end' (evenly spaced moments between them).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "times": { "type": "array", "items": { "type": "number" }, "description": "The exact values of iTime to render, 2 to 8 of them, in the order to show them." },
                        "start": { "type": "number", "description": "iTime of the first frame, in seconds. Used when 'times' is not given." },
                        "end": { "type": "number", "description": "iTime of the last frame, in seconds. For a repeating motion, stop one step short of a full period so the last frame is not a copy of the first." },
                        "frames": { "type": "integer", "description": "How many evenly spaced frames from start to end, 2 to 8. Default 6." }
                    }
                }
            }
        }),
    ];
    if edit_tool {
        tools.insert(
            1,
            json!({
                "type": "function",
                "function": {
                    "name": "edit_shader",
                    "description": "Change the current shader by replacing exact pieces of its text, then compile it. Each old_text must appear exactly once in the current source. Returns 'compiled', the compiler's error log, or which edit could not be applied (in which case nothing changes).",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "edits": {
                                "type": "array",
                                "description": "Replacements, applied in order.",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "old_text": { "type": "string", "description": "Text to replace, copied exactly from the current shader, with enough surrounding text to be unique." },
                                        "new_text": { "type": "string", "description": "What to put in its place. Empty deletes old_text." }
                                    },
                                    "required": ["old_text", "new_text"]
                                }
                            }
                        },
                        "required": ["edits"]
                    }
                }
            }),
        );
    }
    if benchmark {
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "done",
                "description": "Declare the work finished. Ends the session; the current shader is the result.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string", "description": "One or two sentences on what the shader does." }
                    },
                    "required": ["summary"]
                }
            }
        }));
    }
    Value::Array(tools)
}

/// How a turn ended: the session status to record, and the details.
struct Ending {
    status: &'static str,
    error: Option<String>,
    summary: Option<String>,
}

impl Ending {
    fn status(status: &'static str) -> Self {
        Self { status, error: None, summary: None }
    }
    fn error(message: impl Into<String>) -> Self {
        Self { status: "error", error: Some(message.into()), summary: None }
    }
}

/// Runs one turn to its end and records the outcome. Never fails: errors
/// become the session's status.
pub async fn run_turn(bench: &Bench, session_id: i64, cancel: Arc<Notify>) {
    let session = match store::get_session(&bench.db, session_id).await {
        Ok(Some(session)) => session,
        Ok(None) => return,
        Err(e) => {
            tracing::error!("session {session_id}: could not load: {e}");
            return;
        }
    };
    let interactive = session.kind == "interactive";

    // Set once the model is free and work begins; time spent queued behind
    // another session is not counted.
    let work_started: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let ending = tokio::select! {
        ending = async {
            let _guard = bench.model_lock().lock().await;
            let _ = work_started.set(Instant::now());
            match work(bench, &session).await {
                Ok(ending) => ending,
                Err(e) => Ending::error(format!("{e:#}")),
            }
        } => ending,
        _ = cancel.notified() => Ending::status("cancelled"),
    };
    let turn_ms = work_started.get().map_or(0, |t| t.elapsed().as_millis() as i64);

    // An interactive session is never finished: whatever happened, it goes
    // back to waiting for the person, with any error kept for them to read.
    let status = if interactive { "idle" } else { ending.status };
    let error = match (interactive, ending.status) {
        (true, "max_steps") => Some("stopped after the step limit for one turn".to_string()),
        (true, "timeout") => Some("stopped after the time limit for one turn".to_string()),
        _ => ending.error,
    };
    if let Err(e) = store::finish_turn(
        &bench.db,
        session_id,
        status,
        error.as_deref(),
        ending.summary.as_deref(),
        turn_ms,
    )
    .await
    {
        tracing::error!("session {session_id}: could not record the end of the turn: {e}");
    }
    bench.emit(session_id, "status", json!({ "status": status, "error": error }));
}

async fn work(bench: &Bench, session: &Session) -> Result<Ending> {
    let params: Params = serde_json::from_str(&session.params).unwrap_or_default();
    let benchmark = session.kind == "benchmark";
    let api_key = match session.endpoint_id {
        Some(id) => store::get_endpoint(&bench.db, id).await?.and_then(|e| e.api_key),
        None => None,
    };

    store::set_status(&bench.db, session.id, "running").await?;
    bench.live_turn_started(session.id);
    bench.emit(session.id, "status", json!({ "status": "running" }));

    let started = Instant::now();
    let limit = Duration::from_secs(params.timeout_secs);

    for _step in 0..params.max_steps {
        let Some(remaining) = limit.checked_sub(started.elapsed()) else {
            return Ok(Ending::status("timeout"));
        };

        let responses_api = params.api == "responses";
        let effort = params.reasoning_effort.as_deref().map(str::trim).filter(|e| !e.is_empty());
        let messages = build_messages(bench, session).await?;
        let tools = tools(benchmark, params.edit_tool);
        let mut body = if responses_api {
            let (instructions, input) = responses_input(&messages);
            let mut body = json!({
                "model": session.model,
                "instructions": instructions,
                "input": input,
                "tools": responses_tools(&tools),
                // Nothing is kept on the server: the whole conversation is
                // sent each time, reasoning included (encrypted).
                "store": false,
                "include": ["reasoning.encrypted_content"],
                "reasoning": { "summary": "auto" },
            });
            if let Some(effort) = effort {
                body["reasoning"]["effort"] = json!(effort);
            }
            if let Some(n) = params.max_tokens {
                body["max_output_tokens"] = json!(n);
            }
            body
        } else {
            let mut body = json!({ "model": session.model, "messages": chat_messages(messages), "tools": tools });
            if let Some(effort) = effort {
                body["reasoning_effort"] = json!(effort);
            }
            if let Some(n) = params.max_tokens {
                body["max_tokens"] = json!(n);
            }
            body
        };
        if let Some(t) = params.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(p) = params.top_p {
            body["top_p"] = json!(p);
        }

        let request_id = store::insert_request(&bench.db, session.id).await?;
        bench.live_request_started(session.id);
        bench.emit(session.id, "request", json!({ "id": request_id, "state": "started" }));
        let request_started = Instant::now();
        let on_delta = |delta: Delta<'_>| {
            bench.live_chunk(session.id);
            let data = match delta {
                Delta::Content(text) => json!({ "request_id": request_id, "content": text }),
                Delta::Reasoning(text) => json!({ "request_id": request_id, "reasoning": text }),
                Delta::Tool { index, name, arguments } => json!({
                    "request_id": request_id,
                    "tool": { "index": index, "name": name, "arguments": arguments },
                }),
            };
            bench.emit(session.id, "delta", data);
        };
        let chat = async {
            if responses_api {
                llm::responses_stream(&bench.http, &session.base_url, api_key.as_deref(), body, on_delta).await
            } else {
                llm::chat_stream(&bench.http, &session.base_url, api_key.as_deref(), body, on_delta).await
            }
        };
        let result = match tokio::time::timeout(remaining, chat).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => {
                let wall_ms = request_started.elapsed().as_millis() as i64;
                store::fail_request(&bench.db, request_id, wall_ms, &format!("{e:#}")).await?;
                return Ok(Ending::error(format!("{e:#}")));
            }
            Err(_) => {
                let wall_ms = request_started.elapsed().as_millis() as i64;
                store::fail_request(&bench.db, request_id, wall_ms, "turn time limit reached").await?;
                return Ok(Ending::status("timeout"));
            }
        };
        store::finish_request(&bench.db, request_id, &result).await?;
        bench.emit(session.id, "request", json!({ "id": request_id, "state": "finished" }));

        // Some servers leave tool call ids empty; the reply to each call
        // needs one, so make them up.
        let mut calls = result.tool_calls.clone();
        for (i, call) in calls.iter_mut().enumerate() {
            if call.id.is_empty() {
                call.id = format!("call_{request_id}_{i}");
            }
        }

        let mut assistant = json!({ "role": "assistant", "content": result.content });
        if !result.reasoning.is_empty() {
            assistant["reasoning_content"] = json!(result.reasoning);
        }
        if !calls.is_empty() {
            assistant["tool_calls"] = calls
                .iter()
                .map(|c| json!({
                    "id": c.id,
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments },
                }))
                .collect();
        }
        if !result.response_items.is_empty() {
            assistant["response_items"] = json!(result.response_items);
        }
        store::insert_message(&bench.db, session.id, &assistant).await?;
        bench.emit(session.id, "message", json!({ "role": "assistant", "request_id": request_id }));

        if calls.is_empty() {
            if result.finish_reason.as_deref() == Some("length") {
                return Ok(Ending::error("the model's answer was cut off by the token limit"));
            }
            // In a benchmark the model was told to call `done`; stopping
            // without it is its own outcome.
            return Ok(Ending::status(if benchmark { "no_done" } else { "idle" }));
        }

        let mut screenshots: Vec<(i64, String)> = Vec::new();
        let mut done: Option<String> = None;
        for call in &calls {
            let tool_started = Instant::now();
            let outcome = run_tool(bench, session, &params, benchmark, call).await?;
            let duration_ms = tool_started.elapsed().as_millis() as i64;

            let tool_call_id = store::insert_tool_call(
                &bench.db,
                store::NewToolCall {
                    session_id: session.id,
                    request_id,
                    name: &call.name,
                    arguments: &call.arguments,
                    ok: outcome.ok,
                    result: &outcome.text,
                    shader_id: outcome.shader_id,
                    screenshot_id: outcome.screenshot.as_ref().map(|(id, _)| *id),
                    duration_ms,
                },
            )
            .await?;
            store::insert_message(
                &bench.db,
                session.id,
                // `harness_call` ties the result to its recorded call for
                // the interface; it is removed before anything is sent.
                &json!({ "role": "tool", "tool_call_id": call.id, "content": outcome.text, "harness_call": tool_call_id }),
            )
            .await?;
            bench.emit(
                session.id,
                "tool",
                json!({
                    "id": tool_call_id,
                    "name": call.name,
                    "ok": outcome.ok,
                    "shader_id": outcome.shader_id,
                    "screenshot_id": outcome.screenshot.as_ref().map(|(id, _)| *id),
                }),
            );
            screenshots.extend(outcome.screenshot);
            if outcome.done.is_some() {
                done = outcome.done;
            }
        }

        // Tool results are text only in this API, so the frames themselves
        // go to the model in a message of their own, after all the results.
        if session.vision && !screenshots.is_empty() {
            let label = screenshots.iter().map(|(_, what)| what.as_str()).collect::<Vec<_>>().join("; then ");
            let mut content = vec![json!({
                "type": "text",
                "text": format!("[harness] The image(s) you asked for, in order: {label}."),
            })];
            content.extend(screenshots.iter().map(|(id, _)| json!({ "type": "screenshot", "id": id })));
            store::insert_message(&bench.db, session.id, &json!({ "role": "user", "content": content })).await?;
        }

        if let Some(summary) = done {
            return Ok(Ending { status: "done", error: None, summary: Some(summary) });
        }
    }

    Ok(Ending::status("max_steps"))
}

struct ToolOutcome {
    ok: bool,
    /// What the model is told.
    text: String,
    shader_id: Option<i64>,
    /// Screenshot id and its iTime.
    /// The stored image and what it shows, for the message that carries it.
    screenshot: Option<(i64, String)>,
    done: Option<String>,
}

impl ToolOutcome {
    fn failed(text: impl Into<String>) -> Self {
        Self { ok: false, text: text.into(), shader_id: None, screenshot: None, done: None }
    }
}

async fn run_tool(
    bench: &Bench,
    session: &Session,
    params: &Params,
    benchmark: bool,
    call: &ToolCall,
) -> Result<ToolOutcome> {
    let args: Value = match serde_json::from_str(if call.arguments.trim().is_empty() { "{}" } else { &call.arguments }) {
        Ok(args) => args,
        Err(e) => {
            return Ok(ToolOutcome::failed(format!(
                "The call's arguments were not valid JSON ({e}). This usually means the call was cut off before it \
                 was complete. Nothing was changed: make the call again, in full."
            )));
        }
    };

    match call.name.as_str() {
        "set_shader" => {
            let Some(source) = args["source"].as_str() else {
                return Ok(ToolOutcome::failed("Missing the 'source' argument (a string)."));
            };
            // Compiling means rendering a frame; its image is not kept.
            let rendered = renderer::render(&bench.render, source, 0.0, params.width, params.height).await?;
            let (compiled, log, text) = match rendered {
                Rendered::Frame { .. } => (true, String::new(), "compiled".to_string()),
                Rendered::ShaderError(log) => {
                    let text = format!(
                        "The shader did not compile. Line numbers refer to your source.\n{}",
                        log.trim_end()
                    );
                    (false, log, text)
                }
                Rendered::Failed(why) => (false, why.clone(), why),
            };
            let shader_id = store::insert_shader(&bench.db, session.id, "model", source, compiled, &log).await?;
            Ok(ToolOutcome { ok: compiled, text, shader_id: Some(shader_id), screenshot: None, done: None })
        }

        "edit_shader" if params.edit_tool => {
            // A lone edit is sometimes sent without the list around it.
            let list = match &args["edits"] {
                Value::Null if args["old_text"].is_string() => json!([args.clone()]),
                // Some models send the list as a JSON string.
                Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
                other => other.clone(),
            };
            let edits: Vec<Edit> = match serde_json::from_value(list) {
                Ok(edits) => edits,
                Err(_) => {
                    return Ok(ToolOutcome::failed(
                        "'edits' must be a list of objects, each with 'old_text' and 'new_text' strings.",
                    ));
                }
            };
            if edits.is_empty() {
                return Ok(ToolOutcome::failed("'edits' is empty: there is nothing to change."));
            }
            let Some(shader) = store::latest_shader(&bench.db, session.id).await? else {
                return Ok(ToolOutcome::failed("There is no shader yet. Write one with set_shader first."));
            };
            let source = match apply_edits(&shader.source, &edits) {
                Ok(source) => source,
                Err(why) => return Ok(ToolOutcome::failed(why)),
            };
            let rendered = renderer::render(&bench.render, &source, 0.0, params.width, params.height).await?;
            let (compiled, log, text) = match rendered {
                Rendered::Frame { .. } => (true, String::new(), "compiled".to_string()),
                Rendered::ShaderError(log) => {
                    let text = format!(
                        "The edits were applied, but the shader no longer compiles. Line numbers refer to the \
                         edited source, which is now the current shader.\n{}",
                        log.trim_end()
                    );
                    (false, log, text)
                }
                Rendered::Failed(why) => (false, why.clone(), why),
            };
            let shader_id = store::insert_shader(&bench.db, session.id, "model", &source, compiled, &log).await?;
            Ok(ToolOutcome { ok: compiled, text, shader_id: Some(shader_id), screenshot: None, done: None })
        }

        "screenshot" => {
            let time = match &args["time"] {
                Value::Null => 0.0,
                v => match v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())) {
                    Some(t) if t.is_finite() && (0.0..=86400.0).contains(&t) => t,
                    _ => return Ok(ToolOutcome::failed("'time' must be a number of seconds, 0 or more.")),
                },
            };
            let Some(shader) = store::latest_shader(&bench.db, session.id).await? else {
                return Ok(ToolOutcome::failed("There is no shader yet. Call set_shader first."));
            };
            if !shader.compiled {
                return Ok(ToolOutcome::failed(
                    "The current shader does not compile, so there is nothing to render. Fix it with set_shader first.",
                ));
            }
            match renderer::render(&bench.render, &shader.source, time as f32, params.width, params.height).await? {
                Rendered::Frame { stats, png } => {
                    let stats_json = serde_json::to_string(&stats)?;
                    let id = store::insert_screenshot(&bench.db, session.id, shader.id, time, &stats_json, &png).await?;
                    Ok(ToolOutcome {
                        ok: true,
                        text: describe_frame(&stats, time, session.vision),
                        shader_id: Some(shader.id),
                        screenshot: Some((id, format!("the frame at iTime = {time} s"))),
                        done: None,
                    })
                }
                Rendered::ShaderError(log) => Ok(ToolOutcome::failed(format!("The shader did not compile:\n{log}"))),
                Rendered::Failed(why) => Ok(ToolOutcome::failed(why)),
            }
        }

        "filmstrip" => {
            let number = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()));
            let ok_time = |t: &f64| t.is_finite() && (0.0..=86400.0).contains(t);
            let times: Vec<f32> = match &args["times"] {
                Value::Null => {
                    let (Some(start), Some(end)) =
                        (number(&args["start"]).filter(ok_time), number(&args["end"]).filter(ok_time))
                    else {
                        return Ok(ToolOutcome::failed(
                            "Give either 'times' (a list of 2 to 8 numbers of seconds) or 'start' and 'end' (numbers of seconds, 0 or more).",
                        ));
                    };
                    if end <= start {
                        return Ok(ToolOutcome::failed("'end' must be later than 'start'."));
                    }
                    let count = match &args["frames"] {
                        Value::Null => 6,
                        v => match number(v) {
                            Some(n) if (2.0..=8.0).contains(&n) && n.fract() == 0.0 => n as usize,
                            _ => return Ok(ToolOutcome::failed("'frames' must be a whole number from 2 to 8.")),
                        },
                    };
                    strip_times(start, end, count)
                }
                Value::Array(list) => {
                    let picked: Vec<f32> =
                        list.iter().filter_map(|v| number(v).filter(ok_time)).map(|t| t as f32).collect();
                    if picked.len() != list.len() || !(2..=8).contains(&picked.len()) {
                        return Ok(ToolOutcome::failed("'times' must be a list of 2 to 8 numbers of seconds, 0 or more."));
                    }
                    picked
                }
                _ => return Ok(ToolOutcome::failed("'times' must be a list of numbers, for example [0, 1.5, 3, 4.5].")),
            };
            let (start, count) = (times[0] as f64, times.len());
            let Some(shader) = store::latest_shader(&bench.db, session.id).await? else {
                return Ok(ToolOutcome::failed("There is no shader yet. Call set_shader first."));
            };
            if !shader.compiled {
                return Ok(ToolOutcome::failed(
                    "The current shader does not compile, so there is nothing to render. Fix it with set_shader first.",
                ));
            }
            // Half size, so a strip costs about as much as two screenshots.
            let (w, h) = ((params.width / 2).max(1), (params.height / 2).max(1));
            match renderer::render_times(&bench.render, &shader.source, &times, w, h).await? {
                Rendered::Frame { stats, png } => {
                    let stats_json = serde_json::to_string(&stats)?;
                    let id = store::insert_screenshot(&bench.db, session.id, shader.id, start, &stats_json, &png).await?;
                    let listed = times.iter().map(|t| format!("{t:.2}")).collect::<Vec<_>>().join(", ");
                    Ok(ToolOutcome {
                        ok: true,
                        text: describe_strip(&stats, &times, w, h, session.vision),
                        shader_id: Some(shader.id),
                        screenshot: Some((
                            id,
                            format!(
                                "a filmstrip of {count} frames at iTime = {listed} s, left to right then top to bottom, \
                                 each labelled with its time"
                            ),
                        )),
                        done: None,
                    })
                }
                Rendered::ShaderError(log) => Ok(ToolOutcome::failed(format!("The shader did not compile:\n{log}"))),
                Rendered::Failed(why) => Ok(ToolOutcome::failed(why)),
            }
        }

        "done" if benchmark => {
            let summary = args["summary"].as_str().unwrap_or("").to_string();
            match store::latest_shader(&bench.db, session.id).await? {
                Some(shader) if shader.compiled => Ok(ToolOutcome {
                    ok: true,
                    text: "Session ended.".to_string(),
                    shader_id: Some(shader.id),
                    screenshot: None,
                    done: Some(summary),
                }),
                // Ending on a broken shader would throw the run away over
                // what is usually a slip; say so and let it carry on.
                Some(_) => Ok(ToolOutcome::failed(
                    "Not finished: the current shader does not compile. Fix it with set_shader, then call done again.",
                )),
                None => Ok(ToolOutcome::failed(
                    "Not finished: there is no shader yet. Write one with set_shader, then call done again.",
                )),
            }
        }

        other => Ok(ToolOutcome::failed(format!(
            "There is no tool named '{other}'. The tools are set_shader, {}screenshot, filmstrip{}.",
            if params.edit_tool { "edit_shader, " } else { "" },
            if benchmark { " and done" } else { "" }
        ))),
    }
}

/// The text half of a screenshot result. Carries the numbers a model
/// without vision has to go on, and flags the frames that are almost
/// certainly mistakes.
fn describe_frame(stats: &FrameStats, time: f64, vision: bool) -> String {
    let [r, g, b] = stats.mean_rgb;
    let mut text = format!(
        "Rendered {}x{} at iTime = {time} s in {:.0} ms. Average colour rgb({:.2}, {:.2}, {:.2}); \
         {:.0}% of pixels black, {:.0}% white; contrast (luma standard deviation) {:.3}.",
        stats.width,
        stats.height,
        stats.draw_ms,
        r,
        g,
        b,
        stats.black_fraction * 100.0,
        stats.white_fraction * 100.0,
        stats.luma_stddev,
    );
    if stats.black_fraction > 0.995 {
        text.push_str(" The frame is entirely black.");
    } else if stats.white_fraction > 0.995 {
        text.push_str(" The frame is entirely white.");
    } else if stats.luma_stddev < 0.004 {
        text.push_str(" The frame is one flat colour.");
    }
    if vision {
        text.push_str(" The image follows in the next message.");
    }
    text
}

/// The conversation for a chat-completions server: as stored, without the
/// Responses API's own record of each answer.
fn chat_messages(mut messages: Vec<Value>) -> Vec<Value> {
    for message in &mut messages {
        if let Some(fields) = message.as_object_mut() {
            fields.remove("response_items");
        }
    }
    messages
}

fn valid_arguments(arguments: &Value) -> bool {
    arguments.as_str().is_some_and(|a| serde_json::from_str::<Value>(a).is_ok_and(|v| v.is_object()))
}

/// The conversation in the Responses API's shape: the instructions, and
/// the list of input items.
///
/// An answer that came from the Responses API is replayed as the exact
/// items the server sent, which is how a reasoning model keeps its
/// reasoning between tool calls. Anything else is translated.
fn responses_input(messages: &[Value]) -> (String, Vec<Value>) {
    let mut instructions: Vec<&str> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for message in messages {
        match message["role"].as_str().unwrap_or("") {
            "system" => instructions.extend(message["content"].as_str()),
            "user" => {
                let content = match message["content"].as_array() {
                    None => message["content"].clone(),
                    Some(parts) => parts
                        .iter()
                        .map(|part| {
                            if part["type"] == "image_url" {
                                json!({ "type": "input_image", "image_url": part["image_url"]["url"] })
                            } else {
                                json!({ "type": "input_text", "text": part["text"] })
                            }
                        })
                        .collect(),
                };
                input.push(json!({ "role": "user", "content": content }));
            }
            "assistant" => {
                if let Some(items) = message["response_items"].as_array() {
                    for item in items {
                        let mut item = item.clone();
                        // A call the model did not finish, see repair_tool_calls.
                        if item["type"] == "function_call" && !valid_arguments(&item["arguments"]) {
                            item["arguments"] = json!("{}");
                        }
                        input.push(item);
                    }
                    continue;
                }
                if let Some(text) = message["content"].as_str().filter(|t| !t.is_empty()) {
                    input.push(json!({ "role": "assistant", "content": text }));
                }
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": call["id"],
                        "name": call["function"]["name"],
                        "arguments": call["function"]["arguments"],
                    }));
                }
            }
            "tool" => input.push(json!({
                "type": "function_call_output",
                "call_id": message["tool_call_id"],
                "output": message["content"],
            })),
            _ => {}
        }
    }
    (instructions.join("\n\n"), input)
}

/// The tool list in the Responses API's shape: the function's fields at
/// the top level. Strict mode is declined, since it demands every
/// property be required and these schemas have optional ones.
fn responses_tools(tools: &Value) -> Value {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| {
            let function = &tool["function"];
            json!({
                "type": "function",
                "name": function["name"],
                "description": function["description"],
                "parameters": function["parameters"],
                "strict": false,
            })
        })
        .collect()
}

/// Replaces tool-call arguments that are not valid JSON with `{}`.
///
/// A model sometimes stops part-way through a call. The record keeps what
/// it actually wrote, but servers parse the arguments of earlier calls and
/// reject the whole request if one is malformed, which would end the
/// session. The tool result that follows already tells the model its call
/// was cut off.
fn repair_tool_calls(message: &mut Value) {
    let Some(calls) = message["tool_calls"].as_array_mut() else {
        return;
    };
    for call in calls {
        let arguments = &mut call["function"]["arguments"];
        if !valid_arguments(arguments) {
            *arguments = json!("{}");
        }
    }
}

/// `count` moments evenly spaced from `start` to `end`, both included.
fn strip_times(start: f64, end: f64, count: usize) -> Vec<f32> {
    (0..count).map(|i| (start + (end - start) * i as f64 / (count - 1) as f64) as f32).collect()
}

/// The text half of a filmstrip result. The frame-to-frame differences are
/// the one thing about motion that can be said in words.
fn describe_strip(stats: &FrameStats, times: &[f32], w: u32, h: u32, vision: bool) -> String {
    let listed = times.iter().map(|t| format!("{t:.2}")).collect::<Vec<_>>().join(", ");
    let changes = stats.motion.iter().map(|m| format!("{:.1}%", m * 100.0)).collect::<Vec<_>>().join(", ");
    let mut text = format!(
        "Rendered a filmstrip of {} frames, each {w}x{h}, at iTime = {listed} s, in {:.0} ms. \
         Change from each frame to the next (mean pixel difference): {changes}.",
        times.len(),
        stats.draw_ms,
    );
    if stats.motion.iter().all(|m| *m < 0.0005) {
        text.push_str(" Nothing changes between these frames: the shader is not animating over this range.");
    }
    if stats.black_fraction > 0.995 {
        text.push_str(" Every frame is entirely black.");
    }
    if vision {
        text.push_str(" The image follows in the next message.");
    }
    text
}

/// The conversation as the API wants it: the system prompt, then the stored
/// messages with screenshot references replaced by the images themselves.
async fn build_messages(bench: &Bench, session: &Session) -> Result<Vec<Value>> {
    let mut messages = vec![json!({ "role": "system", "content": session.system_prompt })];
    for row in store::list_messages(&bench.db, session.id).await? {
        let mut body: Value = serde_json::from_str(&row.body)
            .map_err(|e| anyhow!("message {} is not valid JSON: {e}", row.id))?;
        repair_tool_calls(&mut body);
        if let Some(fields) = body.as_object_mut() {
            fields.remove("harness_call");
        }
        if let Some(parts) = body["content"].as_array_mut() {
            for part in parts.iter_mut() {
                if part["type"] == "screenshot" {
                    let id = part["id"].as_i64().unwrap_or(0);
                    // Only this session's own screenshots can be sent.
                    let png = store::session_screenshot_png(&bench.db, session.id, id)
                        .await?
                        .ok_or_else(|| anyhow!("screenshot {id} is not one of session {}'s", session.id))?;
                    let encoded = base64::engine::general_purpose::STANDARD.encode(png);
                    *part = json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:image/png;base64,{encoded}") },
                    });
                } else if part["type"] == "image" {
                    // A reference image the person attached.
                    let id = part["id"].as_i64().unwrap_or(0);
                    let (mime, data) = store::get_image(&bench.db, id)
                        .await?
                        .ok_or_else(|| anyhow!("reference image {id} is missing"))?;
                    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
                    *part = json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime};base64,{encoded}") },
                    });
                }
            }
        }
        messages.push(body);
    }
    Ok(messages)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(black: f32, white: f32, stddev: f32) -> FrameStats {
        FrameStats {
            width: 640,
            height: 360,
            time: 0.0,
            renderer: "test".into(),
            compile_ms: 1.0,
            draw_ms: 2.0,
            mean_rgb: [0.1, 0.2, 0.3],
            black_fraction: black,
            white_fraction: white,
            luma_stddev: stddev,
            times: Vec::new(),
            motion: Vec::new(),
        }
    }

    #[test]
    fn strip_times_are_evenly_spaced_and_include_both_ends() {
        assert_eq!(strip_times(0.0, 5.0, 6), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(strip_times(1.0, 2.0, 2), [1.0, 2.0]);
    }

    #[test]
    fn a_strip_with_no_motion_is_called_out() {
        let mut still = stats(0.0, 0.0, 0.2);
        still.motion = vec![0.0, 0.0];
        assert!(describe_strip(&still, &[0.0, 1.0, 2.0], 320, 180, true).contains("Nothing changes"));
        let mut moving = stats(0.0, 0.0, 0.2);
        moving.motion = vec![0.02, 0.031];
        let text = describe_strip(&moving, &[0.0, 1.0, 2.0], 320, 180, false);
        assert!(text.contains("2.0%, 3.1%") && !text.contains("Nothing changes") && !text.contains("image follows"));
    }

    #[test]
    fn a_black_frame_is_called_out() {
        assert!(describe_frame(&stats(1.0, 0.0, 0.0), 0.0, false).contains("entirely black"));
    }

    #[test]
    fn an_ordinary_frame_gets_no_warning() {
        let text = describe_frame(&stats(0.1, 0.0, 0.2), 1.5, false);
        assert!(!text.contains("entirely") && !text.contains("flat"), "{text}");
        assert!(text.contains("iTime = 1.5 s"));
    }

    #[test]
    fn only_vision_sessions_are_promised_an_image() {
        assert!(describe_frame(&stats(0.1, 0.0, 0.2), 0.0, true).contains("next message"));
        assert!(!describe_frame(&stats(0.1, 0.0, 0.2), 0.0, false).contains("next message"));
    }

    fn tool_names(benchmark: bool, edit_tool: bool) -> Vec<String> {
        tools(benchmark, edit_tool)
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn only_benchmarks_get_the_done_tool() {
        assert_eq!(tool_names(false, false), ["set_shader", "screenshot", "filmstrip"]);
        assert_eq!(tool_names(true, false), ["set_shader", "screenshot", "filmstrip", "done"]);
    }

    #[test]
    fn the_edit_tool_is_offered_and_described_only_when_switched_on() {
        assert_eq!(tool_names(true, true), ["set_shader", "edit_shader", "screenshot", "filmstrip", "done"]);
        assert!(system_prompt_for("benchmark", true).contains("edit_shader"));
        assert!(!system_prompt_for("benchmark", false).contains("edit_shader"));
        assert!(system_prompt_for("benchmark", true).ends_with(BENCHMARK_SUFFIX));
    }

    #[test]
    fn a_cut_off_tool_call_is_sent_back_with_empty_arguments() {
        let mut message = json!({
            "role": "assistant",
            "tool_calls": [
                { "id": "a", "function": { "name": "set_shader", "arguments": "{\"source\":\"void mainIm" } },
                { "id": "b", "function": { "name": "screenshot", "arguments": "{\"time\":1.5}" } },
                { "id": "c", "function": { "name": "done", "arguments": "" } },
            ],
        });
        repair_tool_calls(&mut message);
        let args: Vec<&str> =
            message["tool_calls"].as_array().unwrap().iter().map(|c| c["function"]["arguments"].as_str().unwrap()).collect();
        assert_eq!(args, ["{}", "{\"time\":1.5}", "{}"]);
    }

    #[test]
    fn a_conversation_is_translated_for_the_responses_api() {
        let messages = vec![
            json!({ "role": "system", "content": "Write shaders." }),
            json!({ "role": "user", "content": [
                { "type": "text", "text": "like this" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
            ] }),
            // An answer recorded by the Responses API: replayed as it came.
            json!({ "role": "assistant", "content": "", "tool_calls": [{ "id": "call_1", "function": { "name": "set_shader", "arguments": "{}" } }],
                "response_items": [
                    { "type": "reasoning", "id": "rs_1", "encrypted_content": "abc", "summary": [] },
                    { "type": "function_call", "call_id": "call_1", "name": "set_shader", "arguments": "{\"source\":\"cut" },
                ] }),
            json!({ "role": "tool", "tool_call_id": "call_1", "content": "cut off" }),
            // An answer from a chat server: translated.
            json!({ "role": "assistant", "content": "Trying again.", "tool_calls": [{ "id": "call_2", "function": { "name": "screenshot", "arguments": "{\"time\":1}" } }] }),
            json!({ "role": "tool", "tool_call_id": "call_2", "content": "Rendered." }),
        ];
        let (instructions, input) = responses_input(&messages);
        assert_eq!(instructions, "Write shaders.");
        assert_eq!(input[0]["content"][0], json!({ "type": "input_text", "text": "like this" }));
        assert_eq!(input[0]["content"][1], json!({ "type": "input_image", "image_url": "data:image/png;base64,AAAA" }));
        assert_eq!(input[1]["encrypted_content"], "abc");
        assert_eq!(input[2]["arguments"], "{}", "an unfinished call is repaired");
        assert_eq!(input[3], json!({ "type": "function_call_output", "call_id": "call_1", "output": "cut off" }));
        assert_eq!(input[4], json!({ "role": "assistant", "content": "Trying again." }));
        assert_eq!(input[5]["type"], "function_call");
        assert_eq!(input[5]["call_id"], "call_2");
        assert_eq!(input[6]["type"], "function_call_output");
        assert_eq!(input.len(), 7);

        // A chat server never sees the Responses record.
        assert!(chat_messages(messages).iter().all(|m| m.get("response_items").is_none()));
    }

    #[test]
    fn tools_are_flattened_for_the_responses_api() {
        let flat = responses_tools(&tools(true, true));
        let first = &flat[0];
        assert_eq!(first["type"], "function");
        assert_eq!(first["name"], "set_shader");
        assert_eq!(first["strict"], false);
        assert!(first["parameters"]["properties"]["source"].is_object());
        assert!(first.get("function").is_none());
        assert_eq!(flat.as_array().unwrap().len(), 5);
    }

    fn edit(old: &str, new: &str) -> Edit {
        Edit { old_text: old.into(), new_text: new.into() }
    }

    #[test]
    fn edits_apply_in_order_and_each_sees_the_one_before() {
        let out = apply_edits("float a = 1.0;\nfloat b = 2.0;\n", &[edit("a = 1.0", "a = 3.0"), edit("3.0;\nfloat b", "3.0;\nfloat c")]);
        assert_eq!(out.unwrap(), "float a = 3.0;\nfloat c = 2.0;\n");
    }

    #[test]
    fn an_edit_that_matches_nowhere_or_twice_changes_nothing() {
        let source = "x = 1.0;\nx = 1.0;\ny = 2.0;";
        let missing = apply_edits(source, &[edit("y = 2.0", "y = 5.0"), edit("z = 9.0", "")]).unwrap_err();
        assert!(missing.contains("Edit 2 of 2") && missing.contains("does not occur"));
        assert!(apply_edits(source, &[edit("x = 1.0", "x = 0.0")]).unwrap_err().contains("occurs 2 times"));
        assert!(apply_edits(source, &[edit("", "x")]).unwrap_err().contains("empty"));
    }

    #[test]
    fn stored_params_missing_fields_fall_back_to_defaults() {
        let p: Params = serde_json::from_str(r#"{"max_steps": 5}"#).unwrap();
        assert_eq!(p.max_steps, 5);
        assert_eq!(p.width, 640);
        assert_eq!(p.timeout_secs, 1800);
    }
}
