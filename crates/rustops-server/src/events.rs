use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

pub const EVENT_BUS_CAPACITY: usize = 256;

pub const EVENT_JOB_UPDATED: &str = "job.updated";
pub const EVENT_HOST_METRICS: &str = "host.metrics";
pub const EVENT_AUDIT_CREATED: &str = "audit.created";
pub const EVENT_DISCOVERY_UPDATED: &str = "discovery.updated";
pub const EVENT_SERVICE_UPDATED: &str = "service.updated";
pub const EVENT_DEPLOYMENT_UPDATED: &str = "deployment.updated";
pub const EVENT_SUPERVISOR_UPDATED: &str = "supervisor.updated";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerEvent {
    pub id: u64,
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct EventBus {
    tx: broadcast::Sender<ServerEvent>,
    next_id: Arc<AtomicU64>,
    shutdown: CancellationToken,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_BUS_CAPACITY);
        Self {
            tx,
            next_id: Arc::new(AtomicU64::new(1)),
            shutdown: CancellationToken::new(),
        }
    }

    pub fn publish(&self, kind: impl Into<String>, payload: serde_json::Value) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let event = ServerEvent {
            id,
            kind: kind.into(),
            payload,
        };
        let _ = self.tx.send(event);
        id
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    pub fn close(&self) {
        self.shutdown.cancel();
    }
}
