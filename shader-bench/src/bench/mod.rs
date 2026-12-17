//! The benchmark harness: model endpoints, sessions, the agent loop that
//! drives a model through writing a shader, and what gets recorded.

pub mod agent;
pub mod llm;
pub mod renderer;
pub mod store;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    pub timeout: Duration,
}

pub struct BenchInner {
    pub db: SqlitePool,
    pub http: reqwest::Client,
    pub events: broadcast::Sender<Event>,
    pub render: RenderSettings,
    /// Sessions with a turn in flight, and how to cancel each.
    running: Mutex<HashMap<i64, Arc<Notify>>>,
    /// One model, one GPU: turns run one at a time, in arrival order.
    model_lock: tokio::sync::Mutex<()>,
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
    pub async fn new(db: SqlitePool, device: Option<PathBuf>, render_timeout: Duration) -> anyhow::Result<Self> {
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
            render: RenderSettings { exe: std::env::current_exe()?, device, timeout: render_timeout },
            running: Mutex::new(HashMap::new()),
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

    pub(crate) fn model_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.model_lock
    }
}
