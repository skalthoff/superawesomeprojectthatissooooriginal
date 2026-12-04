//! Restarting and stopping the server from the dashboard.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::state::AppState;

/// Whether the server is stopping, and whether it should start again.
/// Cheap to clone.
#[derive(Clone, Default)]
pub struct Lifecycle {
    stopping: Arc<AtomicBool>,
    restart: Arc<AtomicBool>,
    /// Notified once to stop serving.
    pub notify: Arc<tokio::sync::Notify>,
}

impl Lifecycle {
    /// Whether a stop has begun (`SystemInfo.IsShuttingDown`).
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }

    /// Whether the process should start again once it has stopped.
    #[must_use]
    pub fn restart_requested(&self) -> bool {
        self.restart.load(Ordering::Relaxed)
    }
}

/// Stop the server, and start it again if `restart`: tell every socket
/// (`ServerRestarting` or `ServerShuttingDown`), answer the request that
/// asked, then stop serving. The caller (`jellyfin-rs serve`) restarts the
/// process in place, so it comes back whatever runs it.
pub async fn stop_server(s: &AppState, restart: bool) {
    let l = &s.lifecycle;
    if l.stopping.swap(true, Ordering::SeqCst) {
        return;
    }
    l.restart.store(restart, Ordering::SeqCst);
    tracing::warn!(restart, "stop requested from the dashboard");
    let kind = if restart {
        "ServerRestarting"
    } else {
        "ServerShuttingDown"
    };
    s.hub
        .send_all(&crate::hub::message(kind, Value::Null))
        .await;
    let hub = s.hub.clone();
    let notify = l.notify.clone();
    tokio::spawn(async move {
        // Let the request that asked be answered, and the message go out.
        tokio::time::sleep(Duration::from_millis(500)).await;
        notify.notify_one();
        // Open sockets would hold a graceful stop.
        hub.close_all().await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        tracing::warn!("connections didn't close; stopping anyway");
        std::process::exit(if restart { 75 } else { 0 });
    });
}
