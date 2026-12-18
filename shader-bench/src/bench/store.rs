//! Everything the harness reads from and writes to SQLite.

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, SqlitePool};

use super::llm::ChatResult;

type Result<T> = sqlx::Result<T>;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Endpoint {
    pub id: i64,
    pub name: String,
    pub base_url: String,
    /// Never sent to the browser; `has_api_key` says whether one is set.
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
    pub model: String,
    pub vision: bool,
    pub notes: String,
    pub archived: bool,
    pub created_at: String,
    /// `chat` or `responses`: which API the server is spoken to with.
    pub api: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Prompt {
    pub id: i64,
    pub name: String,
    pub body: String,
    pub created_at: String,
    /// Reference image ids, as a JSON array.
    pub images: String,
}

impl Prompt {
    pub fn image_ids(&self) -> Vec<i64> {
        serde_json::from_str(&self.images).unwrap_or_default()
    }
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Session {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub endpoint_id: Option<i64>,
    pub endpoint_name: String,
    pub base_url: String,
    pub model: String,
    pub vision: bool,
    pub server_info: Option<String>,
    pub system_prompt: String,
    pub prompt_id: Option<i64>,
    pub params: String,
    pub status: String,
    pub error: Option<String>,
    pub done_summary: Option<String>,
    pub rating: Option<i64>,
    pub notes: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub active_ms: i64,
}

/// A session with its totals, for lists and comparisons.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SessionSummary {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub session: Session,
    pub prompt_name: Option<String>,
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// Generation speed over the whole session: tokens generated divided by
    /// the time the server spent generating them.
    pub gen_tps: Option<f64>,
    pub shaders: i64,
    pub compile_failures: i64,
    /// edit_shader calls, and those whose text did not match the shader.
    pub edits: i64,
    pub edit_failures: i64,
    pub screenshots: i64,
    pub tool_errors: i64,
    pub last_screenshot_id: Option<i64>,
    pub last_shader_id: Option<i64>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Message {
    pub id: i64,
    pub role: String,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Request {
    pub id: i64,
    pub started_at: String,
    pub wall_ms: Option<i64>,
    pub first_token_ms: Option<i64>,
    pub prompt_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub prompt_tps: Option<f64>,
    pub gen_tps: Option<f64>,
    pub finish_reason: Option<String>,
    pub tool_calls: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Shader {
    pub id: i64,
    pub session_id: i64,
    pub author: String,
    pub source: String,
    pub compiled: bool,
    pub compile_log: String,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ScreenshotMeta {
    pub id: i64,
    pub shader_id: i64,
    pub time: f64,
    pub stats: String,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ToolCallRow {
    pub id: i64,
    pub request_id: i64,
    pub name: String,
    pub arguments: String,
    pub ok: bool,
    pub result: String,
    pub shader_id: Option<i64>,
    pub screenshot_id: Option<i64>,
    pub duration_ms: i64,
    pub created_at: String,
}

// --- endpoints ---------------------------------------------------------

pub async fn list_endpoints(db: &SqlitePool) -> Result<Vec<Endpoint>> {
    sqlx::query_as("SELECT * FROM endpoint WHERE archived = 0 ORDER BY name")
        .fetch_all(db)
        .await
}

pub async fn get_endpoint(db: &SqlitePool, id: i64) -> Result<Option<Endpoint>> {
    sqlx::query_as("SELECT * FROM endpoint WHERE id = ?1").bind(id).fetch_optional(db).await
}

pub struct EndpointInput<'a> {
    pub name: &'a str,
    pub base_url: &'a str,
    /// None keeps the stored key on update.
    pub api_key: Option<&'a str>,
    pub model: &'a str,
    pub vision: bool,
    pub notes: &'a str,
    pub api: &'a str,
    /// On update: forget the stored key.
    pub clear_api_key: bool,
}

pub async fn insert_endpoint(db: &SqlitePool, e: EndpointInput<'_>) -> Result<Endpoint> {
    sqlx::query_as(
        "INSERT INTO endpoint (name, base_url, api_key, model, vision, notes, api)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING *",
    )
    .bind(e.name)
    .bind(e.base_url)
    .bind(e.api_key.filter(|k| !k.is_empty()))
    .bind(e.model)
    .bind(e.vision)
    .bind(e.notes)
    .bind(e.api)
    .fetch_one(db)
    .await
}

pub async fn update_endpoint(db: &SqlitePool, id: i64, e: EndpointInput<'_>) -> Result<Option<Endpoint>> {
    sqlx::query_as(
        "UPDATE endpoint SET name = ?2, base_url = ?3,
                api_key = CASE WHEN ?9 THEN NULL ELSE COALESCE(?4, api_key) END,
                model = ?5, vision = ?6, notes = ?7, api = ?8
         WHERE id = ?1 RETURNING *",
    )
    .bind(id)
    .bind(e.name)
    .bind(e.base_url)
    .bind(e.api_key)
    .bind(e.model)
    .bind(e.vision)
    .bind(e.notes)
    .bind(e.api)
    .bind(e.clear_api_key)
    .fetch_optional(db)
    .await
}

/// Hides the endpoint from lists. Sessions keep their own copy of its
/// details, so nothing recorded changes.
pub async fn archive_endpoint(db: &SqlitePool, id: i64) -> Result<()> {
    // Free the name for reuse: it is unique across all rows.
    sqlx::query("UPDATE endpoint SET archived = 1, name = name || ' (removed ' || id || ')' WHERE id = ?1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

// --- prompts -----------------------------------------------------------

pub async fn list_prompts(db: &SqlitePool) -> Result<Vec<Prompt>> {
    sqlx::query_as("SELECT * FROM prompt ORDER BY id DESC").fetch_all(db).await
}

pub async fn get_prompt(db: &SqlitePool, id: i64) -> Result<Option<Prompt>> {
    sqlx::query_as("SELECT * FROM prompt WHERE id = ?1").bind(id).fetch_optional(db).await
}

/// Saves a prompt, reusing the newest row when its name, text and images
/// are unchanged.
pub async fn save_prompt(db: &SqlitePool, name: &str, body: &str, images: &[i64]) -> Result<Prompt> {
    let images = serde_json::to_string(images).unwrap_or_else(|_| "[]".to_string());
    let existing: Option<Prompt> = sqlx::query_as(
        "SELECT * FROM prompt WHERE name = ?1 AND body = ?2 AND images = ?3 ORDER BY id DESC LIMIT 1",
    )
    .bind(name)
    .bind(body)
    .bind(&images)
    .fetch_optional(db)
    .await?;
    if let Some(prompt) = existing {
        return Ok(prompt);
    }
    sqlx::query_as("INSERT INTO prompt (name, body, images) VALUES (?1, ?2, ?3) RETURNING *")
        .bind(name)
        .bind(body)
        .bind(&images)
        .fetch_one(db)
        .await
}

// --- reference images --------------------------------------------------

pub async fn insert_image(db: &SqlitePool, mime: &str, data: &[u8]) -> Result<i64> {
    sqlx::query_scalar("INSERT INTO image (mime, data) VALUES (?1, ?2) RETURNING id")
        .bind(mime)
        .bind(data)
        .fetch_one(db)
        .await
}

/// The image's MIME type and bytes.
pub async fn get_image(db: &SqlitePool, id: i64) -> Result<Option<(String, Vec<u8>)>> {
    sqlx::query_as("SELECT mime, data FROM image WHERE id = ?1").bind(id).fetch_optional(db).await
}

pub async fn image_exists(db: &SqlitePool, id: i64) -> Result<bool> {
    let found: Option<i64> = sqlx::query_scalar("SELECT id FROM image WHERE id = ?1").bind(id).fetch_optional(db).await?;
    Ok(found.is_some())
}

/// Prompts that ship with the program, as (name, text).
///
/// They live in `presets/` in the source tree and are saved like any other
/// prompt at startup. Prompt rows are never edited, so a preset whose text
/// changed in a new build arrives as a new version under the same name and
/// earlier runs keep pointing at the text they were given.
pub const PRESETS: &[(&str, &str)] = &[("Lighthouse", include_str!("../../presets/lighthouse.md"))];

pub async fn seed_presets(db: &SqlitePool) -> Result<()> {
    for (name, body) in PRESETS {
        save_prompt(db, name, body.trim(), &[]).await?;
    }
    Ok(())
}

// --- sessions ----------------------------------------------------------

pub struct NewSession<'a> {
    pub kind: &'a str,
    pub title: &'a str,
    pub endpoint: &'a Endpoint,
    /// What the session will actually use, as detected from the server
    /// when it starts; these can differ from the endpoint's stored values.
    pub model: &'a str,
    pub vision: bool,
    pub server_info: Option<String>,
    pub system_prompt: &'a str,
    pub prompt_id: Option<i64>,
    pub params: String,
    pub status: &'a str,
}

pub async fn insert_session(db: &SqlitePool, s: NewSession<'_>) -> Result<Session> {
    sqlx::query_as(
        "INSERT INTO session (kind, title, endpoint_id, endpoint_name, base_url, model, vision,
                              server_info, system_prompt, prompt_id, params, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) RETURNING *",
    )
    .bind(s.kind)
    .bind(s.title)
    .bind(s.endpoint.id)
    .bind(&s.endpoint.name)
    .bind(&s.endpoint.base_url)
    .bind(s.model)
    .bind(s.vision)
    .bind(s.server_info)
    .bind(s.system_prompt)
    .bind(s.prompt_id)
    .bind(s.params)
    .bind(s.status)
    .fetch_one(db)
    .await
}

pub async fn get_session(db: &SqlitePool, id: i64) -> Result<Option<Session>> {
    sqlx::query_as("SELECT * FROM session WHERE id = ?1").bind(id).fetch_optional(db).await
}

const SUMMARY_SQL: &str = "
    SELECT s.*,
        (SELECT name FROM prompt p WHERE p.id = s.prompt_id) AS prompt_name,
        (SELECT COUNT(*) FROM request r WHERE r.session_id = s.id) AS requests,
        (SELECT COALESCE(SUM(prompt_tokens), 0) FROM request r WHERE r.session_id = s.id) AS prompt_tokens,
        (SELECT COALESCE(SUM(completion_tokens), 0) FROM request r WHERE r.session_id = s.id) AS completion_tokens,
        (SELECT SUM(completion_tokens) / NULLIF(SUM(completion_tokens / gen_tps), 0)
           FROM request r WHERE r.session_id = s.id AND gen_tps > 0 AND completion_tokens > 0) AS gen_tps,
        (SELECT COUNT(*) FROM shader x WHERE x.session_id = s.id AND x.author = 'model') AS shaders,
        (SELECT COUNT(*) FROM shader x WHERE x.session_id = s.id AND x.author = 'model' AND x.compiled = 0) AS compile_failures,
        (SELECT COUNT(*) FROM tool_call x WHERE x.session_id = s.id AND x.name = 'edit_shader') AS edits,
        (SELECT COUNT(*) FROM tool_call x WHERE x.session_id = s.id AND x.name = 'edit_shader' AND x.shader_id IS NULL) AS edit_failures,
        (SELECT COUNT(*) FROM screenshot x WHERE x.session_id = s.id) AS screenshots,
        (SELECT COUNT(*) FROM tool_call t WHERE t.session_id = s.id AND t.ok = 0) AS tool_errors,
        (SELECT MAX(id) FROM screenshot x WHERE x.session_id = s.id) AS last_screenshot_id,
        (SELECT MAX(id) FROM shader x WHERE x.session_id = s.id AND x.compiled = 1) AS last_shader_id
    FROM session s";

pub async fn list_sessions(db: &SqlitePool, kind: Option<&str>) -> Result<Vec<SessionSummary>> {
    sqlx::query_as(&format!("{SUMMARY_SQL} WHERE (?1 IS NULL OR s.kind = ?1) ORDER BY s.id DESC LIMIT 500"))
        .bind(kind)
        .fetch_all(db)
        .await
}

pub async fn session_summary(db: &SqlitePool, id: i64) -> Result<Option<SessionSummary>> {
    sqlx::query_as(&format!("{SUMMARY_SQL} WHERE s.id = ?1")).bind(id).fetch_optional(db).await
}

pub async fn delete_session(db: &SqlitePool, id: i64) -> Result<()> {
    sqlx::query("DELETE FROM session WHERE id = ?1").bind(id).execute(db).await?;
    Ok(())
}

pub async fn set_review(db: &SqlitePool, id: i64, rating: Option<i64>, notes: &str, title: &str) -> Result<()> {
    sqlx::query("UPDATE session SET rating = ?2, notes = ?3, title = ?4 WHERE id = ?1")
        .bind(id)
        .bind(rating)
        .bind(notes)
        .bind(title)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_status(db: &SqlitePool, id: i64, status: &str) -> Result<()> {
    sqlx::query(
        "UPDATE session SET status = ?2, error = NULL,
                started_at = CASE WHEN ?2 = 'running' THEN COALESCE(started_at, CURRENT_TIMESTAMP) ELSE started_at END
         WHERE id = ?1",
    )
    .bind(id)
    .bind(status)
    .execute(db)
    .await?;
    Ok(())
}

/// Records how a turn ended and how long the model worked in it.
pub async fn finish_turn(
    db: &SqlitePool,
    id: i64,
    status: &str,
    error: Option<&str>,
    done_summary: Option<&str>,
    turn_ms: i64,
) -> Result<()> {
    sqlx::query(
        "UPDATE session SET status = ?2, error = ?3, done_summary = COALESCE(?4, done_summary),
                finished_at = CURRENT_TIMESTAMP, active_ms = active_ms + ?5
         WHERE id = ?1",
    )
    .bind(id)
    .bind(status)
    .bind(error)
    .bind(done_summary)
    .bind(turn_ms)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn fail_interrupted(db: &SqlitePool) -> Result<()> {
    sqlx::query(
        "UPDATE session SET status = CASE kind WHEN 'interactive' THEN 'idle' ELSE 'error' END,
                error = 'interrupted: the server stopped while this was in progress',
                finished_at = CURRENT_TIMESTAMP
         WHERE status IN ('running', 'queued')",
    )
    .execute(db)
    .await?;
    Ok(())
}

// --- messages ----------------------------------------------------------

pub async fn insert_message(db: &SqlitePool, session_id: i64, body: &Value) -> Result<i64> {
    let role = body["role"].as_str().unwrap_or("user");
    sqlx::query_scalar("INSERT INTO message (session_id, role, body) VALUES (?1, ?2, ?3) RETURNING id")
        .bind(session_id)
        .bind(role)
        .bind(body.to_string())
        .fetch_one(db)
        .await
}

pub async fn list_messages(db: &SqlitePool, session_id: i64) -> Result<Vec<Message>> {
    sqlx::query_as("SELECT id, role, body, created_at FROM message WHERE session_id = ?1 ORDER BY id")
        .bind(session_id)
        .fetch_all(db)
        .await
}

// --- requests ----------------------------------------------------------

pub async fn insert_request(db: &SqlitePool, session_id: i64) -> Result<i64> {
    sqlx::query_scalar("INSERT INTO request (session_id) VALUES (?1) RETURNING id")
        .bind(session_id)
        .fetch_one(db)
        .await
}

pub async fn finish_request(db: &SqlitePool, id: i64, r: &ChatResult) -> Result<()> {
    sqlx::query(
        "UPDATE request SET wall_ms = ?2, first_token_ms = ?3, prompt_tokens = ?4, cached_tokens = ?5,
                completion_tokens = ?6, prompt_tps = ?7, gen_tps = ?8, finish_reason = ?9, tool_calls = ?10
         WHERE id = ?1",
    )
    .bind(id)
    .bind(r.wall_ms)
    .bind(r.first_token_ms)
    .bind(r.prompt_tokens)
    .bind(r.cached_tokens)
    .bind(r.completion_tokens)
    .bind(r.prompt_tps)
    .bind(r.gen_tps)
    .bind(&r.finish_reason)
    .bind(r.tool_calls.len() as i64)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn fail_request(db: &SqlitePool, id: i64, wall_ms: i64, error: &str) -> Result<()> {
    sqlx::query("UPDATE request SET wall_ms = ?2, error = ?3 WHERE id = ?1")
        .bind(id)
        .bind(wall_ms)
        .bind(error)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn list_requests(db: &SqlitePool, session_id: i64) -> Result<Vec<Request>> {
    sqlx::query_as(
        "SELECT id, started_at, wall_ms, first_token_ms, prompt_tokens, cached_tokens, completion_tokens,
                prompt_tps, gen_tps, finish_reason, tool_calls, error
         FROM request WHERE session_id = ?1 ORDER BY id",
    )
    .bind(session_id)
    .fetch_all(db)
    .await
}

// --- shaders and screenshots -------------------------------------------

pub async fn insert_shader(
    db: &SqlitePool,
    session_id: i64,
    author: &str,
    source: &str,
    compiled: bool,
    compile_log: &str,
) -> Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO shader (session_id, author, source, compiled, compile_log)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
    )
    .bind(session_id)
    .bind(author)
    .bind(source)
    .bind(compiled)
    .bind(compile_log)
    .fetch_one(db)
    .await
}

pub async fn latest_shader(db: &SqlitePool, session_id: i64) -> Result<Option<Shader>> {
    sqlx::query_as("SELECT * FROM shader WHERE session_id = ?1 ORDER BY id DESC LIMIT 1")
        .bind(session_id)
        .fetch_optional(db)
        .await
}

pub async fn get_shader(db: &SqlitePool, id: i64) -> Result<Option<Shader>> {
    sqlx::query_as("SELECT * FROM shader WHERE id = ?1").bind(id).fetch_optional(db).await
}

pub async fn list_shaders(db: &SqlitePool, session_id: i64) -> Result<Vec<Shader>> {
    sqlx::query_as("SELECT * FROM shader WHERE session_id = ?1 ORDER BY id")
        .bind(session_id)
        .fetch_all(db)
        .await
}

pub async fn insert_screenshot(
    db: &SqlitePool,
    session_id: i64,
    shader_id: i64,
    time: f64,
    stats: &str,
    png: &[u8],
) -> Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO screenshot (session_id, shader_id, time, stats, png)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
    )
    .bind(session_id)
    .bind(shader_id)
    .bind(time)
    .bind(stats)
    .bind(png)
    .fetch_one(db)
    .await
}

pub async fn screenshot_png(db: &SqlitePool, id: i64) -> Result<Option<Vec<u8>>> {
    sqlx::query_scalar("SELECT png FROM screenshot WHERE id = ?1").bind(id).fetch_optional(db).await
}

/// A screenshot's image, only if it was taken in this session.
pub async fn session_screenshot_png(db: &SqlitePool, session_id: i64, id: i64) -> Result<Option<Vec<u8>>> {
    sqlx::query_scalar("SELECT png FROM screenshot WHERE id = ?1 AND session_id = ?2")
        .bind(id)
        .bind(session_id)
        .fetch_optional(db)
        .await
}

pub async fn list_screenshots(db: &SqlitePool, session_id: i64) -> Result<Vec<ScreenshotMeta>> {
    sqlx::query_as(
        "SELECT id, shader_id, time, stats, created_at FROM screenshot WHERE session_id = ?1 ORDER BY id",
    )
    .bind(session_id)
    .fetch_all(db)
    .await
}

// --- tool calls --------------------------------------------------------

pub struct NewToolCall<'a> {
    pub session_id: i64,
    pub request_id: i64,
    pub name: &'a str,
    pub arguments: &'a str,
    pub ok: bool,
    pub result: &'a str,
    pub shader_id: Option<i64>,
    pub screenshot_id: Option<i64>,
    pub duration_ms: i64,
}

pub async fn insert_tool_call(db: &SqlitePool, t: NewToolCall<'_>) -> Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO tool_call (session_id, request_id, name, arguments, ok, result,
                                shader_id, screenshot_id, duration_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING id",
    )
    .bind(t.session_id)
    .bind(t.request_id)
    .bind(t.name)
    .bind(t.arguments)
    .bind(t.ok)
    .bind(t.result)
    .bind(t.shader_id)
    .bind(t.screenshot_id)
    .bind(t.duration_ms)
    .fetch_one(db)
    .await
}

pub async fn list_tool_calls(db: &SqlitePool, session_id: i64) -> Result<Vec<ToolCallRow>> {
    sqlx::query_as(
        "SELECT id, request_id, name, arguments, ok, result, shader_id, screenshot_id, duration_ms, created_at
         FROM tool_call WHERE session_id = ?1 ORDER BY id",
    )
    .bind(session_id)
    .fetch_all(db)
    .await
}
