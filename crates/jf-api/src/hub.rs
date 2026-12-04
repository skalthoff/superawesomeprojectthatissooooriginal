//! Connected `/socket` clients and the messages pushed to them.
//!
//! Jellyfin clients keep a WebSocket open to hear about library changes,
//! watch-state changes made on other devices, and remote-control commands
//! ("play this", "pause") sent from another client.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use jf_core::id::JfId;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use tokio::sync::{RwLock, mpsc};

/// The public id of a session: a hash of its token, so listing sessions
/// never reveals a token.
#[must_use]
pub fn session_id(token: &str) -> String {
    format!("{:x}", Md5::digest(token.as_bytes()))
}

/// One open socket.
#[derive(Debug, Clone)]
pub struct Conn {
    pub session_id: String,
    pub user_id: Option<JfId>,
    /// Libraries the user may see; `None` for all.
    pub libraries: Option<HashSet<JfId>>,
    /// An administrator (or API key): hears task and server messages.
    pub admin: bool,
    tx: mpsc::UnboundedSender<String>,
}

/// All open sockets. Cheap to clone.
#[derive(Clone, Default)]
pub struct Hub {
    conns: Arc<RwLock<HashMap<u64, Conn>>>,
    next: Arc<AtomicU64>,
}

/// A message in Jellyfin's socket envelope.
#[must_use]
pub fn message(kind: &str, data: Value) -> String {
    json!({
        "MessageType": kind,
        "MessageId": JfId::new_random(),
        "Data": data,
    })
    .to_string()
}

impl Hub {
    /// Register a socket; the receiver yields what to send it.
    pub async fn connect(
        &self,
        session_id: String,
        user_id: Option<JfId>,
        libraries: Option<Vec<JfId>>,
    ) -> (u64, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.conns.write().await.insert(
            id,
            Conn {
                session_id,
                user_id,
                libraries: libraries.map(|l| l.into_iter().collect()),
                admin: false,
                tx,
            },
        );
        (id, rx)
    }

    /// Mark a socket as an administrator's.
    pub async fn mark_admin(&self, id: u64) {
        if let Some(c) = self.conns.write().await.get_mut(&id) {
            c.admin = true;
        }
    }

    /// Send to every administrator's socket.
    pub async fn send_to_admins(&self, msg: &str) {
        self.send_each(|c| c.admin.then(|| msg.to_owned())).await;
    }

    /// Send to every socket.
    pub async fn send_all(&self, msg: &str) {
        self.send_each(|_| Some(msg.to_owned())).await;
    }

    /// Close every socket (the server is stopping).
    pub async fn close_all(&self) {
        self.conns.write().await.clear();
    }

    pub async fn disconnect(&self, id: u64) {
        self.conns.write().await.remove(&id);
    }

    /// Close every socket of a session (after logout). Its socket task sees
    /// the channel end and hangs up.
    pub async fn close_session(&self, session_id: &str) {
        self.conns
            .write()
            .await
            .retain(|_, c| c.session_id != session_id);
    }

    /// Close every socket of a user, so their devices reconnect with what
    /// they may now see (after a permission change).
    pub async fn close_user(&self, user: JfId) {
        self.conns
            .write()
            .await
            .retain(|_, c| c.user_id != Some(user));
    }

    /// Whether a session has a socket open, so it can be remote controlled.
    pub async fn is_connected(&self, session_id: &str) -> bool {
        self.conns
            .read()
            .await
            .values()
            .any(|c| c.session_id == session_id)
    }

    /// The user behind a connected session.
    pub async fn session_user(&self, session_id: &str) -> Option<Option<JfId>> {
        self.conns
            .read()
            .await
            .values()
            .find(|c| c.session_id == session_id)
            .map(|c| c.user_id)
    }

    /// Send to every socket of one session. False if none is open.
    pub async fn send_to_session(&self, session_id: &str, msg: &str) -> bool {
        let mut sent = false;
        for c in self.conns.read().await.values() {
            if c.session_id == session_id {
                sent |= c.tx.send(msg.to_owned()).is_ok();
            }
        }
        sent
    }

    /// Send to every socket of one user.
    pub async fn send_to_user(&self, user: JfId, msg: &str) {
        for c in self.conns.read().await.values() {
            if c.user_id == Some(user) {
                let _ = c.tx.send(msg.to_owned());
            }
        }
    }

    /// Send `make(conn)` to each socket for which it returns a message.
    pub async fn send_each(&self, make: impl Fn(&Conn) -> Option<String>) {
        for c in self.conns.read().await.values() {
            if let Some(m) = make(c) {
                let _ = c.tx.send(m);
            }
        }
    }

    /// Tell a user's devices that their data for an item changed.
    pub async fn user_data_changed(&self, user: JfId, data: Value) {
        let msg = message(
            "UserDataChanged",
            json!({ "UserId": user.to_n(), "UserDataList": [data] }),
        );
        self.send_to_user(user, &msg).await;
    }

    /// Tell a user's devices their account changed (name, settings, policy
    /// or password), with the user as they are now.
    pub async fn user_updated(&self, user: JfId, dto: Value) {
        self.send_to_user(user, &message("UserUpdated", dto)).await;
    }

    /// Tell a user's devices their account is gone, so they sign out.
    pub async fn user_deleted(&self, user: JfId) {
        self.send_to_user(user, &message("UserDeleted", json!(user.to_n())))
            .await;
    }

    /// Tell every socket that can see `library` what a refresh changed.
    pub async fn library_changed(
        &self,
        library: JfId,
        added: &[JfId],
        updated: &[JfId],
        removed: &[JfId],
    ) {
        if added.is_empty() && updated.is_empty() && removed.is_empty() {
            return;
        }
        let msg = message(
            "LibraryChanged",
            json!({
                "CollectionFolders": [library],
                "FoldersAddedTo": [],
                "FoldersRemovedFrom": [],
                "ItemsAdded": added,
                "ItemsUpdated": updated,
                "ItemsRemoved": removed,
                "IsEmpty": false,
            }),
        );
        self.send_each(|c| {
            c.libraries
                .as_ref()
                .is_none_or(|l| l.contains(&library))
                .then(|| msg.clone())
        })
        .await;
    }

    /// Forward library refresh results to sockets until the refresher goes.
    pub fn follow_refreshes(&self, refresher: &jf_service::Refresher) {
        let mut rx = refresher.subscribe();
        let hub = self.clone();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match rx.recv().await {
                    Ok(jf_service::RefreshEvent::Finished {
                        library,
                        added,
                        updated,
                        removed,
                    }) => {
                        hub.library_changed(library, &added, &updated, &removed)
                            .await;
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn library_changes_reach_only_users_who_can_see_them() {
        let hub = Hub::default();
        let lib = JfId::new_random();
        let other = JfId::new_random();
        let (_, mut all) = hub.connect("a".into(), None, None).await;
        let (_, mut some) = hub.connect("b".into(), None, Some(vec![other])).await;
        hub.library_changed(lib, &[JfId::new_random()], &[], &[])
            .await;
        let m: Value = serde_json::from_str(&all.recv().await.unwrap()).unwrap();
        assert_eq!(m["MessageType"], "LibraryChanged");
        assert!(some.try_recv().is_err());
    }

    #[tokio::test]
    async fn closing_a_user_ends_only_their_sockets() {
        let hub = Hub::default();
        let (a, b) = (JfId::new_random(), JfId::new_random());
        let (_, mut ra) = hub.connect("a".into(), Some(a), None).await;
        let (_, _rb) = hub.connect("b".into(), Some(b), None).await;
        hub.close_user(a).await;
        assert!(ra.recv().await.is_none());
        assert!(hub.is_connected("b").await);
    }

    #[tokio::test]
    async fn user_messages_reach_only_that_user() {
        let hub = Hub::default();
        let (a, b) = (JfId::new_random(), JfId::new_random());
        let (_, mut ra) = hub.connect("a".into(), Some(a), None).await;
        let (_, mut rb) = hub.connect("b".into(), Some(b), None).await;
        hub.user_updated(a, json!({ "Id": a.to_n() })).await;
        hub.user_deleted(a).await;
        let m: Value = serde_json::from_str(&ra.recv().await.unwrap()).unwrap();
        assert_eq!(m["MessageType"], "UserUpdated");
        let m: Value = serde_json::from_str(&ra.recv().await.unwrap()).unwrap();
        assert_eq!(m["MessageType"], "UserDeleted");
        assert_eq!(m["Data"], json!(a.to_n()));
        assert!(rb.try_recv().is_err());
    }

    #[tokio::test]
    async fn session_ids_hide_tokens() {
        let id = session_id("secret-token");
        assert_eq!(id.len(), 32);
        assert!(!id.contains("secret"));
        let hub = Hub::default();
        let (conn, _rx) = hub.connect(id.clone(), None, None).await;
        assert!(hub.is_connected(&id).await);
        assert!(hub.send_to_session(&id, "x").await);
        hub.disconnect(conn).await;
        assert!(!hub.is_connected(&id).await);
    }
}
