//! Delivering one event to each destination that wants it, as the
//! plugin's clients do.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use jf_core::item::ItemKind;

use crate::config::{BaseOption, KeyValue, WebhookConfig};
use crate::{Data, Field, NotificationType, template};

/// Every destination's common settings.
pub(crate) fn bases(c: &WebhookConfig) -> impl Iterator<Item = &BaseOption> {
    c.discord_options
        .iter()
        .map(|o| &o.base)
        .chain(c.generic_options.iter().map(|o| &o.base))
        .chain(c.generic_form_options.iter().map(|o| &o.base))
        .chain(c.gotify_options.iter().map(|o| &o.base))
        .chain(c.pushbullet_options.iter().map(|o| &o.base))
        .chain(c.pushover_options.iter().map(|o| &o.base))
        .chain(c.slack_options.iter().map(|o| &o.base))
}

/// Whether a destination wants this event at all.
fn wanted(o: &BaseOption, data: &Data) -> bool {
    if !o.enable_webhook || !o.notification_types.contains(&data.kind) {
        return false;
    }
    let item_ok = match data.item_kind {
        None => true,
        Some(ItemKind::Movie) => o.enable_movies,
        Some(ItemKind::Episode) => o.enable_episodes,
        Some(ItemKind::Series) => o.enable_series,
        Some(ItemKind::Season) => o.enable_seasons,
        Some(ItemKind::MusicAlbum) => o.enable_albums,
        Some(ItemKind::Audio) => o.enable_songs,
        Some(ItemKind::Video) => o.enable_videos,
        Some(_) => false,
    };
    if !item_ok {
        return false;
    }
    // The user filter applies to everything but new users.
    if data.kind != NotificationType::UserCreated
        && !o.user_filter.is_empty()
        && let Some(user) = data.user()
    {
        let dashed = user.0.hyphenated().to_string();
        let plain = user.to_string();
        return o.user_filter.iter().any(|f| {
            let f = f.trim();
            f.eq_ignore_ascii_case(&dashed) || f.eq_ignore_ascii_case(&plain)
        });
    }
    true
}

/// The message for one destination: its template, or every value as JSON.
/// `None` when it should not be sent.
fn body(o: &BaseOption, fields: &BTreeMap<String, Field>) -> Option<String> {
    let body = if o.send_all_properties {
        let m: serde_json::Map<String, serde_json::Value> =
            fields.iter().map(|(k, v)| (k.clone(), v.json())).collect();
        serde_json::Value::Object(m).to_string()
    } else {
        // Booleans stay booleans so `{{#if IsPaused}}` works as in .NET;
        // everything else is text, printed the way .NET prints it.
        let text: BTreeMap<String, serde_json::Value> = fields
            .iter()
            .map(|(k, v)| {
                let v = match v {
                    Field::Bool(b) => (*b).into(),
                    other => other.text().into(),
                };
                (k.clone(), v)
            })
            .collect();
        match template::render(&template::decode(o.template.as_deref()), &text) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(webhook = ?o.webhook_name, error = %e, "webhook template failed");
                return None;
            }
        }
    };
    let body = if o.trim_whitespace {
        body.trim().to_owned()
    } else {
        body
    };
    if o.skip_empty_message_body && body.trim().is_empty() {
        return None;
    }
    Some(body)
}

fn add_fields(fields: &mut BTreeMap<String, Field>, extra: &[KeyValue]) {
    for f in extra {
        if !f.key.is_empty() && !f.value.is_empty() {
            fields.insert(f.key.clone(), Field::Str(f.value.clone()));
        }
    }
}

fn set(fields: &mut BTreeMap<String, Field>, key: &str, value: impl Into<Field>) {
    fields.insert(key.to_owned(), value.into());
}

/// A request ready to go, or why not.
struct Post {
    name: Option<String>,
    req: reqwest::RequestBuilder,
}

/// Destinations that couldn't be reached, by URL: sends to them pause
/// for a while (doubling, up to ten minutes) rather than failing, and
/// logging, on every event.
#[derive(Default)]
pub(crate) struct Health(Mutex<HashMap<String, Down>>);

struct Down {
    until: Instant,
    delay: Duration,
    skipped: u32,
}

const FIRST_PAUSE: Duration = Duration::from_secs(30);
const LONGEST_PAUSE: Duration = Duration::from_secs(600);

impl Health {
    /// False while `url` is paused (and counts the skipped event).
    fn may_send(&self, url: &str) -> bool {
        let mut m = self.0.lock().unwrap();
        match m.get_mut(url) {
            Some(d) if Instant::now() < d.until => {
                d.skipped += 1;
                false
            }
            _ => true,
        }
    }

    /// Returns the pause, and whether this is a new outage (to log once).
    fn failed(&self, url: &str) -> (Duration, bool) {
        let mut m = self.0.lock().unwrap();
        let now = Instant::now();
        match m.get_mut(url) {
            Some(d) => {
                d.delay = (d.delay * 2).min(LONGEST_PAUSE);
                d.until = now + d.delay;
                (d.delay, false)
            }
            None => {
                m.insert(
                    url.to_owned(),
                    Down {
                        until: now + FIRST_PAUSE,
                        delay: FIRST_PAUSE,
                        skipped: 0,
                    },
                );
                (FIRST_PAUSE, true)
            }
        }
    }

    /// Events skipped while it was down, if it was.
    fn recovered(&self, url: &str) -> Option<u32> {
        self.0.lock().unwrap().remove(url).map(|d| d.skipped)
    }
}

/// The error and its causes ("connection refused", "timed out"), which
/// reqwest's own message leaves out.
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cur = c.source();
    }
    out
}

async fn deliver(http: &reqwest::Client, health: &Health, p: Post) {
    let req = match p.req.build() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(webhook = ?p.name, error = %chain(&e), "webhook not sent");
            return;
        }
    };
    let url = req.url().to_string();
    if !health.may_send(&url) {
        return;
    }
    match http.execute(req).await {
        Ok(r) => {
            if let Some(skipped) = health.recovered(&url) {
                tracing::info!(webhook = ?p.name, skipped, "webhook reachable again");
            }
            if r.status().is_success() {
                tracing::debug!(webhook = ?p.name, "webhook sent");
            } else {
                let status = r.status();
                let text = r.text().await.unwrap_or_default();
                tracing::warn!(webhook = ?p.name, %status, body = %text.chars().take(300).collect::<String>(), "webhook refused");
            }
        }
        Err(e) => {
            let (pause, new) = health.failed(&url);
            if new {
                tracing::warn!(webhook = ?p.name, %url, error = %chain(&e), pause_secs = pause.as_secs(), "webhook unreachable; pausing it");
            } else {
                tracing::debug!(webhook = ?p.name, error = %chain(&e), pause_secs = pause.as_secs(), "webhook still unreachable");
            }
        }
    }
}

fn uri(o: &BaseOption) -> Option<&str> {
    o.webhook_uri
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
}

/// Send to every destination that wants this event.
pub(crate) async fn all(http: &reqwest::Client, health: &Health, c: &WebhookConfig, data: &Data) {
    let mut posts = Vec::new();
    let json = "application/json";

    for o in c.discord_options.iter().filter(|o| wanted(&o.base, data)) {
        let Some(u) = uri(&o.base) else { continue };
        let mut f = data.fields.clone();
        let mention = match o.mention_type.as_deref() {
            Some("Everyone") => "@everyone",
            Some("Here") => "@here",
            _ => "",
        };
        set(&mut f, "MentionType", mention);
        if let Some(c) = o.embed_color.as_deref()
            && let Ok(n) = i64::from_str_radix(c.trim().trim_start_matches('#'), 16)
        {
            set(&mut f, "EmbedColor", n);
        }
        if let Some(a) = o.avatar_url.as_deref().filter(|a| !a.is_empty()) {
            set(&mut f, "AvatarUrl", a);
        }
        if let Some(n) = o.username.as_deref().filter(|n| !n.is_empty()) {
            set(&mut f, "Username", n);
            set(&mut f, "BotUsername", n);
        }
        if let Some(b) = body(&o.base, &f) {
            posts.push(Post {
                name: o.base.webhook_name.clone(),
                req: http.post(u).header("Content-Type", json).body(b),
            });
        }
    }

    for o in c.generic_options.iter().filter(|o| wanted(&o.base, data)) {
        let Some(u) = uri(&o.base) else { continue };
        let mut f = data.fields.clone();
        add_fields(&mut f, &o.fields);
        let Some(b) = body(&o.base, &f) else { continue };
        let mut content_type = "text/plain".to_owned();
        let mut req = http.post(u);
        for h in o
            .headers
            .iter()
            .filter(|h| !h.key.is_empty() && !h.value.is_empty())
        {
            if h.key.eq_ignore_ascii_case("content-type") {
                content_type.clone_from(&h.value);
            } else {
                req = req.header(&h.key, &h.value);
            }
        }
        posts.push(Post {
            name: o.base.webhook_name.clone(),
            req: req.header("Content-Type", content_type).body(b),
        });
    }

    for o in c
        .generic_form_options
        .iter()
        .filter(|o| wanted(&o.base, data))
    {
        let Some(u) = uri(&o.base) else { continue };
        let mut f = data.fields.clone();
        add_fields(&mut f, &o.fields);
        let Some(b) = body(&o.base, &f) else { continue };
        // The template writes a JSON object; it is sent as a form.
        let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(&b) else {
            tracing::warn!(webhook = ?o.base.webhook_name, "form webhook template is not a JSON object");
            continue;
        };
        let form: Vec<(String, String)> = obj
            .into_iter()
            .map(|(k, v)| {
                let v = match v {
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Null => String::new(),
                    other => other.to_string(),
                };
                (k, v)
            })
            .collect();
        let mut req = http.post(u);
        for h in o
            .headers
            .iter()
            .filter(|h| !h.key.is_empty() && !h.value.is_empty())
        {
            req = req.header(&h.key, &h.value);
        }
        posts.push(Post {
            name: o.base.webhook_name.clone(),
            req: req.form(&form),
        });
    }

    for o in c.gotify_options.iter().filter(|o| wanted(&o.base, data)) {
        let Some(u) = uri(&o.base) else { continue };
        let mut f = data.fields.clone();
        set(&mut f, "Priority", o.priority.unwrap_or(0));
        let Some(b) = body(&o.base, &f) else { continue };
        let url = format!(
            "{}/message?token={}",
            u.trim_end(),
            o.token.as_deref().unwrap_or_default()
        );
        posts.push(Post {
            name: o.base.webhook_name.clone(),
            req: http.post(url).header("Content-Type", json).body(b),
        });
    }

    for o in c
        .pushbullet_options
        .iter()
        .filter(|o| wanted(&o.base, data))
    {
        let mut f = data.fields.clone();
        set(&mut f, "PushbulletToken", o.token.as_str());
        set(&mut f, "PushbulletDeviceId", o.device_id.as_str());
        set(&mut f, "PushbulletChannel", o.channel.as_str());
        let Some(b) = body(&o.base, &f) else { continue };
        let url = uri(&o.base).unwrap_or("https://api.pushbullet.com/v2/pushes");
        posts.push(Post {
            name: o.base.webhook_name.clone(),
            req: http
                .post(url)
                .header("Access-Token", &o.token)
                .header("Content-Type", json)
                .body(b),
        });
    }

    for o in c.pushover_options.iter().filter(|o| wanted(&o.base, data)) {
        let mut f = data.fields.clone();
        set(&mut f, "Token", o.token.as_str());
        set(&mut f, "UserToken", o.user_token.as_str());
        for (k, v) in [
            ("Device", &o.device),
            ("Title", &o.title),
            ("MessageUrl", &o.message_url),
            ("MessageUrlTitle", &o.message_url_title),
            ("NotificationSound", &o.notification_sound),
        ] {
            if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
                set(&mut f, k, v);
            }
        }
        if let Some(p) = o.message_priority {
            set(&mut f, "MessagePriority", p);
        }
        let Some(b) = body(&o.base, &f) else { continue };
        let url = uri(&o.base).unwrap_or("https://api.pushover.net/1/messages.json");
        posts.push(Post {
            name: o.base.webhook_name.clone(),
            req: http.post(url).header("Content-Type", json).body(b),
        });
    }

    for o in c.slack_options.iter().filter(|o| wanted(&o.base, data)) {
        let Some(u) = uri(&o.base) else { continue };
        let mut f = data.fields.clone();
        set(&mut f, "SlackUsername", o.username.as_str());
        set(&mut f, "BotUsername", o.username.as_str());
        set(&mut f, "SlackIconUrl", o.icon_url.as_str());
        let Some(b) = body(&o.base, &f) else { continue };
        posts.push(Post {
            name: o.base.webhook_name.clone(),
            req: http.post(u).header("Content-Type", json).body(b),
        });
    }

    for p in posts {
        deliver(http, health, p).await;
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;

    #[tokio::test]
    async fn an_unreachable_destination_pauses_and_says_so_once() {
        // A port nothing listens on.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}/jellyfin");
        let http = reqwest::Client::new();
        let health = Health::default();
        let post = || Post {
            name: Some("ntfy".into()),
            req: http.post(&url).body("x"),
        };
        deliver(&http, &health, post()).await;
        assert!(!health.may_send(&url), "paused after the first failure");
        deliver(&http, &health, post()).await;
        assert_eq!(health.recovered(&url), Some(2));
        assert!(health.may_send(&url));
    }
}
