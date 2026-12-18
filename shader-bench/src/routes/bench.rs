//! `/api/bench`: endpoints, prompts, sessions and their recorded data.

use std::convert::Infallible;
use std::time::Duration;

use aide::axum::ApiRouter;
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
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
        .route("/probe", post(probe_unsaved))
        .route("/prompts", get(list_prompts).post(save_prompt))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}", get(get_session).post(review_session).delete(delete_session))
        .route("/sessions/{id}/messages", post(post_message))
        .route("/sessions/{id}/shader", post(post_shader))
        .route("/sessions/{id}/stop", post(stop_session))
        .route("/shaders/{id}", get(get_shader))
        .route("/screenshots/{id}", get(get_screenshot))
        .route("/video", post(export_video))
        .route("/images", post(upload_image))
        .route("/images/{id}", get(get_image))
        // Room for a reference image sent as base64 in JSON.
        .layer(DefaultBodyLimit::max(MAX_IMAGE_BYTES * 2))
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
            "interactive": agent::system_prompt_for("interactive", false),
            "benchmark": agent::system_prompt_for("benchmark", false),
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
    /// Empty means "whatever the server is running", detected per session.
    #[serde(default)]
    model: String,
    #[serde(default = "yes")]
    vision: bool,
    #[serde(default)]
    notes: String,
    /// `chat` (the default) or `responses`.
    #[serde(default = "chat_api")]
    api: String,
    /// When updating: forget the stored key instead of keeping it.
    #[serde(default)]
    clear_api_key: bool,
}

fn chat_api() -> String {
    "chat".to_string()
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
        } else if !matches!(self.api.as_str(), "chat" | "responses") {
            Some("api must be 'chat' or 'responses'")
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
            api: &self.api,
            clear_api_key: self.clear_api_key,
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

#[derive(Deserialize)]
struct ProbeBody {
    base_url: String,
    api_key: Option<String>,
    /// A saved server being edited: its stored key is used when none is
    /// typed, since the form never shows the key.
    endpoint_id: Option<i64>,
}

/// Asks a server that has not been saved yet what it offers, so its models
/// can be listed while it is being added.
async fn probe_unsaved(State(state): State<AppState>, Json(body): Json<ProbeBody>) -> ApiResult {
    let base_url = body.base_url.trim();
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return bad_request("base_url must start with http:// or https://");
    }
    let typed = body.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty());
    let stored = match (typed, body.endpoint_id) {
        (None, Some(id)) => store::get_endpoint(&state.db, id).await?.and_then(|e| e.api_key),
        _ => None,
    };
    let key = typed.or(stored.as_deref());
    Ok(json_ok(llm::server_info(&state.bench.http, base_url, key).await))
}

// --- prompts -----------------------------------------------------------

async fn list_prompts(State(state): State<AppState>) -> ApiResult<Vec<store::Prompt>> {
    Ok(json_ok(store::list_prompts(&state.db).await?))
}

#[derive(Deserialize)]
struct PromptBody {
    name: String,
    body: String,
    /// Reference images, by id from POST /images.
    #[serde(default)]
    images: Vec<i64>,
}

// --- reference images --------------------------------------------------

/// Largest reference image accepted, after the browser has scaled it down.
const MAX_IMAGE_BYTES: usize = 6 * 1024 * 1024;
/// Most reference images on one prompt or message.
const MAX_IMAGES: usize = 4;

#[derive(Deserialize)]
struct ImageBody {
    /// `data:image/png;base64,...`
    data_url: String,
}

/// Splits a data URL into its MIME type and bytes, for the image types a
/// vision model takes.
fn decode_data_url(url: &str) -> Result<(String, Vec<u8>), &'static str> {
    use base64::Engine as _;
    let rest = url.strip_prefix("data:").ok_or("not a data URL")?;
    let (meta, encoded) = rest.split_once(',').ok_or("not a data URL")?;
    let mime = meta.strip_suffix(";base64").ok_or("the image must be base64 encoded")?;
    if !matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
        return Err("the image must be a PNG, JPEG or WebP");
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| "the image data is not valid base64")?;
    if data.is_empty() {
        return Err("the image is empty");
    }
    if data.len() > MAX_IMAGE_BYTES {
        return Err("the image is larger than 6 MB");
    }
    Ok((mime.to_string(), data))
}

async fn upload_image(State(state): State<AppState>, Json(body): Json<ImageBody>) -> ApiResult {
    match decode_data_url(&body.data_url) {
        Ok((mime, data)) => Ok(json_ok(json!({ "id": store::insert_image(&state.db, &mime, &data).await? }))),
        Err(why) => bad_request(why),
    }
}

async fn get_image(State(state): State<AppState>, Path(id): Path<i64>) -> Result<Response, AppError> {
    match store::get_image(&state.db, id).await? {
        Some((mime, data)) => Ok((
            [
                (header::CONTENT_TYPE, mime),
                // An image row never changes.
                (header::CACHE_CONTROL, "private, max-age=31536000, immutable".to_string()),
            ],
            data,
        )
            .into_response()),
        None => Ok(StatusCode::NOT_FOUND.into_response()),
    }
}

/// Why these images cannot go on a prompt or message, if they cannot.
async fn images_problem(state: &AppState, images: &[i64]) -> Result<Option<String>, AppError> {
    if images.len() > MAX_IMAGES {
        return Ok(Some(format!("at most {MAX_IMAGES} reference images")));
    }
    for id in images {
        if !store::image_exists(&state.db, *id).await? {
            return Ok(Some(format!("reference image {id} does not exist")));
        }
    }
    Ok(None)
}

/// A user message: plain text, or text followed by its reference images.
fn user_message(text: &str, images: &[i64]) -> Value {
    if images.is_empty() {
        return json!({ "role": "user", "content": text });
    }
    let mut parts = vec![json!({ "type": "text", "text": text })];
    parts.extend(images.iter().map(|id| json!({ "type": "image", "id": id })));
    json!({ "role": "user", "content": parts })
}

const NEEDS_VISION: &str = "this has reference images, but the model server is text-only (its vision is off), so it could not see them";

async fn save_prompt(State(state): State<AppState>, Json(body): Json<PromptBody>) -> ApiResult<store::Prompt> {
    if body.name.trim().is_empty() || body.body.trim().is_empty() {
        return bad_request("a prompt needs a name and some text");
    }
    if let Some(problem) = images_problem(&state, &body.images).await? {
        return bad_request(&problem);
    }
    Ok(json_ok(store::save_prompt(&state.db, body.name.trim(), &body.body, &body.images).await?))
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
    /// Which of the server's models to use. Absent detects it.
    model: Option<String>,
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
    let mut params = body.params.unwrap_or_default();
    // How the server is spoken to belongs to the server, not the request.
    params.api = endpoint.api.clone();
    if params.max_steps == 0 || params.width == 0 || params.height == 0 || params.width > 4096 || params.height > 4096 {
        return bad_request("max_steps must be at least 1 and the size between 1 and 4096");
    }
    let count = if benchmark { body.count.clamp(1, 50) } else { 1 };

    let info = llm::server_info(&state.bench.http, &endpoint.base_url, endpoint.api_key.as_deref()).await;
    // Not every OpenAI-compatible API lists its models. With a model named
    // there is something to try; without one there is nothing to go on.
    let named = !endpoint.model.trim().is_empty() || body.model.as_deref().is_some_and(|m| !m.trim().is_empty());
    if benchmark && info["models"].is_null() && !named {
        return bad_request(format!(
            "{} did not answer GET /models: it is unreachable or rejected the API key, and no model is set for \
             this server. Nothing was queued.",
            endpoint.base_url
        ));
    }
    let (model, vision) = match detect(&endpoint, body.model.as_deref(), &info) {
        Ok(found) => found,
        Err(msg) => return bad_request(msg),
    };
    if !vision && prompt.as_ref().is_some_and(|p| !p.image_ids().is_empty()) {
        return bad_request(NEEDS_VISION);
    }
    let system_prompt = body
        .system_prompt
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| agent::system_prompt_for(&body.kind, params.edit_tool));

    let mut ids = Vec::new();
    for _ in 0..count {
        let session = store::insert_session(
            &state.db,
            store::NewSession {
                kind: &body.kind,
                title: &body.title,
                endpoint: &endpoint,
                model: &model,
                vision,
                server_info: Some(info.to_string()),
                system_prompt: &system_prompt,
                prompt_id: prompt.as_ref().map(|p| p.id),
                params: serde_json::to_string(&params).unwrap_or_default(),
                status: if benchmark { "queued" } else { "idle" },
            },
        )
        .await?;
        if let (true, Some(prompt)) = (benchmark, &prompt) {
            store::insert_message(&state.db, session.id, &user_message(&prompt.body, &prompt.image_ids())).await?;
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

/// Works out which model a session will talk to and whether it can be sent
/// images, from what the server reports about itself.
///
/// Model: the one asked for, else the endpoint's stored id, else whatever
/// the server lists. A server that lists exactly one model (llama.cpp) is
/// taken at its word whatever was asked for, since that is what will answer.
/// Vision: llama.cpp says whether its projector is loaded; other servers do
/// not say, and the endpoint's own setting stands.
fn detect(endpoint: &store::Endpoint, wanted: Option<&str>, info: &Value) -> Result<(String, bool), String> {
    let listed: Vec<&str> = info["models"]["data"]
        .as_array()
        .map(|models| models.iter().filter_map(|m| m["id"].as_str()).collect())
        .unwrap_or_default();
    let wanted = wanted
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or(Some(endpoint.model.trim()).filter(|m| !m.is_empty()));

    let model = match (wanted, listed.as_slice()) {
        (_, [only]) => only.to_string(),
        (Some(m), []) => m.to_string(),
        (Some(m), _) if listed.contains(&m) => m.to_string(),
        (Some(m), _) => {
            return Err(format!("the server does not offer a model named '{m}'. It offers: {}", listed.join(", ")));
        }
        (None, []) => return Err("the server lists no models; set a model id on this server".to_string()),
        (None, _) => {
            return Err(format!("the server offers several models; choose one: {}", listed.join(", ")));
        }
    };
    let vision = info["props"]["modalities"]["vision"].as_bool().unwrap_or(endpoint.vision);
    Ok((model, vision))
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
    /// Reference images, by id from POST /images.
    #[serde(default)]
    images: Vec<i64>,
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
    if let Some(problem) = images_problem(&state, &body.images).await? {
        return bad_request(&problem);
    }
    if !session.vision && !body.images.is_empty() {
        return bad_request(NEEDS_VISION);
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
    store::insert_message(&state.db, id, &user_message(&text, &body.images)).await?;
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

#[derive(Deserialize, schemars::JsonSchema)]
struct VideoBody {
    source: String,
    seconds: f32,
    #[serde(default = "default_fps")]
    fps: u32,
    #[serde(default = "default_video_width")]
    width: u32,
    #[serde(default = "default_video_height")]
    height: u32,
}

fn default_fps() -> u32 {
    60
}
fn default_video_width() -> u32 {
    1280
}
fn default_video_height() -> u32 {
    720
}

/// Why a video request cannot be rendered, if it cannot.
fn video_problem(body: &VideoBody) -> Option<&'static str> {
    if body.source.trim().is_empty() {
        Some("there is no shader to render")
    } else if !body.seconds.is_finite() || body.seconds < 0.1 || body.seconds > 120.0 {
        Some("the length must be between 0.1 and 120 seconds")
    } else if !(1..=60).contains(&body.fps) {
        Some("the frame rate must be between 1 and 60")
    } else if body.width < 16 || body.height < 16 || body.width > 1920 || body.height > 1920 {
        Some("width and height must be between 16 and 1920")
    } else if body.width % 2 != 0 || body.height % 2 != 0 {
        Some("width and height must be even numbers")
    } else {
        None
    }
}

/// Renders some seconds of a shader, starting at iTime 0, as an MP4.
async fn export_video(State(state): State<AppState>, Json(body): Json<VideoBody>) -> Result<Response, AppError> {
    let refuse = |msg: &str| (StatusCode::BAD_REQUEST, Json(json!({ "error": "bad_request", "message": msg }))).into_response();
    if let Some(problem) = video_problem(&body) {
        return Ok(refuse(problem));
    }
    let rendered =
        renderer::render_video(&state.bench.render, &body.source, body.seconds, body.fps, body.width, body.height)
            .await?;
    Ok(match rendered {
        renderer::Rendered::Frame { png: mp4, .. } => (
            [
                (header::CONTENT_TYPE, "video/mp4"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"shader.mp4\""),
                (header::CACHE_CONTROL, "no-store"),
            ],
            mp4,
        )
            .into_response(),
        renderer::Rendered::ShaderError(log) => refuse(&format!("the shader does not compile:\n{log}")),
        renderer::Rendered::Failed(why) => refuse(&why),
    })
}

fn id_from(segment: &str) -> Option<i64> {
    segment.strip_suffix(".png").unwrap_or(segment).parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(model: &str, vision: bool) -> store::Endpoint {
        store::Endpoint {
            id: 1,
            name: "server".into(),
            base_url: "http://h/v1".into(),
            api_key: None,
            model: model.into(),
            vision,
            notes: String::new(),
            archived: false,
            created_at: String::new(),
            api: "chat".into(),
        }
    }

    #[test]
    fn data_urls_are_decoded_and_limited_to_image_types() {
        assert_eq!(decode_data_url("data:image/png;base64,aGk="), Ok(("image/png".to_string(), b"hi".to_vec())));
        assert!(decode_data_url("data:text/html;base64,aGk=").unwrap_err().contains("PNG"));
        assert!(decode_data_url("data:image/png,hi").unwrap_err().contains("base64"));
        assert!(decode_data_url("https://example.com/a.png").is_err());
        assert!(decode_data_url("data:image/png;base64,").unwrap_err().contains("empty"));
    }

    #[test]
    fn a_message_with_images_carries_them_after_the_text() {
        assert_eq!(user_message("hi", &[]), json!({ "role": "user", "content": "hi" }));
        assert_eq!(
            user_message("hi", &[7, 9])["content"],
            json!([{ "type": "text", "text": "hi" }, { "type": "image", "id": 7 }, { "type": "image", "id": 9 }])
        );
    }

    #[test]
    fn video_requests_are_checked_before_rendering() {
        let ok = VideoBody { source: "x".into(), seconds: 10.0, fps: 60, width: 1280, height: 720 };
        assert_eq!(video_problem(&ok), None);
        assert!(video_problem(&VideoBody { seconds: 500.0, ..clone(&ok) }).unwrap().contains("seconds"));
        assert!(video_problem(&VideoBody { width: 641, ..clone(&ok) }).unwrap().contains("even"));
        assert!(video_problem(&VideoBody { fps: 0, ..clone(&ok) }).unwrap().contains("frame rate"));
        assert!(video_problem(&VideoBody { source: " ".into(), ..clone(&ok) }).unwrap().contains("no shader"));
    }

    fn clone(b: &VideoBody) -> VideoBody {
        VideoBody { source: b.source.clone(), seconds: b.seconds, fps: b.fps, width: b.width, height: b.height }
    }

    #[test]
    fn a_server_with_one_model_decides_the_model_and_its_vision() {
        let info = json!({
            "models": { "data": [{ "id": "qwen4-35b-a3b" }] },
            "props": { "modalities": { "vision": false } },
        });
        assert_eq!(detect(&endpoint("", true), None, &info), Ok(("qwen4-35b-a3b".to_string(), false)));
        // Even a stale stored id gives way to what is actually loaded.
        assert_eq!(detect(&endpoint("old-name", true), None, &info).unwrap().0, "qwen4-35b-a3b");
    }

    #[test]
    fn a_server_with_several_models_needs_a_choice_it_offers() {
        let info = json!({ "models": { "data": [{ "id": "a" }, { "id": "b" }] }, "props": null });
        assert!(detect(&endpoint("", true), None, &info).unwrap_err().contains("choose one"));
        assert!(detect(&endpoint("", true), Some("c"), &info).unwrap_err().contains("does not offer"));
        assert_eq!(detect(&endpoint("", true), Some("b"), &info), Ok(("b".to_string(), true)));
        assert_eq!(detect(&endpoint("a", false), None, &info), Ok(("a".to_string(), false)));
    }

    #[test]
    fn a_server_that_does_not_report_vision_keeps_the_stored_setting() {
        let info = json!({ "models": { "data": [{ "id": "a" }] }, "props": null });
        assert!(detect(&endpoint("a", true), None, &info).unwrap().1);
        assert!(!detect(&endpoint("a", false), None, &info).unwrap().1);
    }
}
