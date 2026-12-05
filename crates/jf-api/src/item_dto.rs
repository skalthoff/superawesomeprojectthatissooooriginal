//! `BaseItemDto`: how items look to clients.
//!
//! Built in batches: one query each for user data, images, related series
//! and seasons, and episode counts, however many items are listed.

use std::collections::{HashMap, HashSet};

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_core::media::{MediaInfo, MediaStream};
use jf_db::{EpisodeCounts, Item, ItemQuery, StoredImage, UserData};
use md5::{Digest, Md5};
use serde_json::{Map, Value, json};

use crate::dto::jf_date;
use crate::error::ApiResult;
use crate::query::Q;
use crate::state::AppState;

/// Which optional fields to include.
#[derive(Debug, Clone, Default)]
pub struct DtoOptions {
    /// Lowercased `Fields` values.
    pub fields: HashSet<String>,
    /// Every field (single-item requests).
    pub all: bool,
    pub user_data: bool,
    pub is_admin: bool,
}

impl DtoOptions {
    pub fn from_query(q: &Q, is_admin: bool) -> Self {
        Self {
            fields: q
                .list("Fields")
                .into_iter()
                .map(|f| f.to_ascii_lowercase())
                .collect(),
            all: false,
            user_data: q.bool("EnableUserData").unwrap_or(true),
            is_admin,
        }
    }

    pub fn all(is_admin: bool) -> Self {
        Self {
            all: true,
            user_data: true,
            is_admin,
            ..Self::default()
        }
    }

    fn has(&self, field: &str) -> bool {
        self.all || self.fields.contains(&field.to_ascii_lowercase())
    }
}

/// Jellyfin's image tag: changes whenever the image does.
pub fn image_tag(img: &StoredImage) -> String {
    let mut h = Md5::new();
    h.update(img.path.as_bytes());
    h.update(img.modified_at.as_bytes());
    format!("{:x}", h.finalize())
}

/// Give each chapter with a picture its `ImageTag` and
/// `ImageDateModified`, as upstream's chapter DTOs.
async fn chapter_image_tags(state: &AppState, id: JfId, v: &mut Value) {
    let Some(chapters) = v.get_mut("Chapters").and_then(Value::as_array_mut) else {
        return;
    };
    for (n, ch) in chapters.iter_mut().enumerate() {
        let Ok(n) = i64::try_from(n) else { break };
        if let Some(img) = crate::routes::images::chapter_image(state, id, n).await {
            ch["ImageTag"] = image_tag(&img).into();
            if let Ok(d) = chrono::DateTime::parse_from_rfc3339(&img.modified_at) {
                ch["ImageDateModified"] = jf_date(d.with_timezone(&chrono::Utc)).into();
            }
        }
    }
}

/// A stable id for a name-only item (genre, studio, person).
pub fn name_id(kind: ItemKind, name: &str) -> JfId {
    jf_db::name_id(kind, name)
}

fn primary_aspect(kind: ItemKind) -> Option<f64> {
    match kind {
        ItemKind::Movie
        | ItemKind::Series
        | ItemKind::Season
        | ItemKind::BoxSet
        | ItemKind::Person
        | ItemKind::Folder
        | ItemKind::Trailer => Some(2.0 / 3.0),
        ItemKind::Episode | ItemKind::Video | ItemKind::CollectionFolder => Some(16.0 / 9.0),
        ItemKind::MusicAlbum | ItemKind::Audio | ItemKind::MusicArtist | ItemKind::Playlist => {
            Some(1.0)
        }
        _ => None,
    }
}

fn image_tags(images: Option<&Vec<StoredImage>>) -> (Map<String, Value>, Vec<String>) {
    let mut tags = Map::new();
    let mut backdrops = Vec::new();
    for img in images.into_iter().flatten() {
        if img.image_type == "Backdrop" {
            backdrops.push(image_tag(img));
        } else if img.idx == 0 {
            tags.insert(img.image_type.clone(), image_tag(img).into());
        }
    }
    (tags, backdrops)
}

fn first_tag(images: Option<&Vec<StoredImage>>, kind: &str) -> Option<String> {
    images?
        .iter()
        .find(|i| i.image_type == kind && i.idx == 0)
        .map(image_tag)
}

/// `UserItemDataDto`.
pub fn user_data_dto(item: &Item, d: Option<&UserData>, counts: Option<&EpisodeCounts>) -> Value {
    let d = d.cloned().unwrap_or_default();
    let mut v = json!({
        "PlaybackPositionTicks": d.playback_position_ticks,
        "PlayCount": d.play_count,
        "IsFavorite": d.is_favorite,
        "Played": d.played,
        "Key": item.id,
        "ItemId": item.id,
    });
    if let Some(t) = d.last_played_at {
        v["LastPlayedDate"] = jf_date(t).into();
    }
    if let Some(r) = d.rating {
        v["Rating"] = r.into();
        v["Likes"] = (r >= 5.0).into();
    }
    if d.playback_position_ticks > 0
        && let Some(rt) = item.run_time_ticks.filter(|&r| r > 0)
    {
        let pct = d.playback_position_ticks as f64 * 100.0 / rt as f64;
        v["PlayedPercentage"] = pct.min(100.0).into();
    }
    if let Some(c) = counts {
        v["UnplayedItemCount"] = c.unplayed.into();
        v["Played"] = (c.total > 0 && c.unplayed == 0).into();
        if let Some(t) = c.last_played_at {
            v["LastPlayedDate"] = jf_date(t).into();
        }
    }
    v
}

fn strings(meta: &Value, key: &str) -> Vec<String> {
    meta.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn name_pairs(kind: ItemKind, names: &[String]) -> Vec<Value> {
    names
        .iter()
        .map(|n| json!({"Name": n, "Id": name_id(kind, n)}))
        .collect()
}

fn video_type(item: &Item) -> &'static str {
    match item.video_type.as_deref() {
        Some("Dvd") => "Dvd",
        Some("BluRay") => "BluRay",
        Some("Iso") => "Iso",
        _ => "VideoFile",
    }
}

/// The parsed probe result of an item, if any.
pub fn media_info(item: &Item) -> Option<MediaInfo> {
    let mut info: MediaInfo = item
        .media_info
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())?;
    // Streams numbered the old server's way point at the wrong streams:
    // treat as not probed, so the file is probed again before playback.
    if !info.stream_indexes_ok() {
        return None;
    }
    if info.bitrate.is_none() {
        info.bitrate = estimated_bitrate(&info, item.size);
    }
    Some(info)
}

/// The file's overall bitrate when the probe (or the old server's
/// database) didn't record one: its size over its length, else the sum of
/// its streams'. Without it, playback would never be held to the client's
/// bitrate limit.
fn estimated_bitrate(info: &MediaInfo, size: Option<i64>) -> Option<i64> {
    let ticks = info.run_time_ticks.filter(|t| *t > 0);
    if let (Some(size), Some(ticks)) = (size.filter(|s| *s > 0), ticks) {
        let bits = i128::from(size) * 8 * 10_000_000 / i128::from(ticks);
        return i64::try_from(bits).ok();
    }
    let streams: i64 = info.streams.iter().filter_map(|s| s.bit_rate).sum();
    info.streams
        .iter()
        .any(|s| s.kind == "Video" && s.bit_rate.is_some())
        .then_some(streams)
}

/// One `MediaSourceInfo` for a video item (or one of its versions).
pub fn media_source(item: &Item, name: Option<&str>, external: &[MediaStream]) -> Value {
    let info = media_info(item).unwrap_or_default();
    let mut streams = info.streams.clone();
    let first_external = streams.iter().map(|s| s.index + 1).max().unwrap_or(0);
    for (i, s) in external.iter().enumerate() {
        let mut s = s.clone();
        s.index = first_external + i32::try_from(i).unwrap_or(0);
        streams.push(s);
    }
    let default_audio = streams
        .iter()
        .filter(|s| s.kind == "Audio")
        .find(|s| s.is_default)
        .or_else(|| streams.iter().find(|s| s.kind == "Audio"))
        .map(|s| s.index);
    let default_sub = streams
        .iter()
        .filter(|s| s.kind == "Subtitle")
        .find(|s| s.is_default || s.is_forced)
        .map(|s| s.index);
    let container = info.container.clone().or_else(|| item.container.clone());
    let display_name = name.map(str::to_owned).unwrap_or_else(|| {
        item.path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or(&item.name)
            .to_owned()
    });
    let mut v = json!({
        "Protocol": "File",
        "Id": item.id,
        "Path": item.path,
        "Type": "Default",
        "Container": container,
        "Size": item.size,
        "Name": display_name,
        "IsRemote": false,
        "ETag": format!("{:x}", Md5::digest(item.updated_at.to_rfc3339().as_bytes())),
        "RunTimeTicks": info.run_time_ticks.or(item.run_time_ticks),
        "ReadAtNativeFramerate": false,
        "IgnoreDts": false,
        "IgnoreIndex": false,
        "GenPtsInput": false,
        "SupportsTranscoding": true,
        "SupportsDirectStream": true,
        "SupportsDirectPlay": true,
        "IsInfiniteStream": false,
        "UseMostCompatibleTranscodingProfile": false,
        "RequiresOpening": false,
        "RequiresClosing": false,
        "RequiresLooping": false,
        "SupportsProbing": true,
        "VideoType": video_type(item),
        "MediaStreams": streams,
        "MediaAttachments": [],
        "Formats": [],
        "Bitrate": info.bitrate,
        "RequiredHttpHeaders": {},
        "TranscodingSubProtocol": "http",
        "HasSegments": false,
    });
    if let Some(a) = default_audio {
        v["DefaultAudioStreamIndex"] = a.into();
    }
    if let Some(s) = default_sub {
        v["DefaultSubtitleStreamIndex"] = s.into();
    }
    v
}

/// External subtitle files next to a video.
pub async fn external_streams(item: &Item) -> Vec<MediaStream> {
    let Some(path) = item.path.clone() else {
        return Vec::new();
    };
    if item.video_type.as_deref().is_some_and(|v| v != "VideoFile") {
        return Vec::new();
    }
    let first = media_info(item)
        .and_then(|m| m.streams.iter().map(|s| s.index + 1).max())
        .unwrap_or(0);
    tokio::task::spawn_blocking(move || {
        jf_media::subtitles::external_subtitles(std::path::Path::new(&path), first)
    })
    .await
    .unwrap_or_default()
}

/// Every media source of a video: itself and its alternate versions, in
/// Jellyfin 12.4's order (the requested one first, then the primary, the
/// versions merged into it, and the ones grouped by file name, highest
/// resolution first) and with its names (`2160p`, `Director's Cut`).
pub async fn media_sources(state: &AppState, item: &Item) -> ApiResult<Vec<Value>> {
    let primary_id = item.primary_version_id.unwrap_or(item.id);
    let primary = if primary_id == item.id {
        Some(item.clone())
    } else {
        state.db.item(primary_id).await?
    };
    let mut versions = vec![item.clone()];
    let mut linked = HashSet::new();
    if let Some(primary) = primary {
        linked = state.db.linked_versions(primary_id).await?;
        let (merged, mut local): (Vec<Item>, Vec<Item>) = state
            .db
            .alternate_versions(primary_id)
            .await?
            .into_iter()
            .partition(|v| linked.contains(&v.id));
        local.sort_by(|a, b| {
            jf_naming::video_list::version_order(
                a.path.as_deref().unwrap_or_default(),
                b.path.as_deref().unwrap_or_default(),
            )
        });
        versions.extend(
            std::iter::once(primary)
                .chain(merged)
                .chain(local)
                .filter(|v| v.id != item.id),
        );
    }
    // Merged versions are "Grouping" sources, from either side.
    let grouping = |v: &Item| {
        v.id != item.id
            && (linked.contains(&v.id) || (v.id == primary_id && linked.contains(&item.id)))
    };
    let three_d = |v: &Item| v.path.as_deref().is_some_and(jf_naming::versions::is_3d);
    // Files before disc folders, 2D before 3D; otherwise as listed.
    versions.sort_by_key(|v| (video_type(v) != "VideoFile", three_d(v)));
    let stems: Vec<String> = versions
        .iter()
        .map(|v| {
            v.path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).file_stem())
                .and_then(|s| s.to_str())
                .map_or_else(|| v.name.clone(), str::to_owned)
        })
        .collect();
    let stem_refs: Vec<&str> = stems.iter().map(String::as_str).collect();
    let names = jf_naming::versions::version_names(&stem_refs);
    let mut out = Vec::new();
    for (v, name) in versions.iter().zip(names) {
        let mut terms = vec![name];
        if three_d(v) {
            terms.push("3D".into());
        }
        match video_type(v) {
            "BluRay" => terms.push("Bluray".into()),
            "Dvd" => terms.push("DVD".into()),
            "Iso" => terms.push("ISO".into()),
            _ => {}
        }
        let external = external_streams(v).await;
        let mut src = media_source(v, Some(&terms.join("/")), &external);
        if grouping(v) {
            src["Type"] = "Grouping".into();
        }
        out.push(src);
    }
    let ids: Vec<JfId> = versions.iter().map(|v| v.id).collect();
    let with = state.db.items_with_segments(&ids).await?;
    for (src, v) in out.iter_mut().zip(&versions) {
        src["HasSegments"] = with.contains(&v.id).into();
    }
    Ok(out)
}

/// Builds DTOs for a batch of items.
pub async fn item_dtos(
    state: &AppState,
    user: Option<JfId>,
    items: &[Item],
    opts: &DtoOptions,
) -> ApiResult<Vec<Value>> {
    let server_id = state.settings().await.server_id;
    let ids: Vec<JfId> = items.iter().map(|i| i.id).collect();

    // Related items: series and seasons of episodes, series of seasons.
    let mut related_ids: HashSet<JfId> = HashSet::new();
    for i in items {
        related_ids.extend(i.series_id);
        related_ids.extend(i.season_id);
        related_ids.extend(i.album_id);
    }
    related_ids.retain(|id| !ids.contains(id));
    let related: HashMap<JfId, Item> = if related_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .db
            .query_items(&ItemQuery {
                ids: related_ids.iter().copied().collect(),
                include_hidden: true,
                ..ItemQuery::default()
            })
            .await?
            .0
            .into_iter()
            .map(|i| (i.id, i))
            .collect()
    };
    let lookup = |id: JfId| -> Option<&Item> {
        items
            .iter()
            .find(|i| i.id == id)
            .or_else(|| related.get(&id))
    };

    let mut image_ids = ids.clone();
    image_ids.extend(related.keys().copied());
    let images = state.db.images_for(&image_ids).await?;

    let user_data = match user {
        Some(u) if opts.user_data => state.db.user_data(u, &ids).await?,
        _ => HashMap::new(),
    };
    let counts_user = user.unwrap_or_default();
    let series: Vec<JfId> = items
        .iter()
        .filter(|i| i.kind == ItemKind::Series)
        .map(|i| i.id)
        .collect();
    let seasons: Vec<JfId> = items
        .iter()
        .filter(|i| i.kind == ItemKind::Season)
        .map(|i| i.id)
        .collect();
    let mut counts = HashMap::new();
    if !series.is_empty() {
        counts.extend(state.db.episode_counts(counts_user, &series, false).await?);
    }
    if !seasons.is_empty() {
        counts.extend(state.db.episode_counts(counts_user, &seasons, true).await?);
    }
    // Alternate versions per primary item, for MediaSourceCount.
    let versions = if opts.has("MediaSourceCount") {
        let primaries: Vec<JfId> = items
            .iter()
            .filter(|i| i.kind.media_type() == Some("Video"))
            .map(|i| i.primary_version_id.unwrap_or(i.id))
            .collect();
        state.db.version_counts(&primaries).await?
    } else {
        HashMap::new()
    };
    let music_ids: Vec<JfId> = items
        .iter()
        .filter(|i| is_music(i.kind))
        .map(|i| i.id)
        .collect();
    let (links, stored_lyrics) = if music_ids.is_empty() {
        (HashMap::new(), HashSet::new())
    } else {
        (
            state.db.links_for(&music_ids).await?,
            state.db.have_stored_lyrics(&music_ids).await?,
        )
    };
    // Trickplay tile sets, by media source (each version is its own item).
    let mut trickplay = if opts.has("Trickplay") {
        let video: Vec<JfId> = items
            .iter()
            .filter(|i| i.kind.media_type() == Some("Video"))
            .map(|i| i.id)
            .collect();
        if video.is_empty() {
            HashMap::new()
        } else {
            state.db.trickplay_infos(&video).await?
        }
    } else {
        HashMap::new()
    };
    let libraries: HashMap<JfId, Option<String>> =
        if items.iter().any(|i| i.kind == ItemKind::CollectionFolder) {
            state
                .db
                .libraries()
                .await?
                .into_iter()
                .map(|l| (l.id, l.collection_type))
                .collect()
        } else {
            HashMap::new()
        };

    // Photos kept for the people credited on this page (imported from
    // Jellyfin, or set by hand), in one query.
    let person_photos = if opts.has("People") {
        let people: HashSet<JfId> = items
            .iter()
            .filter_map(|i| i.metadata.get("People")?.as_array())
            .flatten()
            .filter_map(|p| Some(name_id(ItemKind::Person, p.get("Name")?.as_str()?)))
            .collect();
        if people.is_empty() {
            HashMap::new()
        } else {
            state
                .db
                .name_primary_images(&people.into_iter().collect::<Vec<_>>())
                .await?
        }
    } else {
        HashMap::new()
    };

    // Starting tracks for videos' media sources follow the user's settings.
    let wants_sources = opts.has("MediaSources") || opts.has("MediaStreams");
    let (track_prefs, track_data) = match user {
        Some(u) if wants_sources && items.iter().any(|i| i.kind.media_type() == Some("Video")) => {
            let data = if opts.user_data {
                HashMap::new()
            } else {
                state.db.user_data(u, &ids).await?
            };
            (crate::stream_select::prefs_for(state, Some(u)).await, data)
        }
        _ => (crate::stream_select::TrackPrefs::default(), HashMap::new()),
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let mut v = base(item, server_id, opts);
        chapter_image_tags(state, item.id, &mut v).await;
        if let Some(people) = v.get_mut("People").and_then(Value::as_array_mut) {
            for p in people {
                if let Some(img) = p
                    .get("Id")
                    .and_then(|i| serde_json::from_value::<JfId>(i.clone()).ok())
                    .and_then(|i| person_photos.get(&i))
                {
                    p["PrimaryImageTag"] = image_tag(img).into();
                }
            }
        }
        let own = images.get(&item.id);
        let (tags, backdrops) = image_tags(own);
        let has_primary = tags.contains_key("Primary");
        v["ImageTags"] = Value::Object(tags);
        v["BackdropImageTags"] = backdrops.clone().into();
        v["ImageBlurHashes"] = json!({});
        if has_primary && let Some(a) = primary_aspect(item.kind) {
            v["PrimaryImageAspectRatio"] = a.into();
        }

        if item.id == jf_db::collections_folder_id() {
            v["Type"] = "ManualCollectionsFolder".into();
            v["CollectionType"] = "boxsets".into();
        } else if item.id == jf_db::playlists_folder_id() {
            v["Type"] = "ManualPlaylistsFolder".into();
            v["CollectionType"] = "playlists".into();
        } else if item.kind == ItemKind::CollectionFolder {
            v["CollectionType"] = libraries.get(&item.id).cloned().flatten().into();
        }

        // Series and season context for episodes and seasons.
        if let Some(sid) = item.series_id
            && let Some(s) = lookup(sid)
        {
            v["SeriesName"] = s.name.clone().into();
            if opts.has("SeriesStudio")
                && let Some(studio) = strings(&s.metadata, "Studios").into_iter().next()
            {
                v["SeriesStudio"] = studio.into();
            }
            v["SeriesId"] = json!(sid);
            let simg = images.get(&sid);
            if let Some(t) = first_tag(simg, "Primary") {
                v["SeriesPrimaryImageTag"] = t.into();
            }
            if backdrops.is_empty() {
                let b: Vec<String> = simg
                    .into_iter()
                    .flatten()
                    .filter(|i| i.image_type == "Backdrop")
                    .map(image_tag)
                    .collect();
                if !b.is_empty() {
                    v["ParentBackdropItemId"] = json!(sid);
                    v["ParentBackdropImageTags"] = b.into();
                }
            }
            for (kind, id_key, tag_key) in [
                ("Logo", "ParentLogoItemId", "ParentLogoImageTag"),
                ("Thumb", "ParentThumbItemId", "ParentThumbImageTag"),
                ("Art", "ParentArtItemId", "ParentArtImageTag"),
            ] {
                if let Some(t) = first_tag(simg, kind) {
                    v[id_key] = json!(sid);
                    v[tag_key] = t.into();
                }
            }
            if let Some(st) = s
                .metadata
                .get("Status")
                .and_then(Value::as_str)
                .filter(|_| item.kind == ItemKind::Season)
            {
                v["Status"] = st.into();
            }
        }
        if let Some(sid) = item.season_id
            && let Some(s) = lookup(sid)
        {
            v["SeasonId"] = json!(sid);
            v["SeasonName"] = s.name.clone().into();
            if !has_primary && let Some(t) = first_tag(images.get(&sid), "Primary") {
                // Not upstream, but harmless: lets cards fall back to the
                // season poster.
                v["ParentPrimaryImageItemId"] = json!(sid);
                v["ParentPrimaryImageTag"] = t.into();
            }
        }

        if is_music(item.kind) {
            music_fields(&mut v, item, links.get(&item.id), opts);
            if stored_lyrics.contains(&item.id) {
                v["HasLyrics"] = true.into();
            }
            if let Some(aid) = item.album_id
                && let Some(album) = lookup(aid)
            {
                v["Album"] = album.name.clone().into();
                v["AlbumId"] = json!(aid);
                if let Some(t) = first_tag(images.get(&aid), "Primary") {
                    v["AlbumPrimaryImageTag"] = t.into();
                }
            }
            if item.kind == ItemKind::MusicAlbum && opts.has("ChildCount") {
                let (_, n) = state
                    .db
                    .query_items(&ItemQuery {
                        album_ids: vec![item.id],
                        include_kinds: vec![ItemKind::Audio],
                        recursive: true,
                        limit: Some(0),
                        ..ItemQuery::default()
                    })
                    .await?;
                v["ChildCount"] = n.into();
            }
        }

        if item.kind == ItemKind::Playlist
            && let Some(info) = state.db.playlist_info(item.id).await?
        {
            let n = state.db.playlist_entries(item.id).await?.len();
            v["ChildCount"] = n.into();
            v["MediaType"] = info.media_type.as_deref().unwrap_or("Unknown").into();
            v["CanDelete"] = user
                .is_some_and(|u| info.owner_user_id == Some(u) || opts.is_admin)
                .into();
        }

        let c = counts.get(&item.id);
        if let Some(c) = c {
            v["ChildCount"] = c.total.into();
            v["RecursiveItemCount"] = c.total.into();
        } else if matches!(
            item.kind,
            ItemKind::CollectionFolder | ItemKind::Folder | ItemKind::BoxSet
        ) && (opts.has("ChildCount") || opts.all)
        {
            v["ChildCount"] = if item.kind == ItemKind::BoxSet {
                state.db.collection_size(item.id).await?
            } else {
                state.db.child_count(item.id).await?
            }
            .into();
        }
        if user.is_some() && opts.user_data {
            v["UserData"] = user_data_dto(item, user_data.get(&item.id), c);
        }

        if item.kind == ItemKind::Audio && (opts.has("MediaSources") || opts.has("MediaStreams")) {
            let src = audio_source(item);
            v["MediaStreams"] = src["MediaStreams"].clone();
            if opts.has("MediaSources") {
                v["MediaSources"] = json!([src]);
            }
        }
        if item.kind.media_type() == Some("Video")
            && (opts.has("MediaSources") || opts.has("MediaStreams"))
        {
            let mut sources = media_sources(state, item).await?;
            let data = user_data.get(&item.id).or_else(|| track_data.get(&item.id));
            for src in &mut sources {
                crate::stream_select::apply(src, &track_prefs, data);
            }
            if let Some(first) = sources.first() {
                v["MediaStreams"] = first["MediaStreams"].clone();
                v["HasSubtitles"] = first["MediaStreams"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|s| s["Type"] == "Subtitle"))
                    .into();
            }
            if opts.has("Trickplay") {
                // Other versions' sets too, keyed by their source id.
                let others: Vec<JfId> = sources
                    .iter()
                    .filter_map(|src| src["Id"].as_str()?.parse::<JfId>().ok())
                    .filter(|id| *id != item.id && !trickplay.contains_key(id))
                    .collect();
                if !others.is_empty() {
                    trickplay.extend(state.db.trickplay_infos(&others).await?);
                }
                let ids = sources
                    .iter()
                    .filter_map(|src| src["Id"].as_str()?.parse::<JfId>().ok());
                v["Trickplay"] = trickplay_dto(&trickplay, ids);
            }
            if opts.has("MediaSources") {
                v["MediaSources"] = sources.into();
            }
        } else if item.kind.media_type() == Some("Video") && opts.has("Trickplay") {
            v["Trickplay"] = trickplay_dto(&trickplay, std::iter::once(item.id));
        }
        if opts.has("MediaSourceCount")
            && item.kind.media_type() == Some("Video")
            && let Some(&n) = versions.get(&item.primary_version_id.unwrap_or(item.id))
        {
            // Only told when there's more than one, as upstream.
            v["MediaSourceCount"] = (n + 1).into();
        }
        if opts.has("ItemCounts")
            && matches!(item.kind, ItemKind::MusicArtist | ItemKind::MusicGenre)
        {
            let link = if item.kind == ItemKind::MusicArtist {
                ItemQuery {
                    artist_ids: vec![item.id],
                    ..ItemQuery::default()
                }
            } else {
                ItemQuery {
                    genre_item_ids: vec![item.id],
                    ..ItemQuery::default()
                }
            };
            for (kind, key) in [
                (ItemKind::MusicAlbum, "AlbumCount"),
                (ItemKind::Audio, "SongCount"),
            ] {
                let (_, n) = state
                    .db
                    .query_items(&ItemQuery {
                        recursive: true,
                        include_kinds: vec![kind],
                        user_id: user,
                        limit: Some(0),
                        ..link.clone()
                    })
                    .await?;
                v[key] = n.into();
            }
        }
        if opts.all {
            let extras = state.db.extras(item.id).await?;
            let count = |f: &dyn Fn(Option<&str>) -> bool| {
                extras.iter().filter(|e| f(e.extra_type.as_deref())).count()
            };
            v["LocalTrailerCount"] = count(&|t| t == Some("Trailer")).into();
            v["SpecialFeatureCount"] =
                count(&|t| !matches!(t, Some("Trailer" | "ThemeSong" | "ThemeVideo"))).into();
        }
        out.push(v);
    }
    crate::policy::apply_to_dtos(state, user, items, &mut out).await?;
    Ok(out)
}

/// `{ "<source id>": { "<width>": TrickplayInfoDto } }`, for sources
/// that have tiles.
fn trickplay_dto(
    sets: &HashMap<JfId, Vec<jf_db::TrickplayInfo>>,
    sources: impl Iterator<Item = JfId>,
) -> Value {
    let mut out = Map::new();
    for id in sources {
        let Some(list) = sets.get(&id).filter(|l| !l.is_empty()) else {
            continue;
        };
        let by_width: Map<String, Value> = list
            .iter()
            .map(|t| {
                (
                    t.width.to_string(),
                    json!({
                        "Width": t.width,
                        "Height": t.height,
                        "TileWidth": t.tile_width,
                        "TileHeight": t.tile_height,
                        "ThumbnailCount": t.thumbnail_count,
                        "Interval": t.interval_ms,
                        "Bandwidth": t.bandwidth,
                    }),
                )
            })
            .collect();
        out.insert(id.to_n(), Value::Object(by_width));
    }
    Value::Object(out)
}

fn is_music(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Audio | ItemKind::MusicAlbum)
}

/// A track's only media source.
pub fn audio_source(item: &Item) -> Value {
    let mut src = media_source(item, None, &[]);
    if let Some(o) = src.as_object_mut() {
        o.remove("VideoType");
    }
    src
}

/// Artists, album artists and genres of tracks and albums, with the ids of
/// the artist and genre items they link to.
fn music_fields(v: &mut Value, item: &Item, links: Option<&Vec<jf_db::Link>>, opts: &DtoOptions) {
    let of = |t: jf_db::LinkType| -> Vec<Value> {
        links
            .into_iter()
            .flatten()
            .filter(|l| l.link_type == t)
            .map(|l| json!({"Name": l.name, "Id": l.target_id}))
            .collect()
    };
    let artists = of(jf_db::LinkType::Artist);
    let album_artists = of(jf_db::LinkType::AlbumArtist);
    v["Artists"] = artists
        .iter()
        .map(|a| a["Name"].clone())
        .collect::<Vec<_>>()
        .into();
    v["ArtistItems"] = artists.into();
    if let Some(first) = album_artists.first() {
        v["AlbumArtist"] = first["Name"].clone();
    }
    v["AlbumArtists"] = album_artists.into();
    if opts.has("Genres") {
        let genres = of(jf_db::LinkType::Genre);
        if !genres.is_empty() {
            v["GenreItems"] = genres.into();
        }
    }
    let meta = &item.metadata;
    if item.kind == ItemKind::Audio {
        if let Some(album) = meta.get("Album").filter(|a| a.is_string()) {
            v["Album"] = album.clone();
        }
        let embedded = meta
            .get("HasEmbeddedLyrics")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        v["HasLyrics"] = (item.lyric_path.is_some() || embedded).into();
    }
    // Measured loudness wins over tagged gain, against Jellyfin's -18 LUFS
    // reference (as ReplayGain 2.0).
    if let Some(lufs) = meta.get("LUFS").and_then(Value::as_f64) {
        v["NormalizationGain"] = json!(-18.0 - lufs);
    } else if let Some(g) = meta.get("NormalizationGain").filter(|g| g.is_number()) {
        v["NormalizationGain"] = g.clone();
    }
}

/// The fields that come from the item row alone.
fn base(item: &Item, server_id: JfId, opts: &DtoOptions) -> Value {
    let meta = &item.metadata;
    let mut v = json!({
        "Name": item.name,
        "ServerId": server_id,
        "Id": item.id,
        "Etag": format!("{:x}", Md5::digest(item.updated_at.to_rfc3339().as_bytes())),
        "DateCreated": jf_date(item.created_at),
        "CanDelete": false,
        "CanDownload": item.kind.media_type().is_some(),
        "SortName": item.forced_sort_name.clone().unwrap_or_else(|| item.sort_name.clone()),
        "IsFolder": item.is_folder,
        "Type": item.kind.as_str(),
        "LocationType": if item.is_virtual { "Virtual" } else { "FileSystem" },
        "MediaType": item.kind.media_type().unwrap_or("Unknown"),
        "PlayAccess": "Full",
    });
    let set = |v: &mut Value, k: &str, x: Value| {
        if !x.is_null() {
            v[k] = x;
        }
    };
    set(&mut v, "ParentId", json!(item.parent_id));
    set(&mut v, "PremiereDate", json!(item.premiere_date.map(date)));
    set(&mut v, "EndDate", json!(item.end_date.map(date)));
    set(&mut v, "OfficialRating", json!(item.official_rating));
    set(&mut v, "CommunityRating", json!(item.community_rating));
    set(&mut v, "CriticRating", json!(item.critic_rating));
    set(&mut v, "RunTimeTicks", json!(item.run_time_ticks));
    set(&mut v, "ProductionYear", json!(item.production_year));
    set(&mut v, "IndexNumber", json!(item.index_number));
    set(&mut v, "IndexNumberEnd", json!(item.index_number_end));
    set(&mut v, "ParentIndexNumber", json!(item.parent_index_number));
    set(&mut v, "Container", json!(item.container));
    set(&mut v, "OriginalTitle", json!(item.original_title));
    if item.kind.media_type() == Some("Video") {
        v["VideoType"] = video_type(item).into();
        if let Some(info) = media_info(item)
            && let Some(vs) = info.streams.iter().find(|s| s.kind == "Video")
        {
            set(&mut v, "Width", json!(vs.width));
            set(&mut v, "Height", json!(vs.height));
            v["IsHD"] = vs.width.is_some_and(|w| w >= 1200).into();
        }
    }
    if item.kind == ItemKind::Series {
        set(
            &mut v,
            "Status",
            meta.get("Status").cloned().unwrap_or_default(),
        );
        v["AirDays"] = json!([]);
    }
    if let Some(e) = &item.extra_type {
        v["ExtraType"] = e.clone().into();
    }
    if opts.has("Overview") {
        set(&mut v, "Overview", json!(item.overview));
    }
    if opts.has("Taglines") {
        v["Taglines"] = json!(item.tagline.iter().collect::<Vec<_>>());
    }
    if opts.has("Genres") {
        let g = strings(meta, "Genres");
        v["GenreItems"] = name_pairs(ItemKind::Genre, &g).into();
        v["Genres"] = g.into();
    }
    if opts.has("Studios") {
        v["Studios"] = name_pairs(ItemKind::Studio, &strings(meta, "Studios")).into();
    }
    if opts.has("Tags") {
        v["Tags"] = strings(meta, "Tags").into();
    }
    if opts.has("ProductionLocations") {
        v["ProductionLocations"] = strings(meta, "ProductionLocations").into();
    }
    let all_locked = item.locked_fields.iter().any(|f| f == "All");
    v["LockData"] = all_locked.into();
    v["LockedFields"] = if all_locked {
        json!([])
    } else {
        json!(item.locked_fields)
    };
    if opts.has("ProviderIds") {
        v["ProviderIds"] = meta.get("ProviderIds").cloned().unwrap_or(json!({}));
    }
    if opts.has("ExternalUrls") {
        v["ExternalUrls"] = external_urls(item).into();
    }
    if opts.has("People") {
        let people: Vec<Value> = meta
            .get("People")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let name = p.get("Name")?.as_str()?;
                let mut o = json!({
                    "Name": name,
                    "Id": name_id(ItemKind::Person, name),
                    "Type": p.get("Type").cloned().unwrap_or("Actor".into()),
                });
                if let Some(r) = p.get("Role").and_then(Value::as_str) {
                    o["Role"] = r.into();
                }
                // A photo the metadata service named; `/Items/{id}/Images`
                // fetches it on first use.
                if let Some(url) = p.get("ImageUrl").and_then(Value::as_str) {
                    o["PrimaryImageTag"] = format!("{:x}", Md5::digest(url.as_bytes())).into();
                }
                Some(o)
            })
            .collect();
        v["People"] = people.into();
    }
    if opts.has("Chapters")
        && let Some(info) = media_info(item)
    {
        v["Chapters"] = serde_json::to_value(&info.chapters).unwrap_or_default();
    }
    if opts.is_admin && opts.has("Path") {
        set(&mut v, "Path", json!(item.path));
    }
    if opts.has("DateLastMediaAdded") && item.is_folder {
        v["DateLastMediaAdded"] = jf_date(item.updated_at).into();
    }
    if item.kind == ItemKind::Series
        && let Some(t) = meta.get("AirTime").filter(|t| t.is_string())
    {
        v["AirTime"] = t.clone();
    }
    if opts.has("CustomRating") {
        set(
            &mut v,
            "CustomRating",
            meta.get("CustomRating").cloned().unwrap_or_default(),
        );
    }
    if opts.has("RemoteTrailers") {
        v["RemoteTrailers"] = meta.get("RemoteTrailers").cloned().unwrap_or(json!([]));
    }
    if opts.has("EnableMediaSourceDisplay") {
        v["EnableMediaSourceDisplay"] = true.into();
    }
    if opts.has("DisplayPreferencesId") {
        v["DisplayPreferencesId"] = item.id.to_n().into();
    }
    if opts.has("CumulativeRunTimeTicks") && item.is_folder {
        set(&mut v, "CumulativeRunTimeTicks", json!(item.run_time_ticks));
    }
    if opts.has("Settings") {
        set(&mut v, "ForcedSortName", json!(item.forced_sort_name));
    }
    if opts.has("SpecialEpisodeNumbers") && item.kind == ItemKind::Episode {
        for k in [
            "AirsAfterSeasonNumber",
            "AirsBeforeEpisodeNumber",
            "AirsBeforeSeasonNumber",
        ] {
            set(&mut v, k, meta.get(k).cloned().unwrap_or_default());
        }
    }
    v
}

fn date(d: chrono::NaiveDate) -> String {
    format!("{d}T00:00:00.0000000Z")
}

fn external_urls(item: &Item) -> Vec<Value> {
    let ids = item.metadata.get("ProviderIds");
    let get = |k: &str| ids.and_then(|i| i.get(k)).and_then(Value::as_str);
    let mut out = Vec::new();
    if let Some(id) = get("Imdb") {
        out.push(json!({"Name": "IMDb", "Url": format!("https://www.imdb.com/title/{id}")}));
    }
    if let Some(id) = get("Tmdb") {
        let kind = if item.kind == ItemKind::Movie {
            "movie"
        } else {
            "tv"
        };
        out.push(
            json!({"Name": "TheMovieDb", "Url": format!("https://www.themoviedb.org/{kind}/{id}")}),
        );
    }
    if let Some(id) = get("Tvdb") {
        out.push(
            json!({"Name": "TheTVDB", "Url": format!("https://thetvdb.com/?tab=series&id={id}")}),
        );
    }
    out
}

#[cfg(test)]
mod bitrate_tests {
    use super::*;

    #[test]
    fn a_missing_bitrate_is_estimated() {
        let stream = |kind: &str, b: Option<i64>| MediaStream {
            kind: kind.into(),
            bit_rate: b,
            ..MediaStream::default()
        };
        let info = MediaInfo {
            run_time_ticks: Some(100 * 10_000_000),
            streams: vec![
                stream("Video", Some(20_000_000)),
                stream("Audio", Some(1_000_000)),
            ],
            ..MediaInfo::default()
        };
        // No size: the streams' sum.
        assert_eq!(estimated_bitrate(&info, None), Some(21_000_000));
        // 300 MB over 100 s: 24 Mbps.
        assert_eq!(
            estimated_bitrate(&info, Some(300_000_000)),
            Some(24_000_000)
        );
        // Nothing to go on.
        assert_eq!(estimated_bitrate(&MediaInfo::default(), None), None);
    }
}
