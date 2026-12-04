//! The remote pass: internet metadata for items that have none yet.
//!
//! Runs after the local pass, so NFO files and local images are already
//! in place and win. It only looks at items that were never looked up
//! (or whose last lookup failed and is due again); items carried over from
//! Jellyfin are marked `imported` and skipped. Each item's outcome is
//! saved as soon as it is known, so an interrupted pass resumes where it
//! stopped.
//!
//! - Movies: TMDB, by TMDB id, else IMDb id, else title and year.
//! - Series: the same; then one TMDB request per season fills the season
//!   and all its episodes.
//! - Albums: MusicBrainz release (from tags, else a search) and the Cover
//!   Art Archive for a cover when there's no folder or embedded art.
//! - Artists: MusicBrainz, then Discogs for a photo and biography.

use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Db, ImageRecord, MetadataUpdate, RemoteMode, RemoteStatus, RemoteTarget};
use jf_providers::tmdb::{ExternalSource, Locale, SeasonMetadata};
use jf_providers::{ProviderError, Providers, RemoteImage, RemoteMetadata};

/// Ticks (100 ns) per minute.
const TICKS_PER_MINUTE: i64 = 600_000_000;
/// A title the service doesn't know may appear there later.
const RETRY_NOT_FOUND: Duration = Duration::days(3);
/// A failing service is probably back soon.
const RETRY_ERROR: Duration = Duration::hours(6);
/// MusicBrainz's "Various Artists": nothing useful to look up.
const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// What a remote pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteCounts {
    /// Items that got internet metadata.
    pub updated: usize,
    /// Items no service knew.
    pub not_found: usize,
    /// Lookups that failed (network, service errors).
    pub failed: usize,
    /// The items that got internet metadata.
    pub updated_ids: Vec<JfId>,
}

/// The result of looking up one item.
enum Outcome {
    Updated,
    NotFound,
    /// Nothing worth looking up (tagged and has art, Various Artists).
    Skipped,
    /// No provider for this kind is configured. Not recorded, so the item
    /// is looked up once one is.
    Unavailable,
    /// Metadata stored, but some artwork failed to download; retried
    /// like an error.
    Partial,
}

/// What a lookup does with artwork (Jellyfin's `ImageRefreshMode` and
/// `ReplaceAllImages`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImagePolicy {
    /// Leave images alone.
    Skip,
    /// Download types the item has none of.
    #[default]
    FillMissing,
    /// Drop every image that isn't next to the media or embedded in it
    /// (downloads, Jellyfin's, uploads) and download a fresh set.
    ReplaceAll,
}

pub(crate) struct Remote<'a> {
    pub db: &'a Db,
    pub providers: &'a Providers,
    pub locale: Locale,
    pub mode: RemoteMode,
    /// False for an artwork-only refresh: metadata is looked up but not
    /// written.
    pub metadata: bool,
    pub images: ImagePolicy,
    /// Stop starting new lookups after this, so a huge first pass (20,000
    /// albums at MusicBrainz's one a second) doesn't hold up refreshes of
    /// other libraries. What's left is picked up by the next refresh.
    pub deadline: Option<tokio::time::Instant>,
}

/// The item kinds a library of this type gets internet metadata for.
pub(crate) fn kinds_for(collection_type: &str) -> &'static [ItemKind] {
    match collection_type {
        "movies" => &[ItemKind::Movie],
        "tvshows" => &[ItemKind::Series, ItemKind::Season, ItemKind::Episode],
        "music" => &[ItemKind::MusicAlbum, ItemKind::MusicArtist],
        _ => &[
            ItemKind::Movie,
            ItemKind::Series,
            ItemKind::Season,
            ItemKind::Episode,
        ],
    }
}

impl Remote<'_> {
    /// Look up every target, series before their seasons and episodes.
    pub async fn run(
        &self,
        targets: Vec<RemoteTarget>,
        counts: &mut RemoteCounts,
    ) -> Result<(), PassError> {
        let (series, rest): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|t| t.kind == ItemKind::Series);
        let (children, rest): (Vec<_>, Vec<_>) = rest
            .into_iter()
            .partition(|t| matches!(t.kind, ItemKind::Season | ItemKind::Episode));
        for t in rest.iter().chain(&series) {
            if self.out_of_time() {
                return Ok(());
            }
            let r = self.lookup(t).await;
            self.record(t.id, r, counts).await?;
        }
        self.children(children, counts).await
    }

    /// Look up one item, whatever its lookup state. For explicit refreshes.
    pub async fn one(&self, t: &RemoteTarget) -> Result<RemoteCounts, PassError> {
        let mut counts = RemoteCounts::default();
        if matches!(t.kind, ItemKind::Season | ItemKind::Episode) {
            self.children(vec![t.clone()], &mut counts).await?;
        } else {
            let r = self.lookup(t).await;
            self.record(t.id, r, &mut counts).await?;
        }
        Ok(counts)
    }

    fn out_of_time(&self) -> bool {
        self.deadline
            .is_some_and(|d| tokio::time::Instant::now() >= d)
    }

    async fn record(
        &self,
        id: JfId,
        r: Result<Outcome, ProviderError>,
        counts: &mut RemoteCounts,
    ) -> Result<(), PassError> {
        match r {
            Ok(Outcome::Updated) => {
                counts.updated += 1;
                counts.updated_ids.push(id);
                self.db.set_remote_state(id, RemoteStatus::Ok, None).await?;
            }
            Ok(Outcome::Skipped) => {
                self.db.set_remote_state(id, RemoteStatus::Ok, None).await?;
            }
            Ok(Outcome::Unavailable) => {}
            Ok(Outcome::Partial) => {
                counts.updated += 1;
                counts.updated_ids.push(id);
                self.db
                    .set_remote_state(id, RemoteStatus::Error, Some(Utc::now() + RETRY_ERROR))
                    .await?;
            }
            Ok(Outcome::NotFound) => {
                counts.not_found += 1;
                self.db
                    .set_remote_state(
                        id,
                        RemoteStatus::NotFound,
                        Some(Utc::now() + RETRY_NOT_FOUND),
                    )
                    .await?;
            }
            Err(e) if e.is_unauthorized() => {
                return Err(PassError::Unauthorized);
            }
            Err(e) => {
                counts.failed += 1;
                tracing::warn!(item = %id, error = %e, "metadata lookup failed");
                self.db
                    .set_remote_state(id, RemoteStatus::Error, Some(Utc::now() + RETRY_ERROR))
                    .await?;
            }
        }
        Ok(())
    }

    async fn lookup(&self, t: &RemoteTarget) -> Result<Outcome, ProviderError> {
        match t.kind {
            ItemKind::Movie | ItemKind::Trailer => self.movie(t).await,
            ItemKind::BoxSet => self.boxset(t).await,
            ItemKind::Series => self.series(t).await,
            ItemKind::MusicAlbum => self.album(t).await,
            ItemKind::MusicArtist => self.artist(t).await,
            _ => Ok(Outcome::Unavailable),
        }
    }

    async fn movie(&self, t: &RemoteTarget) -> Result<Outcome, ProviderError> {
        let Some(tmdb) = &self.providers.tmdb else {
            return Ok(Outcome::Unavailable);
        };
        let mut id = t
            .provider_ids
            .get("Tmdb")
            .and_then(|v| v.trim().parse().ok());
        if id.is_none()
            && let Some(imdb) = t.provider_ids.get("Imdb")
        {
            id = tmdb.find(imdb, ExternalSource::Imdb).await?.movie;
        }
        if id.is_none() {
            id = tmdb
                .match_movie(&t.name, t.production_year, &self.locale)
                .await?;
        }
        let Some(id) = id else {
            return Ok(Outcome::NotFound);
        };
        match tmdb.movie(id, &self.locale).await? {
            Some(m) => self.apply(t, m).await,
            None => Ok(Outcome::NotFound),
        }
    }

    /// A collection, by its TMDB id or else the best-named search hit.
    async fn boxset(&self, t: &RemoteTarget) -> Result<Outcome, ProviderError> {
        let Some(tmdb) = &self.providers.tmdb else {
            return Ok(Outcome::Unavailable);
        };
        let mut id = t
            .provider_ids
            .get("Tmdb")
            .and_then(|v| v.trim().parse::<u64>().ok());
        if id.is_none() {
            let want = jf_providers::normalise_title(&t.name);
            let hits = tmdb.search_collection(&t.name, &self.locale).await?;
            id = hits
                .iter()
                .find(|h| jf_providers::normalise_title(&h.title) == want)
                .or(hits.first())
                .map(|h| h.id);
        }
        let Some(id) = id else {
            return Ok(Outcome::NotFound);
        };
        match tmdb.collection(id, &self.locale).await? {
            Some(m) => self.apply(t, m).await,
            None => Ok(Outcome::NotFound),
        }
    }

    async fn series(&self, t: &RemoteTarget) -> Result<Outcome, ProviderError> {
        let Some(tmdb) = &self.providers.tmdb else {
            return Ok(Outcome::Unavailable);
        };
        let Some(id) = self
            .series_tmdb_id(&t.provider_ids, Some((&t.name, t.production_year)))
            .await?
        else {
            return Ok(Outcome::NotFound);
        };
        match tmdb.tv(id, &self.locale).await? {
            Some(m) => self.apply(t, m).await,
            None => Ok(Outcome::NotFound),
        }
    }

    /// A series' TMDB id from its ids, else (when given) its name and year.
    pub(crate) async fn series_tmdb_id(
        &self,
        ids: &BTreeMap<String, String>,
        search: Option<(&str, Option<i32>)>,
    ) -> Result<Option<u64>, ProviderError> {
        let Some(tmdb) = &self.providers.tmdb else {
            return Ok(None);
        };
        if let Some(id) = ids.get("Tmdb").and_then(|v| v.trim().parse().ok()) {
            return Ok(Some(id));
        }
        if let Some(tvdb) = ids.get("Tvdb")
            && let Some(id) = tmdb.find(tvdb, ExternalSource::Tvdb).await?.tv
        {
            return Ok(Some(id));
        }
        if let Some(imdb) = ids.get("Imdb")
            && let Some(id) = tmdb.find(imdb, ExternalSource::Imdb).await?.tv
        {
            return Ok(Some(id));
        }
        match search {
            Some((name, year)) => tmdb.match_tv(name, year, &self.locale).await,
            None => Ok(None),
        }
    }

    /// Seasons and episodes, grouped by series so each season is fetched
    /// once for all its episodes.
    async fn children(
        &self,
        children: Vec<RemoteTarget>,
        counts: &mut RemoteCounts,
    ) -> Result<(), PassError> {
        let Some(tmdb) = &self.providers.tmdb else {
            for t in &children {
                self.record(t.id, Ok(Outcome::Unavailable), counts).await?;
            }
            return Ok(());
        };
        let mut by_series: BTreeMap<JfId, Vec<RemoteTarget>> = BTreeMap::new();
        let mut orphans = Vec::new();
        for t in children {
            match t.series_id {
                Some(s) => by_series.entry(s).or_default().push(t),
                None => orphans.push(t),
            }
        }
        for t in orphans {
            self.record(t.id, Ok(Outcome::NotFound), counts).await?;
        }
        let series_ids: Vec<JfId> = by_series.keys().copied().collect();
        let mut series_ext = self.db.external_ids_for(&series_ids).await?;
        for (series, items) in by_series {
            if self.out_of_time() {
                return Ok(());
            }
            let ids = series_ext.remove(&series).unwrap_or_default();
            // Only the series' own lookup searches by name; children of a
            // series that wasn't found wait for it.
            let tv_id = match self.series_tmdb_id(&ids, None).await {
                Ok(id) => id,
                Err(e) => {
                    for t in &items {
                        self.record(t.id, Err(clone_err(&e)), counts).await?;
                    }
                    continue;
                }
            };
            let Some(tv_id) = tv_id else {
                for t in &items {
                    self.record(t.id, Ok(Outcome::NotFound), counts).await?;
                }
                continue;
            };
            let mut seasons: HashMap<i32, Result<Option<SeasonMetadata>, ProviderError>> =
                HashMap::new();
            for t in items {
                let number = match t.kind {
                    ItemKind::Season => t.index_number,
                    _ => t.parent_index_number,
                };
                let Some(number) = number else {
                    self.record(t.id, Ok(Outcome::NotFound), counts).await?;
                    continue;
                };
                if let std::collections::hash_map::Entry::Vacant(e) = seasons.entry(number) {
                    let s = tmdb.season(tv_id, number, &self.locale).await;
                    e.insert(s);
                }
                let r = match &seasons[&number] {
                    Err(e) => Err(clone_err(e)),
                    Ok(None) => Ok(Outcome::NotFound),
                    Ok(Some(season)) => self.season_child(&t, season).await,
                };
                self.record(t.id, r, counts).await?;
            }
        }
        Ok(())
    }

    async fn season_child(
        &self,
        t: &RemoteTarget,
        season: &SeasonMetadata,
    ) -> Result<Outcome, ProviderError> {
        if t.kind == ItemKind::Season {
            return self.apply(t, season.metadata.clone()).await;
        }
        let Some(n) = t.index_number else {
            return Ok(Outcome::NotFound);
        };
        match season.episodes.iter().find(|e| e.episode_number == n) {
            Some(e) => self.apply(t, e.metadata.clone()).await,
            None => Ok(Outcome::NotFound),
        }
    }

    async fn album(&self, t: &RemoteTarget) -> Result<Outcome, ProviderError> {
        let Some(mb) = &self.providers.musicbrainz else {
            return Ok(Outcome::Unavailable);
        };
        let has_cover = t.own_image_types.iter().any(|i| i == "Primary");
        let release_id = t.provider_ids.get("MusicBrainzAlbum").cloned();
        // Tagged with an id and has its own cover: tags already say what
        // MusicBrainz would, so spare the one-a-second budget.
        // (Only for routine lookups: an Identify or a "replace all" asks
        // for the lookup to run.)
        if release_id.is_some()
            && has_cover
            && self.mode == RemoteMode::FillMissing
            && self.images == ImagePolicy::FillMissing
            && self.metadata
        {
            return Ok(Outcome::Skipped);
        }
        let release_id = match release_id {
            Some(id) => Some(id),
            None => {
                let artist = first_string(&t.metadata, "AlbumArtists")
                    .or_else(|| first_string(&t.metadata, "Artists"));
                mb.search_release(&t.name, artist.as_deref()).await?
            }
        };
        let Some(release_id) = release_id else {
            return Ok(Outcome::NotFound);
        };
        let Some(mut album) = mb.release(&release_id).await? else {
            return Ok(Outcome::NotFound);
        };
        if !has_cover && let Some(caa) = &self.providers.coverart {
            album.metadata.images = caa
                .album_art(Some(&album.release_id), album.release_group_id.as_deref())
                .await?;
        }
        // Keep the album's name from its tags; MusicBrainz spelling may
        // differ from what the user chose.
        album.metadata.name = None;
        self.apply(t, album.metadata).await
    }

    async fn artist(&self, t: &RemoteTarget) -> Result<Outcome, ProviderError> {
        let mbid = t
            .provider_ids
            .get("MusicBrainzArtist")
            .or_else(|| t.provider_ids.get("MusicBrainzAlbumArtist"))
            .cloned();
        if mbid.as_deref() == Some(VARIOUS_ARTISTS)
            || t.name.eq_ignore_ascii_case("Various Artists")
        {
            return Ok(Outcome::Skipped);
        }
        let mut meta = RemoteMetadata::default();
        let mut discogs_id = t
            .provider_ids
            .get("DiscogsArtist")
            .and_then(|d| d.parse().ok());
        let mut found = false;
        if let Some(mb) = &self.providers.musicbrainz {
            let mbid = match mbid {
                Some(id) => Some(id),
                None => mb.search_artist(&t.name).await?,
            };
            if let Some(mbid) = mbid
                && let Some(a) = mb.artist(&mbid).await?
            {
                found = true;
                discogs_id = discogs_id.or(a.discogs_id);
                meta = a.metadata;
            }
        }
        if let Some(discogs) = &self.providers.discogs {
            if discogs_id.is_none() {
                discogs_id = discogs.search_artist(&t.name).await?;
            }
            if let Some(id) = discogs_id
                && let Some(d) = discogs.artist(id).await?
            {
                found = true;
                meta.overview = meta.overview.or(d.overview);
                meta.provider_ids.extend(d.provider_ids);
                meta.images.extend(d.images);
            }
        }
        if !found {
            if self.providers.musicbrainz.is_none() && self.providers.discogs.is_none() {
                return Ok(Outcome::Unavailable);
            }
            return Ok(Outcome::NotFound);
        }
        meta.name = None;
        // A begin date is a birth or founding date, not a premiere.
        meta.premiere_date = None;
        meta.end_date = None;
        meta.production_year = None;
        self.apply(t, meta).await
    }

    /// Store metadata and download the images the item lacks.
    async fn apply(
        &self,
        t: &RemoteTarget,
        mut m: RemoteMetadata,
    ) -> Result<Outcome, ProviderError> {
        let all_images = std::mem::take(&mut m.images);
        if self.metadata {
            let update = to_update(m);
            self.db
                .apply_remote_metadata(t.id, &update, self.mode)
                .await
                .map_err(db_err)?;
        }
        let replace_images = self.images == ImagePolicy::ReplaceAll;
        let mut own = t.own_image_types.clone();
        if replace_images {
            self.db
                .drop_images(t.id, &["remote", "imported", "user"])
                .await
                .map_err(db_err)?;
            own = self
                .db
                .item_images(t.id)
                .await
                .map_err(db_err)?
                .into_iter()
                .map(|i| i.image_type)
                .collect();
        }
        let images = if self.images == ImagePolicy::Skip {
            Vec::new()
        } else {
            self.pick_images(&own, &all_images)
        };
        let mut records = Vec::new();
        let mut retry_images = false;
        for img in images {
            match self.providers.images.fetch(&img.url).await {
                Ok(Some(stored)) => records.push(ImageRecord {
                    image_type: img.image_type.to_owned(),
                    path: stored.path.to_string_lossy().into_owned(),
                    width: stored.width.or(img.width),
                    height: stored.height.or(img.height),
                    blurhash: None,
                    modified_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                }),
                Ok(None) => {}
                Err(e) => {
                    // A file that isn't an image won't become one; a network
                    // failure is worth another try (stored images are kept,
                    // so a retry fetches only what's missing).
                    retry_images |= !matches!(e, ProviderError::BadImage { .. });
                    tracing::warn!(item = %t.id, url = %img.url, error = %e, "image download failed");
                }
            }
        }
        if !records.is_empty()
            || (self.mode == RemoteMode::ReplaceAll && self.images != ImagePolicy::Skip)
        {
            self.db
                .replace_images(t.id, "remote", &records)
                .await
                .map_err(db_err)?;
        }
        Ok(if retry_images {
            Outcome::Partial
        } else {
            Outcome::Updated
        })
    }

    /// One image per type (several backdrops), skipping types the item
    /// already has from its own files or from Jellyfin.
    fn pick_images<'i>(&self, own: &[String], all: &'i [RemoteImage]) -> Vec<&'i RemoteImage> {
        let mut out: Vec<&RemoteImage> = Vec::new();
        for img in all {
            if own.iter().any(|k| k == img.image_type) {
                continue;
            }
            let have = out
                .iter()
                .filter(|o| o.image_type == img.image_type)
                .count();
            let max = if img.image_type == "Backdrop" {
                self.providers.max_backdrops
            } else {
                1
            };
            if have < max {
                out.push(img);
            }
        }
        out
    }
}

/// Why a pass stopped early.
#[derive(Debug)]
pub(crate) enum PassError {
    Db(jf_db::DbError),
    /// A credential was refused, so every further lookup would fail too.
    Unauthorized,
}

impl From<jf_db::DbError> for PassError {
    fn from(e: jf_db::DbError) -> Self {
        Self::Db(e)
    }
}

/// Database errors inside a lookup surface as I/O errors, so they count as
/// a failed lookup (retried later) rather than aborting the pass.
fn db_err(e: jf_db::DbError) -> ProviderError {
    ProviderError::Io(std::io::Error::other(e.to_string()))
}

/// Provider errors aren't `Clone`; one season's failure is reported for
/// each of its episodes.
fn clone_err(e: &ProviderError) -> ProviderError {
    match e {
        ProviderError::Status { status, url } => ProviderError::Status {
            status: *status,
            url: url.clone(),
        },
        other => ProviderError::Io(std::io::Error::other(other.to_string())),
    }
}

fn first_string(meta: &serde_json::Value, key: &str) -> Option<String> {
    match meta.get(key)? {
        serde_json::Value::Array(a) => a.first()?.as_str().map(str::to_owned),
        serde_json::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Internet metadata as a database update.
pub(crate) fn to_update(m: RemoteMetadata) -> MetadataUpdate {
    let mut meta = serde_json::Map::new();
    let mut list = |key: &str, v: Vec<String>| {
        if !v.is_empty() {
            meta.insert(key.to_owned(), v.into());
        }
    };
    list("Genres", m.genres);
    list("Studios", m.studios);
    list("Tags", m.tags);
    list("ProductionLocations", m.countries);
    if !m.people.is_empty() {
        meta.insert(
            "People".to_owned(),
            serde_json::to_value(&m.people).unwrap_or_default(),
        );
    }
    if let Some(s) = m.status {
        meta.insert("Status".to_owned(), s.into());
    }
    if let Some(c) = m.collection {
        meta.insert("CollectionName".to_owned(), c.into());
    }
    MetadataUpdate {
        name: m.name,
        original_title: m.original_title,
        forced_sort_name: None,
        overview: m.overview,
        tagline: m.tagline,
        official_rating: m.official_rating,
        community_rating: m.community_rating,
        critic_rating: None,
        production_year: m.production_year,
        premiere_date: m.premiere_date,
        end_date: m.end_date,
        index_number: None,
        parent_index_number: None,
        index_number_end: None,
        run_time_ticks: m.run_time_minutes.map(|r| i64::from(r) * TICKS_PER_MINUTE),
        metadata: meta,
        provider_ids: m.provider_ids.into_iter().collect(),
        lock: false,
    }
}

/// The locale to ask services for, from the server's metadata settings.
pub(crate) fn locale(language: &str, country: &str) -> Locale {
    let language = language.trim();
    let country = country.trim();
    let country = if country.is_empty() { "US" } else { country };
    let language = if language.is_empty() {
        "en-US".to_owned()
    } else if language.contains('-') {
        language.to_owned()
    } else {
        format!("{language}-{}", country.to_uppercase())
    };
    Locale {
        language,
        country: country.to_uppercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_locale() {
        assert_eq!(locale("en", "us").language, "en-US");
        assert_eq!(locale("pt-BR", "BR").language, "pt-BR");
        assert_eq!(locale("", "").language, "en-US");
    }

    #[test]
    fn maps_runtime_and_lists() {
        let u = to_update(RemoteMetadata {
            run_time_minutes: Some(2),
            genres: vec!["Drama".into()],
            ..RemoteMetadata::default()
        });
        assert_eq!(u.run_time_ticks, Some(2 * TICKS_PER_MINUTE));
        assert_eq!(u.metadata["Genres"], serde_json::json!(["Drama"]));
        assert!(!u.metadata.contains_key("Studios"));
    }
}
