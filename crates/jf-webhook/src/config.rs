//! Webhook settings, in the shape Jellyfin's Webhook plugin keeps them, so
//! its `Jellyfin.Plugin.Webhook.xml` carries over as it is.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::NotificationType;

/// Every destination, grouped by kind as the plugin does.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct WebhookConfig {
    /// This server's address as people reach it, for links in messages.
    pub server_url: String,
    pub discord_options: Vec<DiscordOption>,
    pub generic_options: Vec<GenericOption>,
    pub generic_form_options: Vec<GenericOption>,
    pub gotify_options: Vec<GotifyOption>,
    pub pushbullet_options: Vec<PushbulletOption>,
    pub pushover_options: Vec<PushoverOption>,
    pub slack_options: Vec<SlackOption>,
    /// Kept so a save doesn't lose them; email isn't sent.
    pub smtp_options: Vec<Value>,
    /// Kept so a save doesn't lose them; MQTT isn't sent.
    pub mqtt_options: Vec<Value>,
}

/// What every destination has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BaseOption {
    pub notification_types: Vec<NotificationType>,
    pub webhook_name: Option<String>,
    pub webhook_uri: Option<String>,
    #[serde(deserialize_with = "de_bool")]
    pub enable_movies: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_episodes: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_series: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_seasons: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_albums: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_songs: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_videos: bool,
    #[serde(deserialize_with = "de_bool")]
    pub send_all_properties: bool,
    #[serde(deserialize_with = "de_bool")]
    pub trim_whitespace: bool,
    #[serde(deserialize_with = "de_bool")]
    pub skip_empty_message_body: bool,
    #[serde(deserialize_with = "de_bool")]
    pub enable_webhook: bool,
    /// A Handlebars template, base64 encoded.
    pub template: Option<String>,
    /// Only events of these users (empty: everyone's).
    pub user_filter: Vec<String>,
}

impl Default for BaseOption {
    fn default() -> Self {
        Self {
            notification_types: Vec::new(),
            webhook_name: None,
            webhook_uri: None,
            enable_movies: false,
            enable_episodes: false,
            enable_series: false,
            enable_seasons: false,
            enable_albums: false,
            enable_songs: false,
            enable_videos: false,
            send_all_properties: false,
            trim_whitespace: false,
            skip_empty_message_body: false,
            enable_webhook: true,
            template: None,
            user_filter: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct DiscordOption {
    #[serde(flatten)]
    pub base: BaseOption,
    pub embed_color: Option<String>,
    pub avatar_url: Option<String>,
    pub username: Option<String>,
    /// `None`, `Everyone` or `Here`.
    pub mention_type: Option<String>,
}

/// A header or extra template field.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
}

/// Generic (raw body) and generic form destinations.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GenericOption {
    #[serde(flatten)]
    pub base: BaseOption,
    pub headers: Vec<KeyValue>,
    pub fields: Vec<KeyValue>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GotifyOption {
    #[serde(flatten)]
    pub base: BaseOption,
    pub token: Option<String>,
    #[serde(deserialize_with = "de_int")]
    pub priority: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PushbulletOption {
    #[serde(flatten)]
    pub base: BaseOption,
    pub token: String,
    pub device_id: String,
    pub channel: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PushoverOption {
    #[serde(flatten)]
    pub base: BaseOption,
    pub token: String,
    pub user_token: String,
    pub device: Option<String>,
    pub title: Option<String>,
    pub message_url: Option<String>,
    pub message_url_title: Option<String>,
    #[serde(deserialize_with = "de_int")]
    pub message_priority: Option<i64>,
    pub notification_sound: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SlackOption {
    #[serde(flatten)]
    pub base: BaseOption,
    pub username: String,
    pub icon_url: String,
}

/// A bool written as a bool or, from XML, as "true"/"false".
fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Bool(b) => b,
        Value::String(s) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    })
}

/// A number written as a number, a string, or nothing.
fn de_int<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// Elements whose children are list entries.
const LISTS: &[&str] = &[
    "DiscordOptions",
    "GenericOptions",
    "GenericFormOptions",
    "GotifyOptions",
    "PushbulletOptions",
    "PushoverOptions",
    "SlackOptions",
    "SmtpOptions",
    "MqttOptions",
    "NotificationTypes",
    "UserFilter",
    "Headers",
    "Fields",
];

/// Errors reading the plugin's XML.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("bad XML: {0}")]
    Xml(String),
    #[error("unexpected settings: {0}")]
    Shape(#[from] serde_json::Error),
}

impl WebhookConfig {
    /// Read the plugin's `Jellyfin.Plugin.Webhook.xml`.
    ///
    /// # Errors
    /// If the file isn't XML or doesn't have the plugin's shape.
    pub fn from_plugin_xml(xml: &str) -> Result<Self, ConfigError> {
        let tree = xml_to_json(xml)?;
        Ok(serde_json::from_value(tree)?)
    }

    /// Add another server's destinations (both of Jellyfin's servers may
    /// have had some). The first server URL set wins.
    pub fn merge(&mut self, other: Self) {
        if self.server_url.is_empty() {
            self.server_url = other.server_url;
        }
        self.discord_options.extend(other.discord_options);
        self.generic_options.extend(other.generic_options);
        self.generic_form_options.extend(other.generic_form_options);
        self.gotify_options.extend(other.gotify_options);
        self.pushbullet_options.extend(other.pushbullet_options);
        self.pushover_options.extend(other.pushover_options);
        self.slack_options.extend(other.slack_options);
        self.smtp_options.extend(other.smtp_options);
        self.mqtt_options.extend(other.mqtt_options);
    }

    /// Whether any destination would send anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.discord_options.is_empty()
            && self.generic_options.is_empty()
            && self.generic_form_options.is_empty()
            && self.gotify_options.is_empty()
            && self.pushbullet_options.is_empty()
            && self.pushover_options.is_empty()
            && self.slack_options.is_empty()
    }
}

/// An element being read: its name, child elements and text.
struct Open {
    name: String,
    children: Vec<(String, Value)>,
    text: String,
    nil: bool,
}

impl Open {
    fn new(name: String, nil: bool) -> Self {
        Self {
            name,
            children: Vec::new(),
            text: String::new(),
            nil,
        }
    }

    fn finish(self) -> (String, Value) {
        let value = if LISTS.contains(&self.name.as_str()) {
            Value::Array(self.children.into_iter().map(|(_, v)| v).collect())
        } else if !self.children.is_empty() {
            let mut m = Map::new();
            for (k, v) in self.children {
                m.insert(k, v);
            }
            Value::Object(m)
        } else if self.nil {
            Value::Null
        } else {
            Value::String(self.text)
        };
        (self.name, value)
    }
}

fn xml_to_json(xml: &str) -> Result<Value, ConfigError> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Open> = Vec::new();
    let mut root: Option<Value> = None;
    let local = |n: &[u8]| {
        let n = String::from_utf8_lossy(n).into_owned();
        n.rsplit(':').next().unwrap_or_default().to_owned()
    };
    let is_nil = |e: &quick_xml::events::BytesStart<'_>| {
        e.attributes()
            .flatten()
            .any(|a| a.key.local_name().as_ref() == b"nil" && a.value.as_ref() == b"true")
    };
    loop {
        match reader
            .read_event()
            .map_err(|e| ConfigError::Xml(e.to_string()))?
        {
            Event::Start(e) => stack.push(Open::new(local(e.name().as_ref()), is_nil(&e))),
            Event::Empty(e) => {
                let (k, v) = Open::new(local(e.name().as_ref()), is_nil(&e)).finish();
                match stack.last_mut() {
                    Some(parent) => parent.children.push((k, v)),
                    None => root = Some(v),
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    let s = t.unescape().map_err(|e| ConfigError::Xml(e.to_string()))?;
                    top.text.push_str(&s);
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Event::End(_) => {
                let Some(done) = stack.pop() else {
                    return Err(ConfigError::Xml("unbalanced tags".into()));
                };
                let (k, v) = done.finish();
                match stack.last_mut() {
                    Some(parent) => parent.children.push((k, v)),
                    None => root = Some(v),
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    match root {
        Some(v @ Value::Object(_)) => Ok(v),
        Some(_) => Ok(Value::Object(Map::new())),
        None => Err(ConfigError::Xml("empty document".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<PluginConfiguration xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema">
  <ServerUrl>https://jellyfin.example.com</ServerUrl>
  <DiscordOptions>
    <DiscordOption>
      <NotificationTypes>
        <NotificationType>ItemAdded</NotificationType>
      </NotificationTypes>
      <WebhookName>Discord</WebhookName>
      <WebhookUri>https://discord.com/api/webhooks/1/abc</WebhookUri>
      <EnableMovies>true</EnableMovies>
      <EnableEpisodes>true</EnableEpisodes>
      <EnableSeries>false</EnableSeries>
      <EnableSeasons>false</EnableSeasons>
      <EnableAlbums>false</EnableAlbums>
      <EnableSongs>false</EnableSongs>
      <EnableVideos>false</EnableVideos>
      <SendAllProperties>false</SendAllProperties>
      <TrimWhitespace>false</TrimWhitespace>
      <SkipEmptyMessageBody>false</SkipEmptyMessageBody>
      <EnableWebhook>true</EnableWebhook>
      <Template>e30=</Template>
      <UserFilter />
      <EmbedColor>#AA5CC3</EmbedColor>
      <MentionType>None</MentionType>
    </DiscordOption>
  </DiscordOptions>
  <GenericOptions>
    <GenericOption>
      <NotificationTypes>
        <NotificationType>PlaybackStart</NotificationType>
        <NotificationType>PlaybackStop</NotificationType>
      </NotificationTypes>
      <WebhookUri>http://ha.local/api/webhook/jf</WebhookUri>
      <EnableMovies>true</EnableMovies>
      <EnableWebhook>true</EnableWebhook>
      <UserFilter>
        <guid>5e1c8a3a-1c2d-4b5e-8f9a-0b1c2d3e4f50</guid>
      </UserFilter>
      <Headers>
        <GenericOptionValue><Key>Content-Type</Key><Value>application/json</Value></GenericOptionValue>
      </Headers>
      <Fields />
    </GenericOption>
  </GenericOptions>
  <GenericFormOptions />
  <GotifyOptions>
    <GotifyOption>
      <WebhookUri>https://gotify.local</WebhookUri>
      <Token>abc</Token>
      <Priority>5</Priority>
    </GotifyOption>
  </GotifyOptions>
  <PushbulletOptions />
  <PushoverOptions>
    <PushoverOption>
      <MessagePriority xsi:nil="true" />
    </PushoverOption>
  </PushoverOptions>
  <SlackOptions />
  <SmtpOptions />
  <MqttOptions />
</PluginConfiguration>"#;

    #[test]
    fn reads_the_plugin_xml() {
        let c = WebhookConfig::from_plugin_xml(XML).unwrap();
        assert_eq!(c.server_url, "https://jellyfin.example.com");
        let d = &c.discord_options[0];
        assert_eq!(d.base.notification_types, [NotificationType::ItemAdded]);
        assert!(d.base.enable_movies && d.base.enable_episodes && !d.base.enable_series);
        assert!(d.base.enable_webhook);
        assert_eq!(d.base.template.as_deref(), Some("e30="));
        assert_eq!(d.embed_color.as_deref(), Some("#AA5CC3"));
        let g = &c.generic_options[0];
        assert_eq!(g.base.notification_types.len(), 2);
        assert_eq!(g.base.user_filter.len(), 1);
        assert_eq!(g.headers[0].value, "application/json");
        assert!(g.fields.is_empty());
        assert_eq!(c.gotify_options[0].priority, Some(5));
        // Left out means on, as in the plugin.
        assert!(c.gotify_options[0].base.enable_webhook);
        assert_eq!(c.pushover_options[0].message_priority, None);
        assert!(c.generic_form_options.is_empty());
        // And it round-trips as JSON for storage.
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(serde_json::from_value::<WebhookConfig>(json).unwrap(), c);
    }
}
