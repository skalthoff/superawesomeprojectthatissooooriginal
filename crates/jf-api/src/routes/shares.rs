//! Public share links for library music.
//!
//! `POST /streaming/shares` makes a link for a song, album, artist or
//! playlist; `/share/{token}` is the public page, meant to be served on
//! its own hostname (`share_url`), with Open Graph tags for chat
//! previews and links to the same music on Spotify and Tidal, found
//! with the server's own API access when the share is made. The page
//! never plays or serves audio.
//!
//! The page is a template: `<data_dir>/share/share.html` and
//! `<data_dir>/share/share.css` replace the built-in ones when present.
//! `{{name}}` is replaced with an HTML-escaped value and `{{name_html}}`
//! with ready-made markup; see `web/share.html` for the names.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::routes::system::local_address;
use crate::state::AppState;

const SHARE_HTML: &str = include_str!("../../web/share.html");
const SHARE_CSS: &str = include_str!("../../web/share.css");
const NOT_FOUND_HTML: &str = "<!doctype html><meta charset=utf-8><title>Not found</title>\
<p style=\"font-family:system-ui;text-align:center;margin-top:20vh\">This share link has expired or was removed.</p>";

/// Tracks listed on an album or playlist page.
const MAX_TRACKS: usize = 200;
/// Longest a share may last; none means forever.
const MAX_EXPIRY_DAYS: i64 = 3650;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/streaming/shares", get(list).post(create))
        .route("/streaming/shares/{token}", delete(remove))
        .route("/share/style.css", get(css))
        .route("/share/{token}", get(page))
        .route("/share/{token}/cover", get(cover))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NewShare {
    item_id: JfId,
    #[serde(default)]
    expires_in_days: Option<i64>,
}

fn shareable(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Audio | ItemKind::MusicAlbum | ItemKind::MusicArtist | ItemKind::Playlist
    )
}

/// Where share pages live: the share hostname, else the public URL, else
/// the address this request came in on.
fn share_base(state: &AppState, headers: &HeaderMap) -> String {
    state
        .streaming
        .share_url()
        .or_else(|| state.streaming.public_url())
        .map_or_else(|| local_address(state, headers), str::to_owned)
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Authed,
    Json(body): Json<NewShare>,
) -> ApiResult<Json<Value>> {
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    let v = crate::routes::items::viewer(&auth, None)?;
    let item = crate::routes::items::visible_item(&state, &v, body.item_id).await?;
    // A playlist is shared only by someone who may see it themselves
    // (owner, shared with them, or public); admin rights don't publish
    // another user's private playlist.
    if item.kind == ItemKind::Playlist {
        let info = state
            .db
            .playlist_info(item.id)
            .await?
            .ok_or(ApiError::NotFound)?;
        if !info.can_view(user) {
            return Err(ApiError::NotFound);
        }
    }
    if !shareable(item.kind) {
        return Err(ApiError::BadRequest(
            "only songs, albums, artists and playlists can be shared".into(),
        ));
    }
    let expires_at = match body.expires_in_days {
        Some(d) if !(1..=MAX_EXPIRY_DAYS).contains(&d) => {
            return Err(ApiError::BadRequest("ExpiresInDays out of range".into()));
        }
        Some(d) => Some(Utc::now() + Duration::days(d)),
        None => None,
    };
    let links = if matches!(item.kind, ItemKind::Audio | ItemKind::MusicAlbum) {
        let index = state
            .streaming
            .library_index()
            .await
            .map_err(super::streaming::api_error)?;
        state
            .streaming
            .share_links(user, &item, &index)
            .await
            .map_err(super::streaming::api_error)?
    } else {
        json!({})
    };
    let token = jf_streaming::share::new_token();
    state
        .db
        .create_share(&token, user, item.id, &links, expires_at)
        .await?;
    let base = share_base(&state, &headers);
    Ok(Json(json!({
        "Token": token,
        "Url": format!("{base}/share/{token}"),
        "ItemId": item.id.to_n(),
        "Name": item.name,
        "Links": links,
        "ExpiresAt": expires_at,
    })))
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Authed,
) -> ApiResult<Json<Value>> {
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    let base = share_base(&state, &headers);
    let mut out = Vec::new();
    for s in state.db.user_shares(user).await? {
        let item = state.db.item(s.item_id).await?;
        out.push(json!({
            "Token": s.token,
            "Url": format!("{base}/share/{}", s.token),
            "ItemId": s.item_id.to_n(),
            "Name": item.as_ref().map(|i| i.name.clone()),
            "Type": item.as_ref().map(|i| i.kind.as_str()),
            "Links": s.links,
            "Views": s.views,
            "CreatedAt": s.created_at,
            "ExpiresAt": s.expires_at,
            "Expired": s.expires_at.is_some_and(|e| e <= Utc::now()),
        }));
    }
    Ok(Json(json!({ "Items": out })))
}

async fn remove(
    State(state): State<AppState>,
    Path(token): Path<String>,
    auth: Authed,
) -> ApiResult<StatusCode> {
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    if state.db.delete_share(user, &token).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

/// A file from `<data_dir>/share/`, else the built-in one.
async fn template(state: &AppState, name: &str, builtin: &'static str) -> String {
    let path = state.config.data_dir.join("share").join(name);
    match tokio::fs::read_to_string(&path).await {
        Ok(s) => s,
        Err(_) => builtin.to_owned(),
    }
}

async fn css(State(state): State<AppState>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        template(&state, "share.css", SHARE_CSS).await,
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        NOT_FOUND_HTML,
    )
        .into_response()
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn kind_label(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Audio => "Song",
        ItemKind::MusicAlbum => "Album",
        ItemKind::MusicArtist => "Artist",
        ItemKind::Playlist => "Playlist",
        _ => "Music",
    }
}

fn duration(ticks: Option<i64>) -> String {
    let Some(t) = ticks.filter(|&t| t > 0) else {
        return String::new();
    };
    let secs = t / 10_000_000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

async fn page(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let Some(share) = state.db.open_share(&token).await? else {
        return Ok(not_found());
    };
    let Some(item) = state.db.item(share.item_id).await? else {
        return Ok(not_found());
    };
    let base = share_base(&state, &headers);
    let page_url = format!("{base}/share/{token}");

    let artists = {
        let a = strings(&item.metadata, "AlbumArtists");
        if a.is_empty() {
            strings(&item.metadata, "Artists")
        } else {
            a
        }
    };
    let album_name = match item.album_id {
        Some(a) if item.kind == ItemKind::Audio => state.db.item(a).await?.map(|a| a.name),
        _ => None,
    };
    let subtitle = artists.join(", ");
    let kind = kind_label(item.kind);
    let mut description = kind.to_owned();
    if !subtitle.is_empty() {
        description.push_str(" by ");
        description.push_str(&subtitle);
    }
    if let Some(a) = &album_name {
        description.push_str(" · ");
        description.push_str(a);
    }
    if let Some(y) = item.production_year {
        description.push_str(&format!(" · {y}"));
    }

    // Track list for albums and playlists.
    let mut tracks: Vec<(String, String)> = Vec::new();
    match item.kind {
        ItemKind::MusicAlbum => {
            for (id, name) in state.db.album_track_names(item.id).await? {
                let len = state
                    .db
                    .item(id)
                    .await?
                    .map(|t| duration(t.run_time_ticks))
                    .unwrap_or_default();
                tracks.push((name, len));
                if tracks.len() >= MAX_TRACKS {
                    break;
                }
            }
        }
        ItemKind::Playlist => {
            // Only what the sharer may still see: the playlist itself, and
            // tracks in libraries their policy allows.
            let Some(owner) = state.db.user_by_id(share.user_id).await? else {
                return Ok(not_found());
            };
            let still_visible = state
                .db
                .playlist_info(item.id)
                .await?
                .is_some_and(|i| i.can_view(owner.id));
            if !still_visible {
                return Ok(not_found());
            }
            let v = crate::routes::items::Viewer {
                user: Some(owner.id),
                libraries: crate::routes::items::policy_libraries(&owner.policy),
                is_admin: false,
            };
            for (_, id) in state.db.playlist_entries(item.id).await? {
                if let Ok(t) = crate::routes::items::visible_item(&state, &v, id).await {
                    let by = strings(&t.metadata, "Artists").join(", ");
                    let name = if by.is_empty() {
                        t.name.clone()
                    } else {
                        format!("{} · {by}", t.name)
                    };
                    tracks.push((name, duration(t.run_time_ticks)));
                }
                if tracks.len() >= MAX_TRACKS {
                    break;
                }
            }
        }
        _ => {}
    }
    let tracks_html = if tracks.is_empty() {
        String::new()
    } else {
        let mut h = String::from("<ol class=\"tracks\">");
        for (n, len) in &tracks {
            h.push_str(&format!(
                "<li><span class=\"name\">{}</span><span class=\"len\">{}</span></li>",
                esc(n),
                esc(len)
            ));
        }
        h.push_str("</ol>");
        h
    };

    let link = |k: &str| share.links[k].as_str().unwrap_or_default().to_owned();
    let spotify = link("spotify");
    let tidal = link("tidal");
    let jellyfin = state
        .streaming
        .public_url()
        .map(|u| format!("{u}/web/#/details?id={}", item.id.to_n()))
        .unwrap_or_default();
    let mut links_html = String::new();
    for (url, class, label) in [
        (&spotify, "spotify", "Open in Spotify"),
        (&tidal, "tidal", "Open in Tidal"),
        (&jellyfin, "jellyfin", "Open in Jellyfin"),
    ] {
        if !url.is_empty() {
            links_html.push_str(&format!(
                "<a class=\"service {class}\" href=\"{}\" rel=\"noopener\">{label}</a>",
                esc(url)
            ));
        }
    }

    let site_name = url_host(&base);
    let vars: Vec<(&str, String)> = vec![
        ("title", item.name.clone()),
        ("subtitle", subtitle),
        ("album", album_name.unwrap_or_default()),
        (
            "year",
            item.production_year
                .map(|y| y.to_string())
                .unwrap_or_default(),
        ),
        ("kind", kind.to_owned()),
        (
            "og_type",
            match item.kind {
                ItemKind::Audio => "music.song",
                ItemKind::MusicAlbum => "music.album",
                ItemKind::Playlist => "music.playlist",
                _ => "music.musician",
            }
            .to_owned(),
        ),
        ("description", description),
        ("page_url", page_url.clone()),
        ("image_url", format!("{page_url}/cover")),
        ("css_url", format!("{base}/share/style.css")),
        ("site_name", site_name),
        ("spotify_url", spotify),
        ("tidal_url", tidal),
        ("jellyfin_url", jellyfin),
        ("track_count", tracks.len().to_string()),
        ("links_html", links_html),
        ("tracks_html", tracks_html),
    ];
    let tpl = template(&state, "share.html", SHARE_HTML).await;
    Ok((
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=60"),
        ],
        render(&tpl, &vars),
    )
        .into_response())
}

async fn cover(State(state): State<AppState>, Path(token): Path<String>) -> ApiResult<Response> {
    let share = state.db.share(&token).await?.ok_or(ApiError::NotFound)?;
    let item = state
        .db
        .item(share.item_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let mut ids = vec![item.id];
    if let Some(a) = item.album_id {
        ids.push(a);
    }
    for id in ids {
        let img = state
            .db
            .item_images(id)
            .await?
            .into_iter()
            .find(|i| i.image_type == "Primary" && i.idx == 0);
        if let Some(img) = img {
            let q = Q::parse("maxWidth=1200&maxHeight=1200&format=jpg&quality=85");
            return crate::routes::images::serve_image(&state, img, &q).await;
        }
    }
    Err(ApiError::NotFound)
}

fn url_host(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// Fill `{{name}}` (escaped) and `{{name_html}}` (as is). Unknown names
/// become empty, so a template can't leak anything else.
fn render(tpl: &str, vars: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(tpl.len() + 1024);
    let mut rest = tpl;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = after[..end].trim();
        if let Some((_, v)) = vars.iter().find(|(k, _)| *k == name) {
            if name.ends_with("_html") {
                out.push_str(v);
            } else {
                out.push_str(&esc(v));
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_escapes() {
        let vars = vec![
            ("title", "<b>Hi</b> & \"you\"".to_owned()),
            ("links_html", "<a href=x>x</a>".to_owned()),
        ];
        assert_eq!(
            render("{{ title }}|{{links_html}}|{{nope}}|{{", &vars),
            "&lt;b&gt;Hi&lt;/b&gt; &amp; &quot;you&quot;|<a href=x>x</a>||{{"
        );
    }

    #[test]
    fn hosts() {
        assert_eq!(
            url_host("https://tunez.skalthoff.com"),
            "tunez.skalthoff.com"
        );
        assert_eq!(url_host("http://10.0.0.2:8096/jf"), "10.0.0.2:8096");
    }

    #[test]
    fn durations() {
        assert_eq!(duration(Some(2_150_000_000)), "3:35");
        assert_eq!(duration(None), "");
    }
}
