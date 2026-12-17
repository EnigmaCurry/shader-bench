//! The benchmark harness: model endpoints, sessions, the agent loop that
//! drives a model through writing a shader, and what gets recorded.

pub mod agent;
pub mod llm;
pub mod renderer;
pub mod store;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::SqlitePool;
use tokio::sync::{Notify, broadcast};

/// Something that happened in a session, pushed to browsers over SSE.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub session_id: i64,
    /// `delta`, `message`, `tool`, `shader`, `request` or `status`.
    pub kind: &'static str,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct RenderSettings {
    /// This program; screenshots are made by running its `render` command.
    pub exe: PathBuf,
    pub device: Option<PathBuf>,
    /// Resolved once at startup and handed to every render, so the search
    /// is not repeated per frame.
    pub egl_library: Option<PathBuf>,
    pub timeout: Duration,
}

/// Progress of a turn in flight. Kept in memory only: it exists so a run can
/// be watched, and the request's real figures replace it when it finishes.
#[derive(Debug, Clone, Copy)]
struct Live {
    turn_started: Instant,
    request_started: Option<Instant>,
    first_token: Option<Instant>,
    last_token: Option<Instant>,
    /// Stream chunks received for this request. Servers send about one
    /// token per chunk, so this is an estimate of tokens generated.
    chunks: u64,
}

pub struct BenchInner {
    pub db: SqlitePool,
    pub http: reqwest::Client,
    pub events: broadcast::Sender<Event>,
    pub render: RenderSettings,
    /// Sessions with a turn in flight, and how to cancel each.
    running: Mutex<HashMap<i64, Arc<Notify>>>,
    live: Mutex<HashMap<i64, Live>>,
    /// One model, one GPU: turns run one at a time, in arrival order.
    model_lock: tokio::sync::Mutex<()>,
}

/// How to run this same program again, for the renderer.
///
/// On Linux that is /proc/self/exe rather than the path it was started
/// from: a rebuild replaces the file at that path while the server keeps
/// running, and the old path then names nothing (or a newer build with
/// different arguments). The proc link always runs the binary in memory.
fn own_executable() -> std::io::Result<PathBuf> {
    let proc_link = PathBuf::from("/proc/self/exe");
    if proc_link.exists() {
        return Ok(proc_link);
    }
    std::env::current_exe()
}

/// Shared handle to the harness, kept in `AppState`.
#[derive(Clone)]
pub struct Bench(Arc<BenchInner>);

impl std::ops::Deref for Bench {
    type Target = BenchInner;
    fn deref(&self) -> &BenchInner {
        &self.0
    }
}

impl Bench {
    pub async fn new(
        db: SqlitePool,
        device: Option<PathBuf>,
        egl_library: Option<PathBuf>,
        render_timeout: Duration,
    ) -> anyhow::Result<Self> {
        // Say now, not at the first screenshot of a run, if rendering
        // cannot work. The server still starts: reading old runs needs no GPU.
        let egl_library = match crate::render::find_egl_library(egl_library.as_deref()) {
            Ok(path) => {
                tracing::info!("renderer will load EGL from {}", path.display());
                Some(path)
            }
            Err(e) => {
                tracing::error!("shaders cannot be rendered: {e:#}");
                egl_library
            }
        };
        // A turn that was in flight when the server last stopped can never
        // finish; say so instead of leaving it "running" forever.
        store::fail_interrupted(&db).await?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()?;
        let (events, _) = broadcast::channel(1024);
        Ok(Self(Arc::new(BenchInner {
            db,
            http,
            events,
            render: RenderSettings { exe: own_executable()?, device, egl_library, timeout: render_timeout },
            running: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            model_lock: tokio::sync::Mutex::new(()),
        })))
    }

    pub fn emit(&self, session_id: i64, kind: &'static str, data: serde_json::Value) {
        // No subscribers is the normal case for an unattended run.
        let _ = self.events.send(Event { session_id, kind, data });
    }

    pub fn is_running(&self, session_id: i64) -> bool {
        self.running.lock().unwrap().contains_key(&session_id)
    }

    /// Starts the model working on `session_id` in the background. Returns
    /// false if a turn is already in flight for it.
    pub fn spawn_turn(&self, session_id: i64) -> bool {
        let cancel = Arc::new(Notify::new());
        {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(&session_id) {
                return false;
            }
            running.insert(session_id, cancel.clone());
        }
        let bench = self.clone();
        tokio::spawn(async move {
            agent::run_turn(&bench, session_id, cancel).await;
            bench.live.lock().unwrap().remove(&session_id);
            bench.running.lock().unwrap().remove(&session_id);
        });
        true
    }

    /// Asks the turn in flight for `session_id` to stop. Returns false if
    /// there is none.
    pub fn cancel(&self, session_id: i64) -> bool {
        match self.running.lock().unwrap().get(&session_id) {
            Some(cancel) => {
                // notify_one stores a permit, so this is not lost if the
                // turn is not waiting on it at this instant.
                cancel.notify_one();
                true
            }
            None => false,
        }
    }

    /// The model has started working on this session.
    pub(crate) fn live_turn_started(&self, session_id: i64) {
        self.live.lock().unwrap().insert(
            session_id,
            Live { turn_started: Instant::now(), request_started: None, first_token: None, last_token: None, chunks: 0 },
        );
    }

    /// A new request was sent; its counters start from zero.
    pub(crate) fn live_request_started(&self, session_id: i64) {
        if let Some(live) = self.live.lock().unwrap().get_mut(&session_id) {
            live.request_started = Some(Instant::now());
            live.first_token = None;
            live.last_token = None;
            live.chunks = 0;
        }
    }

    /// One more chunk of the answer arrived.
    pub(crate) fn live_chunk(&self, session_id: i64) {
        if let Some(live) = self.live.lock().unwrap().get_mut(&session_id) {
            let now = Instant::now();
            live.first_token.get_or_insert(now);
            live.last_token = Some(now);
            live.chunks += 1;
        }
    }

    /// Progress of the turn in flight for `session_id`, if there is one:
    /// time in the turn and in the current request, and an estimate of the
    /// tokens generated so far and their rate.
    pub fn live(&self, session_id: i64) -> Option<serde_json::Value> {
        let live = *self.live.lock().unwrap().get(&session_id)?;
        let ms = |t: Instant| t.elapsed().as_millis() as u64;
        // Rate over the time tokens were actually arriving, so waiting for
        // the prompt to be read does not drag it down.
        let rate = match (live.first_token, live.last_token) {
            (Some(first), Some(last)) if live.chunks > 1 => {
                let secs = last.duration_since(first).as_secs_f64();
                (secs > 0.0).then(|| (live.chunks - 1) as f64 / secs)
            }
            _ => None,
        };
        Some(serde_json::json!({
            "turn_ms": ms(live.turn_started),
            "request_ms": live.request_started.map(ms),
            "first_token_ms": live.request_started.zip(live.first_token).map(|(s, f)| f.duration_since(s).as_millis() as u64),
            "tokens": live.chunks,
            "tps": rate,
        }))
    }

    pub(crate) fn model_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.model_lock
    }
}
