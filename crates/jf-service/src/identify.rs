//! Jellyfin's "Identify" and image search: searching metadata services
//! for an item by hand, applying a chosen match, and listing the artwork
//! the services have so one can be picked.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{NewImage, RemoteMode, RemoteTarget};
use jf_providers::tmdb::{ExternalSource, ImagesOf, SearchHit};
use jf_providers::{ProviderError, Providers, RemoteImage};

use crate::remote::{ImagePolicy, Remote};
use crate::{RefreshError, Refresher};

pub const TMDB: &str = "TheMovieDb";
pub const MUSICBRAINZ: &str = "MusicBrainz";
pub const COVER_ART: &str = "Cover Art Archive";
pub const DISCOGS: &str = "Discogs";

/// What `/Items/RemoteSearch/{type}` searches for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Movie,
    Trailer,
    Series,
    BoxSet,
    Person,
    MusicAlbum,
    MusicArtist,
    /// Books and music videos: no service for them yet.
    Unsupported,
}

impl SearchKind {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "movie" => Self::Movie,
            "trailer" => Self::Trailer,
            "series" => Self::Series,
            "boxset" => Self::BoxSet,
            "person" => Self::Person,
            "musicalbum" => Self::MusicAlbum,
            "musicartist" => Self::MusicArtist,
            "book" | "musicvideo" => Self::Unsupported,
            _ => return None,
        })
    }
}

/// The search form (Jellyfin's `ItemLookupInfo`).
#[derive(Debug, Clone, Default)]
pub struct SearchInfo {
    pub name: String,
    pub year: Option<i32>,
    /// `Tmdb`, `Imdb`, `Tvdb`, `MusicBrainzAlbum`, ...; a known id finds
    /// exactly that item.
    pub provider_ids: BTreeMap<String, String>,
    /// For albums.
    pub album_artist: Option<String>,
}

/// A candidate (Jellyfin's `RemoteSearchResult`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResult {
    pub name: String,
    pub provider_ids: BTreeMap<String, String>,
    pub production_year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    pub image_url: Option<String>,
    pub overview: Option<String>,
    pub provider: &'static str,
    pub album_artist: Option<String>,
}

/// A remote image and the service offering it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvidedImage {
    pub provider: &'static str,
    pub image: RemoteImage,
}

impl Refresher {
    fn need_providers(&self) -> Result<&Providers, RefreshError> {
        self.providers()
            .ok_or_else(|| RefreshError::Unsupported("internet metadata is turned off".into()))
    }

    /// Search the services for `info`, best match first.
    ///
    /// # Errors
    /// If the database fails or a service refuses its credentials; other
    /// service failures give no results.
    pub async fn remote_search(
        &self,
        kind: SearchKind,
        info: &SearchInfo,
    ) -> Result<Vec<SearchResult>, RefreshError> {
        let providers = self.need_providers()?;
        let remote = self.remote(providers, RemoteMode::FillMissing).await?;
        match search(&remote, kind, info).await {
            Ok(r) => Ok(r),
            Err(e) if e.is_unauthorized() => Err(RefreshError::Unauthorized),
            Err(e) => {
                tracing::warn!(error = %e, "remote search failed");
                Ok(Vec::new())
            }
        }
    }

    /// Identify: give the item these provider ids and look it up again,
    /// replacing its metadata (and, with `replace_images`, its artwork).
    /// Waits for the lookup, as Jellyfin does.
    ///
    /// # Errors
    /// If the database fails or a service refuses its credentials.
    pub async fn apply_identity(
        &self,
        id: JfId,
        provider_ids: &BTreeMap<String, String>,
        replace_images: bool,
    ) -> Result<bool, RefreshError> {
        let providers = self.need_providers()?;
        self.db.set_provider_ids(id, provider_ids).await?;
        let Some(target) = self.db.remote_target(id).await? else {
            return Ok(false);
        };
        let mut remote = self.remote(providers, RemoteMode::ReplaceAll).await?;
        remote.images = if replace_images {
            ImagePolicy::ReplaceAll
        } else {
            ImagePolicy::FillMissing
        };
        let counts = remote.one(&target).await.map_err(crate::pass_error)?;
        Ok(counts.updated > 0)
    }

    /// The artwork the services offer for an item, best first, optionally
    /// of one type.
    ///
    /// # Errors
    /// If the database fails or a service refuses its credentials.
    pub async fn remote_images(
        &self,
        id: JfId,
        image_type: Option<&str>,
        all_languages: bool,
    ) -> Result<Vec<ProvidedImage>, RefreshError> {
        let providers = self.need_providers()?;
        let Some(target) = self.db.remote_target(id).await? else {
            return Ok(Vec::new());
        };
        let remote = self.remote(providers, RemoteMode::FillMissing).await?;
        let mut out = match images(&remote, &target, all_languages).await {
            Ok(i) => i,
            Err(e) if e.is_unauthorized() => return Err(RefreshError::Unauthorized),
            Err(e) => {
                tracing::warn!(item = %id, error = %e, "remote image search failed");
                Vec::new()
            }
        };
        if let Some(t) = image_type {
            out.retain(|i| i.image.image_type.eq_ignore_ascii_case(t));
        }
        Ok(out)
    }

    /// Download `url` and make it the item's image of that type (added
    /// for backdrops). Returns false when the URL has no image.
    ///
    /// # Errors
    /// If the database fails, or the download fails or isn't an image.
    pub async fn download_image(
        &self,
        id: JfId,
        image_type: &str,
        url: &str,
    ) -> Result<bool, RefreshError> {
        let providers = self.need_providers()?;
        let stored = match providers.images.fetch(url).await {
            Ok(Some(s)) => s,
            Ok(None) => return Ok(false),
            Err(e) => return Err(RefreshError::Task(e.to_string())),
        };
        // Chosen by hand, so it ranks with uploads rather than with what
        // the next lookup replaces.
        self.db
            .add_image(
                id,
                &NewImage {
                    image_type: image_type.to_owned(),
                    path: stored.path.to_string_lossy().into_owned(),
                    width: stored.width,
                    height: stored.height,
                    source: "user".to_owned(),
                },
            )
            .await?;
        Ok(true)
    }
}

/// The services that have artwork for a kind of item.
#[must_use]
pub fn image_providers(kind: ItemKind, providers: Option<&Providers>) -> Vec<&'static str> {
    let Some(p) = providers else {
        return Vec::new();
    };
    let found = match kind {
        ItemKind::Movie
        | ItemKind::Trailer
        | ItemKind::Series
        | ItemKind::Season
        | ItemKind::Episode
        | ItemKind::BoxSet
        | ItemKind::Person => p.tmdb.is_some().then_some(TMDB),
        ItemKind::MusicAlbum => p.coverart.is_some().then_some(COVER_ART),
        ItemKind::MusicArtist => p.discogs.is_some().then_some(DISCOGS),
        _ => None,
    };
    found.into_iter().collect()
}

fn from_hit(h: SearchHit, key: &str) -> SearchResult {
    SearchResult {
        name: h.title,
        provider_ids: BTreeMap::from([(key.to_owned(), h.id.to_string())]),
        production_year: h.year,
        premiere_date: h.date,
        image_url: h.image_url,
        overview: h.overview,
        provider: TMDB,
        album_artist: None,
    }
}

async fn search(
    r: &Remote<'_>,
    kind: SearchKind,
    info: &SearchInfo,
) -> Result<Vec<SearchResult>, ProviderError> {
    let p = r.providers;
    let id = |k: &str| {
        info.provider_ids
            .get(k)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    match kind {
        SearchKind::Movie | SearchKind::Trailer => {
            let Some(tmdb) = &p.tmdb else {
                return Ok(Vec::new());
            };
            let mut known = id("Tmdb").and_then(|v| v.parse::<u64>().ok());
            if known.is_none()
                && let Some(imdb) = id("Imdb")
            {
                known = tmdb.find(&imdb, ExternalSource::Imdb).await?.movie;
            }
            if let Some(tid) = known {
                return Ok(tmdb
                    .movie(tid, &r.locale)
                    .await?
                    .map(|m| vec![from_metadata(m, TMDB)])
                    .unwrap_or_default());
            }
            let hits = tmdb.search_movie(&info.name, info.year, &r.locale).await?;
            Ok(hits.into_iter().map(|h| from_hit(h, "Tmdb")).collect())
        }
        SearchKind::Series => {
            let Some(tmdb) = &p.tmdb else {
                return Ok(Vec::new());
            };
            if let Some(tid) = r.series_tmdb_id(&info.provider_ids, None).await? {
                return Ok(tmdb
                    .tv(tid, &r.locale)
                    .await?
                    .map(|m| vec![from_metadata(m, TMDB)])
                    .unwrap_or_default());
            }
            let hits = tmdb.search_tv(&info.name, info.year, &r.locale).await?;
            Ok(hits.into_iter().map(|h| from_hit(h, "Tmdb")).collect())
        }
        SearchKind::BoxSet => {
            let Some(tmdb) = &p.tmdb else {
                return Ok(Vec::new());
            };
            let hits = tmdb.search_collection(&info.name, &r.locale).await?;
            Ok(hits.into_iter().map(|h| from_hit(h, "Tmdb")).collect())
        }
        SearchKind::Person => {
            let Some(tmdb) = &p.tmdb else {
                return Ok(Vec::new());
            };
            let hits = tmdb.search_person(&info.name, &r.locale).await?;
            Ok(hits.into_iter().map(|h| from_hit(h, "Tmdb")).collect())
        }
        SearchKind::MusicAlbum => {
            let Some(mb) = &p.musicbrainz else {
                return Ok(Vec::new());
            };
            let release = match id("MusicBrainzAlbum") {
                Some(v) => Some(v),
                None => {
                    mb.search_release(&info.name, info.album_artist.as_deref())
                        .await?
                }
            };
            let Some(release) = release else {
                return Ok(Vec::new());
            };
            let Some(album) = mb.release(&release).await? else {
                return Ok(Vec::new());
            };
            let mut res = from_metadata(album.metadata, MUSICBRAINZ);
            res.album_artist = info.album_artist.clone();
            if let Some(caa) = &p.coverart
                && let Ok(art) = caa
                    .album_art(Some(&album.release_id), album.release_group_id.as_deref())
                    .await
            {
                res.image_url = art.into_iter().next().map(|i| i.url);
            }
            Ok(vec![res])
        }
        SearchKind::MusicArtist => {
            let Some(mb) = &p.musicbrainz else {
                return Ok(Vec::new());
            };
            let mbid = match id("MusicBrainzArtist") {
                Some(v) => Some(v),
                None => mb.search_artist(&info.name).await?,
            };
            let Some(mbid) = mbid else {
                return Ok(Vec::new());
            };
            Ok(mb
                .artist(&mbid)
                .await?
                .map(|a| {
                    let mut res = from_metadata(a.metadata, MUSICBRAINZ);
                    if res.name.is_empty() {
                        res.name.clone_from(&info.name);
                    }
                    // A begin date is a birth or founding date.
                    res.premiere_date = None;
                    res.production_year = None;
                    vec![res]
                })
                .unwrap_or_default())
        }
        SearchKind::Unsupported => Ok(Vec::new()),
    }
}

fn from_metadata(m: jf_providers::RemoteMetadata, provider: &'static str) -> SearchResult {
    let image_url = m
        .images
        .iter()
        .find(|i| i.image_type == "Primary")
        .map(|i| i.url.clone());
    SearchResult {
        name: m.name.unwrap_or_default(),
        provider_ids: m.provider_ids,
        production_year: m.production_year,
        premiere_date: m.premiere_date,
        image_url,
        overview: m.overview,
        provider,
        album_artist: None,
    }
}

/// Every image the services have for the item, by its provider ids.
async fn images(
    r: &Remote<'_>,
    t: &RemoteTarget,
    all_languages: bool,
) -> Result<Vec<ProvidedImage>, ProviderError> {
    let p = r.providers;
    let tag = |provider: &'static str, list: Vec<RemoteImage>| -> Vec<ProvidedImage> {
        list.into_iter()
            .map(|image| ProvidedImage { provider, image })
            .collect()
    };
    let tmdb_id = |k: &str| {
        t.provider_ids
            .get(k)
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    let of = match t.kind {
        ItemKind::Movie | ItemKind::Trailer => {
            let Some(tmdb) = &p.tmdb else {
                return Ok(Vec::new());
            };
            let mut id = tmdb_id("Tmdb");
            if id.is_none()
                && let Some(imdb) = t.provider_ids.get("Imdb")
            {
                id = tmdb.find(imdb, ExternalSource::Imdb).await?.movie;
            }
            id.map(ImagesOf::Movie)
        }
        ItemKind::BoxSet => tmdb_id("Tmdb").map(ImagesOf::Collection),
        ItemKind::Person => tmdb_id("Tmdb").map(ImagesOf::Person),
        ItemKind::Series => r
            .series_tmdb_id(&t.provider_ids, None)
            .await?
            .map(ImagesOf::Tv),
        ItemKind::Season | ItemKind::Episode => {
            let Some(series) = t.series_id else {
                return Ok(Vec::new());
            };
            let ids =
                r.db.external_ids_for(&[series])
                    .await
                    .map_err(|e| ProviderError::Io(std::io::Error::other(e.to_string())))?
                    .remove(&series)
                    .unwrap_or_default();
            let tv = r.series_tmdb_id(&ids, None).await?;
            match (tv, t.kind) {
                (Some(tv), ItemKind::Season) => {
                    t.index_number.map(|season| ImagesOf::Season { tv, season })
                }
                (Some(tv), _) => match (t.parent_index_number, t.index_number) {
                    (Some(season), Some(episode)) => Some(ImagesOf::Episode {
                        tv,
                        season,
                        episode,
                    }),
                    _ => None,
                },
                (None, _) => None,
            }
        }
        ItemKind::MusicAlbum => {
            let Some(caa) = &p.coverart else {
                return Ok(Vec::new());
            };
            let release = t.provider_ids.get("MusicBrainzAlbum").map(String::as_str);
            let group = t
                .provider_ids
                .get("MusicBrainzReleaseGroup")
                .map(String::as_str);
            if release.is_none() && group.is_none() {
                return Ok(Vec::new());
            }
            return Ok(tag(COVER_ART, caa.album_art(release, group).await?));
        }
        ItemKind::MusicArtist => {
            let Some(discogs) = &p.discogs else {
                return Ok(Vec::new());
            };
            let mut id = t
                .provider_ids
                .get("DiscogsArtist")
                .and_then(|d| d.parse().ok());
            if id.is_none()
                && let Some(mb) = &p.musicbrainz
                && let Some(mbid) = t.provider_ids.get("MusicBrainzArtist")
            {
                id = mb.artist(mbid).await?.and_then(|a| a.discogs_id);
            }
            let Some(id) = id else {
                return Ok(Vec::new());
            };
            return Ok(discogs
                .artist(id)
                .await?
                .map(|a| tag(DISCOGS, a.images))
                .unwrap_or_default());
        }
        _ => None,
    };
    let (Some(of), Some(tmdb)) = (of, &p.tmdb) else {
        return Ok(Vec::new());
    };
    Ok(tag(
        TMDB,
        tmdb.image_list(of, all_languages, &r.locale).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_search_kinds() {
        assert_eq!(SearchKind::parse("movie"), Some(SearchKind::Movie));
        assert_eq!(
            SearchKind::parse("MusicAlbum"),
            Some(SearchKind::MusicAlbum)
        );
        assert_eq!(SearchKind::parse("book"), Some(SearchKind::Unsupported));
        assert_eq!(SearchKind::parse("game"), None);
    }
}
