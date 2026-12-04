//! The music passes of a library refresh, after the folder scan:
//!
//! 1. **Tags**: read the tags of new or changed tracks only, several files
//!    at a time, storing results in batches so a first scan of a large
//!    library keeps its progress if it is interrupted.
//! 2. **Lyrics files**: note `Song.lrc` next to each track (folder listings
//!    only, no file reads).
//! 3. **Albums**: roll up names, artists, genres, dates and MusicBrainz
//!    ids from tracks, for albums whose tracks changed.
//! 4. **Artists**: point tags at artist folders where they exist, and drop
//!    by-name artists and genres nothing refers to any more.
//! 5. **Cover art**: for albums without an image next to them, take the
//!    picture embedded in the first track.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jf_core::id::JfId;
use jf_db::{
    AlbumUpdate, Db, ImageRecord, LibraryRecord, Link, LinkType, TrackTagResult, TrackUpdate,
};
use jf_music::album::{TrackFacts, album_from_tracks};
use jf_music::names::{TagOptions, artist_id, match_key, music_genre_id};
use jf_music::{art, lyrics, tags};
use tokio::sync::mpsc;

use crate::RefreshError;

/// Settings for the music passes.
#[derive(Debug, Clone)]
pub struct MusicOptions {
    /// Where cover art taken out of audio files is kept. Not a cache: the
    /// database points at these files.
    pub art_dir: PathBuf,
    /// How many files to read at once. Spinning disks in a raidz pool
    /// serve several requests in parallel; much more than 8 just queues.
    pub concurrency: usize,
}

impl Default for MusicOptions {
    fn default() -> Self {
        Self {
            art_dir: std::env::temp_dir().join("jellyfin-rs-music-art"),
            concurrency: 8,
        }
    }
}

/// What the music passes did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicReport {
    pub tags_read: usize,
    /// Files lofty couldn't read; ffprobe tries them next.
    pub tags_failed: usize,
    pub lyrics_changed: usize,
    pub albums_rolled_up: usize,
    pub links_moved: u64,
    pub names_removed: u64,
    pub art_found: usize,
}

/// Tracks stored per database transaction.
const BATCH: usize = 500;

/// Run `f` over `items` on `workers` threads, streaming results back in
/// completion order.
fn parallel<T, R>(
    items: Vec<T>,
    workers: usize,
    f: impl Fn(&T) -> R + Send + Sync + 'static,
) -> mpsc::Receiver<R>
where
    T: Send + Sync + 'static,
    R: Send + 'static,
{
    let (tx, rx) = mpsc::channel(BATCH * 2);
    let items = Arc::new(items);
    let next = Arc::new(AtomicUsize::new(0));
    let f = Arc::new(f);
    for _ in 0..workers.max(1) {
        let (items, next, f, tx) = (items.clone(), next.clone(), f.clone(), tx.clone());
        tokio::task::spawn_blocking(move || {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                if tx.blocking_send(f(item)).is_err() {
                    break;
                }
            }
        });
    }
    rx
}

/// Links for names, pointing at artist folders where one has the name.
struct Resolver {
    folders: HashMap<String, JfId>,
}

impl Resolver {
    fn artist(&self, name: &str) -> JfId {
        self.folders
            .get(&match_key(name))
            .copied()
            .unwrap_or_else(|| artist_id(name))
    }

    fn links(&self, artists: &[String], album_artists: &[String], genres: &[String]) -> Vec<Link> {
        let mut out = Vec::new();
        for (t, names) in [
            (LinkType::Artist, artists),
            (LinkType::AlbumArtist, album_artists),
        ] {
            out.extend(names.iter().map(|n| Link {
                link_type: t,
                name: n.clone(),
                target_id: self.artist(n),
            }));
        }
        out.extend(genres.iter().map(|g| Link {
            link_type: LinkType::Genre,
            name: g.clone(),
            target_id: music_genre_id(g),
        }));
        out
    }

    fn track_update(&self, t: tags::AudioTags) -> TrackUpdate {
        let links = self.links(&t.artists, &t.album_artists, &t.genres);
        TrackUpdate {
            title: t.title,
            album: t.album,
            artists: t.artists,
            album_artists: t.album_artists,
            composers: t.composers,
            genres: t.genres,
            track_number: t.track_number,
            disc_number: t.disc_number,
            year: t.year,
            premiere_date: t.premiere_date,
            provider_ids: t
                .provider_ids
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
            normalization_gain: t.normalization_gain,
            has_embedded_lyrics: t.has_embedded_lyrics,
            media: t.media,
            links,
        }
    }
}

fn meta_strings(meta: &serde_json::Value, key: &str) -> Vec<String> {
    meta.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn modified(p: &Path) -> String {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .map(|t| {
            chrono::DateTime::<chrono::Utc>::from(t)
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
        })
        .unwrap_or_default()
}

pub(crate) async fn music_pass(
    db: &Db,
    opts: &MusicOptions,
    record: &LibraryRecord,
) -> Result<(MusicReport, Vec<JfId>), RefreshError> {
    let mut report = MusicReport::default();
    // Existing items whose metadata or images changed.
    let mut updated: Vec<JfId> = Vec::new();
    let tag_opts = TagOptions::from_library_options(&record.options);
    let resolver = Arc::new(Resolver {
        folders: db.folder_artists().await?,
    });
    report.links_moved = db.relink_artists(&resolver.folders, artist_id).await?;

    // 1. Tags.
    let targets = db.tag_targets(record.id).await?;
    let total = targets.len();
    if total > 0 {
        tracing::info!(library = %record.name, tracks = total, "reading tags");
    }
    let r = resolver.clone();
    let mut rx = parallel(targets, opts.concurrency, move |t| {
        let update = match tags::read(Path::new(&t.path), &tag_opts) {
            Ok(tags) => Some(r.track_update(tags)),
            Err(e) => {
                tracing::debug!(path = %t.path, error = %e, "tags unreadable");
                None
            }
        };
        TrackTagResult {
            id: t.id,
            read_at: t.file_modified_at.clone(),
            update,
        }
    });
    let mut batch = Vec::with_capacity(BATCH);
    let mut done = 0;
    while let Some(r) = rx.recv().await {
        if r.update.is_some() {
            report.tags_read += 1;
            updated.push(r.id);
        } else {
            report.tags_failed += 1;
        }
        batch.push(r);
        if batch.len() >= BATCH {
            db.apply_track_tags(&batch).await?;
            done += batch.len();
            batch.clear();
            if done % 10_000 < BATCH {
                tracing::info!(library = %record.name, done, total, "reading tags");
            }
        }
    }
    db.apply_track_tags(&batch).await?;

    // 2. Lyrics files.
    let rows = db.lyric_rows(record.id).await?;
    let changes = tokio::task::spawn_blocking(move || {
        let mut by_dir: HashMap<&str, Vec<&jf_db::LyricRow>> = HashMap::new();
        for r in &rows {
            let dir = r.path.rsplit_once('/').map_or("", |(d, _)| d);
            by_dir.entry(dir).or_default().push(r);
        }
        let mut changes = Vec::new();
        for (dir, tracks) in by_dir {
            let names: Vec<String> = std::fs::read_dir(dir)
                .map(|rd| {
                    rd.filter_map(Result::ok)
                        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            for t in tracks {
                let file = t.path.rsplit('/').next().unwrap_or_default();
                let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
                let found = lyrics::find_sidecar(stem, &names).map(|n| format!("{dir}/{n}"));
                if found != t.lyric_path
                    && let Ok(id) = t.id.parse::<JfId>()
                {
                    changes.push((id, found));
                }
            }
        }
        changes
    })
    .await
    .map_err(|e| RefreshError::Task(e.to_string()))?;
    report.lyrics_changed = changes.len();
    db.set_lyric_paths(&changes).await?;

    // 3. Albums.
    for (album, fingerprint) in db.albums_needing_rollup(record.id).await? {
        let tracks: Vec<TrackFacts> = db
            .album_tracks(album)
            .await?
            .into_iter()
            .map(|t| TrackFacts {
                album: t
                    .metadata
                    .get("Album")
                    .and_then(|a| a.as_str())
                    .map(str::to_owned),
                artists: meta_strings(&t.metadata, "Artists"),
                album_artists: meta_strings(&t.metadata, "AlbumArtists"),
                genres: meta_strings(&t.metadata, "Genres"),
                year: t.production_year,
                premiere_date: t.premiere_date,
                run_time_ticks: t.run_time_ticks,
                provider_ids: t.provider_ids,
            })
            .collect();
        let a = album_from_tracks(&tracks);
        let links = resolver.links(&a.artists, &a.album_artists, &a.genres);
        db.apply_album_rollup(
            album,
            &AlbumUpdate {
                name: a.name,
                artists: a.artists,
                album_artists: a.album_artists,
                genres: a.genres,
                year: a.year,
                premiere_date: a.premiere_date,
                run_time_ticks: a.run_time_ticks,
                provider_ids: a
                    .provider_ids
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
                links,
            },
            &fingerprint,
        )
        .await?;
        report.albums_rolled_up += 1;
        updated.push(album);
    }

    // 4. By-name artists and genres nothing points at.
    report.names_removed = db.remove_unlinked_names().await?;

    // 5. Embedded cover art.
    for (album, path) in db.superseded_embedded_art(record.id).await? {
        db.replace_images(album, "embedded", &[]).await?;
        // Look again should the file next to the album go away.
        db.set_embedded_art_from(album, "").await?;
        let _ = std::fs::remove_file(path);
    }
    // Art whose file is gone (older builds kept it in a temporary folder):
    // take it from the track again.
    for (album, path) in db.embedded_art(record.id).await? {
        if !Path::new(&path).is_file() {
            db.replace_images(album, "embedded", &[]).await?;
            db.set_embedded_art_from(album, "").await?;
        }
    }
    let targets = db.embedded_art_targets(record.id).await?;
    if !targets.is_empty() {
        std::fs::create_dir_all(&opts.art_dir)
            .map_err(|e| RefreshError::Task(format!("creating {}: {e}", opts.art_dir.display())))?;
    }
    let art_dir = opts.art_dir.clone();
    let mut rx = parallel(targets, opts.concurrency, move |t| {
        let saved = art::front_cover(Path::new(&t.track_path)).and_then(|img| {
            let file = art_dir.join(format!("{}.{}", t.album_id, img.extension));
            match std::fs::write(&file, &img.data) {
                Ok(()) => Some(file),
                Err(e) => {
                    tracing::warn!(path = %file.display(), error = %e, "saving cover art");
                    None
                }
            }
        });
        (t.album_id, t.stamp.clone(), saved)
    });
    while let Some((album, stamp, saved)) = rx.recv().await {
        let images: Vec<ImageRecord> = saved
            .iter()
            .filter_map(|p| {
                Some(ImageRecord {
                    image_type: "Primary".to_owned(),
                    path: p.to_str()?.to_owned(),
                    width: None,
                    height: None,
                    blurhash: None,
                    modified_at: modified(p),
                })
            })
            .collect();
        report.art_found += images.len();
        db.replace_images(album, "embedded", &images).await?;
        db.set_embedded_art_from(album, &stamp).await?;
        updated.push(album);
    }
    Ok((report, updated))
}
