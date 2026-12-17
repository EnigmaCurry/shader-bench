//! `/api/bench`: endpoints, prompts, sessions and their recorded data.

use std::convert::Infallible;
use std::time::Duration;

use aide::axum::ApiRouter;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures_util::stream::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::BroadcastStream;

use crate::bench::{agent, llm, renderer, store};
use crate::prelude::*;
use crate::render;
use crate::response::{ApiJson, json_error, json_ok};

pub fn router() -> ApiRouter<AppState> {
    ApiRouter::<AppState>::new()
        .route("/wrapper", get(wrapper))
        .route("/defaults", get(defaults))
        .route("/events", get(events))
        .route("/endpoints", get(list_endpoints).post(create_endpoint))
        .route("/endpoints/{id}", post(update_endpoint).delete(delete_endpoint))
        .route("/endpoints/{id}/probe", get(probe_endpoint))
        .route("/prompts", get(list_prompts).post(save_prompt))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}", get(get_session).post(review_session).delete(delete_session))
        .route("/sessions/{id}/messages", post(post_message))
        .route("/sessions/{id}/shader", post(post_shader))
        .route("/sessions/{id}/stop", post(stop_session))
        .route("/shaders/{id}", get(get_shader))
        .route("/screenshots/{id}", get(get_screenshot))
}

type ApiResult<T = Value> = Result<ApiJson<T>, AppError>;
use crate::errors::AppError;

fn bad_request<T>(msg: impl Into<String>) -> ApiResult<T> {
    Ok(json_error(StatusCode::BAD_REQUEST, msg))
}

fn not_found<T>(what: &str) -> ApiResult<T> {
    Ok(json_error(StatusCode::NOT_FOUND, format!("{what} not found")))
}

/// The GLSL the harness puts around a shader, so the browser's live view
/// compiles exactly what the headless renderer does.
async fn wrapper() -> ApiJson<Value> {
    json_ok(json!({
        "vertex": render::VERTEX_SHADER,
        "prelude": render::FRAGMENT_PRELUDE,
        "epilogue": render::FRAGMENT_EPILOGUE,
    }))
}

async fn defaults() -> ApiJson<Value> {
    json_ok(json!({
        "params": agent::Params::default(),
        "system_prompt": {
            "interactive": agent::system_prompt_for("interactive"),
            "benchmark": agent::system_prompt_for("benchmark"),
        },
    }))
}

#[derive(Deserialize)]
struct EventsQuery {
    session: Option<i64>,
}

/// Live events, for one session or for all of them.
async fn events(
    State(state): State<AppState>,
    Query(q): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let stream = BroadcastStream::new(state.bench.events.subscribe()).filter_map(move |item| async move {
        let event = item.ok()?;
        if q.session.is_some_and(|id| id != event.session_id) {
            return None;
        }
        Some(Ok(SseEvent::default().event(event.kind).data(serde_json::to_string(&event).ok()?)))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text(""))
}

// --- endpoints ---------------------------------------------------------

fn endpoint_json(e: &store::Endpoint) -> Value {
    let mut v = serde_json::to_value(e).unwrap_or_default();
    v["has_api_key"] = json!(e.api_key.as_deref().is_some_and(|k| !k.is_empty()));
    v
}

async fn list_endpoints(State(state): State<AppState>) -> ApiResult {
    let endpoints = store::list_endpoints(&state.db).await?;
    Ok(json_ok(json!(endpoints.iter().map(endpoint_json).collect::<Vec<_>>())))
}

#[derive(Deserialize)]
struct EndpointBody {
    name: String,
    base_url: String,
    /// Absent or empty keeps the stored key when updating.
    api_key: Option<String>,
    model: String,
    #[serde(default = "yes")]
    vision: bool,
    #[serde(default)]
    notes: String,
}

fn yes() -> bool {
    true
}

impl EndpointBody {
    fn check(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            Some("name is required")
        } else if !(self.base_url.starts_with("http://") || self.base_url.starts_with("https://")) {
            Some("base_url must start with http:// or https://")
        } else if self.model.trim().is_empty() {
            Some("model is required")
        } else {
            None
        }
    }

    fn input(&self) -> store::EndpointInput<'_> {
        store::EndpointInput {
            name: self.name.trim(),
            base_url: self.base_url.trim(),
            api_key: self.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty()),
            model: self.model.trim(),
            vision: self.vision,
            notes: &self.notes,
        }
    }
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(db) if db.is_unique_violation())
}

async fn create_endpoint(State(state): State<AppState>, Json(body): Json<EndpointBody>) -> ApiResult {
    if let Some(msg) = body.check() {
        return bad_request(msg);
    }
    match store::insert_endpoint(&state.db, body.input()).await {
        Ok(e) => Ok(json_ok(endpoint_json(&e))),
        Err(e) if is_unique_violation(&e) => bad_request("an endpoint with that name already exists"),
        Err(e) => Err(e.into()),
    }
}

async fn update_endpoint(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<EndpointBody>,
) -> ApiResult {
    if let Some(msg) = body.check() {
        return bad_request(msg);
    }
    match store::update_endpoint(&state.db, id, body.input()).await {
        Ok(Some(e)) => Ok(json_ok(endpoint_json(&e))),
        Ok(None) => not_found("endpoint"),
        Err(e) if is_unique_violation(&e) => bad_request("an endpoint with that name already exists"),
        Err(e) => Err(e.into()),
    }
}

async fn delete_endpoint(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    store::archive_endpoint(&state.db, id).await?;
    Ok(json_ok(json!({})))
}

/// Asks the endpoint's server what it is running.
async fn probe_endpoint(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let Some(endpoint) = store::get_endpoint(&state.db, id).await? else {
        return not_found("endpoint");
    };
    let info = llm::server_info(&state.bench.http, &endpoint.base_url, endpoint.api_key.as_deref()).await;
    Ok(json_ok(info))
}

// --- prompts -----------------------------------------------------------

async fn list_prompts(State(state): State<AppState>) -> ApiResult<Vec<store::Prompt>> {
    Ok(json_ok(store::list_prompts(&state.db).await?))
}

#[derive(Deserialize)]
struct PromptBody {
    name: String,
    body: String,
}

async fn save_prompt(State(state): State<AppState>, Json(body): Json<PromptBody>) -> ApiResult<store::Prompt> {
    if body.name.trim().is_empty() || body.body.trim().is_empty() {
        return bad_request("a prompt needs a name and some text");
    }
    Ok(json_ok(store::save_prompt(&state.db, body.name.trim(), &body.body).await?))
}

// --- sessions ----------------------------------------------------------

#[derive(Deserialize)]
struct ListQuery {
    kind: Option<String>,
}

async fn list_sessions(State(state): State<AppState>, Query(q): Query<ListQuery>) -> ApiResult {
    let sessions = store::list_sessions(&state.db, q.kind.as_deref()).await?;
    let rows: Vec<Value> = sessions
        .iter()
        .map(|s| {
            let mut row = serde_json::to_value(s).unwrap_or_default();
            row["live"] = json!(state.bench.live(s.session.id));
            row
        })
        .collect();
    Ok(json_ok(json!(rows)))
}

#[derive(Deserialize)]
struct CreateSession {
    /// `interactive` or `benchmark`.
    kind: String,
    endpoint_id: i64,
    #[serde(default)]
    title: String,
    /// Benchmark: the saved prompt to run. Its text becomes the only user
    /// message.
    prompt_id: Option<i64>,
    /// Overrides the default instructions.
    system_prompt: Option<String>,
    #[serde(default)]
    params: Option<agent::Params>,
    /// Benchmark: how many identical runs to queue. Sampling makes single
    /// runs noisy, so comparisons want several.
    #[serde(default = "one")]
    count: u32,
}

fn one() -> u32 {
    1
}

async fn create_session(State(state): State<AppState>, Json(body): Json<CreateSession>) -> ApiResult {
    let benchmark = match body.kind.as_str() {
        "benchmark" => true,
        "interactive" => false,
        _ => return bad_request("kind must be 'interactive' or 'benchmark'"),
    };
    let Some(endpoint) = store::get_endpoint(&state.db, body.endpoint_id).await? else {
        return not_found("endpoint");
    };
    let prompt = match body.prompt_id {
        Some(id) => match store::get_prompt(&state.db, id).await? {
            Some(p) => Some(p),
            None => return not_found("prompt"),
        },
        None => None,
    };
    if benchmark && prompt.is_none() {
        return bad_request("a benchmark run needs prompt_id");
    }
    let params = body.params.unwrap_or_default();
    if params.max_steps == 0 || params.width == 0 || params.height == 0 || params.width > 4096 || params.height > 4096 {
        return bad_request("max_steps must be at least 1 and the size between 1 and 4096");
    }
    let count = if benchmark { body.count.clamp(1, 50) } else { 1 };

    let info = llm::server_info(&state.bench.http, &endpoint.base_url, endpoint.api_key.as_deref()).await;
    if benchmark && info["models"].is_null() {
        return bad_request(format!(
            "{} did not answer GET /models: it is unreachable or rejected the API key. Nothing was queued.",
            endpoint.base_url
        ));
    }
    // A llama.cpp server says whether its vision projector is loaded. Sending
    // images to one without it fails on the first screenshot, so stop here.
    if endpoint.vision && info["props"]["modalities"]["vision"] == json!(false) {
        return bad_request(format!(
            "'{}' is set to receive screenshots as images, but its server reports that vision is off. \
             Start the server with its vision projector, or add this model again without images.",
            endpoint.name
        ));
    }
    let system_prompt = body
        .system_prompt
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| agent::system_prompt_for(&body.kind));

    let mut ids = Vec::new();
    for _ in 0..count {
        let session = store::insert_session(
            &state.db,
            store::NewSession {
                kind: &body.kind,
                title: &body.title,
                endpoint: &endpoint,
                server_info: Some(info.to_string()),
                system_prompt: &system_prompt,
                prompt_id: prompt.as_ref().map(|p| p.id),
                params: serde_json::to_string(&params).unwrap_or_default(),
                status: if benchmark { "queued" } else { "idle" },
            },
        )
        .await?;
        if let (true, Some(prompt)) = (benchmark, &prompt) {
            store::insert_message(&state.db, session.id, &json!({ "role": "user", "content": prompt.body })).await?;
            state.bench.spawn_turn(session.id);
        }
        ids.push(session.id);
    }
    Ok(json_ok(json!({ "ids": ids })))
}

/// Everything recorded for one session.
async fn get_session(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let Some(summary) = store::session_summary(&state.db, id).await? else {
        return not_found("session");
    };
    let messages: Vec<Value> = store::list_messages(&state.db, id)
        .await?
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "created_at": m.created_at,
                "body": serde_json::from_str::<Value>(&m.body).unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(json_ok(json!({
        "session": summary,
        "running": state.bench.is_running(id),
        "live": state.bench.live(id),
        "messages": messages,
        "requests": store::list_requests(&state.db, id).await?,
        "tool_calls": store::list_tool_calls(&state.db, id).await?,
        "shaders": store::list_shaders(&state.db, id).await?,
        "screenshots": store::list_screenshots(&state.db, id).await?,
    })))
}

#[derive(Deserialize)]
struct ReviewBody {
    rating: Option<i64>,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    title: String,
}

async fn review_session(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<ReviewBody>,
) -> ApiResult {
    if body.rating.is_some_and(|r| !(1..=5).contains(&r)) {
        return bad_request("rating must be 1 to 5");
    }
    store::set_review(&state.db, id, body.rating, &body.notes, &body.title).await?;
    Ok(json_ok(json!({})))
}

async fn delete_session(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    if state.bench.is_running(id) {
        return bad_request("stop the session before deleting it");
    }
    store::delete_session(&state.db, id).await?;
    Ok(json_ok(json!({})))
}

#[derive(Deserialize)]
struct MessageBody {
    text: String,
    /// A shader the person edited by hand since the model last saw the
    /// code; its source is shown to the model along with the message.
    shader_id: Option<i64>,
}

/// The person's turn in an interactive session; starts the model working.
async fn post_message(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<MessageBody>,
) -> ApiResult {
    let Some(session) = store::get_session(&state.db, id).await? else {
        return not_found("session");
    };
    if session.kind != "interactive" {
        return bad_request("a benchmark run takes no further messages");
    }
    if state.bench.is_running(id) {
        return bad_request("the model is still working; stop it first or wait");
    }
    if body.text.trim().is_empty() {
        return bad_request("the message is empty");
    }
    let mut text = body.text.clone();
    if let Some(shader_id) = body.shader_id {
        match store::get_shader(&state.db, shader_id).await? {
            Some(shader) if shader.session_id == id => {
                text = format!(
                    "[harness] The user edited the shader by hand. It is now the current shader{}:\n\n```glsl\n{}\n```\n\n{}",
                    if shader.compiled { "" } else { " (it does not compile)" },
                    shader.source,
                    text
                );
            }
            _ => return not_found("shader"),
        }
    }
    store::insert_message(&state.db, id, &json!({ "role": "user", "content": text })).await?;
    state.bench.spawn_turn(id);
    Ok(json_ok(json!({})))
}

#[derive(Deserialize)]
struct ShaderBody {
    source: String,
}

/// Saves a hand edit as the session's current shader.
async fn post_shader(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<ShaderBody>,
) -> ApiResult {
    let Some(session) = store::get_session(&state.db, id).await? else {
        return not_found("session");
    };
    if session.kind != "interactive" {
        return bad_request("only interactive sessions take hand edits");
    }
    if state.bench.is_running(id) {
        return bad_request("the model is working on this shader; stop it first or wait");
    }
    let params: agent::Params = serde_json::from_str(&session.params).unwrap_or_default();
    let rendered = renderer::render(&state.bench.render, &body.source, 0.0, params.width, params.height).await?;
    let (compiled, log) = match rendered {
        renderer::Rendered::Frame { .. } => (true, String::new()),
        renderer::Rendered::ShaderError(log) | renderer::Rendered::Failed(log) => (false, log),
    };
    let shader_id = store::insert_shader(&state.db, id, "user", &body.source, compiled, &log).await?;
    Ok(json_ok(json!({ "id": shader_id, "compiled": compiled, "compile_log": log })))
}

async fn stop_session(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    Ok(json_ok(json!({ "stopped": state.bench.cancel(id) })))
}

async fn get_shader(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<store::Shader> {
    match store::get_shader(&state.db, id).await? {
        Some(shader) => Ok(json_ok(shader)),
        None => not_found("shader"),
    }
}

async fn get_screenshot(State(state): State<AppState>, Path(id): Path<String>) -> Result<Response, AppError> {
    // Accept "12" and "12.png".
    let Some(id) = id_from(&id) else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    match store::screenshot_png(&state.db, id).await? {
        Some(png) => Ok((
            [
                (header::CONTENT_TYPE, "image/png"),
                // A screenshot row never changes.
                (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
            ],
            png,
        )
            .into_response()),
        None => Ok(StatusCode::NOT_FOUND.into_response()),
    }
}

fn id_from(segment: &str) -> Option<i64> {
    segment.strip_suffix(".png").unwrap_or(segment).parse().ok()
}
