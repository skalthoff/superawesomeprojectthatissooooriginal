//! LRCLIB's database dump: the whole LRCLIB database (every synced and
//! plain lyric, with its track, artist, album and duration) as one SQLite
//! file, published now and then at <https://lrclib.net/db-dumps>.
//!
//! With a copy on disk, lyrics are matched locally, the same way LRCLIB's
//! `/api/get` matches them (names normalised the way LRCLIB stores them,
//! duration within two seconds), and the website is only asked about
//! tracks the dump doesn't have.
//!
//! The dump's tables (LRCLIB's `core/migrations/01-initial`):
//! `tracks (id, name, name_lower, artist_name, artist_name_lower,
//! album_name, album_name_lower, duration, last_lyrics_id, ..)` and
//! `lyrics (id, plain_lyrics, synced_lyrics, track_id, instrumental, ..)`.
//! A track's id is the same id the LRCLIB API answers with.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::lrclib::Record;

/// LRCLIB's own rule for `/api/get`: durations within two seconds match.
const DURATION_SLACK: f64 = 2.0;
/// Candidates read per name pair; real ones number a handful.
const CANDIDATES: i64 = 200;
/// The index this server adds to a dump, so a lookup is one index probe.
const INDEX: &str = "jfrs_tracks_name_artist";
/// The extension of an unpacked dump.
const EXT: &str = "sqlite3";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("LRCLIB dump: {0}")]
    Db(#[from] sqlx::Error),
    #[error("LRCLIB dump: {0}")]
    Io(#[from] std::io::Error),
    #[error("LRCLIB dump download: {0}")]
    Http(#[from] reqwest::Error),
    #[error("LRCLIB dump: {0}")]
    Invalid(String),
    #[error("stopped")]
    Cancelled,
}

// ---- Names --------------------------------------------------------------

/// A name as LRCLIB stores it in its `*_lower` columns (its
/// `prepare_input`): accents dropped, lower case, punctuation turned into
/// spaces, apostrophes removed, runs of spaces collapsed.
#[must_use]
pub fn normalize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.nfkd().filter(|c| !is_combining_mark(*c)) {
        match c {
            '\'' | '\u{2019}' => {}
            '`' | '~' | '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '(' | ')' | '_' | '|'
            | '+' | '-' | '=' | '?' | ';' | ':' | '"' | ',' | '.' | '<' | '>' | '{' | '}' | '['
            | ']' | '\\' | '/' | '\0' | '\n' => out.push(' '),
            c => out.extend(c.to_lowercase()),
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        // Punctuation-only names are kept as they are, as LRCLIB does.
        input.trim().to_lowercase()
    } else {
        collapsed
    }
}

/// Words in a trailing `(..)`, `[..]` or ` - ..` part of a title that mark
/// a release variant rather than a different song.
const VARIANT_WORDS: &[&str] = &[
    "remaster",
    "remastered",
    "deluxe",
    "bonus",
    "mono",
    "stereo",
    "explicit",
    "clean",
    "version",
    "edit",
    "feat",
    "ft",
    "featuring",
    "with",
    "single",
    "album",
    "anniversary",
];

/// The title without one trailing release-variant part, if it has one:
/// "Help! (Remastered 2009)" -> "Help!", "Song - 2011 Remaster" -> "Song".
fn strip_variant(title: &str) -> Option<String> {
    let t = title.trim_end();
    let cut = if let Some(open) = t
        .strip_suffix(')')
        .and_then(|s| s.rfind('('))
        .or_else(|| t.strip_suffix(']').and_then(|s| s.rfind('[')))
    {
        Some(open)
    } else {
        t.rfind(" - ")
    }?;
    let tail = normalize(&t[cut..]);
    let variant = tail.split(' ').any(|w| VARIANT_WORDS.contains(&w));
    let head = t[..cut].trim_end();
    (variant && !head.is_empty()).then(|| head.to_owned())
}

/// The normalised titles to try, most exact first.
#[must_use]
pub fn title_keys(title: &str) -> Vec<String> {
    let mut out = vec![normalize(title)];
    let mut t = title.to_owned();
    while let Some(shorter) = strip_variant(&t) {
        let k = normalize(&shorter);
        if !out.contains(&k) {
            out.push(k);
        }
        t = shorter;
    }
    out
}

/// The normalised artist names to try: all of a track's artists joined
/// (as LRCLIB usually has them), then each one, then the first one cut at
/// "feat."; at most eight.
#[must_use]
pub fn artist_keys(artists: &[String]) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    if artists.len() > 1 {
        raw.push(artists.join(", "));
        raw.push(artists.join(" & "));
    }
    raw.extend(artists.iter().cloned());
    if let Some(first) = artists.first() {
        let lower = first.to_lowercase();
        for sep in [
            " feat. ",
            " feat ",
            " ft. ",
            " featuring ",
            " & ",
            ", ",
            " x ",
            " and ",
        ] {
            if let Some(at) = lower.find(sep) {
                raw.push(first[..at].to_owned());
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    for k in raw.iter().map(|a| normalize(a)).filter(|k| !k.is_empty()) {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out.truncate(8);
    out
}

// ---- Lookups ------------------------------------------------------------

/// What a track is matched by.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    /// The track's artists, then its album artists; any may match.
    pub artists: Vec<String>,
    pub title: String,
    pub album: Option<String>,
    /// Seconds.
    pub seconds: Option<f64>,
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: i64,
    name: Option<String>,
    artist_name: Option<String>,
    album_name: Option<String>,
    album_name_lower: Option<String>,
    duration: Option<f64>,
    instrumental: Option<bool>,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

impl Row {
    fn record(self) -> Record {
        Record {
            id: self.id,
            track_name: self.name,
            artist_name: self.artist_name,
            album_name: self.album_name,
            duration: self.duration,
            instrumental: self.instrumental.unwrap_or(false),
            plain_lyrics: self.plain_lyrics,
            synced_lyrics: self.synced_lyrics,
        }
    }
}

const SELECT: &str = "SELECT t.id, t.name, t.artist_name, t.album_name, t.album_name_lower,
        t.duration, l.instrumental, l.plain_lyrics, l.synced_lyrics
    FROM tracks t JOIN lyrics l ON l.id = t.last_lyrics_id";

/// The best of `rows` for `album` and `seconds`, as LRCLIB would pick:
/// the duration must be within two seconds (when both are known); then the
/// same album wins, then synced over plain over instrumental, then the
/// closest duration. A track with no duration only matches one with no
/// album clash.
fn best(rows: Vec<Row>, album: Option<&str>, seconds: Option<f64>) -> Option<Record> {
    let album = album.map(normalize).filter(|a| !a.is_empty());
    rows.into_iter()
        .filter_map(|r| {
            let off = match (seconds, r.duration) {
                (Some(a), Some(b)) => (a - b).abs(),
                _ => 0.0,
            };
            if off > DURATION_SLACK {
                return None;
            }
            let same_album = album.is_some() && r.album_name_lower.as_deref() == album.as_deref();
            if seconds.is_none() && album.is_some() && !same_album {
                return None;
            }
            let rec = r.record();
            let kind = if has_text(rec.synced_lyrics.as_deref()) {
                3
            } else if has_text(rec.plain_lyrics.as_deref()) {
                2
            } else if rec.instrumental {
                1
            } else {
                0
            };
            (kind > 0).then_some((same_album, kind, off, rec))
        })
        .max_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(b.2.total_cmp(&a.2)))
        .map(|(_, _, _, r)| r)
}

fn has_text(s: Option<&str>) -> bool {
    s.is_some_and(|s| !s.trim().is_empty())
}

/// An unpacked dump, open read-only.
#[derive(Debug, Clone)]
pub struct Dump {
    pool: SqlitePool,
    path: PathBuf,
    /// When this file was put in place: lookups that missed before then
    /// are worth trying again.
    pub installed: DateTime<Utc>,
}

impl Dump {
    /// Open an unpacked dump. It is never written to while open.
    pub async fn open(path: &Path) -> Result<Self, Error> {
        let opts = SqliteConnectOptions::from_str("sqlite://")?
            .filename(path)
            .read_only(true)
            .immutable(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        let tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('tracks', 'lyrics')",
        )
        .fetch_one(&pool)
        .await?;
        if tables != 2 {
            pool.close().await;
            return Err(Error::Invalid(format!(
                "{} has no tracks and lyrics tables",
                path.display()
            )));
        }
        if !has_index(&pool).await? {
            tracing::warn!(
                path = %path.display(),
                "LRCLIB dump has no name+artist index yet; lookups are slow until the refresh task adds it"
            );
        }
        let installed = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(|_| Utc::now());
        Ok(Self {
            pool,
            path: path.to_owned(),
            installed,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the dump has this server's lookup index.
    pub async fn indexed(&self) -> bool {
        has_index(&self.pool).await.unwrap_or(false)
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    async fn candidates(&self, title: &str, artist: &str) -> Result<Vec<Row>, Error> {
        Ok(sqlx::query_as(&format!(
            "{SELECT} WHERE t.name_lower = ? AND t.artist_name_lower = ? LIMIT {CANDIDATES}"
        ))
        .bind(title)
        .bind(artist)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The lyrics for one track, or `None` when the dump has nothing that
    /// matches. An instrumental match comes back with no text.
    pub async fn lookup(&self, q: &Query) -> Result<Option<Record>, Error> {
        let artists = artist_keys(&q.artists);
        for title in title_keys(&q.title) {
            for artist in &artists {
                let rows = self.candidates(&title, artist).await?;
                if let Some(r) = best(rows, q.album.as_deref(), q.seconds) {
                    return Ok(Some(r));
                }
            }
        }
        Ok(None)
    }

    /// Every record with lyrics for an artist and title, best first (for
    /// the dashboard's lyrics search).
    pub async fn search(&self, artists: &[String], title: &str) -> Result<Vec<Record>, Error> {
        let mut out: Vec<Record> = Vec::new();
        for t in title_keys(title) {
            for a in artist_keys(artists) {
                for r in self.candidates(&t, &a).await? {
                    let r = r.record();
                    if r.content().is_some() && !out.iter().any(|o| o.id == r.id) {
                        out.push(r);
                    }
                }
            }
        }
        out.sort_by_key(|r| !has_text(r.synced_lyrics.as_deref()));
        Ok(out)
    }

    /// One record by LRCLIB track id.
    pub async fn by_id(&self, id: i64) -> Result<Option<Record>, Error> {
        let row: Option<Row> = sqlx::query_as(&format!("{SELECT} WHERE t.id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Row::record))
    }
}

async fn has_index(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?")
            .bind(INDEX)
            .fetch_one(pool)
            .await?;
    Ok(n > 0)
}

/// Make an unpacked dump ready for lookups: rollback journal instead of
/// WAL (so it opens read-only with nothing beside it), and a name+artist
/// index. Takes a few minutes the first time; instant after. The file's
/// modification time (when the dump was put in place) is kept.
pub async fn prepare(path: &Path) -> Result<(), Error> {
    let modified = std::fs::metadata(path)?.modified()?;
    let opts = SqliteConnectOptions::from_str("sqlite://")?
        .filename(path)
        .create_if_missing(false)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    let result = async {
        if !has_index(&pool).await? {
            tracing::info!(path = %path.display(), "indexing LRCLIB dump");
            sqlx::query(&format!(
                "CREATE INDEX IF NOT EXISTS {INDEX} ON tracks (name_lower, artist_name_lower)"
            ))
            .execute(&pool)
            .await?;
        }
        Ok::<_, sqlx::Error>(())
    }
    .await;
    pool.close().await;
    result?;
    std::fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(modified)?;
    Ok(())
}

// ---- Files on disk ------------------------------------------------------

/// The dump in use in `dir`: the newest unpacked one (file names carry the
/// dump's date, so the last by name). A dump unpacked there by hand counts.
#[must_use]
pub fn current(dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == EXT) && p.is_file())
        .collect();
    found.sort();
    found.pop()
}

/// Delete every unpacked dump in `dir` except `keep`, and download
/// leftovers. A partial download (`.gz.part`) is only deleted when
/// `latest` (the newest published file name) is known and it is for an
/// older file, so an interrupted download of the newest one can resume.
pub fn remove_others(dir: &Path, keep: &Path, latest: Option<&str>) -> std::io::Result<u64> {
    let mut freed = 0;
    for e in std::fs::read_dir(dir)?.filter_map(Result::ok) {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let stale = if name.ends_with(".gz.part") {
            latest.is_some_and(|l| !name.starts_with(l))
        } else {
            name.ends_with(".gz")
                || name.ends_with(&format!(".{EXT}.part"))
                || p.extension().is_some_and(|x| x == EXT)
        };
        if stale && p != keep && p.is_file() {
            freed += e.metadata().map(|m| m.len()).unwrap_or(0);
            std::fs::remove_file(&p)?;
        }
    }
    Ok(freed)
}

// ---- Downloads ----------------------------------------------------------

/// A dump on offer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Published {
    /// File name, such as `lrclib-db-dump-20261119T035719Z.sqlite3.gz`.
    pub key: String,
    /// Bytes (compressed).
    pub size: u64,
    #[serde(default)]
    pub uploaded: Option<String>,
}

impl Published {
    /// The unpacked file's name.
    #[must_use]
    pub fn unpacked_name(&self) -> String {
        let stem = self.key.strip_suffix(".gz").unwrap_or(&self.key);
        if Path::new(stem).extension().is_some_and(|e| e == EXT) {
            stem.to_owned()
        } else {
            format!("{stem}.{EXT}")
        }
    }
}

#[derive(Deserialize)]
struct Listing {
    #[serde(default)]
    objects: Vec<Published>,
}

/// A client for downloading dumps: no overall timeout (a dump is tens of
/// GB), and no transparent gunzip (the file is fetched as stored, so a
/// broken download can resume where it stopped).
pub fn http_client() -> Result<reqwest::Client, Error> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("jellyfin-rs/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(120))
        .no_gzip()
        .build()?)
}

/// The newest published dump.
pub async fn latest(http: &reqwest::Client, list_url: &str) -> Result<Option<Published>, Error> {
    let listing: Listing = http
        .get(list_url)
        .timeout(Duration::from_secs(60))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(newest(listing.objects))
}

/// The newest dump file in a listing (names carry the date).
fn newest(objects: Vec<Published>) -> Option<Published> {
    objects
        .into_iter()
        .filter(|o| o.key.ends_with(".sqlite3.gz") && !o.key.contains('/'))
        .max_by(|a, b| a.key.cmp(&b.key))
}

/// Download `dump` into `dir` (as `<key>`), resuming a `<key>.part` left by
/// an earlier try. `progress` gets the fraction done, 0 to 1.
pub async fn download(
    http: &reqwest::Client,
    base_url: &str,
    dump: &Published,
    dir: &Path,
    progress: &(dyn Fn(f64) + Sync),
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<PathBuf, Error> {
    use tokio::io::AsyncWriteExt;

    let done = dir.join(&dump.key);
    if std::fs::metadata(&done).is_ok_and(|m| m.len() == dump.size) {
        return Ok(done);
    }
    let part = dir.join(format!("{}.part", dump.key));
    let url = format!("{}/{}", base_url.trim_end_matches('/'), dump.key);
    let mut failures = 0u32;
    loop {
        let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if have >= dump.size {
            break;
        }
        let attempt = async {
            let resp = http
                .get(&url)
                .header(reqwest::header::RANGE, format!("bytes={have}-"))
                .send()
                .await?
                .error_for_status()?;
            let resumed = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(resumed)
                .truncate(!resumed)
                .open(&part)
                .await?;
            let mut at = if resumed { have } else { 0 };
            let mut resp = resp;
            while let Some(chunk) = resp.chunk().await? {
                if cancelled() {
                    file.flush().await?;
                    return Err(Error::Cancelled);
                }
                file.write_all(&chunk).await?;
                at += chunk.len() as u64;
                #[allow(clippy::cast_precision_loss)]
                progress(at as f64 / dump.size.max(1) as f64);
            }
            file.flush().await?;
            Ok::<_, Error>(())
        }
        .await;
        match attempt {
            Ok(()) => failures = 0,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                failures += 1;
                if failures > 8 {
                    return Err(e);
                }
                tracing::warn!(error = %e, failures, "LRCLIB dump download interrupted; resuming");
                tokio::time::sleep(Duration::from_secs(u64::from(failures) * 15)).await;
            }
        }
    }
    let got = std::fs::metadata(&part)?.len();
    if got != dump.size {
        std::fs::remove_file(&part)?;
        return Err(Error::Invalid(format!(
            "downloaded {got} bytes of {}, expected exactly {}",
            dump.key, dump.size
        )));
    }
    std::fs::rename(&part, &done)?;
    Ok(done)
}

/// Unpack `gz` to `out` (via `out.part`). Blocking: run it off the async
/// threads. gzip's own checksum catches a damaged download.
pub fn unpack(
    gz: &Path,
    out: &Path,
    progress: &dyn Fn(f64),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Error> {
    use std::io::{BufReader, BufWriter, Read, Write};

    struct Counting<'a, R> {
        inner: R,
        read: u64,
        total: u64,
        progress: &'a dyn Fn(f64),
        cancelled: &'a dyn Fn() -> bool,
    }
    impl<R: Read> Read for Counting<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if (self.cancelled)() {
                // Not `Interrupted`: `io::copy` retries that forever.
                return Err(std::io::Error::other("stopped"));
            }
            let n = self.inner.read(buf)?;
            let before = self.read >> 26;
            self.read += n as u64;
            if self.read >> 26 != before {
                #[allow(clippy::cast_precision_loss)]
                (self.progress)(self.read as f64 / self.total.max(1) as f64);
            }
            Ok(n)
        }
    }

    let total = std::fs::metadata(gz)?.len();
    let src = Counting {
        inner: BufReader::with_capacity(1 << 20, std::fs::File::open(gz)?),
        read: 0,
        total,
        progress,
        cancelled,
    };
    let part = out.with_extension(format!("{EXT}.part"));
    let result = (|| {
        let mut dec = flate2::read::MultiGzDecoder::new(src);
        let mut dst = BufWriter::with_capacity(1 << 20, std::fs::File::create(&part)?);
        std::io::copy(&mut dec, &mut dst)?;
        dst.flush()?;
        dst.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok::<_, std::io::Error>(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(if cancelled() {
            Error::Cancelled
        } else {
            e.into()
        });
    }
    std::fs::rename(&part, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_like_lrclib() {
        assert_eq!(normalize("Don't Stop!"), "dont stop");
        assert_eq!(normalize("AC/DC"), "ac dc");
        assert_eq!(normalize("Beyoncé"), "beyonce");
        assert_eq!(normalize("  Sigur   Rós "), "sigur ros");
        assert_eq!(normalize("?"), "?");
        assert_eq!(normalize("Mötley Crüe & Friends"), "motley crue friends");
    }

    #[test]
    fn title_variants() {
        assert_eq!(
            title_keys("Help! (Remastered 2009)"),
            vec!["help remastered 2009", "help"]
        );
        assert_eq!(
            title_keys("Song - 2011 Remaster"),
            vec!["song 2011 remaster", "song"]
        );
        assert_eq!(title_keys("Intro (Reprise)"), vec!["intro reprise"]);
        assert_eq!(
            title_keys("Hey [feat. X] (Deluxe Edition)"),
            vec!["hey feat x deluxe edition", "hey feat x", "hey"]
        );
        assert_eq!(title_keys("Up - Down"), vec!["up down"]);
    }

    #[test]
    fn artist_variants() {
        let a = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(artist_keys(&a(&["Daft Punk"])), vec!["daft punk"]);
        assert_eq!(
            artist_keys(&a(&["Calvin Harris feat. Rihanna"])),
            vec!["calvin harris feat rihanna", "calvin harris"]
        );
        assert_eq!(
            artist_keys(&a(&["Simon", "Garfunkel"])),
            vec!["simon garfunkel", "simon", "garfunkel"]
        );
    }

    fn row(id: i64, album: &str, dur: f64, synced: Option<&str>, plain: Option<&str>) -> Row {
        Row {
            id,
            name: Some("t".into()),
            artist_name: Some("a".into()),
            album_name: Some(album.into()),
            album_name_lower: Some(normalize(album)),
            duration: Some(dur),
            instrumental: Some(synced.is_none() && plain.is_none()),
            plain_lyrics: plain.map(Into::into),
            synced_lyrics: synced.map(Into::into),
        }
    }

    #[test]
    fn picks_like_lrclib() {
        // Too far off in duration: no match.
        assert!(best(vec![row(1, "A", 200.0, Some("x"), None)], None, Some(203.0)).is_none());
        // Same album wins over synced elsewhere.
        let r = best(
            vec![
                row(1, "Other", 200.0, Some("[00:01]x"), None),
                row(2, "Album", 201.0, None, Some("x")),
            ],
            Some("album"),
            Some(200.0),
        )
        .unwrap();
        assert_eq!(r.id, 2);
        // Synced beats plain; then closest duration.
        let r = best(
            vec![
                row(1, "A", 200.0, None, Some("x")),
                row(2, "A", 201.5, Some("[00:01]x"), None),
                row(3, "A", 200.5, Some("[00:01]x"), None),
            ],
            None,
            Some(200.0),
        )
        .unwrap();
        assert_eq!(r.id, 3);
        // Without a duration, an album clash doesn't match.
        assert!(best(vec![row(1, "B", 200.0, Some("x"), None)], Some("A"), None).is_none());
    }

    async fn sample(dir: &Path) -> PathBuf {
        let path = dir.join("lrclib-db-dump-20261119T035719Z.sqlite3");
        let opts = SqliteConnectOptions::from_str("sqlite://")
            .unwrap()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let pool = SqlitePool::connect_with(opts).await.unwrap();
        for sql in [
            "CREATE TABLE tracks (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_lower TEXT,
               artist_name TEXT, artist_name_lower TEXT, album_name TEXT, album_name_lower TEXT,
               duration FLOAT, last_lyrics_id INTEGER, created_at DATETIME, updated_at DATETIME)",
            "CREATE TABLE lyrics (id INTEGER PRIMARY KEY AUTOINCREMENT, plain_lyrics TEXT,
               synced_lyrics TEXT, track_id INTEGER, has_plain_lyrics BOOLEAN,
               has_synced_lyrics BOOLEAN, instrumental BOOLEAN, source TEXT,
               created_at DATETIME, updated_at DATETIME)",
            "INSERT INTO tracks VALUES (7, 'Help!', 'help', 'The Beatles', 'the beatles', 'Help!', 'help', 138.0, 70, NULL, NULL)",
            "INSERT INTO lyrics VALUES (69, NULL, NULL, 7, 1, 0, 0, NULL, NULL, NULL)",
            "INSERT INTO lyrics VALUES (70, 'Help, I need somebody', '[00:01.00]Help, I need somebody', 7, 1, 1, 0, NULL, NULL, NULL)",
            "INSERT INTO tracks VALUES (8, 'Flim', 'flim', 'Aphex Twin', 'aphex twin', 'Come to Daddy', 'come to daddy', 177.0, 71, NULL, NULL)",
            "INSERT INTO lyrics VALUES (71, NULL, NULL, 8, 0, 0, 1, NULL, NULL, NULL)",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        pool.close().await;
        path
    }

    #[tokio::test]
    async fn looks_up_a_dump() {
        let dir = tempfile::tempdir().unwrap();
        let path = sample(dir.path()).await;
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        prepare(&path).await.unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
        prepare(&path).await.unwrap();
        assert_eq!(current(dir.path()).as_deref(), Some(path.as_path()));
        let dump = Dump::open(&path).await.unwrap();
        assert!(has_index(&dump.pool).await.unwrap());

        let q = Query {
            artists: vec!["The Beatles".into()],
            title: "Help! (Remastered 2009)".into(),
            album: Some("Help! (Remastered)".into()),
            seconds: Some(139.2),
        };
        let r = dump.lookup(&q).await.unwrap().unwrap();
        assert_eq!(r.id, 7);
        assert_eq!(r.content(), Some("[00:01.00]Help, I need somebody"));

        // Instrumental: a match with no text.
        let q = Query {
            artists: vec!["Aphex Twin".into()],
            title: "Flim".into(),
            album: None,
            seconds: Some(177.4),
        };
        let r = dump.lookup(&q).await.unwrap().unwrap();
        assert!(r.instrumental && r.content().is_none());

        let q = Query {
            artists: vec!["Nobody".into()],
            title: "Help!".into(),
            album: None,
            seconds: None,
        };
        assert!(dump.lookup(&q).await.unwrap().is_none());

        assert_eq!(dump.by_id(7).await.unwrap().unwrap().id, 7);
        assert!(dump.by_id(99).await.unwrap().is_none());
        let found = dump.search(&["the beatles".into()], "help").await.unwrap();
        assert_eq!(found.len(), 1);
        dump.close().await;
    }

    fn out_gz(dir: &Path) -> PathBuf {
        use std::io::Write;
        let gz = dir.join("other.gz");
        let mut enc = flate2::write::GzEncoder::new(
            std::fs::File::create(&gz).unwrap(),
            flate2::Compression::fast(),
        );
        enc.write_all(&[1u8; 1000]).unwrap();
        enc.finish().unwrap();
        gz
    }

    #[test]
    fn unpacks_and_cleans_up() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let gz = dir
            .path()
            .join("lrclib-db-dump-20261201T000000Z.sqlite3.gz");
        let mut enc = flate2::write::GzEncoder::new(
            std::fs::File::create(&gz).unwrap(),
            flate2::Compression::fast(),
        );
        enc.write_all(&vec![7u8; 300_000]).unwrap();
        enc.finish().unwrap();
        let p = Published {
            key: "lrclib-db-dump-20261201T000000Z.sqlite3.gz".into(),
            size: 1,
            uploaded: None,
        };
        let out = dir.path().join(p.unpacked_name());
        assert!(out.ends_with("lrclib-db-dump-20261201T000000Z.sqlite3"));
        unpack(&gz, &out, &|_| {}, &|| false).unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 300_000);

        let old = dir.path().join("lrclib-db-dump-20250101T000000Z.sqlite3");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"keep").unwrap();
        let resume = dir
            .path()
            .join("lrclib-db-dump-20261219T000000Z.sqlite3.gz.part");
        let stale = dir
            .path()
            .join("lrclib-db-dump-20261101T000000Z.sqlite3.gz.part");
        std::fs::write(&resume, b"half").unwrap();
        std::fs::write(&stale, b"half").unwrap();
        assert_eq!(current(dir.path()).as_deref(), Some(out.as_path()));
        remove_others(dir.path(), &out, None).unwrap();
        assert!(!old.exists() && !gz.exists() && out.exists());
        assert!(dir.path().join("notes.txt").exists() && resume.exists() && stale.exists());
        remove_others(
            dir.path(),
            &out,
            Some("lrclib-db-dump-20261219T000000Z.sqlite3.gz"),
        )
        .unwrap();
        assert!(resume.exists() && !stale.exists());

        // Stopping part-way returns at once and leaves nothing behind.
        let stopped = dir.path().join("stopped.sqlite3");
        assert!(matches!(
            unpack(&out_gz(dir.path()), &stopped, &|_| {}, &|| true),
            Err(Error::Cancelled)
        ));
        assert!(!stopped.exists() && !dir.path().join("stopped.sqlite3.part").exists());

        // A damaged file fails and leaves nothing behind.
        std::fs::write(&gz, b"\x1f\x8bnot really gzip").unwrap();
        let bad = dir.path().join("bad.sqlite3");
        assert!(unpack(&gz, &bad, &|_| {}, &|| false).is_err());
        assert!(!bad.exists() && !dir.path().join("bad.sqlite3.part").exists());
    }

    #[test]
    fn picks_the_newest_listing() {
        let l: Listing = serde_json::from_str(
            r#"{"objects":[
                {"key":"lrclib-db-dump-20261019T035719Z.sqlite3.gz","size":5,"uploaded":"x"},
                {"key":"lrclib-db-dump-20261119T035719Z.sqlite3.gz","size":64325951597},
                {"key":"other/thing.sqlite3.gz","size":1}
            ],"truncated":false}"#,
        )
        .unwrap();
        let newest = newest(l.objects).unwrap();
        assert_eq!(newest.size, 64_325_951_597);
    }
}
