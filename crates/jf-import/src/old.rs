//! Reading a Jellyfin 10.11+ server's database (EF Core schema), read-only.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_core::media::{Chapter, MediaInfo, MediaStream};
use jf_db::{ImportedSession, ImportedUser, MetadataUpdate, UserData};
use serde_json::{Map, Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::{Row, SqlitePool as Pool};

use crate::{OldItem, parse_date};

/// An open old server.
pub struct OldServer {
    pool: SqlitePool,
    /// Columns of each table, so a fork or a newer release with a column
    /// added or dropped still imports: missing columns read as NULL and
    /// missing tables as empty.
    schema: HashMap<String, HashSet<String>>,
    /// The copies of the databases being read; removed on drop.
    snapshot: tempfile::TempDir,
    /// Jellyfin stores paths under its data and metadata folders with
    /// `%AppDataPath%` / `%MetadataPath%` in place of the folder; these are
    /// what they stand for, as the old server saw them.
    virtual_paths: Vec<(&'static str, String)>,
}

/// A library found in the old server's config.
#[derive(Debug, Clone)]
pub(crate) struct OldLibrary {
    pub id: JfId,
    pub name: String,
    pub collection_type: Option<String>,
    pub paths: Vec<String>,
    /// The library's settings from `options.xml`, as `LibraryOptions` JSON
    /// (scalar settings and string lists; `PathInfos` and `TypeOptions`
    /// left out). Empty when there's no file.
    pub options: Value,
}

#[derive(Debug, Clone)]
pub(crate) struct OldImage {
    pub image_type: String,
    pub path: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
    pub modified: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub(crate) struct OldSegment {
    pub id: JfId,
    pub item: JfId,
    pub kind: String,
    pub start: i64,
    pub end: i64,
    pub provider: Option<String>,
}

/// A row of `TrickplayInfos`.
#[derive(Debug, Clone)]
pub(crate) struct OldTrickplay {
    pub item: JfId,
    pub info: jf_db::TrickplayInfo,
}

#[derive(Debug, Clone)]
pub(crate) struct OldPlayback {
    pub at: DateTime<Utc>,
    pub user: JfId,
    pub item: JfId,
    pub item_type: Option<String>,
    pub item_name: Option<String>,
    pub method: Option<String>,
    pub client: Option<String>,
    pub device: Option<String>,
    pub seconds: i64,
}

/// A playlist as Jellyfin stores it: a `Playlist` item whose `Data` JSON
/// holds the entries and sharing.
#[derive(Debug, Clone)]
pub(crate) struct OldPlaylist {
    pub id: JfId,
    pub name: String,
    pub owner: Option<JfId>,
    /// `Audio`, `Video`, or None when mixed or unknown.
    pub media_type: Option<String>,
    pub is_public: bool,
    /// `(user, can_edit)`.
    pub shares: Vec<(JfId, bool)>,
    pub created: Option<DateTime<Utc>>,
    /// Entries in order: the item id when stored, and the path.
    pub entries: Vec<(Option<JfId>, Option<String>)>,
}

/// The `<Path>` values of an old `playlist.xml` or `collection.xml`, in
/// order.
fn xml_paths(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Path>") {
        rest = &rest[i + 6..];
        let Some(j) = rest.find("</Path>") else { break };
        let v = rest[..j]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&");
        if !v.trim().is_empty() {
            out.push(v.trim().to_owned());
        }
        rest = &rest[j..];
    }
    out
}

/// The unescaped text of the first `<tag>` element.
pub(crate) fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    let v = xml[start..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let v = v.trim().to_owned();
    (!v.is_empty()).then_some(v)
}

/// Read a playlist's `Data` JSON.
pub(crate) fn parse_playlist(
    id: JfId,
    name: String,
    created: Option<DateTime<Utc>>,
    data: &str,
) -> Option<OldPlaylist> {
    // Older rows may have no JSON at all; their entries come from the XML
    // file next to the item, so keep the item with what we know.
    let v: Value = if data.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str(data).ok()?
    };
    let gid = |v: &Value| v.as_str().and_then(|s| s.parse::<JfId>().ok());
    let entries = v
        .get("LinkedChildren")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|c| {
                    let item = c
                        .get("ItemId")
                        .and_then(gid)
                        .or_else(|| c.get("LibraryItemId").and_then(gid))
                        .filter(|i| *i != JfId::nil());
                    let path = c
                        .get("Path")
                        .and_then(Value::as_str)
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned);
                    (item, path)
                })
                .filter(|(i, p)| i.is_some() || p.is_some())
                .collect()
        })
        .unwrap_or_default();
    let shares = v
        .get("Shares")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some((
                        s.get("UserId").and_then(gid)?,
                        s.get("CanEdit").and_then(Value::as_bool).unwrap_or(false),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let media_type = v
        .get("PlaylistMediaType")
        .or_else(|| v.get("MediaType"))
        .and_then(Value::as_str)
        .filter(|t| matches!(*t, "Audio" | "Video"))
        .map(str::to_owned);
    Some(OldPlaylist {
        id,
        name,
        owner: v
            .get("OwnerUserId")
            .and_then(gid)
            .filter(|i| *i != JfId::nil()),
        media_type,
        is_public: v
            .get("OpenAccess")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        shares,
        created,
        entries,
    })
}

/// A JSON object under construction.
type Obj = Map<String, Value>;
/// Preferences that belong in the policy and in the configuration.
type PrefMaps = (Obj, Obj);
/// A display preference key and the top-level and custom fields to set.
type PrefUpdate = ((JfId, String, String), Obj, Obj);

/// `LibraryOptions` JSON from a library's `options.xml`: elements holding
/// text become booleans, numbers or strings, and elements holding only
/// `<string>` children become string lists. Nested settings (`PathInfos`,
/// `TypeOptions`) and empty elements are left out, so defaults apply.
pub(crate) fn library_options(xml: &str) -> Value {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = Map::new();
    // Depth 1 is <LibraryOptions>, 2 a setting, 3 a list entry.
    let mut depth = 0usize;
    let mut key: Option<String> = None;
    let mut text = String::new();
    let mut list: Vec<Value> = Vec::new();
    let mut nested = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                depth += 1;
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match depth {
                    2 => {
                        key = Some(name);
                        text.clear();
                        list.clear();
                        nested = false;
                    }
                    3 if name == "string" => text.clear(),
                    d if d >= 3 => nested = true,
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if let Ok(t) = t.unescape() {
                    text.push_str(&t);
                }
            }
            Ok(Event::End(_)) => {
                match depth {
                    3 if !nested => list.push(Value::String(text.trim().to_owned())),
                    2 => {
                        if let Some(k) = key.take()
                            && !nested
                        {
                            let t = text.trim();
                            let v = if !list.is_empty() {
                                Some(Value::Array(std::mem::take(&mut list)))
                            } else if t.eq_ignore_ascii_case("true") {
                                Some(Value::Bool(true))
                            } else if t.eq_ignore_ascii_case("false") {
                                Some(Value::Bool(false))
                            } else if let Ok(n) = t.parse::<i64>() {
                                Some(Value::from(n))
                            } else if t.is_empty() {
                                None
                            } else {
                                Some(Value::String(t.to_owned()))
                            };
                            if let Some(v) = v {
                                out.insert(k, v);
                            }
                        }
                    }
                    _ => {}
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    Value::Object(out)
}

fn id(s: Option<String>) -> Option<JfId> {
    s.and_then(|s| s.parse().ok())
}

fn date(s: Option<String>) -> Option<DateTime<Utc>> {
    s.as_deref().and_then(parse_date)
}

fn split(s: Option<String>) -> Vec<String> {
    s.map(|s| {
        s.split('|')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

/// Size and modification time of a database and its WAL, to tell whether
/// the server wrote to them while they were being copied.
fn stamp(db: &Path, wal: &Path) -> Vec<Option<(u64, std::time::SystemTime)>> {
    [db, wal]
        .iter()
        .map(|p| {
            std::fs::metadata(p)
                .ok()
                .and_then(|m| Some((m.len(), m.modified().ok()?)))
        })
        .collect()
}

/// Copy a database and its `-wal` file into `dir` and open the copy.
///
/// Opening the original in place would either miss changes still in the
/// WAL (immutable mode) or need write access to the folder to replay it.
/// The two files are copied one after the other, so a server writing or
/// checkpointing in between would leave a torn pair: the copy is retried
/// until neither file changed while it ran. The `-shm` index is not
/// copied; SQLite rebuilds it from the WAL.
async fn open_snapshot(path: &Path, dir: &Path) -> Result<Pool, sqlx::Error> {
    let err = |m: String| sqlx::Error::Configuration(m.into());
    let name = path
        .file_name()
        .ok_or_else(|| err("database path has no file name".into()))?;
    let copy = dir.join(name);
    let wal = |p: &Path| {
        let mut s = p.as_os_str().to_owned();
        s.push("-wal");
        std::path::PathBuf::from(s)
    };
    let (src_wal, dst_wal) = (wal(path), wal(&copy));
    let mut stable = false;
    for attempt in 0..10 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let before = stamp(path, &src_wal);
        std::fs::copy(path, &copy).map_err(|e| err(format!("copying {}: {e}", path.display())))?;
        let _ = std::fs::remove_file(&dst_wal);
        if src_wal.is_file() {
            std::fs::copy(&src_wal, &dst_wal)
                .map_err(|e| err(format!("copying {}: {e}", src_wal.display())))?;
        }
        if stamp(path, &src_wal) == before {
            stable = true;
            break;
        }
    }
    if !stable {
        return Err(err(format!(
            "{} kept changing while being copied; stop the old server and retry",
            path.display()
        )));
    }
    // Opened read-write so SQLite can fold the copied WAL in; only the
    // copy is touched.
    let opts = SqliteConnectOptions::new().filename(&copy);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
}

/// Every table's column names.
async fn read_schema(pool: &Pool) -> Result<HashMap<String, HashSet<String>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT m.name AS t, p.name AS c
         FROM sqlite_master m JOIN pragma_table_info(m.name) p
         WHERE m.type = 'table'",
    )
    .fetch_all(pool)
    .await?;
    let mut out: HashMap<String, HashSet<String>> = HashMap::new();
    for r in rows {
        out.entry(r.try_get("t")?)
            .or_default()
            .insert(r.try_get("c")?);
    }
    Ok(out)
}

/// A select list for `table` (aliased `alias` when not empty), reading
/// missing columns as NULL.
fn select_list(
    schema: &HashMap<String, HashSet<String>>,
    table: &str,
    alias: &str,
    cols: &[&str],
) -> String {
    let have = schema.get(table);
    let prefix = if alias.is_empty() {
        String::new()
    } else {
        format!("{alias}.")
    };
    cols.iter()
        .map(|c| {
            if have.is_some_and(|h| h.contains(*c)) {
                format!("{prefix}\"{c}\" AS \"{c}\"")
            } else {
                tracing::warn!(
                    table,
                    column = c,
                    "column missing in old database; read as empty"
                );
                format!("NULL AS \"{c}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `Users` columns the import reads.
const USER_COLUMNS: &[&str] = &[
    "Id",
    "Username",
    "Password",
    "LastLoginDate",
    "LastActivityDate",
    "MaxParentalRatingScore",
    "MaxParentalRatingSubScore",
    "RemoteClientBitrateLimit",
    "LoginAttemptsBeforeLockout",
    "MaxActiveSessions",
    "InvalidLoginAttemptCount",
    "SyncPlayAccess",
    "AuthenticationProviderId",
    "PasswordResetProviderId",
    "EnableUserPreferenceAccess",
    "PlayDefaultAudioTrack",
    "DisplayMissingEpisodes",
    "DisplayCollectionsView",
    "EnableLocalPassword",
    "HidePlayedInLatest",
    "RememberAudioSelections",
    "RememberSubtitleSelections",
    "EnableNextEpisodeAutoPlay",
    "SubtitleLanguagePreference",
    "AudioLanguagePreference",
    "CastReceiverId",
    "SubtitleMode",
    "EnableAutoLogin",
    "MustUpdatePassword",
];

/// A wall-clock time in `tz`, as UTC.
fn local_date(s: &str, tz: chrono_tz::Tz) -> Option<DateTime<Utc>> {
    use chrono::TimeZone;
    let t = parse_date(s)?;
    tz.from_local_datetime(&t.naive_utc())
        .earliest()
        .map(|t| t.with_timezone(&Utc))
}

/// Upstream's `PermissionKind`, in order.
const PERMISSIONS: [&str; 24] = [
    "IsAdministrator",
    "IsHidden",
    "IsDisabled",
    "EnableSharedDeviceControl",
    "EnableRemoteAccess",
    "EnableLiveTvManagement",
    "EnableLiveTvAccess",
    "EnableMediaPlayback",
    "EnableAudioPlaybackTranscoding",
    "EnableVideoPlaybackTranscoding",
    "EnableContentDeletion",
    "EnableContentDownloading",
    "EnableSyncTranscoding",
    "EnableMediaConversion",
    "EnableAllDevices",
    "EnableAllChannels",
    "EnableAllFolders",
    "EnablePublicSharing",
    "EnableRemoteControlOfOtherUsers",
    "EnablePlaybackRemuxing",
    "ForceRemoteSourceTranscoding",
    "EnableCollectionManagement",
    "EnableSubtitleManagement",
    "EnableLyricManagement",
];

/// Upstream's `PreferenceKind`: name, and whether it lives in the
/// configuration (true) or the policy.
const PREFERENCES: [(&str, bool); 13] = [
    ("BlockedTags", false),
    ("BlockedChannels", false),
    ("BlockedMediaFolders", false),
    ("EnabledDevices", false),
    ("EnabledChannels", false),
    ("EnabledFolders", false),
    ("EnableContentDeletionFromFolders", false),
    ("LatestItemsExcludes", true),
    ("MyMediaExcludes", true),
    ("GroupedFolders", true),
    ("BlockUnratedItems", false),
    ("OrderedViews", true),
    ("AllowedTags", false),
];

const SUBTITLE_MODES: [&str; 5] = ["Default", "Always", "OnlyForced", "None", "Smart"];
const SYNC_PLAY: [&str; 3] = ["CreateAndJoinGroups", "JoinGroups", "None"];
const IMAGE_TYPES: [&str; 13] = [
    "Primary",
    "Art",
    "Backdrop",
    "Banner",
    "Logo",
    "Thumb",
    "Disc",
    "Box",
    "Screenshot",
    "Menu",
    "Chapter",
    "BoxRear",
    "Profile",
];
const METADATA_FIELDS: [&str; 9] = [
    "Cast",
    "Genres",
    "ProductionLocations",
    "Studios",
    "Tags",
    "Name",
    "Overview",
    "Runtime",
    "OfficialRating",
];
const SEGMENT_TYPES: [&str; 6] = [
    "Unknown",
    "Commercial",
    "Preview",
    "Recap",
    "Outro",
    "Intro",
];
const HOME_SECTIONS: [&str; 10] = [
    "none",
    "smalllibrarytiles",
    "librarybuttons",
    "activerecordings",
    "resume",
    "resumeaudio",
    "latestmedia",
    "nextup",
    "livetv",
    "resumebook",
];

fn named(table: &[&'static str], i: i64) -> Option<&'static str> {
    usize::try_from(i).ok().and_then(|i| table.get(i).copied())
}

impl OldServer {
    /// Open `<config>/data/jellyfin.db` read-only.
    ///
    /// # Errors
    /// If the database can't be opened.
    pub async fn open(config_dir: &Path) -> Result<Self, sqlx::Error> {
        let snapshot = tempfile::tempdir()
            .map_err(|e| sqlx::Error::Configuration(format!("temporary folder: {e}").into()))?;
        let pool = open_snapshot(
            &config_dir.join("data").join("jellyfin.db"),
            snapshot.path(),
        )
        .await?;
        let schema = read_schema(&pool).await?;
        Ok(Self {
            pool,
            schema,
            snapshot,
            virtual_paths: Vec::new(),
        })
    }

    /// Tell the reader where the old server kept its data and metadata
    /// folders (`<prefix>/data`, and `<prefix>/metadata` unless
    /// `system.xml` moved it), so stored `%AppDataPath%` and
    /// `%MetadataPath%` paths can be expanded.
    pub fn set_config_prefix(&mut self, prefix: &str, metadata_path: Option<String>) {
        let prefix = prefix.trim_end_matches('/');
        self.virtual_paths = vec![
            ("%AppDataPath%", format!("{prefix}/data")),
            (
                "%MetadataPath%",
                metadata_path.filter(|m| !m.trim().is_empty()).map_or_else(
                    || format!("{prefix}/metadata"),
                    |m| m.trim_end_matches('/').to_owned(),
                ),
            ),
        ];
    }

    /// A stored path with Jellyfin's virtual folder names expanded, as
    /// upstream's `ExpandVirtualPath` does.
    pub(crate) fn expand(&self, path: String) -> String {
        expand_virtual(&self.virtual_paths, path)
    }

    /// `SELECT cols FROM table tail`, tolerating a missing table (no rows)
    /// or missing columns (NULL).
    async fn select(
        &self,
        table: &str,
        cols: &[&str],
        tail: &str,
    ) -> Result<Vec<sqlx::sqlite::SqliteRow>, sqlx::Error> {
        if !self.schema.contains_key(table) {
            tracing::warn!(table, "table missing in old database; skipped");
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {} FROM \"{table}\" {tail}",
            select_list(&self.schema, table, "", cols)
        );
        sqlx::query(&sql).fetch_all(&self.pool).await
    }

    fn has_table(&self, table: &str) -> bool {
        self.schema.contains_key(table)
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    pub(crate) async fn users(&self) -> Result<Vec<ImportedUser>, sqlx::Error> {
        let mut perms: HashMap<JfId, Map<String, Value>> = HashMap::new();
        for row in self
            .select(
                "Permissions",
                &["UserId", "Kind", "Value"],
                "WHERE UserId IS NOT NULL",
            )
            .await?
        {
            let (Some(u), Some(k)) = (
                id(row.try_get("UserId")?),
                named(
                    &PERMISSIONS,
                    row.try_get::<Option<i64>, _>("Kind")?.unwrap_or(-1),
                ),
            ) else {
                continue;
            };
            perms.entry(u).or_default().insert(
                k.into(),
                Value::Bool(row.try_get::<Option<bool>, _>("Value")?.unwrap_or(false)),
            );
        }
        let mut prefs: HashMap<JfId, PrefMaps> = HashMap::new();
        for row in self
            .select(
                "Preferences",
                &["UserId", "Kind", "Value"],
                "WHERE UserId IS NOT NULL",
            )
            .await?
        {
            let Some(u) = id(row.try_get("UserId")?) else {
                continue;
            };
            let kind: i64 = row.try_get::<Option<i64>, _>("Kind")?.unwrap_or(-1);
            let Some(&(name, in_config)) =
                usize::try_from(kind).ok().and_then(|k| PREFERENCES.get(k))
            else {
                continue;
            };
            let values: Vec<String> = split(row.try_get("Value")?);
            // Folder and view lists hold ids; store them in "N" form.
            let values: Vec<Value> = values
                .into_iter()
                .map(|v| match v.parse::<JfId>() {
                    Ok(i) if name != "BlockedTags" && name != "AllowedTags" => i.to_n().into(),
                    _ => v.into(),
                })
                .collect();
            let e = prefs.entry(u).or_default();
            let target = if in_config { &mut e.1 } else { &mut e.0 };
            target.insert(name.into(), Value::Array(values));
        }

        let rows = self.select("Users", USER_COLUMNS, "").await?;
        let mut out = Vec::new();
        for row in rows {
            let Some(uid) = id(row.try_get("Id")?) else {
                continue;
            };
            let get_b = |c: &str| row.try_get::<Option<bool>, _>(c).ok().flatten();
            let get_i = |c: &str| row.try_get::<Option<i64>, _>(c).ok().flatten();
            let get_s = |c: &str| row.try_get::<Option<String>, _>(c).ok().flatten();
            let mut policy: Map<String, Value> = perms.remove(&uid).unwrap_or_default();
            let (p_prefs, c_prefs) = prefs.remove(&uid).unwrap_or_default();
            policy.extend(p_prefs);
            for (k, v) in [
                ("MaxParentalRating", get_i("MaxParentalRatingScore")),
                ("MaxParentalSubRating", get_i("MaxParentalRatingSubScore")),
                (
                    "RemoteClientBitrateLimit",
                    get_i("RemoteClientBitrateLimit"),
                ),
                (
                    "LoginAttemptsBeforeLockout",
                    get_i("LoginAttemptsBeforeLockout"),
                ),
                ("MaxActiveSessions", get_i("MaxActiveSessions")),
                (
                    "InvalidLoginAttemptCount",
                    get_i("InvalidLoginAttemptCount"),
                ),
            ] {
                if let Some(v) = v {
                    policy.insert(k.into(), v.into());
                }
            }
            if let Some(s) = get_i("SyncPlayAccess").and_then(|i| named(&SYNC_PLAY, i)) {
                policy.insert("SyncPlayAccess".into(), s.into());
            }
            for k in ["AuthenticationProviderId", "PasswordResetProviderId"] {
                if let Some(v) = get_s(k) {
                    policy.insert(k.into(), v.into());
                }
            }
            if let Some(b) = get_b("EnableUserPreferenceAccess") {
                policy.insert("EnableUserPreferenceAccess".into(), b.into());
            }

            let mut config: Map<String, Value> = c_prefs;
            for k in [
                "PlayDefaultAudioTrack",
                "DisplayMissingEpisodes",
                "DisplayCollectionsView",
                "EnableLocalPassword",
                "HidePlayedInLatest",
                "RememberAudioSelections",
                "RememberSubtitleSelections",
                "EnableNextEpisodeAutoPlay",
            ] {
                if let Some(b) = get_b(k) {
                    config.insert(k.into(), b.into());
                }
            }
            for k in [
                "SubtitleLanguagePreference",
                "AudioLanguagePreference",
                "CastReceiverId",
            ] {
                if let Some(v) = get_s(k) {
                    config.insert(k.into(), v.into());
                }
            }
            if let Some(m) = get_i("SubtitleMode").and_then(|i| named(&SUBTITLE_MODES, i)) {
                config.insert("SubtitleMode".into(), m.into());
            }

            out.push(ImportedUser {
                id: uid,
                name: get_s("Username").unwrap_or_default(),
                password_hash: get_s("Password").filter(|p| !p.is_empty()),
                policy: Value::Object(policy),
                configuration: Value::Object(config),
                created_at: None,
                last_login_at: date(get_s("LastLoginDate")),
                last_activity_at: date(get_s("LastActivityDate")),
            });
        }
        Ok(out)
    }

    /// Profile pictures: the user and the file as the old server saw it.
    pub(crate) async fn user_images(&self) -> Result<Vec<(JfId, String)>, sqlx::Error> {
        let mut out = Vec::new();
        for row in self
            .select(
                "ImageInfos",
                &["UserId", "Path"],
                "WHERE UserId IS NOT NULL",
            )
            .await?
        {
            let (Some(u), Some(p)) = (
                id(row.try_get("UserId")?),
                row.try_get::<Option<String>, _>("Path")?,
            ) else {
                continue;
            };
            if !p.is_empty() {
                out.push((u, p));
            }
        }
        Ok(out)
    }

    /// Logged-in devices, most recently active first.
    pub(crate) async fn sessions(&self) -> Result<Vec<ImportedSession>, sqlx::Error> {
        let rows = self
            .select(
                "Devices",
                &[
                    "AccessToken",
                    "UserId",
                    "DeviceId",
                    "DeviceName",
                    "AppName",
                    "AppVersion",
                    "DateCreated",
                    "DateLastActivity",
                ],
                "ORDER BY DateLastActivity DESC",
            )
            .await?;
        let mut out = Vec::new();
        for row in rows {
            let (Some(token), Some(user)) = (
                row.try_get::<Option<String>, _>("AccessToken")?,
                id(row.try_get("UserId")?),
            ) else {
                continue;
            };
            let created = date(row.try_get("DateCreated")?).unwrap_or_else(Utc::now);
            out.push(ImportedSession {
                token,
                user_id: user,
                device_id: row
                    .try_get::<Option<String>, _>("DeviceId")?
                    .unwrap_or_default(),
                device_name: row
                    .try_get::<Option<String>, _>("DeviceName")?
                    .unwrap_or_default(),
                client: row
                    .try_get::<Option<String>, _>("AppName")?
                    .unwrap_or_default(),
                app_version: row
                    .try_get::<Option<String>, _>("AppVersion")?
                    .unwrap_or_default(),
                created_at: created,
                last_used_at: date(row.try_get("DateLastActivity")?).unwrap_or(created),
            });
        }
        Ok(out)
    }

    /// The dashboard's activity log (`ActivityLogs`), oldest first. User
    /// ids are as the old server had them.
    pub(crate) async fn activity_log(&self) -> Result<Vec<jf_db::NewActivity>, sqlx::Error> {
        let rows = self
            .select(
                "ActivityLogs",
                &[
                    "Name",
                    "Overview",
                    "ShortOverview",
                    "Type",
                    "UserId",
                    "ItemId",
                    "DateCreated",
                    "LogSeverity",
                ],
                "ORDER BY DateCreated",
            )
            .await?;
        let mut out = Vec::new();
        for row in rows {
            let (Some(name), Some(kind), Some(when)) = (
                row.try_get::<Option<String>, _>("Name")?,
                row.try_get::<Option<String>, _>("Type")?,
                date(row.try_get("DateCreated")?),
            ) else {
                continue;
            };
            // Microsoft.Extensions.Logging.LogLevel, stored as a number.
            let severity = match row.try_get::<Option<i64>, _>("LogSeverity").ok().flatten() {
                Some(0) => "Trace",
                Some(1) => "Debug",
                Some(3) => "Warning",
                Some(4) => "Error",
                Some(5) => "Critical",
                _ => "Information",
            };
            out.push(jf_db::NewActivity {
                name,
                overview: row.try_get("Overview")?,
                short_overview: row.try_get("ShortOverview")?,
                kind,
                item_id: row
                    .try_get::<Option<String>, _>("ItemId")?
                    .filter(|i| !i.is_empty())
                    .map(|i| i.parse::<JfId>().map_or(i, |id| id.to_n())),
                user_id: id(row.try_get("UserId")?).filter(|u| *u != JfId::nil()),
                severity: Some(severity.into()),
                date: Some(when),
            });
        }
        Ok(out)
    }

    pub(crate) async fn api_keys(
        &self,
    ) -> Result<Vec<(String, String, Option<DateTime<Utc>>)>, sqlx::Error> {
        let rows = self
            .select("ApiKeys", &["AccessToken", "Name", "DateCreated"], "")
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some((
                    r.try_get::<Option<String>, _>("AccessToken").ok()??,
                    r.try_get::<Option<String>, _>("Name")
                        .ok()?
                        .unwrap_or_default(),
                    date(r.try_get("DateCreated").ok()?),
                ))
            })
            .collect())
    }

    /// Libraries: `CollectionFolder` items, with folders and type read from
    /// `root/default/<name>` (`*.mln` files and a `<type>.collection`
    /// marker).
    pub(crate) async fn libraries(
        &self,
        config_dir: &Path,
        prefix: &str,
    ) -> Result<Vec<OldLibrary>, sqlx::Error> {
        let rows = self
            .select(
                "BaseItems",
                &["Id", "Name", "Path"],
                "WHERE Type = 'MediaBrowser.Controller.Entities.CollectionFolder'",
            )
            .await?;
        let mut out = Vec::new();
        for row in rows {
            let (Some(lid), Some(path)) = (
                id(row.try_get("Id")?),
                row.try_get::<Option<String>, _>("Path")?
                    .map(|p| self.expand(p)),
            ) else {
                continue;
            };
            let rel = path
                .strip_prefix(prefix.trim_end_matches('/'))
                .unwrap_or(&path)
                .trim_start_matches('/');
            let dir = config_dir.join(rel);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                tracing::warn!(dir = %dir.display(), "library folder not found; skipped");
                continue;
            };
            let mut paths = Vec::new();
            let mut collection_type = None;
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(t) = name.strip_suffix(".collection") {
                    collection_type = Some(t.to_ascii_lowercase());
                } else if (name.ends_with(".mblink") || name.ends_with(".mln"))
                    && let Ok(p) = std::fs::read_to_string(e.path())
                {
                    let p = p.trim().trim_end_matches('/').to_owned();
                    if !p.is_empty() {
                        paths.push(p);
                    }
                }
            }
            // Newer releases keep the folders in options.xml (PathInfos)
            // rather than, or as well as, .mblink shortcut files.
            let xml = std::fs::read_to_string(dir.join("options.xml")).ok();
            let options = xml.as_deref().map_or_else(|| json!({}), library_options);
            if let Some(x) = xml
                && let Some(infos) = x
                    .find("<PathInfos>")
                    .and_then(|a| Some(&x[a..a + x[a..].find("</PathInfos>")?]))
            {
                for p in xml_paths(infos) {
                    let p = p.trim_end_matches('/').to_owned();
                    if !p.is_empty() && !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
            let paths: Vec<String> = paths
                .into_iter()
                .map(|p| self.expand(p.trim_start_matches('\u{feff}').to_owned()))
                .collect();
            let mut paths = paths;
            paths.sort();
            paths.dedup();
            let name = row
                .try_get::<Option<String>, _>("Name")?
                .unwrap_or_else(|| {
                    Path::new(&path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                });
            out.push(OldLibrary {
                id: lid,
                name,
                collection_type: collection_type.filter(|c| c != "mixed"),
                paths,
                options,
            });
        }
        Ok(out)
    }

    pub(crate) async fn items(&self) -> Result<Vec<OldItem>, sqlx::Error> {
        let rows = self
            .select(
                "BaseItems",
                &[
                    "Id",
                    "Type",
                    "Path",
                    "Name",
                    "OriginalTitle",
                    "ForcedSortName",
                    "Overview",
                    "Tagline",
                    "OfficialRating",
                    "CommunityRating",
                    "CriticRating",
                    "ProductionYear",
                    "PremiereDate",
                    "EndDate",
                    "IndexNumber",
                    "ParentIndexNumber",
                    "Genres",
                    "Studios",
                    "Tags",
                    "ProductionLocations",
                    "IsLocked",
                    "DateCreated",
                    "SeriesId",
                ],
                "WHERE Type NOT IN ('MediaBrowser.Controller.Entities.CollectionFolder',
                                    'MediaBrowser.Controller.Entities.UserRootFolder',
                                    'MediaBrowser.Controller.Entities.AggregateFolder')",
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(iid) = id(row.try_get("Id")?) else {
                continue;
            };
            let s = |c: &str| row.try_get::<Option<String>, _>(c).ok().flatten();
            let i = |c: &str| {
                row.try_get::<Option<i64>, _>(c)
                    .ok()
                    .flatten()
                    .and_then(|n| i32::try_from(n).ok())
            };
            let f = |c: &str| row.try_get::<Option<f64>, _>(c).ok().flatten();
            let kind = s("Type").and_then(|t| ItemKind::from_type_full_name(&t));
            let mut meta = Map::new();
            for (key, col) in [
                ("Genres", "Genres"),
                ("Studios", "Studios"),
                ("Tags", "Tags"),
                ("ProductionLocations", "ProductionLocations"),
            ] {
                let v = split(s(col));
                if !v.is_empty() {
                    meta.insert(key.into(), json!(v));
                }
            }
            let premiere = date(s("PremiereDate")).map(|d| d.date_naive());
            let (index, parent_index) = (i("IndexNumber"), i("ParentIndexNumber"));
            out.push(OldItem {
                id: iid,
                kind,
                path: s("Path").map(|p| self.expand(p)),
                update: MetadataUpdate {
                    name: s("Name").filter(|n| !n.trim().is_empty()),
                    original_title: s("OriginalTitle"),
                    forced_sort_name: s("ForcedSortName"),
                    overview: s("Overview"),
                    tagline: s("Tagline"),
                    official_rating: s("OfficialRating"),
                    community_rating: f("CommunityRating"),
                    critic_rating: f("CriticRating"),
                    production_year: i("ProductionYear"),
                    premiere_date: premiere,
                    end_date: date(s("EndDate")).map(|d| d.date_naive()),
                    index_number: index,
                    parent_index_number: parent_index,
                    index_number_end: None,
                    run_time_ticks: None,
                    metadata: meta,
                    provider_ids: Vec::new(),
                    lock: false,
                },
                is_locked: row.try_get::<Option<bool>, _>("IsLocked")?.unwrap_or(false),
                date_created: date(s("DateCreated")),
                series_id: id(s("SeriesId")),
            });
        }
        Ok(out)
    }

    /// What the old server's probes found, per item: streams, chapters,
    /// runtime and bitrate, with the file size they were taken at.
    pub(crate) async fn media_info(&self) -> Result<HashMap<JfId, OldMedia>, sqlx::Error> {
        let mut out: HashMap<JfId, OldMedia> = HashMap::new();
        for row in self
            .select(
                "BaseItems",
                &["Id", "Path", "Size", "RunTimeTicks", "TotalBitrate"],
                "WHERE Size IS NOT NULL AND Path IS NOT NULL",
            )
            .await?
        {
            let Some(iid) = id(row.try_get("Id")?) else {
                continue;
            };
            let n = |c: &str| row.try_get::<Option<i64>, _>(c).ok().flatten();
            let path = row
                .try_get::<Option<String>, _>("Path")
                .ok()
                .flatten()
                .map(|p| self.expand(p));
            out.insert(
                iid,
                OldMedia {
                    size: n("Size"),
                    info: MediaInfo {
                        container: path.as_deref().and_then(container_for),
                        bitrate: n("TotalBitrate").filter(|b| *b > 0),
                        run_time_ticks: n("RunTimeTicks").filter(|t| *t > 0),
                        ..MediaInfo::default()
                    },
                },
            );
        }
        if out.is_empty() {
            return Ok(out);
        }
        let mut external_before: HashMap<JfId, i32> = HashMap::new();
        for row in self
            .select(
                "MediaStreamInfos",
                &[
                    "ItemId",
                    "StreamIndex",
                    "StreamType",
                    "Codec",
                    "Language",
                    "ChannelLayout",
                    "Profile",
                    "AspectRatio",
                    "Path",
                    "IsInterlaced",
                    "BitRate",
                    "Channels",
                    "SampleRate",
                    "IsDefault",
                    "IsForced",
                    "IsExternal",
                    "Height",
                    "Width",
                    "AverageFrameRate",
                    "RealFrameRate",
                    "Level",
                    "PixelFormat",
                    "BitDepth",
                    "IsAnamorphic",
                    "RefFrames",
                    "CodecTag",
                    "IsAvc",
                    "Title",
                    "TimeBase",
                    "ColorPrimaries",
                    "ColorSpace",
                    "ColorTransfer",
                    "DvVersionMajor",
                    "DvVersionMinor",
                    "DvProfile",
                    "DvLevel",
                    "RpuPresentFlag",
                    "ElPresentFlag",
                    "BlPresentFlag",
                    "DvBlSignalCompatibilityId",
                    "IsHearingImpaired",
                ],
                "ORDER BY ItemId, StreamIndex",
            )
            .await?
        {
            let Some(m_id) = id(row.try_get("ItemId")?) else {
                continue;
            };
            let Some(m) = out.get_mut(&m_id) else {
                continue;
            };
            let s = |c: &str| {
                row.try_get::<Option<String>, _>(c)
                    .ok()
                    .flatten()
                    .filter(|v| !v.is_empty())
            };
            let n = |c: &str| row.try_get::<Option<i64>, _>(c).ok().flatten();
            let i = |c: &str| n(c).and_then(|v| i32::try_from(v).ok());
            let f = |c: &str| {
                row.try_get::<Option<f64>, _>(c)
                    .ok()
                    .flatten()
                    .or_else(|| n(c).map(|v| v as f64))
            };
            let b = |c: &str| n(c).map(|v| v != 0);
            // Sidecar subtitles and lyrics are found next to the file at
            // playback time; stored here they'd be offered twice and read
            // as if embedded.
            if b("IsExternal") == Some(true) {
                *external_before.entry(m_id).or_default() += 1;
                continue;
            }
            let kind = match n("StreamType") {
                Some(0) => "Audio",
                Some(1) => "Video",
                Some(2) => "Subtitle",
                Some(3) => "EmbeddedImage",
                Some(4) => "Data",
                Some(5) => "Lyric",
                _ => continue,
            };
            let mut st = MediaStream {
                kind: kind.to_owned(),
                // Jellyfin numbers sidecar subtitles first and shifts the
                // file's own streams up by as many; ffmpeg (and this
                // server) number the file's streams from 0.
                index: i("StreamIndex").unwrap_or_default()
                    - external_before.get(&m_id).copied().unwrap_or(0),
                codec: s("Codec"),
                codec_tag: s("CodecTag"),
                profile: s("Profile"),
                level: f("Level"),
                language: s("Language"),
                title: s("Title"),
                time_base: s("TimeBase"),
                bit_rate: n("BitRate").filter(|v| *v > 0),
                bit_depth: i("BitDepth"),
                width: i("Width"),
                height: i("Height"),
                aspect_ratio: s("AspectRatio"),
                average_frame_rate: f("AverageFrameRate"),
                real_frame_rate: f("RealFrameRate"),
                pixel_format: s("PixelFormat"),
                ref_frames: i("RefFrames"),
                is_interlaced: b("IsInterlaced").unwrap_or(false),
                is_avc: b("IsAvc"),
                is_anamorphic: b("IsAnamorphic"),
                color_space: s("ColorSpace"),
                color_transfer: s("ColorTransfer"),
                color_primaries: s("ColorPrimaries"),
                dv_version_major: i("DvVersionMajor"),
                dv_version_minor: i("DvVersionMinor"),
                dv_profile: i("DvProfile"),
                dv_level: i("DvLevel"),
                rpu_present_flag: i("RpuPresentFlag"),
                el_present_flag: i("ElPresentFlag"),
                bl_present_flag: i("BlPresentFlag"),
                dv_bl_signal_compatibility_id: i("DvBlSignalCompatibilityId"),
                channels: i("Channels"),
                channel_layout: s("ChannelLayout"),
                sample_rate: i("SampleRate"),
                is_default: b("IsDefault").unwrap_or(false),
                is_forced: b("IsForced").unwrap_or(false),
                is_hearing_impaired: b("IsHearingImpaired").unwrap_or(false),
                ..MediaStream::default()
            };
            st.finish();
            m.info.streams.push(st);
        }
        for row in self
            .select(
                "Chapters",
                &["ItemId", "ChapterIndex", "StartPositionTicks", "Name"],
                "ORDER BY ItemId, ChapterIndex",
            )
            .await?
        {
            let Some(m) = id(row.try_get("ItemId")?).and_then(|i| out.get_mut(&i)) else {
                continue;
            };
            let Some(start) = row
                .try_get::<Option<i64>, _>("StartPositionTicks")
                .ok()
                .flatten()
            else {
                continue;
            };
            m.info.chapters.push(Chapter {
                start_position_ticks: start,
                name: row.try_get::<Option<String>, _>("Name").ok().flatten(),
            });
        }
        // Only items the old server actually probed.
        out.retain(|_, m| !m.info.streams.is_empty());
        Ok(out)
    }

    /// Items of `type_full_name` that hold a `LinkedChildren` list:
    /// playlists and collections (BoxSets).
    ///
    /// When the database row has no entries, the list is read from the
    /// `playlist.xml` / `collection.xml` older releases kept in the item's
    /// folder under the config dir.
    pub(crate) async fn linked_lists(
        &self,
        type_full_name: &str,
        config_dir: &Path,
        prefix: &str,
    ) -> Result<Vec<OldPlaylist>, sqlx::Error> {
        let rows = self
            .select(
                "BaseItems",
                &["Id", "Name", "Data", "DateCreated", "Path"],
                &format!("WHERE Type = '{}'", type_full_name.replace('\'', "''")),
            )
            .await?;
        let mut out = Vec::new();
        for row in rows {
            let Some(pid) = id(row.try_get("Id")?) else {
                continue;
            };
            let name: String = row
                .try_get::<Option<String>, _>("Name")?
                .unwrap_or_default();
            let created = date(row.try_get("DateCreated")?);
            let data: String = row
                .try_get::<Option<String>, _>("Data")?
                .unwrap_or_default();
            match parse_playlist(pid, name, created, &data) {
                Some(mut p) => {
                    if p.entries.is_empty()
                        && let Some(dir) = row
                            .try_get::<Option<String>, _>("Path")?
                            .map(|p| self.expand(p))
                    {
                        let rel = dir
                            .strip_prefix(prefix.trim_end_matches('/'))
                            .unwrap_or(&dir)
                            .trim_start_matches('/');
                        for f in ["playlist.xml", "collection.xml"] {
                            if let Ok(x) = std::fs::read_to_string(config_dir.join(rel).join(f)) {
                                p.entries = xml_paths(&x)
                                    .into_iter()
                                    .map(|p| (None, Some(self.expand(p))))
                                    .collect();
                                if p.owner.is_none() {
                                    p.owner = xml_tag(&x, "OwnerUserId")
                                        .and_then(|o| o.parse().ok())
                                        .filter(|o| *o != JfId::nil());
                                }
                                break;
                            }
                        }
                    }
                    out.push(p);
                }
                None => tracing::warn!(item = %pid, "linked-children data unreadable; skipped"),
            }
        }
        Ok(out)
    }

    pub(crate) async fn providers(
        &self,
    ) -> Result<HashMap<JfId, Vec<(String, String)>>, sqlx::Error> {
        let mut out: HashMap<JfId, Vec<(String, String)>> = HashMap::new();
        for row in self
            .select(
                "BaseItemProviders",
                &["ItemId", "ProviderId", "ProviderValue"],
                "",
            )
            .await?
        {
            let (Some(i), Some(p), Some(v)) = (
                id(row.try_get("ItemId")?),
                row.try_get::<Option<String>, _>("ProviderId")?,
                row.try_get::<Option<String>, _>("ProviderValue")?,
            ) else {
                continue;
            };
            out.entry(i).or_default().push((p, v));
        }
        Ok(out)
    }

    pub(crate) async fn people(&self) -> Result<HashMap<JfId, Vec<Value>>, sqlx::Error> {
        if !self.has_table("PeopleBaseItemMap") || !self.has_table("Peoples") {
            tracing::warn!("people tables missing in old database; skipped");
            return Ok(HashMap::new());
        }
        let m = select_list(
            &self.schema,
            "PeopleBaseItemMap",
            "m",
            &["ItemId", "Role", "SortOrder", "ListOrder"],
        );
        let p = select_list(&self.schema, "Peoples", "p", &["Name", "PersonType"]);
        let rows = sqlx::query(&format!(
            "SELECT * FROM (SELECT {m}, {p}
             FROM PeopleBaseItemMap m JOIN Peoples p ON p.Id = m.PeopleId)
             ORDER BY ItemId, COALESCE(ListOrder, SortOrder, 0)"
        ))
        .fetch_all(&self.pool)
        .await?;
        let mut out: HashMap<JfId, Vec<Value>> = HashMap::new();
        for row in rows {
            let (Some(i), Some(name)) = (
                id(row.try_get("ItemId")?),
                row.try_get::<Option<String>, _>("Name")?,
            ) else {
                continue;
            };
            let mut p = json!({
                "Name": name,
                "Type": row.try_get::<Option<String>, _>("PersonType")?.unwrap_or_else(|| "Actor".into()),
            });
            if let Some(r) = row
                .try_get::<Option<String>, _>("Role")?
                .filter(|r| !r.is_empty())
            {
                p["Role"] = r.into();
            }
            if let Some(o) = row.try_get::<Option<i64>, _>("SortOrder")? {
                p["SortOrder"] = o.into();
            }
            out.entry(i).or_default().push(p);
        }
        Ok(out)
    }

    pub(crate) async fn locked_fields(&self) -> Result<HashMap<JfId, Vec<String>>, sqlx::Error> {
        let mut out: HashMap<JfId, Vec<String>> = HashMap::new();
        for row in self
            .select("BaseItemMetadataFields", &["Id", "ItemId"], "")
            .await?
        {
            if let (Some(i), Some(f)) = (
                id(row.try_get("ItemId")?),
                named(
                    &METADATA_FIELDS,
                    row.try_get::<Option<i64>, _>("Id")?.unwrap_or(-1),
                ),
            ) {
                out.entry(i).or_default().push(f.to_owned());
            }
        }
        Ok(out)
    }

    pub(crate) async fn images(&self) -> Result<HashMap<JfId, Vec<OldImage>>, sqlx::Error> {
        let rows = self
            .select(
                "BaseItemImageInfos",
                &[
                    "ItemId",
                    "Path",
                    "ImageType",
                    "Width",
                    "Height",
                    "Blurhash",
                    "DateModified",
                ],
                "ORDER BY ItemId, ImageType, rowid",
            )
            .await?;
        let mut out: HashMap<JfId, Vec<OldImage>> = HashMap::new();
        for row in rows {
            let (Some(i), Some(path), Some(t)) = (
                id(row.try_get("ItemId")?),
                row.try_get::<Option<String>, _>("Path")?
                    .map(|p| self.expand(p)),
                named(
                    &IMAGE_TYPES,
                    row.try_get::<Option<i64>, _>("ImageType")?.unwrap_or(-1),
                ),
            ) else {
                continue;
            };
            let dim = |c: &str| {
                row.try_get::<Option<i64>, _>(c)
                    .ok()
                    .flatten()
                    .and_then(|n| i32::try_from(n).ok())
                    .filter(|n| *n > 0)
            };
            let blurhash = row
                .try_get::<Option<Vec<u8>>, _>("Blurhash")
                .ok()
                .flatten()
                .and_then(|b| String::from_utf8(b).ok());
            out.entry(i).or_default().push(OldImage {
                image_type: t.to_owned(),
                path,
                width: dim("Width"),
                height: dim("Height"),
                blurhash,
                modified: date(row.try_get("DateModified").ok().flatten()),
            });
        }
        Ok(out)
    }

    /// Per item, Jellyfin's stream index to this server's. Jellyfin numbers
    /// sidecar subtitles 0..k and the file's own streams from k; this
    /// server numbers the file's streams as ffmpeg does, from 0, and the
    /// sidecars after them. Items without sidecars need no entry.
    async fn stream_index_maps(&self) -> Result<HashMap<JfId, HashMap<i32, i32>>, sqlx::Error> {
        let mut streams: HashMap<JfId, Vec<(i32, bool)>> = HashMap::new();
        for row in self
            .select(
                "MediaStreamInfos",
                &["ItemId", "StreamIndex", "IsExternal"],
                "ORDER BY ItemId, StreamIndex",
            )
            .await?
        {
            let Some(item) = id(row.try_get("ItemId")?) else {
                continue;
            };
            let Some(index) = row
                .try_get::<Option<i64>, _>("StreamIndex")
                .ok()
                .flatten()
                .and_then(|n| i32::try_from(n).ok())
            else {
                continue;
            };
            let external = row
                .try_get::<Option<i64>, _>("IsExternal")
                .ok()
                .flatten()
                .is_some_and(|v| v != 0);
            streams.entry(item).or_default().push((index, external));
        }
        Ok(streams
            .into_iter()
            .filter(|(_, s)| s.iter().any(|(_, ext)| *ext))
            .map(|(item, s)| (item, map_stream_indexes(&s)))
            .collect())
    }

    /// `(item, user, custom data key, data)` rows.
    pub(crate) async fn user_data(
        &self,
    ) -> Result<Vec<(JfId, JfId, Option<String>, UserData)>, sqlx::Error> {
        let index_maps = self.stream_index_maps().await.unwrap_or_default();
        let rows = self
            .select(
                "UserData",
                &[
                    "ItemId",
                    "UserId",
                    "CustomDataKey",
                    "Played",
                    "PlayCount",
                    "IsFavorite",
                    "PlaybackPositionTicks",
                    "LastPlayedDate",
                    "Rating",
                    "Likes",
                    "AudioStreamIndex",
                    "SubtitleStreamIndex",
                ],
                "",
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let (Some(item), Some(user)) = (id(row.try_get("ItemId")?), id(row.try_get("UserId")?))
            else {
                continue;
            };
            let likes: Option<bool> = row.try_get("Likes")?;
            let map = index_maps.get(&item);
            let idx = |c: &str| {
                let n = row
                    .try_get::<Option<i64>, _>(c)
                    .ok()
                    .flatten()
                    .and_then(|n| i32::try_from(n).ok())?;
                // -1 is "none"; a stream that no longer exists is dropped.
                match map {
                    Some(m) if n >= 0 => m.get(&n).copied(),
                    _ => Some(n),
                }
            };
            out.push((
                item,
                user,
                row.try_get::<Option<String>, _>("CustomDataKey")?,
                UserData {
                    played: row.try_get::<Option<bool>, _>("Played")?.unwrap_or(false),
                    play_count: row.try_get::<Option<i64>, _>("PlayCount")?.unwrap_or(0),
                    last_played_at: date(row.try_get("LastPlayedDate")?),
                    playback_position_ticks: row
                        .try_get::<Option<i64>, _>("PlaybackPositionTicks")?
                        .unwrap_or(0),
                    is_favorite: row
                        .try_get::<Option<bool>, _>("IsFavorite")?
                        .unwrap_or(false),
                    rating: row
                        .try_get::<Option<f64>, _>("Rating")?
                        .or_else(|| likes.map(|l| if l { 10.0 } else { 0.0 })),
                    audio_stream_index: idx("AudioStreamIndex"),
                    subtitle_stream_index: idx("SubtitleStreamIndex"),
                },
            ));
        }
        Ok(out)
    }

    /// Display preferences as Jellyfin Web reads them: `(user, id, client,
    /// DisplayPreferencesDto)`.
    pub(crate) async fn display_preferences(
        &self,
    ) -> Result<Vec<(JfId, String, String, Value)>, sqlx::Error> {
        // Jellyfin keys preferences by a Guid: the view's id, or the MD5 of a
        // name such as "usersettings". Map known names back.
        let known: HashMap<JfId, &str> = ["usersettings", "home", "movies", "tvshows", "music"]
            .into_iter()
            .map(|n| (JfId::for_item("", n, false), n))
            .collect();
        let key_of = |g: JfId| known.get(&g).map_or_else(|| g.to_n(), |n| (*n).to_owned());

        let mut map: HashMap<(JfId, String, String), Value> = HashMap::new();
        let mut entry = |user: JfId, item: JfId, client: String| {
            let k = (user, key_of(item), client.clone());
            map.entry(k.clone()).or_insert_with(|| {
                json!({
                    "Id": k.1, "ViewType": "", "SortBy": "SortName", "IndexBy": "",
                    "RememberIndexing": false, "PrimaryImageHeight": 250,
                    "PrimaryImageWidth": 250, "CustomPrefs": {},
                    "ScrollDirection": "Horizontal", "ShowBackdrop": true,
                    "RememberSorting": false, "SortOrder": "Ascending",
                    "ShowSidebar": false, "Client": client,
                })
            });
            k
        };

        let mut sections: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
        for row in self
            .select(
                "HomeSection",
                &["DisplayPreferencesId", "Order", "Type"],
                "",
            )
            .await?
        {
            sections
                .entry(
                    row.try_get::<Option<i64>, _>("DisplayPreferencesId")?
                        .unwrap_or(-1),
                )
                .or_default()
                .push((
                    row.try_get::<Option<i64>, _>("Order")?.unwrap_or(0),
                    row.try_get::<Option<i64>, _>("Type")?.unwrap_or(0),
                ));
        }
        let mut updates: Vec<PrefUpdate> = Vec::new();
        for row in self
            .select(
                "DisplayPreferences",
                &[
                    "Id",
                    "UserId",
                    "ItemId",
                    "Client",
                    "ShowSidebar",
                    "ShowBackdrop",
                    "ScrollDirection",
                    "SkipForwardLength",
                    "SkipBackwardLength",
                    "ChromecastVersion",
                    "EnableNextVideoInfoOverlay",
                    "DashboardTheme",
                    "TvHome",
                ],
                "",
            )
            .await?
        {
            let (Some(u), Some(i)) = (id(row.try_get("UserId")?), id(row.try_get("ItemId")?))
            else {
                continue;
            };
            let client: String = row
                .try_get::<Option<String>, _>("Client")?
                .unwrap_or_default();
            let k = entry(u, i, client);
            let mut top = Map::new();
            top.insert(
                "ShowSidebar".into(),
                row.try_get::<Option<bool>, _>("ShowSidebar")?
                    .unwrap_or(false)
                    .into(),
            );
            top.insert(
                "ShowBackdrop".into(),
                row.try_get::<Option<bool>, _>("ShowBackdrop")?
                    .unwrap_or(true)
                    .into(),
            );
            let dir: i64 = row
                .try_get::<Option<i64>, _>("ScrollDirection")?
                .unwrap_or(0);
            top.insert(
                "ScrollDirection".into(),
                if dir == 1 { "Vertical" } else { "Horizontal" }.into(),
            );
            let mut custom = Map::new();
            custom.insert(
                "skipForwardLength".into(),
                row.try_get::<Option<i64>, _>("SkipForwardLength")?
                    .unwrap_or(30_000)
                    .to_string()
                    .into(),
            );
            custom.insert(
                "skipBackLength".into(),
                row.try_get::<Option<i64>, _>("SkipBackwardLength")?
                    .unwrap_or(10_000)
                    .to_string()
                    .into(),
            );
            let cc: i64 = row
                .try_get::<Option<i64>, _>("ChromecastVersion")?
                .unwrap_or(0);
            custom.insert(
                "chromecastVersion".into(),
                if cc == 1 { "unstable" } else { "stable" }.into(),
            );
            custom.insert(
                "enableNextVideoInfoOverlay".into(),
                row.try_get::<Option<bool>, _>("EnableNextVideoInfoOverlay")?
                    .unwrap_or(true)
                    .to_string()
                    .into(),
            );
            if let Some(t) = row.try_get::<Option<String>, _>("DashboardTheme")? {
                custom.insert("dashboardtheme".into(), t.into());
            }
            if let Some(t) = row.try_get::<Option<String>, _>("TvHome")? {
                custom.insert("tvhome".into(), t.into());
            }
            let pid: i64 = row.try_get::<Option<i64>, _>("Id")?.unwrap_or(-1);
            if let Some(mut s) = sections.remove(&pid) {
                s.sort_unstable();
                for (order, kind) in s {
                    if let Some(name) = named(&HOME_SECTIONS, kind) {
                        custom.insert(format!("homesection{order}"), name.into());
                    }
                }
            }
            updates.push((k, top, custom));
        }
        for row in self
            .select(
                "CustomItemDisplayPreferences",
                &["UserId", "ItemId", "Client", "Key", "Value"],
                "",
            )
            .await?
        {
            let (Some(u), Some(i), Some(key)) = (
                id(row.try_get("UserId")?),
                id(row.try_get("ItemId")?),
                row.try_get::<Option<String>, _>("Key")?,
            ) else {
                continue;
            };
            let client: String = row
                .try_get::<Option<String>, _>("Client")?
                .unwrap_or_default();
            let k = entry(u, i, client);
            let mut custom = Map::new();
            custom.insert(
                key,
                row.try_get::<Option<String>, _>("Value")?
                    .map_or(Value::Null, Value::String),
            );
            updates.push((k, Map::new(), custom));
        }
        for (k, top, custom) in updates {
            if let Some(v) = map.get_mut(&k) {
                for (a, b) in top {
                    v[a] = b;
                }
                for (a, b) in custom {
                    v["CustomPrefs"][a] = b;
                }
            }
        }
        Ok(map.into_iter().map(|((u, i, c), v)| (u, i, c, v)).collect())
    }

    pub(crate) async fn segments(&self) -> Result<Vec<OldSegment>, sqlx::Error> {
        let rows = self
            .select(
                "MediaSegments",
                &[
                    "Id",
                    "ItemId",
                    "Type",
                    "StartTicks",
                    "EndTicks",
                    "SegmentProviderId",
                ],
                "",
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(OldSegment {
                    id: id(r.try_get("Id").ok()?)?,
                    item: id(r.try_get("ItemId").ok()?)?,
                    kind: named(&SEGMENT_TYPES, r.try_get("Type").ok()?)?.to_owned(),
                    start: r.try_get("StartTicks").ok()?,
                    end: r.try_get("EndTicks").ok()?,
                    provider: r.try_get("SegmentProviderId").ok()?,
                })
            })
            .collect())
    }

    /// Versions merged by hand (`MergeVersions`): (alternate, primary)
    /// pairs from `LinkedChildren` rows of type LinkedAlternateVersion.
    pub(crate) async fn merged_versions(&self) -> Result<Vec<(JfId, JfId)>, sqlx::Error> {
        let rows = self
            .select(
                "LinkedChildren",
                &["ParentId", "ChildId"],
                "WHERE ChildType = 3",
            )
            .await?;
        let mut out = Vec::new();
        for row in rows {
            if let (Some(primary), Some(alt)) =
                (id(row.try_get("ParentId")?), id(row.try_get("ChildId")?))
            {
                out.push((alt, primary));
            }
        }
        Ok(out)
    }

    pub(crate) async fn trickplay(&self) -> Result<Vec<OldTrickplay>, sqlx::Error> {
        let rows = self
            .select(
                "TrickplayInfos",
                &[
                    "ItemId",
                    "Width",
                    "Height",
                    "TileWidth",
                    "TileHeight",
                    "ThumbnailCount",
                    "Interval",
                    "Bandwidth",
                ],
                "",
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let n = |c: &str| r.try_get::<Option<i64>, _>(c).ok().flatten();
                Some(OldTrickplay {
                    item: id(r.try_get("ItemId").ok()?)?,
                    info: jf_db::TrickplayInfo {
                        width: n("Width")?,
                        height: n("Height")?,
                        tile_width: n("TileWidth")?,
                        tile_height: n("TileHeight")?,
                        thumbnail_count: n("ThumbnailCount")?,
                        interval_ms: n("Interval")?,
                        bandwidth: n("Bandwidth").unwrap_or(0),
                    },
                })
            })
            .filter(|t| t.info.width > 0 && t.info.thumbnail_count > 0)
            .collect())
    }

    /// Playback Reporting's `PlaybackActivity`, from
    /// `data/playback_reporting.db` if present.
    pub(crate) async fn playback_reporting(
        &self,
        config_dir: &Path,
        tz: chrono_tz::Tz,
    ) -> Result<Vec<OldPlayback>, sqlx::Error> {
        let path = config_dir.join("data").join("playback_reporting.db");
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let dir = self.snapshot.path().join("playback_reporting");
        std::fs::create_dir_all(&dir)
            .map_err(|e| sqlx::Error::Configuration(format!("temporary folder: {e}").into()))?;
        let pool = open_snapshot(&path, &dir).await?;
        let schema = read_schema(&pool).await?;
        if !schema.contains_key("PlaybackActivity") {
            pool.close().await;
            return Ok(Vec::new());
        }
        let cols = select_list(
            &schema,
            "PlaybackActivity",
            "",
            &[
                "DateCreated",
                "UserId",
                "ItemId",
                "ItemType",
                "ItemName",
                "PlaybackMethod",
                "ClientName",
                "DeviceName",
                "PlayDuration",
            ],
        );
        let rows = sqlx::query(&format!("SELECT {cols} FROM PlaybackActivity"))
            .fetch_all(&pool)
            .await?;
        pool.close().await;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let s = |c: &str| r.try_get::<Option<String>, _>(c).ok().flatten();
                Some(OldPlayback {
                    // The plugin writes the server's local time.
                    at: local_date(s("DateCreated").as_deref()?, tz)?,
                    user: id(s("UserId"))?,
                    item: id(s("ItemId"))?,
                    item_type: s("ItemType"),
                    item_name: s("ItemName"),
                    method: s("PlaybackMethod"),
                    client: s("ClientName"),
                    device: s("DeviceName"),
                    seconds: r
                        .try_get::<Option<i64>, _>("PlayDuration")
                        .ok()
                        .flatten()
                        .unwrap_or(0),
                })
            })
            .collect())
    }
}

fn expand_virtual(virtual_paths: &[(&str, String)], path: String) -> String {
    for (token, real) in virtual_paths {
        if path
            .get(..token.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(token))
        {
            return format!("{real}{}", &path[token.len()..]);
        }
    }
    path
}

/// Probe facts from the old server for one item.
pub(crate) struct OldMedia {
    /// The file size they were taken at.
    pub size: Option<i64>,
    pub info: MediaInfo,
}

/// The container name our prober would report for a file, from its
/// extension (the old database doesn't store it).
fn container_for(path: &str) -> Option<String> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    Some(
        match ext.as_str() {
            "m4v" | "mov" | "3gp" => "mov",
            "m2ts" | "mts" | "ts" => "ts",
            "mpg" | "vob" => "mpeg",
            "wmv" | "wma" | "asf" => "asf",
            "opus" | "oga" => "ogg",
            "iso" => return None,
            e => e,
        }
        .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_options_from_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<LibraryOptions xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <Enabled>true</Enabled>
  <EnableTrickplayImageExtraction>false</EnableTrickplayImageExtraction>
  <AutomaticRefreshIntervalDays>30</AutomaticRefreshIntervalDays>
  <SeasonZeroDisplayName>Specials &amp; Extras</SeasonZeroDisplayName>
  <SubtitleDownloadLanguages>
    <string>eng</string>
    <string>spa</string>
  </SubtitleDownloadLanguages>
  <DisabledLyricFetchers />
  <PathInfos>
    <MediaPathInfo><Path>/data/movies</Path></MediaPathInfo>
  </PathInfos>
  <TypeOptions><TypeOptions><Type>Movie</Type></TypeOptions></TypeOptions>
</LibraryOptions>"#;
        let o = library_options(xml);
        assert_eq!(
            o,
            json!({
                "Enabled": true,
                "EnableTrickplayImageExtraction": false,
                "AutomaticRefreshIntervalDays": 30,
                "SeasonZeroDisplayName": "Specials & Extras",
                "SubtitleDownloadLanguages": ["eng", "spa"],
            })
        );
    }

    #[test]
    fn virtual_paths_expand() {
        let v = [
            ("%AppDataPath%", "/config/data".to_owned()),
            ("%MetadataPath%", "/config/metadata".to_owned()),
        ];
        let e = |p: &str| expand_virtual(&v, p.to_owned());
        assert_eq!(e("%appdatapath%/playlists/x"), "/config/data/playlists/x");
        assert_eq!(
            e("%MetadataPath%/library/a.jpg"),
            "/config/metadata/library/a.jpg"
        );
        // A multi-byte character where a token would end must not panic.
        assert_eq!(e("/media/films/éclair.mkv"), "/media/films/éclair.mkv");
        assert_eq!(e("/media/é"), "/media/é");
    }

    #[test]
    fn playback_reporting_times_are_local() {
        let t = local_date("2026-07-01 21:00:00", chrono_tz::America::Los_Angeles).unwrap();
        assert_eq!(t.to_rfc3339(), "2026-07-02T04:00:00+00:00");
        let t = local_date("2026-12-01 21:00:00.1234567", chrono_tz::UTC).unwrap();
        assert_eq!(t.to_rfc3339(), "2026-12-01T21:00:00.123456700+00:00");
    }

    #[test]
    fn playlist_data() {
        let data = r#"{"OwnerUserId":"11111111-2222-3333-4444-555555555555",
            "OpenAccess":false,"PlaylistMediaType":"Audio",
            "Shares":[{"UserId":"66666666-2222-3333-4444-555555555555","CanEdit":true}],
            "LinkedChildren":[
              {"Path":"/mnt/speedy/Music/a.flac","Type":"Manual","ItemId":"aaaaaaaa-0000-0000-0000-000000000001"},
              {"Path":"/mnt/speedy/Music/b.flac","Type":"Manual"},
              {"Type":"Manual","LibraryItemId":"bbbbbbbb000000000000000000000002"}]}"#;
        let p = parse_playlist(JfId::new_random(), "Mix".into(), None, data).unwrap();
        assert_eq!(p.media_type.as_deref(), Some("Audio"));
        assert_eq!(p.shares.len(), 1);
        assert!(p.shares[0].1);
        assert_eq!(p.entries.len(), 3);
        assert!(p.entries[1].0.is_none());
        assert_eq!(
            p.entries[2].0.unwrap().to_n(),
            "bbbbbbbb000000000000000000000002"
        );
    }

    #[test]
    fn playlist_without_data_is_kept() {
        let p = parse_playlist(JfId::new_random(), "Old".into(), None, "").unwrap();
        assert!(p.entries.is_empty() && p.owner.is_none());
    }

    #[test]
    fn old_xml_lists() {
        let x = "<Item><PlaylistItems><PlaylistItem><Path>/m/a &amp; b.flac</Path></PlaylistItem>\
                 <PlaylistItem><Path>/m/c.flac</Path></PlaylistItem></PlaylistItems></Item>";
        assert_eq!(xml_paths(x), ["/m/a & b.flac", "/m/c.flac"]);
    }

    #[test]
    fn missing_columns_read_as_null() {
        let mut schema = HashMap::new();
        schema.insert("T".to_owned(), HashSet::from(["A".to_owned()]));
        assert_eq!(
            select_list(&schema, "T", "t", &["A", "B"]),
            "t.\"A\" AS \"A\", NULL AS \"B\""
        );
    }
}

/// Jellyfin's `(index, external)` streams of one item, in index order, to
/// this server's numbering: the file's own streams from 0 in their order,
/// then the sidecars.
fn map_stream_indexes(streams: &[(i32, bool)]) -> HashMap<i32, i32> {
    let mut map = HashMap::new();
    let mut external_before = 0;
    let mut last_internal = -1;
    for &(index, external) in streams {
        if external {
            external_before += 1;
        } else {
            let new = index - external_before;
            last_internal = last_internal.max(new);
            map.insert(index, new);
        }
    }
    let mut next = last_internal + 1;
    for &(index, external) in streams {
        if external {
            map.insert(index, next);
            next += 1;
        }
    }
    map
}

#[cfg(test)]
mod stream_index_tests {
    use super::map_stream_indexes;

    #[test]
    fn sidecars_move_after_the_files_streams() {
        // Jellyfin: 0 sidecar srt, 1 video, 2 audio, 3 audio, 4 embedded srt.
        let m = map_stream_indexes(&[(0, true), (1, false), (2, false), (3, false), (4, false)]);
        assert_eq!(m[&1], 0);
        assert_eq!(m[&2], 1);
        assert_eq!(m[&4], 3);
        assert_eq!(m[&0], 4);
    }

    #[test]
    fn no_sidecars_no_change() {
        let m = map_stream_indexes(&[(0, false), (1, false)]);
        assert_eq!((m[&0], m[&1]), (0, 1));
    }
}
