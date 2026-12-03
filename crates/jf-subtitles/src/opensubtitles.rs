//! OpenSubtitles.com (REST API v1): search and download, replacing the
//! Open Subtitles plugin.
//!
//! Needs an API key from an OpenSubtitles.com "consumer" and, for more
//! than a handful of downloads a day, the account's username and password.
//! All three come from the server config file, never from the repository.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Mutex;

const DEFAULT_BASE: &str = "https://api.opensubtitles.com/api/v1";
/// Shown to the user as the provider, and the prefix of result ids.
pub const PROVIDER: &str = "Open Subtitles";
const ID_PREFIX: &str = "opensubtitles_";

/// Errors talking to OpenSubtitles.
#[derive(Debug, thiserror::Error)]
pub enum OsError {
    #[error("OpenSubtitles is not configured (no api_key)")]
    NotConfigured,
    #[error("OpenSubtitles request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("OpenSubtitles answered {status}: {message}")]
    Api { status: u16, message: String },
    #[error("bad subtitle id {0}")]
    BadId(String),
    #[error("reading the video: {0}")]
    Io(#[from] std::io::Error),
}

/// Credentials, from the `[opensubtitles]` table of the config file.
#[derive(Debug, Clone, Default)]
pub struct Credentials {
    pub api_key: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

/// What to search for.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// ISO 639-2 (three letters), as Jellyfin clients send.
    pub language: String,
    pub is_episode: bool,
    pub name: String,
    pub year: Option<i32>,
    /// The movie's or episode's IMDb id (`tt0123456`).
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    /// For episodes: the series' ids and the episode's numbers.
    pub series_imdb_id: Option<String>,
    pub series_tmdb_id: Option<String>,
    pub series_name: Option<String>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    /// OpenSubtitles' hash of the video file, if it could be read.
    pub moviehash: Option<String>,
    /// Only results whose hash matches the file.
    pub perfect_match: bool,
}

/// Upstream's `RemoteSubtitleInfo`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct RemoteSubtitle {
    #[serde(rename = "ThreeLetterISOLanguageName")]
    pub three_letter_language: String,
    pub id: String,
    pub provider_name: String,
    pub name: String,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_created: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub community_rating: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<f32>,
    pub download_count: i64,
    pub is_hash_match: bool,
    pub ai_translated: bool,
    pub machine_translated: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
}

/// A downloaded subtitle.
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub bytes: Vec<u8>,
    /// `srt`, `vtt`, ...
    pub format: String,
    pub three_letter_language: String,
    pub forced: bool,
    pub hearing_impaired: bool,
}

/// OpenSubtitles' language code for an ISO 639-2 code (mostly ISO 639-1;
/// Portuguese and Chinese have regional variants).
#[must_use]
pub fn os_language(three: &str) -> Option<String> {
    let t = three.to_ascii_lowercase();
    match t.as_str() {
        "pob" | "pt-br" => return Some("pt-br".into()),
        "por" => return Some("pt-pt".into()),
        "chi" | "zho" => return Some("zh-cn".into()),
        "zht" => return Some("zh-tw".into()),
        _ => {}
    }
    if t.len() == 2 {
        return Some(t);
    }
    jf_core::localization::cultures()
        .iter()
        .find(|c| {
            c.three_letter_iso_language_names.contains(&t)
                || c.three_letter_iso_language_name.as_deref() == Some(t.as_str())
        })
        .map(|c| c.two_letter_iso_language_name.clone())
        .filter(|c| c.len() == 2)
}

/// The ISO 639-2 code for an OpenSubtitles language code.
fn three_letter(os: &str) -> String {
    match os.to_ascii_lowercase().as_str() {
        "pt-br" => return "pob".into(),
        "pt-pt" | "pt" => return "por".into(),
        "zh-cn" | "zh-tw" | "ze" => return "chi".into(),
        _ => {}
    }
    let lower = os.to_ascii_lowercase();
    jf_core::localization::cultures()
        .iter()
        .find(|c| c.two_letter_iso_language_name == lower)
        .and_then(|c| c.three_letter_iso_language_name.clone())
        .unwrap_or(lower)
}

/// The OpenSubtitles hash: file size plus the 64-bit little-endian sums of
/// the first and last 64 KiB, as 16 hex digits.
///
/// # Errors
/// If the file can't be read or is smaller than 64 KiB.
pub async fn moviehash(path: &Path) -> std::io::Result<String> {
    const CHUNK: u64 = 65_536;
    let mut f = tokio::fs::File::open(path).await?;
    let size = f.metadata().await?.len();
    if size < CHUNK {
        return Err(std::io::Error::other("file too small to hash"));
    }
    let mut hash = size;
    let mut buf = vec![0u8; usize::try_from(CHUNK).unwrap_or(65_536)];
    for offset in [0, size - CHUNK] {
        f.seek(std::io::SeekFrom::Start(offset)).await?;
        f.read_exact(&mut buf).await?;
        for word in buf.as_chunks::<8>().0 {
            hash = hash.wrapping_add(u64::from_le_bytes(*word));
        }
    }
    Ok(format!("{hash:016x}"))
}

/// IMDb ids as OpenSubtitles wants them: digits without `tt` or leading
/// zeros.
fn imdb_number(id: &str) -> Option<String> {
    let digits = id.trim().trim_start_matches("tt").trim_start_matches('0');
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| digits.to_owned())
}

/// Search parameters, lowercase and sorted by name: OpenSubtitles
/// redirects requests whose parameters aren't, costing a round trip.
fn search_params(q: &Query, lang: &str) -> Vec<(&'static str, String)> {
    let mut p: Vec<(&'static str, String)> = vec![("languages", lang.to_owned())];
    if let Some(h) = &q.moviehash {
        p.push(("moviehash", h.clone()));
    }
    if q.perfect_match {
        p.push(("moviehash_match", "only".into()));
    }
    if q.is_episode {
        p.push(("type", "episode".into()));
        if let Some(s) = q.season {
            p.push(("season_number", s.to_string()));
        }
        if let Some(e) = q.episode {
            p.push(("episode_number", e.to_string()));
        }
        if let Some(id) = q.series_imdb_id.as_deref().and_then(imdb_number) {
            p.push(("parent_imdb_id", id));
        } else if let Some(id) = &q.series_tmdb_id {
            p.push(("parent_tmdb_id", id.clone()));
        } else if let Some(id) = q.imdb_id.as_deref().and_then(imdb_number) {
            p.push(("imdb_id", id));
        } else if let Some(n) = &q.series_name {
            p.push(("query", n.to_lowercase()));
        }
    } else {
        p.push(("type", "movie".into()));
        if let Some(id) = q.imdb_id.as_deref().and_then(imdb_number) {
            p.push(("imdb_id", id));
        } else if let Some(id) = &q.tmdb_id {
            p.push(("tmdb_id", id.clone()));
        } else {
            p.push(("query", q.name.to_lowercase()));
            if let Some(y) = q.year {
                p.push(("year", y.to_string()));
            }
        }
    }
    p.sort_by_key(|(k, _)| *k);
    p
}

/// Turn a search response into results, best first: hash matches, then
/// trusted uploaders, then most downloaded.
fn parse_results(v: &Value) -> Vec<RemoteSubtitle> {
    let mut out = Vec::new();
    for d in v["data"].as_array().into_iter().flatten() {
        let a = &d["attributes"];
        let lang = a["language"].as_str().unwrap_or_default();
        let b = |k: &str| a[k].as_bool().unwrap_or(false);
        let trusted = b("from_trusted");
        for f in a["files"].as_array().into_iter().flatten() {
            let Some(file_id) = f["file_id"].as_i64() else {
                continue;
            };
            let name = f["file_name"]
                .as_str()
                .or_else(|| a["release"].as_str())
                .unwrap_or_default()
                .to_owned();
            let format = a["format"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("srt")
                .to_ascii_lowercase();
            out.push((
                trusted,
                RemoteSubtitle {
                    three_letter_language: three_letter(lang),
                    id: make_id(
                        &format,
                        lang,
                        file_id,
                        b("foreign_parts_only"),
                        b("hearing_impaired"),
                    ),
                    provider_name: PROVIDER.into(),
                    name,
                    format,
                    author: a["uploader"]["name"].as_str().map(str::to_owned),
                    comment: a["comments"]
                        .as_str()
                        .filter(|c| !c.is_empty())
                        .map(str::to_owned),
                    date_created: a["upload_date"].as_str().map(str::to_owned),
                    #[allow(clippy::cast_possible_truncation, reason = "a 0-10 rating")]
                    community_rating: a["ratings"].as_f64().map(|r| r as f32),
                    #[allow(clippy::cast_possible_truncation, reason = "a frame rate")]
                    frame_rate: a["fps"].as_f64().filter(|f| *f > 0.0).map(|f| f as f32),
                    download_count: a["download_count"].as_i64().unwrap_or(0),
                    is_hash_match: b("moviehash_match"),
                    ai_translated: b("ai_translated"),
                    machine_translated: b("machine_translated"),
                    forced: b("foreign_parts_only"),
                    hearing_impaired: b("hearing_impaired"),
                },
            ));
        }
    }
    out.sort_by(|(ta, a), (tb, b)| {
        b.is_hash_match
            .cmp(&a.is_hash_match)
            .then(tb.cmp(ta))
            .then(
                (a.ai_translated || a.machine_translated)
                    .cmp(&(b.ai_translated || b.machine_translated)),
            )
            .then(b.download_count.cmp(&a.download_count))
    });
    out.into_iter().map(|(_, r)| r).collect()
}

/// A result id: `opensubtitles_{format}[_f][_h]-{lang}-{file_id}`, the
/// flags marking forced and hearing-impaired results so a download keeps
/// them.
fn make_id(format: &str, lang: &str, file_id: i64, forced: bool, sdh: bool) -> String {
    let f = if forced { "_f" } else { "" };
    let h = if sdh { "_h" } else { "" };
    format!("{ID_PREFIX}{format}{f}{h}-{lang}-{file_id}")
}

/// A result id taken apart.
#[derive(Debug, PartialEq, Eq)]
struct ParsedId {
    format: String,
    lang: String,
    file_id: i64,
    forced: bool,
    hearing_impaired: bool,
}

fn parse_id(id: &str) -> Result<ParsedId, OsError> {
    let bad = || OsError::BadId(id.to_owned());
    let rest = id.strip_prefix(ID_PREFIX).ok_or_else(bad)?;
    let (head, rest) = rest.split_once('-').ok_or_else(bad)?;
    let (lang, file) = rest.rsplit_once('-').ok_or_else(bad)?;
    let file_id = file.parse().map_err(|_| bad())?;
    let mut parts = head.split('_');
    let format = parts.next().unwrap_or_default();
    if !format.chars().all(|c| c.is_ascii_alphanumeric()) || format.is_empty() {
        return Err(bad());
    }
    let (mut forced, mut hearing_impaired) = (false, false);
    for flag in parts {
        match flag {
            "f" => forced = true,
            "h" => hearing_impaired = true,
            _ => return Err(bad()),
        }
    }
    Ok(ParsedId {
        format: format.to_owned(),
        lang: lang.to_owned(),
        file_id,
        forced,
        hearing_impaired,
    })
}

/// The language token to save a download under: one the external
/// subtitle scanner recognises. Brazilian Portuguese is `pob` in
/// OpenSubtitles' and clients' lists but `pt-br` in the culture table.
fn file_language(os: &str) -> String {
    match three_letter(os).as_str() {
        "pob" => "pt-br".into(),
        other => other.to_owned(),
    }
}

#[derive(Default)]
struct Session {
    token: Option<String>,
    base: Option<String>,
}

/// An OpenSubtitles client. Cheap to clone.
#[derive(Clone)]
pub struct OpenSubtitles {
    creds: Option<Credentials>,
    http: reqwest::Client,
    base: String,
    session: Arc<Mutex<Session>>,
}

impl OpenSubtitles {
    /// A client; without credentials every call fails with
    /// [`OsError::NotConfigured`].
    #[must_use]
    pub fn new(creds: Option<Credentials>) -> Self {
        Self::with_base(creds, DEFAULT_BASE)
    }

    /// A client against another server (tests).
    #[must_use]
    pub fn with_base(creds: Option<Credentials>, base: &str) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("jellyfin-rs v", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self {
            creds: creds.filter(|c| !c.api_key.is_empty()),
            http,
            base: base.trim_end_matches('/').to_owned(),
            session: Arc::default(),
        }
    }

    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.creds.is_some()
    }

    fn creds(&self) -> Result<&Credentials, OsError> {
        self.creds.as_ref().ok_or(OsError::NotConfigured)
    }

    async fn check(resp: reqwest::Response) -> Result<Value, OsError> {
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let message = body["message"]
            .as_str()
            .or_else(|| body["errors"][0].as_str())
            .unwrap_or("")
            .to_owned();
        Err(OsError::Api {
            status: status.as_u16(),
            message,
        })
    }

    /// Log in once per process when a username is configured; the token
    /// lifts the anonymous download limit. Returns the token and the API
    /// host to use (VIP accounts get their own).
    async fn login(&self) -> Result<(Option<String>, String), OsError> {
        let creds = self.creds()?;
        let mut s = self.session.lock().await;
        if s.token.is_none()
            && let (Some(user), Some(pass)) = (&creds.username, &creds.password)
        {
            let resp = self
                .http
                .post(format!("{}/login", self.base))
                .header("Api-Key", &creds.api_key)
                .header(reqwest::header::ACCEPT, "application/json")
                .json(&serde_json::json!({ "username": user, "password": pass }))
                .send()
                .await?;
            let v = Self::check(resp).await?;
            s.token = v["token"].as_str().map(str::to_owned);
            s.base = v["base_url"]
                .as_str()
                .filter(|b| !b.is_empty() && self.base == DEFAULT_BASE)
                .map(|b| {
                    let host = b.trim_start_matches("https://").trim_end_matches('/');
                    format!("https://{host}/api/v1")
                });
        }
        Ok((
            s.token.clone(),
            s.base.clone().unwrap_or_else(|| self.base.clone()),
        ))
    }

    async fn forget_login(&self) {
        *self.session.lock().await = Session::default();
    }

    /// Search for subtitles.
    ///
    /// # Errors
    /// If not configured, the language is unknown, or the API fails.
    pub async fn search(&self, q: &Query) -> Result<Vec<RemoteSubtitle>, OsError> {
        let creds = self.creds()?;
        let lang = os_language(&q.language).ok_or_else(|| OsError::Api {
            status: 400,
            message: format!("unknown language {}", q.language),
        })?;
        let params = search_params(q, &lang);
        let resp = self
            .http
            .get(format!("{}/subtitles", self.base))
            .header("Api-Key", &creds.api_key)
            .header(reqwest::header::ACCEPT, "application/json")
            .query(&params)
            .send()
            .await?;
        let v = Self::check(resp).await?;
        Ok(parse_results(&v))
    }

    /// Download a result by the id [`search`](Self::search) gave it.
    ///
    /// # Errors
    /// If the id is malformed, the daily quota is used up, or the API
    /// fails.
    pub async fn download(&self, id: &str) -> Result<Downloaded, OsError> {
        let ParsedId {
            format,
            lang,
            file_id,
            forced,
            hearing_impaired,
        } = parse_id(id)?;
        let creds = self.creds()?;
        let mut retried = false;
        let link = loop {
            let (token, base) = self.login().await?;
            let mut req = self
                .http
                .post(format!("{base}/download"))
                .header("Api-Key", &creds.api_key)
                .header(reqwest::header::ACCEPT, "application/json")
                .json(&serde_json::json!({ "file_id": file_id }));
            if let Some(t) = &token {
                req = req.bearer_auth(t);
            }
            match Self::check(req.send().await?).await {
                Ok(v) => {
                    if let Some(left) = v["remaining"].as_i64() {
                        tracing::info!(remaining = left, "OpenSubtitles downloads left today");
                    }
                    break v["link"].as_str().unwrap_or_default().to_owned();
                }
                // An expired token: log in again once.
                Err(OsError::Api { status: 401, .. }) if token.is_some() && !retried => {
                    retried = true;
                    self.forget_login().await;
                }
                Err(e) => return Err(e),
            }
        };
        if link.is_empty() {
            return Err(OsError::Api {
                status: 502,
                message: "no download link".into(),
            });
        }
        let resp = self.http.get(&link).send().await?;
        if !resp.status().is_success() {
            return Err(OsError::Api {
                status: resp.status().as_u16(),
                message: "downloading the file".into(),
            });
        }
        let bytes = resp.bytes().await?.to_vec();
        Ok(Downloaded {
            bytes,
            format,
            three_letter_language: file_language(&lang),
            forced,
            hearing_impaired,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(os_language("eng").as_deref(), Some("en"));
        assert_eq!(os_language("ger").as_deref(), Some("de"));
        assert_eq!(os_language("deu").as_deref(), Some("de"));
        assert_eq!(os_language("pob").as_deref(), Some("pt-br"));
        assert_eq!(three_letter("en"), "eng");
        assert_eq!(three_letter("pt-br"), "pob");
    }

    #[test]
    fn params_are_sorted_and_trimmed() {
        let q = Query {
            language: "eng".into(),
            is_episode: true,
            name: "Pilot".into(),
            series_imdb_id: Some("tt0903747".into()),
            season: Some(1),
            episode: Some(2),
            moviehash: Some("8e245d9679d31e12".into()),
            ..Query::default()
        };
        let p = search_params(&q, "en");
        let keys: Vec<&str> = p.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            keys,
            [
                "episode_number",
                "languages",
                "moviehash",
                "parent_imdb_id",
                "season_number",
                "type"
            ]
        );
        assert!(p.contains(&("parent_imdb_id", "903747".into())));

        let m = Query {
            language: "eng".into(),
            name: "Some Movie".into(),
            year: Some(1999),
            ..Query::default()
        };
        let p = search_params(&m, "en");
        assert!(p.contains(&("query", "some movie".into())));
        assert!(p.contains(&("year", "1999".into())));
    }

    #[test]
    fn results_and_ids() {
        let v = serde_json::json!({"data": [
            {"id": "1", "attributes": {"language": "en", "download_count": 10, "format": "srt",
              "files": [{"file_id": 111, "file_name": "a.srt"}], "release": "A"}},
            {"id": "2", "attributes": {"language": "en", "download_count": 5,
              "moviehash_match": true, "hearing_impaired": true,
              "files": [{"file_id": 222, "file_name": "b.srt"}]}},
            {"id": "3", "attributes": {"language": "pt-br", "download_count": 900,
              "machine_translated": true, "files": [{"file_id": 333}], "release": "C"}}
        ]});
        let r = parse_results(&v);
        assert_eq!(r.len(), 3);
        // The hash match first, machine translations last.
        assert_eq!(r[0].id, "opensubtitles_srt_h-en-222");
        assert!(r[0].is_hash_match && r[0].hearing_impaired);
        assert_eq!(r[1].name, "a.srt");
        assert_eq!(r[2].three_letter_language, "pob");
        assert_eq!(r[2].name, "C");
        assert_eq!(
            parse_id("opensubtitles_srt-pt-br-333").unwrap(),
            ParsedId {
                format: "srt".into(),
                lang: "pt-br".into(),
                file_id: 333,
                forced: false,
                hearing_impaired: false
            }
        );
        let flagged = parse_id("opensubtitles_ass_f_h-en-7").unwrap();
        assert!(flagged.forced && flagged.hearing_impaired);
        assert_eq!(flagged.format, "ass");
        assert!(parse_id("opensubtitles_srt_x-en-1").is_err());
        assert_eq!(file_language("pt-br"), "pt-br");
        assert_eq!(file_language("en"), "eng");
        assert!(parse_id("opensubtitles_../x-en-1").is_err());
        assert!(parse_id("other_srt-en-1").is_err());
        let j = serde_json::to_value(&r[0]).unwrap();
        assert_eq!(j["ThreeLetterISOLanguageName"], "eng");
        assert_eq!(j["ProviderName"], "Open Subtitles");
    }

    #[tokio::test]
    async fn hash_matches_reference() {
        // The reference value for a file of 131072 zero bytes is its size.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("z.bin");
        std::fs::write(&p, vec![0u8; 131_072]).unwrap();
        assert_eq!(moviehash(&p).await.unwrap(), "0000000000020000");
        let mut data = vec![0u8; 131_072];
        data[0] = 1;
        data[131_071] = 0x80;
        std::fs::write(&p, &data).unwrap();
        // size + 1 + (0x80 << 56)
        assert_eq!(moviehash(&p).await.unwrap(), "8000000000020001");
        std::fs::write(&p, b"tiny").unwrap();
        assert!(moviehash(&p).await.is_err());
    }

    #[tokio::test]
    async fn unconfigured() {
        let c = OpenSubtitles::new(None);
        assert!(!c.is_configured());
        assert!(matches!(
            c.search(&Query::default()).await,
            Err(OsError::NotConfigured)
        ));
    }

    /// A one-thread fake of the API: answers by request path, records
    /// requests.
    async fn fake_api() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (b, l) = (base.clone(), log.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = vec![0u8; 65536];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let line = req.lines().next().unwrap_or_default().to_owned();
                l.lock().unwrap().push(req.clone());
                let body = if line.starts_with("POST /login") {
                    r#"{"token":"tok123","base_url":"api.opensubtitles.com"}"#.to_owned()
                } else if line.starts_with("GET /subtitles?") {
                    r#"{"data":[{"id":"1","attributes":{"language":"en","download_count":3,
                       "files":[{"file_id":42,"file_name":"Show.S01E02.srt"}]}}]}"#
                        .to_owned()
                } else if line.starts_with("POST /download") {
                    format!(r#"{{"link":"{b}/file/42","file_name":"x.srt","remaining":19}}"#)
                } else if line.starts_with("GET /file/42") {
                    "1\n00:00:01,000 --> 00:00:02,000\nHi\n".to_owned()
                } else {
                    String::new()
                };
                let status = if body.is_empty() {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        (base, log)
    }

    #[tokio::test]
    async fn search_then_download_with_login() {
        let (base, log) = fake_api().await;
        let c = OpenSubtitles::with_base(
            Some(Credentials {
                api_key: "KEY".into(),
                username: Some("me".into()),
                password: Some("pw".into()),
            }),
            &base,
        );
        let found = c
            .search(&Query {
                language: "eng".into(),
                is_episode: true,
                series_imdb_id: Some("tt0903747".into()),
                season: Some(1),
                episode: Some(2),
                ..Query::default()
            })
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "opensubtitles_srt-en-42");
        let d = c.download(&found[0].id).await.unwrap();
        assert_eq!(d.three_letter_language, "eng");
        assert_eq!(d.format, "srt");
        assert!(String::from_utf8(d.bytes).unwrap().contains("Hi"));

        let reqs = log.lock().unwrap().clone();
        let search = reqs
            .iter()
            .find(|r| r.starts_with("GET /subtitles?"))
            .unwrap();
        assert!(search.starts_with(
            "GET /subtitles?episode_number=2&languages=en&parent_imdb_id=903747&season_number=1&type=episode "
        ));
        assert!(search.to_ascii_lowercase().contains("api-key: key"));
        let dl = reqs
            .iter()
            .find(|r| r.starts_with("POST /download"))
            .unwrap();
        assert!(
            dl.to_ascii_lowercase()
                .contains("authorization: bearer tok123")
        );
        assert!(dl.contains(r#""file_id":42"#));
    }
}
