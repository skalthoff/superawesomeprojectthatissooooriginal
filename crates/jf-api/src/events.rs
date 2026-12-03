//! Webhook events: the values Jellyfin's Webhook plugin puts in each
//! notification, built from our items, users and sessions.

use jf_core::item::ItemKind;
use jf_db::{Item, Session, User};
use jf_webhook::{Data, NotificationType, ServerInfo, escape};
use serde_json::Value;

use crate::state::AppState;

/// Most items a single refresh announces; more is a new library being
/// filled, which nobody wants a message per item for.
pub const MAX_ADDED_PER_REFRESH: usize = 200;

async fn server(s: &AppState) -> ServerInfo {
    let settings = s.settings().await;
    ServerInfo {
        id: settings.server_id,
        name: escape(&settings.server_name),
        version: jf_core::COMPAT_API_VERSION.to_owned(),
    }
}

/// Send an event, if any destination wants it.
pub async fn emit(s: &AppState, data: Data) {
    if s.webhooks.wants(data.kind).await {
        let server = server(s).await;
        s.webhooks.notify(&server, data);
    }
}

/// Whether any destination wants this event, so callers can skip building
/// its data.
pub async fn wanted(s: &AppState, kind: NotificationType) -> bool {
    s.webhooks.wants(kind).await
}

/// `hh:mm:ss` from ticks, as the plugin formats run times and positions.
fn clock(ticks: i64) -> String {
    let secs = ticks.max(0) / 10_000_000;
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn padded(d: &mut Data, key: &str, n: Option<i32>) {
    if let Some(n) = n {
        d.set(key, n);
        d.set(&format!("{key}00"), format!("{n:02}"));
        d.set(&format!("{key}000"), format!("{n:03}"));
    }
}

/// An item's values: name, type, year, series and episode numbers,
/// provider ids and its streams.
pub async fn add_item(s: &AppState, d: &mut Data, item: &Item) {
    d.item_kind = Some(item.kind);
    d.set("Timestamp", chrono::Utc::now());
    d.set("UtcTimestamp", chrono::Utc::now());
    d.set("Name", escape(&item.name));
    d.set(
        "Overview",
        escape(item.overview.as_deref().unwrap_or_default()),
    );
    d.set(
        "Tagline",
        escape(item.tagline.as_deref().unwrap_or_default()),
    );
    d.set("ItemId", item.id);
    d.set("ItemType", item.kind.as_str());
    let ticks = item.run_time_ticks.unwrap_or(0);
    d.set("RunTimeTicks", ticks);
    d.set("RunTime", clock(ticks));
    d.opt("Year", item.production_year);
    d.opt(
        "PremiereDate",
        item.premiere_date.map(|p| p.format("%Y-%m-%d").to_string()),
    );
    let genres: Vec<&str> = item.metadata["Genres"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !genres.is_empty() {
        d.set("Genres", genres.join(", "));
    }

    match item.kind {
        ItemKind::Season | ItemKind::Episode => {
            let series = match item.series_id {
                Some(id) => s.db.item(id).await.ok().flatten(),
                None => None,
            };
            if let Some(series) = &series {
                d.set("SeriesName", escape(&series.name));
                d.set("SeriesId", series.id);
                d.opt("Year", series.production_year);
                if item.kind == ItemKind::Episode {
                    d.opt(
                        "SeriesPremiereDate",
                        series
                            .premiere_date
                            .map(|p| p.format("%Y-%m-%d").to_string()),
                    );
                }
            }
            if item.kind == ItemKind::Season {
                padded(d, "SeasonNumber", item.index_number);
            } else {
                d.opt("SeasonId", item.season_id);
                padded(d, "SeasonNumber", item.parent_index_number);
                padded(d, "EpisodeNumber", item.index_number);
                padded(d, "EpisodeNumberEnd", item.index_number_end);
            }
        }
        ItemKind::Audio | ItemKind::MusicAlbum => {
            if item.kind == ItemKind::Audio
                && let Some(album) = item.album_id
                && let Ok(Some(a)) = s.db.item(album).await
            {
                d.set("Album", a.name);
            }
            let links = s.db.links_for(&[item.id]).await.unwrap_or_default();
            let first = links.get(&item.id).and_then(|l| {
                l.iter()
                    .find(|l| l.link_type == jf_db::LinkType::Artist)
                    .or_else(|| {
                        l.iter()
                            .find(|l| l.link_type == jf_db::LinkType::AlbumArtist)
                    })
            });
            if let Some(a) = first {
                d.set("Artist", a.name.clone());
            }
        }
        _ => {}
    }

    if let Some(ids) = item.metadata["ProviderIds"].as_object() {
        for (k, v) in ids {
            if let Some(v) = v.as_str() {
                d.set(&format!("Provider_{}", k.to_lowercase()), v);
            }
        }
    }

    let streams = crate::item_dto::media_info(item)
        .map(|i| i.streams)
        .unwrap_or_default();
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for m in &streams {
        let n = counts.entry(m.kind.clone()).or_default();
        let key = |k: &str| format!("{}_{}_{k}", m.kind, *n);
        let title = m.display_title.clone().unwrap_or_default();
        match m.kind.as_str() {
            "Audio" => {
                d.set(&key("Title"), title);
                d.set(&key("Type"), "Audio");
                d.set(&key("Language"), m.language.clone().unwrap_or_default());
                d.set(&key("Codec"), m.codec.clone().unwrap_or_default());
                d.set(&key("Channels"), m.channels.unwrap_or(0));
                d.set(&key("Bitrate"), m.bit_rate.unwrap_or(0));
                d.set(&key("SampleRate"), m.sample_rate.unwrap_or(0));
                d.set(&key("Default"), m.is_default);
            }
            "Video" => {
                d.set(&key("Title"), title);
                d.set(&key("Type"), "Video");
                d.set(&key("Codec"), m.codec.clone().unwrap_or_default());
                d.set(&key("Profile"), m.profile.clone().unwrap_or_default());
                d.set(&key("Level"), m.level.unwrap_or(0.0));
                d.set(&key("Height"), m.height.unwrap_or(0));
                d.set(&key("Width"), m.width.unwrap_or(0));
                d.set(
                    &key("AspectRatio"),
                    m.aspect_ratio.clone().unwrap_or_default(),
                );
                d.set(&key("Interlaced"), m.is_interlaced);
                d.set(&key("FrameRate"), m.real_frame_rate.unwrap_or(0.0));
                d.set(
                    &key("VideoRange"),
                    m.video_range.clone().unwrap_or_default(),
                );
                d.set(
                    &key("ColorSpace"),
                    m.color_space.clone().unwrap_or_default(),
                );
                d.set(
                    &key("ColorTransfer"),
                    m.color_transfer.clone().unwrap_or_default(),
                );
                d.set(
                    &key("ColorPrimaries"),
                    m.color_primaries.clone().unwrap_or_default(),
                );
                d.set(
                    &key("PixelFormat"),
                    m.pixel_format.clone().unwrap_or_default(),
                );
                d.set(&key("RefFrames"), m.ref_frames.unwrap_or(0));
            }
            "Subtitle" => {
                d.set(&key("Title"), title);
                d.set(&key("Type"), "Subtitle");
                d.set(&key("Language"), m.language.clone().unwrap_or_default());
                d.set(&key("Codec"), m.codec.clone().unwrap_or_default());
                d.set(&key("Default"), m.is_default);
                d.set(&key("Forced"), m.is_forced);
                d.set(&key("External"), m.is_external);
            }
            _ => continue,
        }
        *counts.entry(m.kind.clone()).or_default() += 1;
    }
}

/// A user's values.
pub fn add_user(d: &mut Data, user: &User) {
    d.set("NotificationUsername", escape(&user.name));
    d.set("UserId", user.id);
    d.set(
        "LastLoginDate",
        user.last_login_at.unwrap_or_else(chrono::Utc::now),
    );
    d.set(
        "LastActivityDate",
        user.last_activity_at
            .unwrap_or(chrono::DateTime::UNIX_EPOCH),
    );
}

/// A session's values.
pub fn add_session(d: &mut Data, user: &User, session: &Session) {
    d.set("Id", crate::hub::session_id(&session.token));
    d.set("UserId", user.id);
    d.set("NotificationUsername", escape(&user.name));
    d.set("Client", escape(&session.client));
    d.set("ClientName", escape(&session.client));
    d.set("LastActivityDate", session.last_used_at);
    d.set("DeviceName", escape(&session.device_name));
    d.set("DeviceId", session.device_id.clone());
}

/// Playback values: where, paused, which device.
pub fn add_playback(d: &mut Data, position_ticks: i64, paused: bool, method: Option<&str>) {
    d.set("PlaybackPositionTicks", position_ticks);
    d.set("PlaybackPosition", clock(position_ticks));
    d.set("IsPaused", paused);
    d.set("IsAutomated", false);
    if let Some(m) = method {
        d.set("PlayMethod", m);
    }
}

/// Announce items a library refresh added, once their metadata is in.
pub async fn items_added(s: &AppState, added: &[jf_core::id::JfId]) {
    if added.is_empty() || !wanted(s, NotificationType::ItemAdded).await {
        return;
    }
    if added.len() > MAX_ADDED_PER_REFRESH {
        tracing::info!(
            count = added.len(),
            "not sending a webhook per added item for a refresh this large"
        );
        return;
    }
    for id in added {
        let Ok(Some(item)) = s.db.item(*id).await else {
            continue;
        };
        // Extras and alternate versions aren't news.
        if item.owner_id.is_some() || item.primary_version_id.is_some() || item.is_virtual {
            continue;
        }
        let mut d = Data::new(NotificationType::ItemAdded);
        add_item(s, &mut d, &item).await;
        emit(s, d).await;
    }
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn clock_formats_ticks() {
        assert_eq!(clock(0), "00:00:00");
        assert_eq!(clock(36_610_000_000), "01:01:01");
    }
}
