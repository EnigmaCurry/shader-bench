//! Streaming clients for OpenAI-compatible `/chat/completions` and for
//! OpenAI's `/responses`.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

/// Longest silence tolerated mid-stream. Prompt processing of a very long
/// context produces no bytes until it finishes, so this is generous.
const IDLE_TIMEOUT: Duration = Duration::from_secs(1200);

#[derive(Debug, Clone, Default, Serialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON text exactly as the model wrote it; may be malformed.
    pub arguments: String,
}

#[derive(Debug, Clone, Default)]
pub struct ChatResult {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub prompt_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    /// Tokens per second as measured by the server, when it reports them.
    pub prompt_tps: Option<f64>,
    pub gen_tps: Option<f64>,
    pub wall_ms: i64,
    pub first_token_ms: Option<i64>,
    /// Responses API only: the output items exactly as the server sent
    /// them. They go back in the next request so the model keeps its
    /// (encrypted) reasoning between tool calls.
    pub response_items: Vec<Value>,
}

/// A piece of the answer as it arrives.
pub enum Delta<'a> {
    Content(&'a str),
    Reasoning(&'a str),
    /// A piece of a tool call: its name once, then its arguments (JSON
    /// text) in fragments. Most of a shader arrives this way.
    Tool { index: usize, name: Option<&'a str>, arguments: &'a str },
}

pub fn endpoint_url(base_url: &str, path: &str) -> String {
    format!("{}/{}", base_url.trim_end_matches('/'), path.trim_start_matches('/'))
}

/// Sends `body` (with `stream` forced on) and folds the stream into one
/// result, calling `on_delta` for text as it arrives.
pub async fn chat_stream(
    http: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    mut body: Value,
    mut on_delta: impl FnMut(Delta<'_>),
) -> Result<ChatResult> {
    body["stream"] = Value::Bool(true);
    body["stream_options"] = serde_json::json!({ "include_usage": true });

    let started = Instant::now();
    let mut req = http.post(endpoint_url(base_url, "chat/completions")).json(&body);
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await.map_err(|e| anyhow!("request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        bail!("HTTP {status}: {}", text.chars().take(2000).collect::<String>());
    }

    let mut result = ChatResult::default();
    read_sse(resp, |event| {
        if let Some(err) = event.get("error") {
            bail!("model server error: {err}");
        }
        apply_event(event, &mut result, &started, &mut on_delta);
        Ok(false)
    })
    .await?;

    result.wall_ms = started.elapsed().as_millis() as i64;
    result.gen_tps = result.gen_tps.or(measured_tps(result.completion_tokens, result.first_token_ms, result.wall_ms));
    Ok(result)
}

fn apply_event(
    event: &Value,
    result: &mut ChatResult,
    started: &Instant,
    on_delta: &mut impl FnMut(Delta<'_>),
) {
    let mut saw_token = false;

    if let Some(choice) = event["choices"].get(0) {
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
            result.content.push_str(text);
            on_delta(Delta::Content(text));
            saw_token = true;
        }
        // llama.cpp and most servers say `reasoning_content`; some say `reasoning`.
        let reasoning = delta["reasoning_content"].as_str().or_else(|| delta["reasoning"].as_str());
        if let Some(text) = reasoning.filter(|t| !t.is_empty()) {
            result.reasoning.push_str(text);
            on_delta(Delta::Reasoning(text));
            saw_token = true;
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"].as_u64().unwrap_or(0) as usize;
                while result.tool_calls.len() <= index {
                    result.tool_calls.push(ToolCall::default());
                }
                let slot = &mut result.tool_calls[index];
                if let Some(id) = call["id"].as_str().filter(|s| !s.is_empty()) {
                    slot.id = id.to_string();
                }
                let name = call["function"]["name"].as_str().filter(|s| !s.is_empty());
                if let Some(name) = name {
                    slot.name.push_str(name);
                }
                let args = call["function"]["arguments"].as_str().unwrap_or("");
                slot.arguments.push_str(args);
                on_delta(Delta::Tool { index, name, arguments: args });
                saw_token = true;
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            result.finish_reason = Some(reason.to_string());
        }
    }

    if saw_token && result.first_token_ms.is_none() {
        result.first_token_ms = Some(started.elapsed().as_millis() as i64);
    }

    let usage = &event["usage"];
    if usage.is_object() {
        result.prompt_tokens = usage["prompt_tokens"].as_i64().or(result.prompt_tokens);
        result.completion_tokens = usage["completion_tokens"].as_i64().or(result.completion_tokens);
        result.cached_tokens = usage["prompt_tokens_details"]["cached_tokens"]
            .as_i64()
            .or(result.cached_tokens);
    }
    // llama.cpp's own measurements, more precise than anything timed from here.
    let timings = &event["timings"];
    if timings.is_object() {
        result.prompt_tps = timings["prompt_per_second"].as_f64().or(result.prompt_tps);
        result.gen_tps = timings["predicted_per_second"].as_f64().or(result.gen_tps);
        if result.cached_tokens.is_none() {
            result.cached_tokens = timings["cache_n"].as_i64();
        }
    }
}

/// Asks the server what it is: `/v1/models`, plus llama.cpp's `/props` when
/// it has one. Best effort; a field is null when its request fails.
pub async fn server_info(http: &reqwest::Client, base_url: &str, api_key: Option<&str>) -> Value {
    async fn get(http: &reqwest::Client, url: String, api_key: Option<&str>) -> Option<Value> {
        let mut req = http.get(url).timeout(Duration::from_secs(10));
        if let Some(key) = api_key.filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        let resp = req.send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    let models = get(http, endpoint_url(base_url, "models"), api_key).await;
    // /props lives beside /v1, not under it.
    let root = base_url.trim_end_matches('/').trim_end_matches("/v1");
    let mut props = get(http, endpoint_url(root, "props"), api_key).await;
    if let Some(props) = props.as_mut().and_then(Value::as_object_mut) {
        // The chat template is tens of kilobytes and says nothing a run needs.
        props.remove("chat_template");
        props.remove("chat_template_caps");
    }
    serde_json::json!({ "models": models, "props": props })
}

/// Reads a server-sent event stream, handing each JSON `data:` payload to
/// `on_event` until it returns true, the stream says `[DONE]`, or it ends.
async fn read_sse(mut resp: reqwest::Response, mut on_event: impl FnMut(&Value) -> Result<bool>) -> Result<()> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let chunk = tokio::time::timeout(IDLE_TIMEOUT, resp.chunk())
            .await
            .map_err(|_| anyhow!("no data from the model for {} seconds", IDLE_TIMEOUT.as_secs()))?
            .map_err(|e| anyhow!("stream broke: {e}"))?;
        let Some(chunk) = chunk else { return Ok(()) };
        buf.extend_from_slice(&chunk);

        while let Some(newline) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=newline).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                return Ok(());
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
            if on_event(&event)? {
                return Ok(());
            }
        }
    }
}

// --- Responses API -----------------------------------------------------

/// What has arrived of one response so far.
#[derive(Default)]
struct ResponseState {
    result: ChatResult,
    /// Finished output items by their position in the output.
    items: std::collections::BTreeMap<u64, Value>,
    /// Output position of each function call, in order of appearance: its
    /// place in this list is the tool index reported to the caller.
    calls: Vec<u64>,
    /// Why the response stopped short, if it did.
    incomplete: Option<String>,
    finished: bool,
}

/// Sends `body` to `/responses` (OpenAI's Responses API) with streaming
/// on and folds the stream into the same result as [`chat_stream`].
pub async fn responses_stream(
    http: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    mut body: Value,
    mut on_delta: impl FnMut(Delta<'_>),
) -> Result<ChatResult> {
    body["stream"] = Value::Bool(true);
    let started = Instant::now();

    let send = |body: &Value| {
        let mut req = http.post(endpoint_url(base_url, "responses")).json(body);
        if let Some(key) = api_key.filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        req.send()
    };
    let mut resp = send(&body).await.map_err(|e| anyhow!("request failed: {e}"))?;
    if resp.status() == reqwest::StatusCode::BAD_REQUEST && !body["reasoning"]["summary"].is_null() {
        // Reasoning summaries are refused for some accounts and models.
        // They are only for display, so try once more without them.
        let text = resp.text().await.unwrap_or_default();
        if !text.contains("summary") {
            bail!("HTTP 400 Bad Request: {}", text.chars().take(2000).collect::<String>());
        }
        if let Some(reasoning) = body["reasoning"].as_object_mut() {
            reasoning.remove("summary");
        }
        resp = send(&body).await.map_err(|e| anyhow!("request failed: {e}"))?;
    }
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        bail!("HTTP {status}: {}", text.chars().take(2000).collect::<String>());
    }

    let mut state = ResponseState::default();
    read_sse(resp, |event| apply_response_event(event, &mut state, &started, &mut on_delta)).await?;
    if !state.finished {
        bail!("the stream ended before the response was complete");
    }
    let mut result = finish_response(state);
    result.wall_ms = started.elapsed().as_millis() as i64;
    result.gen_tps = measured_tps(result.completion_tokens, result.first_token_ms, result.wall_ms);
    Ok(result)
}

/// Folds one stream event into `state`. Ok(true) ends the stream.
fn apply_response_event(
    event: &Value,
    state: &mut ResponseState,
    started: &Instant,
    on_delta: &mut impl FnMut(Delta<'_>),
) -> Result<bool> {
    let kind = event["type"].as_str().unwrap_or("");
    let index = event["output_index"].as_u64().unwrap_or(0);
    let mut saw_token = false;
    match kind {
        "response.output_text.delta" => {
            if let Some(text) = event["delta"].as_str().filter(|t| !t.is_empty()) {
                state.result.content.push_str(text);
                on_delta(Delta::Content(text));
                saw_token = true;
            }
        }
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            if let Some(text) = event["delta"].as_str().filter(|t| !t.is_empty()) {
                state.result.reasoning.push_str(text);
                on_delta(Delta::Reasoning(text));
                saw_token = true;
            }
        }
        "response.reasoning_summary_part.added" => {
            if !state.result.reasoning.is_empty() {
                state.result.reasoning.push_str("\n\n");
                on_delta(Delta::Reasoning("\n\n"));
            }
        }
        "response.output_item.added" => {
            if event["item"]["type"] == "function_call" {
                state.calls.push(index);
                on_delta(Delta::Tool {
                    index: state.calls.len() - 1,
                    name: event["item"]["name"].as_str(),
                    arguments: "",
                });
                saw_token = true;
            }
        }
        "response.function_call_arguments.delta" => {
            if let Some(text) = event["delta"].as_str().filter(|t| !t.is_empty()) {
                let tool = state.calls.iter().position(|i| *i == index).unwrap_or(0);
                on_delta(Delta::Tool { index: tool, name: None, arguments: text });
                saw_token = true;
            }
        }
        "response.output_item.done" => {
            state.items.insert(index, event["item"].clone());
        }
        "response.completed" | "response.incomplete" => {
            let response = &event["response"];
            // The final output is the record; fall back to the items seen.
            if let Some(output) = response["output"].as_array().filter(|o| !o.is_empty()) {
                state.items = output.iter().cloned().enumerate().map(|(i, item)| (i as u64, item)).collect();
            }
            let usage = &response["usage"];
            state.result.prompt_tokens = usage["input_tokens"].as_i64();
            state.result.completion_tokens = usage["output_tokens"].as_i64();
            state.result.cached_tokens = usage["input_tokens_details"]["cached_tokens"].as_i64();
            if kind == "response.incomplete" {
                let reason = response["incomplete_details"]["reason"].as_str().unwrap_or("incomplete");
                state.incomplete = Some(reason.to_string());
            }
            state.finished = true;
            return Ok(true);
        }
        "response.failed" => {
            let error = &event["response"]["error"];
            bail!("the model server failed the response: {}", error["message"].as_str().unwrap_or(&error.to_string()));
        }
        "error" => {
            bail!("model server error: {}", event["message"].as_str().unwrap_or(&event.to_string()));
        }
        _ => {}
    }
    if saw_token && state.result.first_token_ms.is_none() {
        state.result.first_token_ms = Some(started.elapsed().as_millis() as i64);
    }
    Ok(false)
}

/// Reads the answer out of the finished output items.
fn finish_response(state: ResponseState) -> ChatResult {
    let mut result = state.result;
    let (mut content, mut reasoning) = (String::new(), Vec::new());
    for item in state.items.values() {
        match item["type"].as_str().unwrap_or("") {
            "message" => {
                for part in item["content"].as_array().into_iter().flatten() {
                    if part["type"] == "output_text" {
                        content.push_str(part["text"].as_str().unwrap_or(""));
                    }
                }
            }
            "reasoning" => {
                for part in item["summary"].as_array().into_iter().flatten() {
                    if let Some(text) = part["text"].as_str().filter(|t| !t.is_empty()) {
                        reasoning.push(text.to_string());
                    }
                }
            }
            "function_call" => result.tool_calls.push(ToolCall {
                id: item["call_id"].as_str().unwrap_or("").to_string(),
                name: item["name"].as_str().unwrap_or("").to_string(),
                arguments: item["arguments"].as_str().unwrap_or("").to_string(),
            }),
            _ => {}
        }
    }
    // The items are authoritative; what was streamed stands only if they
    // carry no text.
    if !content.is_empty() {
        result.content = content;
    }
    if !reasoning.is_empty() {
        result.reasoning = reasoning.join("\n\n");
    }
    result.finish_reason = Some(match state.incomplete.as_deref() {
        Some("max_output_tokens") => "length".to_string(),
        Some(other) => other.to_string(),
        None if result.tool_calls.is_empty() => "stop".to_string(),
        None => "tool_calls".to_string(),
    });
    result.response_items = state.items.into_values().collect();
    result
}

/// Generation speed worked out from the clock, for servers that do not
/// report their own (llama.cpp does; cloud APIs do not): tokens generated
/// over the time from the first token to the end of the response.
fn measured_tps(completion_tokens: Option<i64>, first_token_ms: Option<i64>, wall_ms: i64) -> Option<f64> {
    let tokens = completion_tokens.filter(|t| *t > 1)?;
    let generating_ms = wall_ms - first_token_ms?;
    (generating_ms > 0).then(|| tokens as f64 * 1000.0 / generating_ms as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(events: &[&str]) -> ChatResult {
        let mut result = ChatResult::default();
        let started = Instant::now();
        for e in events {
            apply_event(&serde_json::from_str(e).unwrap(), &mut result, &started, &mut |_| {});
        }
        result
    }

    #[test]
    fn tool_call_arguments_arriving_in_pieces_are_joined() {
        let r = fold(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"set_shader","arguments":"{\"sou"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"rce\":\"x\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ]);
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].id, "c1");
        assert_eq!(r.tool_calls[0].name, "set_shader");
        assert_eq!(r.tool_calls[0].arguments, r#"{"source":"x"}"#);
        assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn two_tool_calls_in_one_answer_stay_separate() {
        let r = fold(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"screenshot","arguments":"{\"time\":0}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"screenshot","arguments":"{\"time\":2}"}}]}}]}"#,
        ]);
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(r.tool_calls[1].id, "b");
        assert_eq!(r.tool_calls[1].arguments, r#"{"time":2}"#);
    }

    #[test]
    fn a_responses_stream_folds_into_text_reasoning_and_a_tool_call() {
        let started = Instant::now();
        let mut state = ResponseState::default();
        let mut seen: Vec<String> = Vec::new();
        let events = [
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[]}}"#,
            r#"{"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"Plan the sky."}"#,
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"Plan the sky."}],"encrypted_content":"abc"}}"#,
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_9","name":"set_shader","arguments":""}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"{\"source\":"}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"\"x\"}"}"#,
            r#"{"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_9","name":"set_shader","arguments":"{\"source\":\"x\"}"}}"#,
        ];
        for raw in events {
            let event: Value = serde_json::from_str(raw).unwrap();
            let done = apply_response_event(&event, &mut state, &started, &mut |d| {
                seen.push(match d {
                    Delta::Content(t) => format!("c:{t}"),
                    Delta::Reasoning(t) => format!("r:{t}"),
                    Delta::Tool { index, name, arguments } => format!("t{index}:{}:{arguments}", name.unwrap_or("")),
                })
            })
            .unwrap();
            assert!(!done);
        }
        // A completed event with no output array falls back to the items seen.
        let completed: Value = serde_json::from_str(
            r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":900,"output_tokens":120,"input_tokens_details":{"cached_tokens":800}}}}"#,
        )
        .unwrap();
        assert!(apply_response_event(&completed, &mut state, &started, &mut |_| {}).unwrap());

        let result = finish_response(state);
        assert_eq!(seen[0], "r:Plan the sky.");
        assert_eq!(seen[1], "t0:set_shader:");
        assert_eq!(result.reasoning, "Plan the sky.");
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].id, "call_9");
        assert_eq!(result.tool_calls[0].arguments, r#"{"source":"x"}"#);
        assert_eq!(result.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!((result.prompt_tokens, result.completion_tokens, result.cached_tokens), (Some(900), Some(120), Some(800)));
        assert_eq!(result.response_items.len(), 2);
        assert_eq!(result.response_items[0]["encrypted_content"], "abc");
    }

    #[test]
    fn a_response_cut_off_by_the_token_limit_or_failed_is_reported() {
        let started = Instant::now();
        let mut state = ResponseState::default();
        let cut: Value = serde_json::from_str(
            r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":"half"}]}],"usage":{}}}"#,
        )
        .unwrap();
        assert!(apply_response_event(&cut, &mut state, &started, &mut |_| {}).unwrap());
        let result = finish_response(state);
        assert_eq!(result.content, "half");
        assert_eq!(result.finish_reason.as_deref(), Some("length"));

        let failed: Value =
            serde_json::from_str(r#"{"type":"response.failed","response":{"error":{"code":"server_error","message":"boom"}}}"#).unwrap();
        let err = apply_response_event(&failed, &mut ResponseState::default(), &started, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("boom"));
    }

    #[test]
    fn speed_is_measured_from_the_clock_when_the_server_reports_none() {
        assert_eq!(measured_tps(Some(500), Some(1000), 11_000), Some(50.0));
        assert_eq!(measured_tps(None, Some(1000), 11_000), None);
        assert_eq!(measured_tps(Some(500), None, 11_000), None);
        assert_eq!(measured_tps(Some(500), Some(11_000), 11_000), None);
    }

    #[test]
    fn usage_and_server_timings_are_read_from_the_final_chunk() {
        let r = fold(&[
            r#"{"choices":[{"delta":{"reasoning_content":"hm"}}]}"#,
            r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":35,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":30}},"timings":{"prompt_per_second":500.0,"predicted_per_second":72.5}}"#,
        ]);
        assert_eq!(r.content, "hi");
        assert_eq!(r.reasoning, "hm");
        assert_eq!(r.prompt_tokens, Some(35));
        assert_eq!(r.cached_tokens, Some(30));
        assert_eq!(r.completion_tokens, Some(7));
        assert_eq!(r.gen_tps, Some(72.5));
        assert!(r.first_token_ms.is_some());
    }

    #[test]
    fn urls_join_without_doubling_slashes() {
        assert_eq!(endpoint_url("http://h:1/v1/", "/models"), "http://h:1/v1/models");
        assert_eq!(endpoint_url("http://h:1/v1", "chat/completions"), "http://h:1/v1/chat/completions");
    }
}
