//! SQLite storage for jellyfin-rs.
//!
//! All SQL lives in this crate. Callers get typed functions, never a raw
//! connection, so the schema can change without touching the API layer.

mod activity;
mod collections;
mod edit;
mod features;
mod images;
mod import;
mod items;
mod libraries;
mod library_tasks;
mod listenbrainz;
mod lyrics;
mod music;
mod name_images;
mod names;
mod personal_mixes;
mod play_events;
mod playlists;
mod recommend;
mod refresh;
mod remote;
#[cfg(test)]
mod scale_tests;
mod segments;
mod sessions;
mod settings;
mod shares;
mod streaming;
mod trickplay;
mod user_data;
mod users;

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

pub use activity::{Activity, ActivityQuery, ActivitySort, NewActivity};
pub use collections::collections_folder_id;
pub use edit::{EditField, EditValue, ItemEdit};
pub use features::EmbedTarget;
pub use images::{NewImage, allows_multiple};
pub use import::{ImportedSession, ImportedUser};
pub use items::{ExtraFilter, Item, ItemQuery, ItemSort, LinkedFilter};
pub use libraries::{LibraryRecord, ScanStats, library_id_for_name};
pub use library_tasks::LoudnessTarget;
pub use listenbrainz::LbKind;
pub use lyrics::StoredLyrics;
pub use music::{
    AlbumTrackRow, AlbumUpdate, ArtTarget, Link, LinkType, LyricRow, TagTarget, TrackTagResult,
    TrackUpdate,
};
pub use names::{NameQuery, name_id, year_id};
pub use personal_mixes::GeneratedPlaylist;
pub use play_events::{Play, PlayEvent, PlayEventKind, PlaybackSoFar};
pub use playlists::{NewPlaylist, NewPlaylistEntry, PlaylistInfo, playlists_folder_id};
pub use recommend::{RecEvent, RecItem, RecUserData};
pub use refresh::{ImageRecord, MetadataUpdate, ProbeTarget, RefreshTarget, StoredImage};
pub use remote::{RemoteMode, RemoteStatus, RemoteTarget};
pub use segments::SegmentCandidate;
pub use sessions::{NewSession, Session};
pub use settings::ServerSettings;
pub use shares::Share;
pub use streaming::{AudioMatchRow, StoredMatch, StreamingAccount, StreamingLinkRequest, TasteRow};
pub use trickplay::{TrickplayCandidate, TrickplayInfo, TrickplayScope};
pub use user_data::{
    EpisodeCounts, MAX_RESUME_PCT, MIN_RESUME_DURATION_SECONDS, MIN_RESUME_PCT, PlaybackStop,
    UserData, WatchRow,
};
pub use users::User;

/// Errors from the storage layer.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("stored JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("could not create data directory: {0}")]
    Io(#[from] std::io::Error),
    #[error("a user with that name already exists")]
    DuplicateName,
}

pub type Result<T, E = DbError> = std::result::Result<T, E>;

/// Handle to the database. Cheap to clone.
#[derive(Clone)]
pub struct Db {
    pool: SqlitePool,
    /// Sessions whose last-used time is being written, so each has at
    /// most one write waiting.
    touching: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl Db {
    /// Open (creating if needed) the database file and apply migrations.
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(30))
            // Rows cross from SQLite's worker thread in batches; the default
            // of 50 makes reading a big table mostly thread hand-offs.
            .row_buffer_size(1024)
            // 16 MiB of pages per connection, up from 2: library pages and
            // name lists stay in memory between requests.
            .pragma("cache_size", "-16384")
            // Keep the planner's statistics current as the library grows.
            .optimize_on_close(true, 400);
        Self::connect(options, 8).await
    }

    /// An in-memory database, for tests.
    pub async fn open_in_memory() -> Result<Self> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        // A single connection: each in-memory connection is its own database.
        Self::connect(options, 1).await
    }

    async fn connect(options: SqliteConnectOptions, max: u32) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(max)
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self {
            pool,
            touching: std::sync::Arc::default(),
        })
    }

    /// Run a trivial query, to tell whether the database answers.
    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// A transaction that takes the write lock at once. A deferred one
    /// that reads first and writes later can't wait for another writer
    /// (SQLite answers "database is locked" straight away), so every
    /// writing transaction starts this way.
    pub(crate) async fn write_tx(&self) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }

    /// The rows of a `SELECT json_group_array(json_array(...))` query.
    ///
    /// sqlx hands SQLite rows over one at a time, at about 10 µs each:
    /// seconds for a full-library read. One JSON row parses in a fraction
    /// of that.
    pub(crate) async fn json_rows<T: serde::de::DeserializeOwned>(
        &self,
        sql: &str,
    ) -> Result<Vec<T>> {
        let (json,): (String,) = sqlx::query_as(sql).fetch_one(&self.pool).await?;
        Ok(serde_json::from_str(&json)?)
    }

    /// [`Self::json_rows`] with one bound parameter.
    pub(crate) async fn json_rows_bound<T: serde::de::DeserializeOwned>(
        &self,
        sql: &str,
        param: &str,
    ) -> Result<Vec<T>> {
        let (json,): (String,) = sqlx::query_as(sql)
            .bind(param)
            .fetch_one(&self.pool)
            .await?;
        Ok(serde_json::from_str(&json)?)
    }

    /// Write a consistent copy of the whole database to `path` (which must
    /// not exist), while the server keeps running: `VACUUM INTO`, so the
    /// copy is compact and needs no WAL file beside it.
    pub async fn snapshot_to(&self, path: &Path) -> Result<()> {
        let path = path.to_str().ok_or_else(|| {
            DbError::Io(std::io::Error::other("snapshot path is not valid UTF-8"))
        })?;
        sqlx::query("VACUUM INTO ?")
            .bind(path)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Close all connections, flushing the WAL.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}

/// Current time as stored in the database.
pub(crate) fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

pub(crate) fn parse_time(s: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&chrono::Utc))
        .unwrap_or_default()
}
