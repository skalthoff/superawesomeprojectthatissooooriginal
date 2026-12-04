//! Notifications to Discord, Slack, Gotify, Pushover, Pushbullet and any
//! HTTP endpoint, set up the way Jellyfin's Webhook plugin sets them up, so
//! its settings and templates carry over unchanged.
//!
//! The server builds a [`Data`] for each event (an item was added, playback
//! started, someone signed in) and hands it to [`Webhooks::notify`], which
//! renders each matching destination's Handlebars template and posts it in
//! the background.

mod config;
mod send;
mod template;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Local, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

pub use config::{
    BaseOption, ConfigError, DiscordOption, GenericOption, GotifyOption, KeyValue,
    PushbulletOption, PushoverOption, SlackOption, WebhookConfig,
};

/// The events a destination can be sent, by the plugin's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationType {
    ItemAdded,
    Generic,
    PlaybackStart,
    PlaybackProgress,
    PlaybackStop,
    SubtitleDownloadFailure,
    AuthenticationFailure,
    AuthenticationSuccess,
    SessionStart,
    PendingRestart,
    TaskCompleted,
    PluginInstallationCancelled,
    PluginInstallationFailed,
    PluginInstalled,
    PluginInstalling,
    PluginUninstalled,
    PluginUpdated,
    UserCreated,
    UserDeleted,
    UserLockedOut,
    UserPasswordChanged,
    UserUpdated,
    UserDataSaved,
    ItemDeleted,
    /// Anything this server doesn't know; kept so it is never sent.
    #[serde(other)]
    None,
}

impl NotificationType {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ItemAdded => "ItemAdded",
            Self::Generic => "Generic",
            Self::PlaybackStart => "PlaybackStart",
            Self::PlaybackProgress => "PlaybackProgress",
            Self::PlaybackStop => "PlaybackStop",
            Self::SubtitleDownloadFailure => "SubtitleDownloadFailure",
            Self::AuthenticationFailure => "AuthenticationFailure",
            Self::AuthenticationSuccess => "AuthenticationSuccess",
            Self::SessionStart => "SessionStart",
            Self::PendingRestart => "PendingRestart",
            Self::TaskCompleted => "TaskCompleted",
            Self::PluginInstallationCancelled => "PluginInstallationCancelled",
            Self::PluginInstallationFailed => "PluginInstallationFailed",
            Self::PluginInstalled => "PluginInstalled",
            Self::PluginInstalling => "PluginInstalling",
            Self::PluginUninstalled => "PluginUninstalled",
            Self::PluginUpdated => "PluginUpdated",
            Self::UserCreated => "UserCreated",
            Self::UserDeleted => "UserDeleted",
            Self::UserLockedOut => "UserLockedOut",
            Self::UserPasswordChanged => "UserPasswordChanged",
            Self::UserUpdated => "UserUpdated",
            Self::UserDataSaved => "UserDataSaved",
            Self::ItemDeleted => "ItemDeleted",
            Self::None => "None",
        }
    }
}

/// One value in an event, kept typed so templates print it the way .NET
/// does ("True", dashed GUIDs) while "send all properties" sends JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Id(JfId),
    Time(DateTime<Utc>),
}

impl Field {
    /// As a template prints it.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => f.to_string(),
            Self::Bool(true) => "True".into(),
            Self::Bool(false) => "False".into(),
            Self::Id(id) => id.0.hyphenated().to_string(),
            // .NET's invariant DateTime.ToString(), in local time.
            Self::Time(t) => t
                .with_timezone(&Local)
                .format("%m/%d/%Y %H:%M:%S")
                .to_string(),
        }
    }

    /// As "send all properties" sends it.
    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        match self {
            Self::Str(s) => s.clone().into(),
            Self::Int(i) => (*i).into(),
            Self::Float(f) => (*f).into(),
            Self::Bool(b) => (*b).into(),
            Self::Id(id) => id.0.hyphenated().to_string().into(),
            Self::Time(t) => t.to_rfc3339().into(),
        }
    }
}

impl From<&str> for Field {
    fn from(s: &str) -> Self {
        Self::Str(s.to_owned())
    }
}
impl From<String> for Field {
    fn from(s: String) -> Self {
        Self::Str(s)
    }
}
impl From<i64> for Field {
    fn from(i: i64) -> Self {
        Self::Int(i)
    }
}
impl From<i32> for Field {
    fn from(i: i32) -> Self {
        Self::Int(i.into())
    }
}
impl From<f64> for Field {
    fn from(f: f64) -> Self {
        Self::Float(f)
    }
}
impl From<bool> for Field {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}
impl From<JfId> for Field {
    fn from(id: JfId) -> Self {
        Self::Id(id)
    }
}
impl From<DateTime<Utc>> for Field {
    fn from(t: DateTime<Utc>) -> Self {
        Self::Time(t)
    }
}

/// An event's values, by the plugin's names.
#[derive(Debug, Clone)]
pub struct Data {
    pub kind: NotificationType,
    /// The item's kind, for the destinations' "enable movies" and so on.
    pub item_kind: Option<ItemKind>,
    pub fields: BTreeMap<String, Field>,
}

impl Data {
    #[must_use]
    pub fn new(kind: NotificationType) -> Self {
        let mut fields = BTreeMap::new();
        fields.insert("NotificationType".into(), Field::Str(kind.as_str().into()));
        Self {
            kind,
            item_kind: None,
            fields,
        }
    }

    /// Set a value; `None` leaves it out.
    pub fn set(&mut self, key: &str, value: impl Into<Field>) -> &mut Self {
        self.fields.insert(key.to_owned(), value.into());
        self
    }

    /// Set a value if there is one.
    pub fn opt<T: Into<Field>>(&mut self, key: &str, value: Option<T>) -> &mut Self {
        if let Some(v) = value {
            self.fields.insert(key.to_owned(), v.into());
        }
        self
    }

    fn user(&self) -> Option<JfId> {
        match self.fields.get("UserId") {
            Some(Field::Id(id)) => Some(*id),
            _ => None,
        }
    }
}

/// What the server says about itself in every event.
#[derive(Debug, Clone, Default)]
pub struct ServerInfo {
    pub id: JfId,
    pub name: String,
    pub version: String,
}

/// Configured destinations. Cheap to clone.
#[derive(Clone)]
pub struct Webhooks {
    config: Arc<RwLock<WebhookConfig>>,
    http: reqwest::Client,
    health: Arc<send::Health>,
}

impl Webhooks {
    #[must_use]
    pub fn new(config: WebhookConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .user_agent(concat!("jellyfin-rs/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self {
            config: Arc::new(RwLock::new(config)),
            http,
            health: Arc::default(),
        }
    }

    pub async fn config(&self) -> WebhookConfig {
        self.config.read().await.clone()
    }

    pub async fn set_config(&self, config: WebhookConfig) {
        *self.config.write().await = config;
    }

    /// Whether anything listens for this event, so callers can skip
    /// building its data.
    pub async fn wants(&self, kind: NotificationType) -> bool {
        let c = self.config.read().await;
        send::bases(&c).any(|b| b.enable_webhook && b.notification_types.contains(&kind))
    }

    /// Send an event to every destination that wants it, in the
    /// background. Failures are logged.
    pub fn notify(&self, server: &ServerInfo, mut data: Data) {
        let this = self.clone();
        data.fields
            .insert("ServerId".into(), Field::Str(server.id.to_string()));
        data.fields
            .insert("ServerName".into(), Field::Str(server.name.clone()));
        data.fields
            .insert("ServerVersion".into(), Field::Str(server.version.clone()));
        tokio::spawn(async move {
            let config = this.config.read().await.clone();
            let mut data = data;
            data.fields.insert(
                "ServerUrl".into(),
                Field::Str(if config.server_url.is_empty() {
                    "localhost:8096".into()
                } else {
                    config.server_url.clone()
                }),
            );
            send::all(&this.http, &this.health, &config, &data).await;
        });
    }

    /// [`Self::notify`], waiting for every send to finish. For tests.
    pub async fn notify_now(&self, server: &ServerInfo, mut data: Data) {
        let config = self.config.read().await.clone();
        data.fields
            .insert("ServerId".into(), Field::Str(server.id.to_string()));
        data.fields
            .insert("ServerName".into(), Field::Str(server.name.clone()));
        data.fields
            .insert("ServerVersion".into(), Field::Str(server.version.clone()));
        data.fields
            .insert("ServerUrl".into(), Field::Str(config.server_url.clone()));
        send::all(&self.http, &self.health, &config, &data).await;
    }
}

/// The plugin's escaping for names and text it puts in events: double
/// quotes are backslash-escaped, so templates that write JSON stay valid.
#[must_use]
pub fn escape(s: &str) -> String {
    s.replace('"', "\\\"")
}
