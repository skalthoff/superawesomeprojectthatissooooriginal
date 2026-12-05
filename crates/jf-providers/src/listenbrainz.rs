//! ListenBrainz: what the world listens to, for music recommendations.
//!
//! - Similar artists, from ListenBrainz Labs: artists people play in the
//!   same listening sessions, by MusicBrainz artist id. One artist a
//!   request; the score is how often they share sessions.
//! - Popularity: how many listens and listeners an artist or a recording
//!   has on ListenBrainz, up to [`POPULARITY_BATCH`] ids a request.
//!
//! Nothing personal is sent: only MusicBrainz ids from the library's tags.

use serde::Deserialize;
use serde_json::Value;

use crate::ProviderError;
use crate::http::{Http, Limit};

pub const DEFAULT_API: &str = "https://api.listenbrainz.org";
pub const DEFAULT_LABS: &str = "https://labs.api.listenbrainz.org";
/// The similar-artists dataset Labs serves. Labs has had one live dataset
/// at a time; when it changes, set `[metadata] listenbrainz_algorithm`.
pub const DEFAULT_ALGORITHM: &str =
    "session_based_days_9000_session_300_contribution_5_threshold_15_limit_50_skip_30";
/// Ids sent per popularity request.
pub const POPULARITY_BATCH: usize = 100;

/// A ListenBrainz client. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ListenBrainz {
    http: Http,
    api: String,
    labs: String,
    algorithm: String,
}

/// An artist like the one asked about.
#[derive(Debug, Clone, PartialEq)]
pub struct SimilarArtist {
    pub mbid: String,
    pub name: Option<String>,
    /// Larger is more alike; only comparable within one artist's list.
    pub score: f64,
}

/// Listens and listeners on ListenBrainz for one id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popularity {
    pub mbid: String,
    pub listens: i64,
    pub listeners: i64,
}

/// Which ids a popularity request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopularityOf {
    Artist,
    Recording,
}

impl PopularityOf {
    fn path(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::Recording => "recording",
        }
    }
    fn field(self) -> &'static str {
        match self {
            Self::Artist => "artist_mbid",
            Self::Recording => "recording_mbid",
        }
    }
}

#[derive(Deserialize)]
struct PopularityRow {
    #[serde(default)]
    artist_mbid: Option<String>,
    #[serde(default)]
    recording_mbid: Option<String>,
    #[serde(default)]
    total_listen_count: Option<i64>,
    #[serde(default)]
    total_user_count: Option<i64>,
}

impl ListenBrainz {
    #[must_use]
    pub fn new(http: Http) -> Self {
        Self {
            http,
            api: DEFAULT_API.to_owned(),
            labs: DEFAULT_LABS.to_owned(),
            algorithm: DEFAULT_ALGORITHM.to_owned(),
        }
    }

    /// Point at other servers (a mirror, or a test server).
    #[must_use]
    pub fn with_bases(mut self, api: Option<&str>, labs: Option<&str>) -> Self {
        if let Some(a) = api {
            self.api = a.trim_end_matches('/').to_owned();
        }
        if let Some(l) = labs {
            self.labs = l.trim_end_matches('/').to_owned();
        }
        self
    }

    /// Use another Labs similar-artists dataset.
    #[must_use]
    pub fn with_algorithm(mut self, algorithm: Option<&str>) -> Self {
        if let Some(a) = algorithm.map(str::trim).filter(|a| !a.is_empty()) {
            a.clone_into(&mut self.algorithm);
        }
        self
    }

    /// Artists like `artist_mbid`, most alike first. Empty when ListenBrainz
    /// doesn't know the artist.
    ///
    /// # Errors
    /// On a network error or an unexpected answer.
    pub async fn similar_artists(
        &self,
        artist_mbid: &str,
    ) -> Result<Vec<SimilarArtist>, ProviderError> {
        let url = format!("{}/similar-artists/json", self.labs);
        let body: Option<Value> = self
            .http
            .get_json(Limit::LISTENBRAINZ, |c| {
                c.get(&url).query(&[
                    ("artist_mbids", artist_mbid),
                    ("algorithm", self.algorithm.as_str()),
                ])
            })
            .await?;
        Ok(body.map_or_else(Vec::new, |b| parse_similar(&b, artist_mbid)))
    }

    /// Listens and listeners for each id ListenBrainz knows, at most
    /// [`POPULARITY_BATCH`] ids at a time.
    ///
    /// # Errors
    /// On a network error or an unexpected answer.
    pub async fn popularity(
        &self,
        of: PopularityOf,
        mbids: &[String],
    ) -> Result<Vec<Popularity>, ProviderError> {
        let mut out = Vec::new();
        for chunk in mbids.chunks(POPULARITY_BATCH) {
            let url = format!("{}/1/popularity/{}", self.api, of.path());
            let body = serde_json::json!({ format!("{}s", of.field()): chunk });
            let rows: Option<Vec<Option<PopularityRow>>> = self
                .http
                .get_json(Limit::LISTENBRAINZ, |c| c.post(&url).json(&body))
                .await?;
            for r in rows.into_iter().flatten().flatten() {
                let mbid = match of {
                    PopularityOf::Artist => r.artist_mbid,
                    PopularityOf::Recording => r.recording_mbid,
                };
                if let (Some(mbid), Some(listens)) = (mbid, r.total_listen_count) {
                    out.push(Popularity {
                        mbid: mbid.to_lowercase(),
                        listens,
                        listeners: r.total_user_count.unwrap_or(0),
                    });
                }
            }
        }
        Ok(out)
    }
}

/// Labs answers a list of rows; some versions wrap it (`{"data": [...]}`
/// or one list per input). Rows about the reference artist itself, and
/// rows without an id or score, are left out.
fn parse_similar(body: &Value, reference: &str) -> Vec<SimilarArtist> {
    fn rows<'a>(v: &'a Value, out: &mut Vec<&'a serde_json::Map<String, Value>>) {
        match v {
            Value::Array(a) => a.iter().for_each(|x| rows(x, out)),
            Value::Object(o) if o.contains_key("artist_mbid") => out.push(o),
            Value::Object(o) => o.values().for_each(|x| rows(x, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    rows(body, &mut found);
    let reference = reference.to_lowercase();
    let mut out: Vec<SimilarArtist> = found
        .into_iter()
        .filter_map(|o| {
            let mbid = o.get("artist_mbid")?.as_str()?.to_lowercase();
            let score = o.get("score")?.as_f64()?;
            (mbid != reference && score > 0.0).then(|| SimilarArtist {
                mbid,
                name: o.get("name").and_then(Value::as_str).map(str::to_owned),
                score,
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.mbid.cmp(&b.mbid)));
    let mut seen = std::collections::HashSet::new();
    out.retain(|a| seen.insert(a.mbid.clone()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn similar_rows_parse_in_any_wrapping() {
        let row = |m: &str, s: i64| json!({"artist_mbid": m, "name": "X", "score": s, "reference_mbid": "ref"});
        for body in [
            json!([row("A", 5), row("b", 9), row("REF", 99)]),
            json!({"data": [row("A", 5), row("b", 9)]}),
            json!([[row("A", 5)], [row("b", 9), {"artist_mbid": null, "score": 3}]]),
        ] {
            let got = parse_similar(&body, "ref");
            let ids: Vec<&str> = got.iter().map(|a| a.mbid.as_str()).collect();
            assert_eq!(ids, ["b", "a"], "{body}");
        }
    }
}
