//! The Movie Database (TMDB): movies, series, seasons and episodes.
//!
//! Uses the v3 API with the server owner's own key. A v3 key (32 hex
//! characters) is sent as the `api_key` parameter; a v4 read access token
//! (a JWT) as a bearer token. One season request returns all of that
//! season's episodes, so a new series costs one request per season, not
//! one per episode.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::http::{Http, Limit};
use crate::{
    ProviderError, RemoteImage, RemoteMetadata, RemotePerson, non_empty, normalise_title,
    parse_date, parse_year,
};

pub const DEFAULT_API_BASE: &str = "https://api.themoviedb.org/3";
pub const DEFAULT_IMAGE_BASE: &str = "https://image.tmdb.org/t/p/original";

/// Cast members kept per item; TMDB lists hundreds for long series.
const MAX_CAST: usize = 50;

/// A TMDB client. Cheap to clone.
#[derive(Clone)]
pub struct Tmdb {
    http: Http,
    key: String,
    /// Send `key` as a bearer token (v4 read access token) rather than
    /// the `api_key` query parameter (v3 key).
    pub(crate) bearer: bool,
    api_base: String,
    image_base: String,
}

impl std::fmt::Debug for Tmdb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tmdb")
            .field("api_base", &self.api_base)
            .finish_non_exhaustive()
    }
}

/// Language and country to ask for, e.g. `en-US` and `US`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locale {
    pub language: String,
    pub country: String,
}

impl Default for Locale {
    fn default() -> Self {
        Self {
            language: "en-US".to_owned(),
            country: "US".to_owned(),
        }
    }
}

impl Locale {
    /// The two-letter language, for image language filters.
    fn short_language(&self) -> &str {
        self.language.split(['-', '_']).next().unwrap_or("en")
    }
}

/// A search hit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchHit {
    pub id: u64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    /// Release or first-air date.
    pub date: Option<chrono::NaiveDate>,
    pub overview: Option<String>,
    /// Poster (or a person's photo), full size.
    pub image_url: Option<String>,
}

/// Something TMDB lists images for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImagesOf {
    Movie(u64),
    Tv(u64),
    Season { tv: u64, season: i32 },
    Episode { tv: u64, season: i32, episode: i32 },
    Collection(u64),
    Person(u64),
}

/// An episode, as one season request returns it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpisodeMetadata {
    pub episode_number: i32,
    pub metadata: RemoteMetadata,
}

/// A season with its episodes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SeasonMetadata {
    pub season_number: i32,
    pub metadata: RemoteMetadata,
    pub episodes: Vec<EpisodeMetadata>,
}

impl Tmdb {
    /// A client using a v3 API key. A v4 read access token (a JWT, `eyJ…`)
    /// given here is recognised and sent as a bearer token.
    #[must_use]
    pub fn new(http: Http, key: impl Into<String>) -> Self {
        let key = key.into().trim().to_owned();
        let bearer = key.starts_with("eyJ");
        Self::build(http, key, bearer)
    }

    /// A client using a v4 API read access token, sent as a bearer token.
    #[must_use]
    pub fn with_read_token(http: Http, token: impl Into<String>) -> Self {
        Self::build(http, token.into().trim().to_owned(), true)
    }

    fn build(http: Http, key: String, bearer: bool) -> Self {
        Self {
            http,
            key,
            bearer,
            api_base: DEFAULT_API_BASE.to_owned(),
            image_base: DEFAULT_IMAGE_BASE.to_owned(),
        }
    }

    /// Point at another server. For tests.
    #[must_use]
    pub fn with_bases(mut self, api: impl Into<String>, images: impl Into<String>) -> Self {
        self.api_base = api.into();
        self.image_base = images.into();
        self
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Option<T>, ProviderError> {
        let url = format!("{}{path}", self.api_base);
        let bearer = self.bearer;
        self.http
            .get_json(Limit::TMDB, |c| {
                let mut r = c.get(&url).query(query);
                if bearer {
                    r = r.bearer_auth(&self.key);
                } else {
                    r = r.query(&[("api_key", &self.key)]);
                }
                r
            })
            .await
    }

    /// Search movies by title, optionally narrowed to a release year.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_movie(
        &self,
        title: &str,
        year: Option<i32>,
        locale: &Locale,
    ) -> Result<Vec<SearchHit>, ProviderError> {
        let mut q = vec![
            ("query", title.to_owned()),
            ("language", locale.language.clone()),
            ("include_adult", "false".to_owned()),
        ];
        if let Some(y) = year {
            q.push(("year", y.to_string()));
        }
        let page: Option<SearchPage<MovieHit>> = self.get("/search/movie", &q).await?;
        Ok(page
            .map(|p| p.results)
            .unwrap_or_default()
            .into_iter()
            .map(|h| SearchHit {
                id: h.id,
                title: h.title.unwrap_or_default(),
                original_title: h.original_title,
                year: parse_year(h.release_date.as_deref()),
                date: parse_date(h.release_date.as_deref()),
                overview: non_empty(h.overview),
                image_url: h.poster_path.map(|p| self.image_url(&p)),
            })
            .collect())
    }

    /// Search series by name, optionally narrowed to a first-air year.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_tv(
        &self,
        name: &str,
        year: Option<i32>,
        locale: &Locale,
    ) -> Result<Vec<SearchHit>, ProviderError> {
        let mut q = vec![
            ("query", name.to_owned()),
            ("language", locale.language.clone()),
            ("include_adult", "false".to_owned()),
        ];
        if let Some(y) = year {
            q.push(("first_air_date_year", y.to_string()));
        }
        let page: Option<SearchPage<TvHit>> = self.get("/search/tv", &q).await?;
        Ok(page
            .map(|p| p.results)
            .unwrap_or_default()
            .into_iter()
            .map(|h| SearchHit {
                id: h.id,
                title: h.name.unwrap_or_default(),
                original_title: h.original_name,
                year: parse_year(h.first_air_date.as_deref()),
                date: parse_date(h.first_air_date.as_deref()),
                overview: non_empty(h.overview),
                image_url: h.poster_path.map(|p| self.image_url(&p)),
            })
            .collect())
    }

    /// Search collections (box sets) by name.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_collection(
        &self,
        name: &str,
        locale: &Locale,
    ) -> Result<Vec<SearchHit>, ProviderError> {
        let q = [
            ("query", name.to_owned()),
            ("language", locale.language.clone()),
        ];
        let page: Option<SearchPage<NamedHit>> = self.get("/search/collection", &q).await?;
        Ok(self.named_hits(page))
    }

    /// A collection (box set): name, overview and artwork.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn collection(
        &self,
        id: u64,
        locale: &Locale,
    ) -> Result<Option<RemoteMetadata>, ProviderError> {
        let q = [
            ("language", locale.language.clone()),
            ("append_to_response", "images".to_owned()),
            self.image_query(locale),
        ];
        let c: Option<CollectionDetails> = self.get(&format!("/collection/{id}"), &q).await?;
        Ok(c.map(|c| {
            let mut images = self.images(c.images, locale);
            if images.iter().all(|i| i.image_type != "Primary")
                && let Some(p) = c.poster_path
            {
                images.push(self.simple_image("Primary", &p));
            }
            if images.iter().all(|i| i.image_type != "Backdrop")
                && let Some(p) = c.backdrop_path
            {
                images.push(self.simple_image("Backdrop", &p));
            }
            RemoteMetadata {
                name: non_empty(c.name),
                overview: non_empty(c.overview),
                provider_ids: BTreeMap::from([("Tmdb".to_owned(), c.id.to_string())]),
                images,
                ..RemoteMetadata::default()
            }
        }))
    }

    /// Search people by name.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_person(
        &self,
        name: &str,
        locale: &Locale,
    ) -> Result<Vec<SearchHit>, ProviderError> {
        let q = [
            ("query", name.to_owned()),
            ("language", locale.language.clone()),
            ("include_adult", "false".to_owned()),
        ];
        let page: Option<SearchPage<NamedHit>> = self.get("/search/person", &q).await?;
        Ok(self.named_hits(page))
    }

    fn named_hits(&self, page: Option<SearchPage<NamedHit>>) -> Vec<SearchHit> {
        page.map(|p| p.results)
            .unwrap_or_default()
            .into_iter()
            .map(|h| SearchHit {
                id: h.id,
                title: h.name.unwrap_or_default(),
                overview: non_empty(h.overview),
                image_url: h.poster_path.or(h.profile_path).map(|p| self.image_url(&p)),
                ..SearchHit::default()
            })
            .collect()
    }

    /// Every image TMDB has for something, best first: in the server's
    /// language (or without text) unless `all_languages`.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn image_list(
        &self,
        of: ImagesOf,
        all_languages: bool,
        locale: &Locale,
    ) -> Result<Vec<RemoteImage>, ProviderError> {
        let path = match of {
            ImagesOf::Movie(id) => format!("/movie/{id}/images"),
            ImagesOf::Tv(id) => format!("/tv/{id}/images"),
            ImagesOf::Season { tv, season } => format!("/tv/{tv}/season/{season}/images"),
            ImagesOf::Episode {
                tv,
                season,
                episode,
            } => format!("/tv/{tv}/season/{season}/episode/{episode}/images"),
            ImagesOf::Collection(id) => format!("/collection/{id}/images"),
            ImagesOf::Person(id) => format!("/person/{id}/images"),
        };
        let q: Vec<(&str, String)> = if all_languages {
            Vec::new()
        } else {
            vec![self.image_query(locale)]
        };
        let set: Option<ImageSet> = self.get(&path, &q).await?;
        Ok(self.images(set, locale))
    }

    /// Find a movie's or series' TMDB id from an IMDb (`tt…`) or TVDB id.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn find(
        &self,
        external_id: &str,
        source: ExternalSource,
    ) -> Result<FindResult, ProviderError> {
        let source_name = match source {
            ExternalSource::Imdb => "imdb_id",
            ExternalSource::Tvdb => "tvdb_id",
        };
        let r: Option<FindResponse> = self
            .get(
                &format!("/find/{}", urlencode(external_id)),
                &[("external_source", source_name.to_owned())],
            )
            .await?;
        let r = r.unwrap_or_default();
        Ok(FindResult {
            movie: r.movie_results.first().map(|h| h.id),
            tv: r.tv_results.first().map(|h| h.id),
        })
    }

    /// Search for a movie and pick the best hit, retrying without the year
    /// when the year finds nothing (release years differ by country).
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn match_movie(
        &self,
        title: &str,
        year: Option<i32>,
        locale: &Locale,
    ) -> Result<Option<u64>, ProviderError> {
        let mut hits = self.search_movie(title, year, locale).await?;
        if hits.is_empty() && year.is_some() {
            hits = self.search_movie(title, None, locale).await?;
        }
        Ok(best_match(title, year, &hits))
    }

    /// As [`Tmdb::match_movie`], for series.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn match_tv(
        &self,
        name: &str,
        year: Option<i32>,
        locale: &Locale,
    ) -> Result<Option<u64>, ProviderError> {
        let mut hits = self.search_tv(name, year, locale).await?;
        if hits.is_empty() && year.is_some() {
            hits = self.search_tv(name, None, locale).await?;
        }
        Ok(best_match(name, year, &hits))
    }

    fn image_query(&self, locale: &Locale) -> (&'static str, String) {
        (
            "include_image_language",
            format!("{},null", locale.short_language()),
        )
    }

    /// A movie's details, credits, images and certification. `None` when
    /// TMDB has no movie with that id.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn movie(
        &self,
        id: u64,
        locale: &Locale,
    ) -> Result<Option<RemoteMetadata>, ProviderError> {
        let q = [
            ("language", locale.language.clone()),
            (
                "append_to_response",
                "credits,images,release_dates,keywords,external_ids".to_owned(),
            ),
            self.image_query(locale),
        ];
        let m: Option<MovieDetails> = self.get(&format!("/movie/{id}"), &q).await?;
        Ok(m.map(|m| self.movie_metadata(m, locale)))
    }

    /// A series' details, credits, images and content rating.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn tv(
        &self,
        id: u64,
        locale: &Locale,
    ) -> Result<Option<RemoteMetadata>, ProviderError> {
        let q = [
            ("language", locale.language.clone()),
            (
                "append_to_response",
                "credits,images,content_ratings,keywords,external_ids".to_owned(),
            ),
            self.image_query(locale),
        ];
        let t: Option<TvDetails> = self.get(&format!("/tv/{id}"), &q).await?;
        Ok(t.map(|t| self.tv_metadata(t, locale)))
    }

    /// A season and all its episodes.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn season(
        &self,
        tv_id: u64,
        season_number: i32,
        locale: &Locale,
    ) -> Result<Option<SeasonMetadata>, ProviderError> {
        let q = [
            ("language", locale.language.clone()),
            ("append_to_response", "images,external_ids".to_owned()),
            self.image_query(locale),
        ];
        let s: Option<SeasonDetails> = self
            .get(&format!("/tv/{tv_id}/season/{season_number}"), &q)
            .await?;
        Ok(s.map(|s| self.season_metadata(s, locale)))
    }

    fn image_url(&self, path: &str) -> String {
        format!("{}{path}", self.image_base)
    }

    fn images(&self, images: Option<ImageSet>, locale: &Locale) -> Vec<RemoteImage> {
        let Some(set) = images else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let lang = locale.short_language();
        let mut add = |kind: &'static str, mut list: Vec<TmdbImage>, text_first: bool| {
            // Posters and logos carry text: the user's language first. For
            // backdrops, clean ones (no language) first.
            list.sort_by(|a, b| {
                let rank = |i: &TmdbImage| match i.iso_639_1.as_deref() {
                    Some(l) if l == lang => u8::from(!text_first),
                    None => u8::from(text_first),
                    Some(_) => 2,
                };
                rank(a).cmp(&rank(b)).then(
                    b.vote_average
                        .unwrap_or(0.0)
                        .total_cmp(&a.vote_average.unwrap_or(0.0)),
                )
            });
            for i in list {
                out.push(RemoteImage {
                    image_type: kind,
                    url: self.image_url(&i.file_path),
                    width: i.width,
                    height: i.height,
                    language: i.iso_639_1,
                    rating: i.vote_average,
                });
            }
        };
        add("Primary", set.posters, true);
        add("Backdrop", set.backdrops, false);
        add("Logo", set.logos, true);
        add("Primary", set.stills, false);
        add("Primary", set.profiles, false);
        out
    }

    fn movie_metadata(&self, m: MovieDetails, locale: &Locale) -> RemoteMetadata {
        let mut ids = BTreeMap::new();
        ids.insert("Tmdb".to_owned(), m.id.to_string());
        if let Some(imdb) =
            non_empty(m.imdb_id).or_else(|| m.external_ids.and_then(|e| non_empty(e.imdb_id)))
        {
            ids.insert("Imdb".to_owned(), imdb);
        }
        if let Some(c) = &m.belongs_to_collection {
            ids.insert("TmdbCollection".to_owned(), c.id.to_string());
        }
        let official_rating = m.release_dates.and_then(|r| {
            r.results
                .into_iter()
                .find(|c| c.iso_3166_1.eq_ignore_ascii_case(&locale.country))
                .and_then(|c| {
                    // Theatrical (3) first, then any release with a rating.
                    let mut dates = c.release_dates;
                    dates.sort_by_key(|d| d.r#type != Some(3));
                    dates.into_iter().find_map(|d| non_empty(d.certification))
                })
        });
        let mut images = self.images(m.images, locale);
        if images.iter().all(|i| i.image_type != "Primary")
            && let Some(p) = m.poster_path
        {
            images.push(self.simple_image("Primary", &p));
        }
        if images.iter().all(|i| i.image_type != "Backdrop")
            && let Some(p) = m.backdrop_path
        {
            images.push(self.simple_image("Backdrop", &p));
        }
        RemoteMetadata {
            name: non_empty(m.title),
            original_title: non_empty(m.original_title),
            overview: non_empty(m.overview),
            tagline: non_empty(m.tagline),
            official_rating,
            community_rating: rating(m.vote_average, m.vote_count),
            production_year: parse_year(m.release_date.as_deref()),
            premiere_date: parse_date(m.release_date.as_deref()),
            end_date: None,
            run_time_minutes: m.runtime.filter(|r| *r > 0),
            genres: names(m.genres),
            studios: names(m.production_companies),
            tags: m
                .keywords
                .map(|k| names(k.keywords.into_iter().chain(k.results).collect()))
                .unwrap_or_default(),
            countries: m
                .production_countries
                .into_iter()
                .filter_map(|c| non_empty(c.name))
                .collect(),
            people: people(m.credits),
            status: None,
            collection: m.belongs_to_collection.and_then(|c| non_empty(c.name)),
            provider_ids: ids,
            images,
        }
    }

    fn tv_metadata(&self, t: TvDetails, locale: &Locale) -> RemoteMetadata {
        let mut ids = BTreeMap::new();
        ids.insert("Tmdb".to_owned(), t.id.to_string());
        if let Some(e) = t.external_ids {
            if let Some(imdb) = non_empty(e.imdb_id) {
                ids.insert("Imdb".to_owned(), imdb);
            }
            if let Some(tvdb) = e.tvdb_id {
                ids.insert("Tvdb".to_owned(), tvdb.to_string());
            }
        }
        let official_rating = t.content_ratings.and_then(|r| {
            r.results
                .into_iter()
                .find(|c| c.iso_3166_1.eq_ignore_ascii_case(&locale.country))
                .and_then(|c| non_empty(c.rating))
        });
        let status = t.status.as_deref().map(|s| match s {
            "Ended" | "Canceled" | "Cancelled" => "Ended".to_owned(),
            _ => "Continuing".to_owned(),
        });
        let mut images = self.images(t.images, locale);
        if images.iter().all(|i| i.image_type != "Primary")
            && let Some(p) = t.poster_path
        {
            images.push(self.simple_image("Primary", &p));
        }
        if images.iter().all(|i| i.image_type != "Backdrop")
            && let Some(p) = t.backdrop_path
        {
            images.push(self.simple_image("Backdrop", &p));
        }
        let mut studios = names(t.networks);
        studios.extend(names(t.production_companies));
        studios.dedup();
        RemoteMetadata {
            name: non_empty(t.name),
            original_title: non_empty(t.original_name),
            overview: non_empty(t.overview),
            tagline: non_empty(t.tagline),
            official_rating,
            community_rating: rating(t.vote_average, t.vote_count),
            production_year: parse_year(t.first_air_date.as_deref()),
            premiere_date: parse_date(t.first_air_date.as_deref()),
            end_date: if status.as_deref() == Some("Ended") {
                parse_date(t.last_air_date.as_deref())
            } else {
                None
            },
            run_time_minutes: t.episode_run_time.into_iter().find(|r| *r > 0),
            genres: names(t.genres),
            studios,
            tags: t
                .keywords
                .map(|k| names(k.results.into_iter().chain(k.keywords).collect()))
                .unwrap_or_default(),
            countries: t.origin_country,
            people: people(t.credits),
            status,
            collection: None,
            provider_ids: ids,
            images,
        }
    }

    fn season_metadata(&self, s: SeasonDetails, locale: &Locale) -> SeasonMetadata {
        let mut ids = BTreeMap::new();
        ids.insert("Tmdb".to_owned(), s.id.to_string());
        if let Some(tvdb) = s.external_ids.and_then(|e| e.tvdb_id) {
            ids.insert("Tvdb".to_owned(), tvdb.to_string());
        }
        let mut images = self.images(s.images, locale);
        if images.is_empty()
            && let Some(p) = &s.poster_path
        {
            images.push(self.simple_image("Primary", p));
        }
        let episodes = s
            .episodes
            .into_iter()
            .map(|e| {
                let mut ids = BTreeMap::new();
                ids.insert("Tmdb".to_owned(), e.id.to_string());
                let mut people = Vec::new();
                for c in e.crew {
                    if let Some(kind) = crew_kind(&c) {
                        people.push(RemotePerson {
                            name: c.name,
                            role: None,
                            kind: kind.to_owned(),
                            sort_order: None,
                            image_url: c.profile_path.map(|p| self.image_url(&p)),
                        });
                    }
                }
                for g in e.guest_stars {
                    people.push(RemotePerson {
                        name: g.name,
                        role: non_empty(g.character),
                        kind: "GuestStar".to_owned(),
                        sort_order: g.order,
                        image_url: g.profile_path.map(|p| self.image_url(&p)),
                    });
                }
                EpisodeMetadata {
                    episode_number: e.episode_number,
                    metadata: RemoteMetadata {
                        name: non_empty(e.name),
                        overview: non_empty(e.overview),
                        community_rating: rating(e.vote_average, e.vote_count),
                        production_year: parse_year(e.air_date.as_deref()),
                        premiere_date: parse_date(e.air_date.as_deref()),
                        run_time_minutes: e.runtime.filter(|r| *r > 0),
                        people,
                        provider_ids: ids,
                        images: e
                            .still_path
                            .map(|p| vec![self.simple_image("Primary", &p)])
                            .unwrap_or_default(),
                        ..RemoteMetadata::default()
                    },
                }
            })
            .collect();
        SeasonMetadata {
            season_number: s.season_number,
            metadata: RemoteMetadata {
                name: non_empty(s.name),
                overview: non_empty(s.overview),
                production_year: parse_year(s.air_date.as_deref()),
                premiere_date: parse_date(s.air_date.as_deref()),
                provider_ids: ids,
                images,
                ..RemoteMetadata::default()
            },
            episodes,
        }
    }

    fn simple_image(&self, kind: &'static str, path: &str) -> RemoteImage {
        RemoteImage {
            image_type: kind,
            url: self.image_url(path),
            width: None,
            height: None,
            language: None,
            rating: None,
        }
    }
}

/// Which id [`Tmdb::find`] looks up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalSource {
    Imdb,
    Tvdb,
}

/// What [`Tmdb::find`] found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindResult {
    pub movie: Option<u64>,
    pub tv: Option<u64>,
}

/// The hit to use for a title and year: an exact (loose) title match in
/// the right year, then a title match within a year, then the first hit in
/// the right year, then the first hit if no year was known.
#[must_use]
pub fn best_match(title: &str, year: Option<i32>, hits: &[SearchHit]) -> Option<u64> {
    let want = normalise_title(title);
    let title_ok = |h: &SearchHit| {
        normalise_title(&h.title) == want
            || h.original_title
                .as_deref()
                .is_some_and(|o| normalise_title(o) == want)
    };
    let year_diff = |h: &SearchHit| match (year, h.year) {
        (Some(a), Some(b)) => Some((a - b).abs()),
        _ => None,
    };
    if let Some(h) = hits
        .iter()
        .find(|h| title_ok(h) && year_diff(h).is_none_or(|d| d == 0))
    {
        return Some(h.id);
    }
    if let Some(h) = hits
        .iter()
        .find(|h| title_ok(h) && year_diff(h).is_some_and(|d| d <= 1))
    {
        return Some(h.id);
    }
    if year.is_some() {
        return hits.iter().find(|h| year_diff(h) == Some(0)).map(|h| h.id);
    }
    hits.first().map(|h| h.id)
}

/// TMDB's 0-10 vote average, when enough people voted for it to mean
/// something.
fn rating(avg: Option<f64>, count: Option<u64>) -> Option<f64> {
    let avg = avg.filter(|a| *a > 0.0)?;
    if count.is_some_and(|c| c < 3) {
        return None;
    }
    Some((avg * 10.0).round() / 10.0)
}

fn names(list: Vec<Named>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in list {
        if let Some(s) = non_empty(n.name)
            && !out.contains(&s)
        {
            out.push(s);
        }
    }
    out
}

fn crew_kind(c: &Crew) -> Option<&'static str> {
    match (c.job.as_deref(), c.department.as_deref()) {
        (Some("Director"), _) => Some("Director"),
        (Some("Screenplay" | "Writer" | "Teleplay" | "Story" | "Novel"), _) => Some("Writer"),
        (Some("Producer"), _) => Some("Producer"),
        (Some("Original Music Composer"), _) => Some("Composer"),
        _ => None,
    }
}

fn people(credits: Option<Credits>) -> Vec<RemotePerson> {
    let Some(c) = credits else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cast = c.cast;
    cast.sort_by_key(|p| p.order.unwrap_or(i32::MAX));
    for p in cast.into_iter().take(MAX_CAST) {
        out.push(RemotePerson {
            name: p.name,
            role: non_empty(p.character),
            kind: "Actor".to_owned(),
            sort_order: p.order,
            image_url: p
                .profile_path
                .map(|path| format!("{DEFAULT_IMAGE_BASE}{path}")),
        });
    }
    for p in c.crew {
        if let Some(kind) = crew_kind(&p) {
            if out.iter().any(|o| o.name == p.name && o.kind == kind) {
                continue;
            }
            out.push(RemotePerson {
                image_url: p
                    .profile_path
                    .as_ref()
                    .map(|path| format!("{DEFAULT_IMAGE_BASE}{path}")),
                name: p.name,
                role: None,
                kind: kind.to_owned(),
                sort_order: None,
            });
        }
    }
    out
}

/// Percent-encode a path segment (ids are plain, but be safe).
fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

// ---- Wire types ----

#[derive(Deserialize)]
#[serde(bound = "T: Deserialize<'de>")]
struct SearchPage<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
}

#[derive(Deserialize)]
struct MovieHit {
    id: u64,
    title: Option<String>,
    original_title: Option<String>,
    release_date: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct TvHit {
    id: u64,
    name: Option<String>,
    original_name: Option<String>,
    first_air_date: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
}

/// A collection or person hit.
#[derive(Deserialize)]
struct NamedHit {
    id: u64,
    name: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize, Default)]
struct FindResponse {
    #[serde(default)]
    movie_results: Vec<IdOnly>,
    #[serde(default)]
    tv_results: Vec<IdOnly>,
}

#[derive(Deserialize)]
struct IdOnly {
    id: u64,
}

#[derive(Deserialize)]
struct Named {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Country {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Collection {
    id: u64,
    name: Option<String>,
}

#[derive(Deserialize)]
struct CollectionDetails {
    id: u64,
    name: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    images: Option<ImageSet>,
}

#[derive(Deserialize, Default)]
struct ImageSet {
    #[serde(default)]
    posters: Vec<TmdbImage>,
    #[serde(default)]
    backdrops: Vec<TmdbImage>,
    #[serde(default)]
    logos: Vec<TmdbImage>,
    #[serde(default)]
    stills: Vec<TmdbImage>,
    #[serde(default)]
    profiles: Vec<TmdbImage>,
}

#[derive(Deserialize)]
struct TmdbImage {
    file_path: String,
    width: Option<i32>,
    height: Option<i32>,
    iso_639_1: Option<String>,
    vote_average: Option<f64>,
}

#[derive(Deserialize)]
struct Credits {
    #[serde(default)]
    cast: Vec<Cast>,
    #[serde(default)]
    crew: Vec<Crew>,
}

#[derive(Deserialize)]
struct Cast {
    name: String,
    character: Option<String>,
    order: Option<i32>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct Crew {
    name: String,
    job: Option<String>,
    department: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct Keywords {
    #[serde(default)]
    keywords: Vec<Named>,
    #[serde(default)]
    results: Vec<Named>,
}

#[derive(Deserialize)]
struct ExternalIds {
    imdb_id: Option<String>,
    tvdb_id: Option<u64>,
}

#[derive(Deserialize)]
struct ReleaseDates {
    #[serde(default)]
    results: Vec<CountryReleases>,
}

#[derive(Deserialize)]
struct CountryReleases {
    iso_3166_1: String,
    #[serde(default)]
    release_dates: Vec<ReleaseDate>,
}

#[derive(Deserialize)]
struct ReleaseDate {
    certification: Option<String>,
    r#type: Option<u8>,
}

#[derive(Deserialize)]
struct ContentRatings {
    #[serde(default)]
    results: Vec<ContentRating>,
}

#[derive(Deserialize)]
struct ContentRating {
    iso_3166_1: String,
    rating: Option<String>,
}

#[derive(Deserialize)]
struct MovieDetails {
    id: u64,
    imdb_id: Option<String>,
    title: Option<String>,
    original_title: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
    release_date: Option<String>,
    runtime: Option<i32>,
    vote_average: Option<f64>,
    vote_count: Option<u64>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    genres: Vec<Named>,
    #[serde(default)]
    production_companies: Vec<Named>,
    #[serde(default)]
    production_countries: Vec<Country>,
    belongs_to_collection: Option<Collection>,
    credits: Option<Credits>,
    images: Option<ImageSet>,
    release_dates: Option<ReleaseDates>,
    keywords: Option<Keywords>,
    external_ids: Option<ExternalIds>,
}

#[derive(Deserialize)]
struct TvDetails {
    id: u64,
    name: Option<String>,
    original_name: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
    first_air_date: Option<String>,
    last_air_date: Option<String>,
    status: Option<String>,
    #[serde(default)]
    episode_run_time: Vec<i32>,
    vote_average: Option<f64>,
    vote_count: Option<u64>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    genres: Vec<Named>,
    #[serde(default)]
    networks: Vec<Named>,
    #[serde(default)]
    production_companies: Vec<Named>,
    #[serde(default)]
    origin_country: Vec<String>,
    credits: Option<Credits>,
    images: Option<ImageSet>,
    content_ratings: Option<ContentRatings>,
    keywords: Option<Keywords>,
    external_ids: Option<ExternalIds>,
}

#[derive(Deserialize)]
struct SeasonDetails {
    id: u64,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    poster_path: Option<String>,
    season_number: i32,
    #[serde(default)]
    episodes: Vec<EpisodeDetails>,
    images: Option<ImageSet>,
    external_ids: Option<ExternalIds>,
}

#[derive(Deserialize)]
struct EpisodeDetails {
    id: u64,
    episode_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    runtime: Option<i32>,
    still_path: Option<String>,
    vote_average: Option<f64>,
    vote_count: Option<u64>,
    #[serde(default)]
    crew: Vec<Crew>,
    #[serde(default)]
    guest_stars: Vec<Cast>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(id: u64, title: &str, year: Option<i32>) -> SearchHit {
        SearchHit {
            id,
            title: title.to_owned(),
            year,
            ..SearchHit::default()
        }
    }

    #[test]
    fn prefers_exact_title_and_year() {
        let hits = [
            hit(1, "Dune: Part Two", Some(2024)),
            hit(2, "Dune", Some(1984)),
            hit(3, "Dune", Some(2021)),
        ];
        assert_eq!(best_match("Dune", Some(2021), &hits), Some(3));
        assert_eq!(best_match("Dune", Some(1984), &hits), Some(2));
        assert_eq!(best_match("Dune", None, &hits), Some(2));
    }

    #[test]
    fn allows_a_year_off_by_one() {
        let hits = [hit(9, "Amélie", Some(2001))];
        assert_eq!(best_match("Amélie", Some(2002), &hits), Some(9));
        assert_eq!(best_match("Amélie", Some(2005), &hits), None);
    }

    #[test]
    fn falls_back_to_first_hit_without_a_year() {
        let hits = [hit(4, "Something Else", None)];
        assert_eq!(best_match("Unknown", None, &hits), Some(4));
        assert_eq!(best_match("Unknown", Some(2000), &hits), None);
    }

    #[test]
    fn v3_key_or_v4_token() {
        let http = Http::new().unwrap();
        assert!(!Tmdb::new(http.clone(), "0123abcd").bearer);
        assert!(Tmdb::new(http.clone(), " eyJhbGciOi ").bearer);
        let t = Tmdb::with_read_token(http, " token\n");
        assert!(t.bearer);
        assert_eq!(t.key, "token");
    }

    #[test]
    fn ratings_need_votes() {
        assert_eq!(rating(Some(7.456), Some(100)), Some(7.5));
        assert_eq!(rating(Some(9.0), Some(1)), None);
        assert_eq!(rating(Some(0.0), Some(100)), None);
    }
}
