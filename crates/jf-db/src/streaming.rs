//! Spotify and Tidal accounts linked by users, and sign-ins in progress.

use chrono::{DateTime, Duration, Utc};
use jf_core::id::JfId;

use crate::{Db, Result, now, parse_time};

/// How long a sign-in may take between leaving for the service and
/// coming back.
const LINK_REQUEST_TTL_MINUTES: i64 = 15;

/// A linked account and its tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamingAccount {
    pub user_id: JfId,
    /// `spotify` or `tidal`.
    pub provider: String,
    /// The user's id on the service.
    pub external_id: Option<String>,
    pub display_name: Option<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: DateTime<Utc>,
    /// Space-separated, as granted.
    pub scopes: String,
    pub linked_at: DateTime<Utc>,
}

/// A sign-in waiting for the service to send the user back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamingLinkRequest {
    pub user_id: JfId,
    pub provider: String,
    pub verifier: String,
    pub redirect_uri: String,
}

type AccountRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    String,
);

const ACCOUNT_COLS: &str = "user_id, provider, external_id, display_name, access_token, \
     refresh_token, expires_at, scopes, linked_at";

fn account(r: AccountRow) -> Option<StreamingAccount> {
    Some(StreamingAccount {
        user_id: r.0.parse().ok()?,
        provider: r.1,
        external_id: r.2,
        display_name: r.3,
        access_token: r.4,
        refresh_token: r.5,
        expires_at: parse_time(&r.6),
        scopes: r.7,
        linked_at: parse_time(&r.8),
    })
}

impl Db {
    /// Remember a sign-in that is leaving for the service. Old unfinished
    /// ones are dropped on the way.
    pub async fn start_streaming_link(
        &self,
        state: &str,
        user: JfId,
        provider: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<()> {
        let cutoff = (Utc::now() - Duration::minutes(LINK_REQUEST_TTL_MINUTES))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        sqlx::query("DELETE FROM streaming_link_requests WHERE created_at < ?")
            .bind(&cutoff)
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "INSERT INTO streaming_link_requests
                (state, user_id, provider, verifier, redirect_uri, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(state)
        .bind(user.to_n())
        .bind(provider)
        .bind(verifier)
        .bind(redirect_uri)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Take (and forget) the sign-in a service's redirect names. `None`
    /// when it is unknown, used already or too old.
    pub async fn take_streaming_link(&self, state: &str) -> Result<Option<StreamingLinkRequest>> {
        let row: Option<(String, String, String, String, String)> = sqlx::query_as(
            "DELETE FROM streaming_link_requests WHERE state = ?
             RETURNING user_id, provider, verifier, redirect_uri, created_at",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(
            row.and_then(|(user, provider, verifier, redirect_uri, at)| {
                let fresh =
                    Utc::now() - parse_time(&at) < Duration::minutes(LINK_REQUEST_TTL_MINUTES);
                fresh.then_some(StreamingLinkRequest {
                    user_id: user.parse().ok()?,
                    provider,
                    verifier,
                    redirect_uri,
                })
            }),
        )
    }

    /// Store a newly linked account, replacing an earlier link to the
    /// same service.
    pub async fn save_streaming_account(&self, a: &StreamingAccount) -> Result<()> {
        let ts = now();
        // A different account on the service: the likes agreed with the
        // old one mean nothing for it, so start the two-way sync afresh.
        sqlx::query(
            "DELETE FROM streaming_favourites WHERE user_id = ?1 AND provider = ?2
                AND EXISTS (SELECT 1 FROM streaming_accounts WHERE user_id = ?1
                    AND provider = ?2 AND external_id IS NOT ?3)",
        )
        .bind(a.user_id.to_n())
        .bind(&a.provider)
        .bind(&a.external_id)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO streaming_accounts
                (user_id, provider, external_id, display_name, access_token,
                 refresh_token, expires_at, scopes, linked_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (user_id, provider) DO UPDATE SET
                external_id = excluded.external_id,
                display_name = excluded.display_name,
                access_token = excluded.access_token,
                refresh_token = excluded.refresh_token,
                expires_at = excluded.expires_at,
                scopes = excluded.scopes,
                linked_at = excluded.linked_at,
                updated_at = excluded.updated_at",
        )
        .bind(a.user_id.to_n())
        .bind(&a.provider)
        .bind(&a.external_id)
        .bind(&a.display_name)
        .bind(&a.access_token)
        .bind(&a.refresh_token)
        .bind(
            a.expires_at
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        )
        .bind(&a.scopes)
        .bind(
            a.linked_at
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        )
        .bind(ts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Store refreshed tokens. A service that sends no new refresh token
    /// keeps the old one.
    pub async fn update_streaming_tokens(
        &self,
        user: JfId,
        provider: &str,
        access_token: &str,
        refresh_token: Option<&str>,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE streaming_accounts SET access_token = ?,
                refresh_token = COALESCE(?, refresh_token), expires_at = ?, updated_at = ?
             WHERE user_id = ? AND provider = ?",
        )
        .bind(access_token)
        .bind(refresh_token)
        .bind(expires_at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
        .bind(now())
        .bind(user.to_n())
        .bind(provider)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A user's linked accounts.
    pub async fn streaming_accounts(&self, user: JfId) -> Result<Vec<StreamingAccount>> {
        let rows: Vec<AccountRow> = sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLS} FROM streaming_accounts WHERE user_id = ? ORDER BY provider"
        ))
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(account).collect())
    }

    /// A user's account on one service.
    pub async fn streaming_account(
        &self,
        user: JfId,
        provider: &str,
    ) -> Result<Option<StreamingAccount>> {
        let row: Option<AccountRow> = sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLS} FROM streaming_accounts WHERE user_id = ? AND provider = ?"
        ))
        .bind(user.to_n())
        .bind(provider)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(account))
    }

    /// Every linked account on one service (for background syncs).
    pub async fn streaming_accounts_for(&self, provider: &str) -> Result<Vec<StreamingAccount>> {
        let rows: Vec<AccountRow> = sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLS} FROM streaming_accounts WHERE provider = ? ORDER BY user_id"
        ))
        .bind(provider)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(account).collect())
    }

    /// Unlink a service. True when there was a link.
    pub async fn delete_streaming_account(&self, user: JfId, provider: &str) -> Result<bool> {
        sqlx::query("DELETE FROM streaming_favourites WHERE user_id = ? AND provider = ?")
            .bind(user.to_n())
            .bind(provider)
            .execute(&self.pool)
            .await?;
        let r = sqlx::query("DELETE FROM streaming_accounts WHERE user_id = ? AND provider = ?")
            .bind(user.to_n())
            .bind(provider)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }
}

/// A library track as the matcher sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioMatchRow {
    pub id: JfId,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub run_time_ticks: Option<i64>,
    pub isrc: Option<String>,
    pub mb_recording: Option<String>,
}

/// A stored match (or miss) for a service track.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredMatch {
    pub provider: String,
    pub external_id: String,
    pub item_id: Option<JfId>,
    pub method: Option<String>,
    pub score: Option<f64>,
    pub isrc: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<i64>,
    pub manual: bool,
}

type MatchRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<f64>,
    Option<String>,
    String,
    String,
    Option<String>,
    Option<i64>,
    bool,
);

fn stored(r: MatchRow) -> StoredMatch {
    StoredMatch {
        provider: r.0,
        external_id: r.1,
        item_id: r.2.and_then(|s| s.parse().ok()),
        method: r.3,
        score: r.4,
        isrc: r.5,
        title: r.6,
        artist: r.7,
        album: r.8,
        duration_ms: r.9,
        manual: r.10,
    }
}

const MATCH_COLS: &str = "provider, external_id, item_id, method, score, isrc, title, artist, \
     album, duration_ms, manual";

impl Db {
    /// Every audio track with what matching needs. About 160k rows on a
    /// big library; read once per sync run.
    pub async fn audio_match_rows(&self) -> Result<Vec<AudioMatchRow>> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT i.id, i.name, json_extract(i.metadata, '$.Artists'),
                    json_extract(i.metadata, '$.Album'), i.run_time_ticks,
                    (SELECT value FROM item_external_ids e
                      WHERE e.item_id = i.id AND e.provider = 'Isrc'),
                    (SELECT value FROM item_external_ids e
                      WHERE e.item_id = i.id AND e.provider = 'MusicBrainzRecording')
               FROM items i WHERE i.kind = 'Audio'",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, title, artists, album, ticks, isrc, mb)| {
                Some(AudioMatchRow {
                    id: id.parse().ok()?,
                    title,
                    artists: artists
                        .and_then(|a| serde_json::from_str(&a).ok())
                        .unwrap_or_default(),
                    album,
                    run_time_ticks: ticks,
                    isrc,
                    mb_recording: mb,
                })
            })
            .collect())
    }

    /// Stored matches for service tracks, by external id.
    pub async fn streaming_matches(
        &self,
        provider: &str,
        external_ids: &[String],
    ) -> Result<Vec<StoredMatch>> {
        let mut out = Vec::new();
        for chunk in external_ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT {MATCH_COLS} FROM streaming_matches
                  WHERE provider = ? AND external_id IN ({marks})"
            );
            let mut q = sqlx::query_as::<_, MatchRow>(&sql).bind(provider);
            for id in chunk {
                q = q.bind(id);
            }
            out.extend(q.fetch_all(&self.pool).await?.into_iter().map(stored));
        }
        Ok(out)
    }

    /// Store a match result. A manual pick already stored is kept unless
    /// this one is manual too.
    pub async fn save_streaming_match(&self, m: &StoredMatch) -> Result<()> {
        sqlx::query(
            "INSERT INTO streaming_matches
                (provider, external_id, item_id, method, score, isrc, title, artist,
                 album, duration_ms, manual, matched_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (provider, external_id) DO UPDATE SET
                item_id = excluded.item_id, method = excluded.method,
                score = excluded.score, isrc = excluded.isrc, title = excluded.title,
                artist = excluded.artist, album = excluded.album,
                duration_ms = excluded.duration_ms, manual = excluded.manual,
                matched_at = excluded.matched_at
             WHERE streaming_matches.manual = 0 OR excluded.manual = 1",
        )
        .bind(&m.provider)
        .bind(&m.external_id)
        .bind(m.item_id.map(|i| i.to_n()))
        .bind(&m.method)
        .bind(m.score)
        .bind(&m.isrc)
        .bind(&m.title)
        .bind(&m.artist)
        .bind(&m.album)
        .bind(m.duration_ms)
        .bind(m.manual)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Service tracks that were not found, newest first (to retry after
    /// scans, and for the "missing" lists).
    pub async fn unmatched_streaming_tracks(&self, provider: &str) -> Result<Vec<StoredMatch>> {
        let rows: Vec<MatchRow> = sqlx::query_as(&format!(
            "SELECT {MATCH_COLS} FROM streaming_matches
              WHERE provider = ? AND item_id IS NULL ORDER BY matched_at DESC"
        ))
        .bind(provider)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(stored).collect())
    }

    /// MusicBrainz recording ids known for an ISRC: `None` when never
    /// looked up.
    pub async fn isrc_recordings(&self, isrc: &str) -> Result<Option<Vec<String>>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT recordings FROM isrc_recordings WHERE isrc = ?")
                .bind(isrc)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(r,)| serde_json::from_str(&r).unwrap_or_default()))
    }

    pub async fn save_isrc_recordings(&self, isrc: &str, recordings: &[String]) -> Result<()> {
        sqlx::query(
            "INSERT INTO isrc_recordings (isrc, recordings, fetched_at) VALUES (?, ?, ?)
             ON CONFLICT (isrc) DO UPDATE SET recordings = excluded.recordings,
                fetched_at = excluded.fetched_at",
        )
        .bind(isrc)
        .bind(serde_json::to_string(recordings).unwrap_or_else(|_| "[]".into()))
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl Db {
    /// Audio tracks a user has favourited.
    pub async fn favourite_audio(&self, user: JfId) -> Result<Vec<JfId>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT d.item_id FROM user_item_data d JOIN items i ON i.id = d.item_id
              WHERE d.user_id = ? AND d.is_favorite = 1 AND i.kind = 'Audio'",
        )
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id,)| id.parse().ok())
            .collect())
    }

    /// The likes both sides agreed on after the last favourites sync:
    /// library item to service track.
    pub async fn favourite_snapshot(
        &self,
        user: JfId,
        provider: &str,
    ) -> Result<Vec<(JfId, String)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT item_id, external_id FROM streaming_favourites
              WHERE user_id = ? AND provider = ?",
        )
        .bind(user.to_n())
        .bind(provider)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(i, e)| Some((i.parse().ok()?, e)))
            .collect())
    }

    /// Replace the snapshot after a sync.
    pub async fn save_favourite_snapshot(
        &self,
        user: JfId,
        provider: &str,
        pairs: &[(JfId, String)],
    ) -> Result<()> {
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM streaming_favourites WHERE user_id = ? AND provider = ?")
            .bind(user.to_n())
            .bind(provider)
            .execute(&mut *tx)
            .await?;
        for (item, ext) in pairs {
            sqlx::query(
                "INSERT OR IGNORE INTO streaming_favourites (user_id, provider, item_id, external_id)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(user.to_n())
            .bind(provider)
            .bind(item.to_n())
            .bind(ext)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The service track already matched to a library track, if any
    /// (the best-scoring one).
    pub async fn external_for_item(&self, provider: &str, item: JfId) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT external_id FROM streaming_matches WHERE provider = ? AND item_id = ?
                AND method IS NOT 'search-miss'
              ORDER BY manual DESC, score DESC LIMIT 1",
        )
        .bind(provider)
        .bind(item.to_n())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(e,)| e))
    }

    /// A library track was searched for on the service and not found,
    /// less than `days` ago.
    pub async fn recent_search_miss(&self, provider: &str, item: JfId, days: i64) -> Result<bool> {
        let cutoff = (Utc::now() - Duration::days(days))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT 1 FROM streaming_matches WHERE provider = ? AND external_id = ?
                AND method = 'search-miss' AND matched_at > ?",
        )
        .bind(provider)
        .bind(format!("miss:{}", item.to_n()))
        .bind(cutoff)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }
}

/// One taste signal from a linked account.
#[derive(Debug, Clone, PartialEq)]
pub struct TasteRow {
    pub provider: String,
    /// `top_tracks_short`, `top_artists_long`, `recent`, `saved`,
    /// `followed_artist`, `collection_track`, `collection_artist`, ...
    pub kind: String,
    /// 0 = first in the service's list.
    pub rank: i64,
    pub external_id: String,
    pub isrc: Option<String>,
    /// Track title, or the artist's name for artist signals.
    pub title: String,
    pub artist: String,
    /// The library track or artist, when found.
    pub item_id: Option<JfId>,
    pub method: Option<String>,
    pub score: Option<f64>,
    /// Played or added at, when the service says.
    pub at: Option<DateTime<Utc>>,
}

impl Db {
    /// Replace one account's taste signals.
    pub async fn save_taste_signals(
        &self,
        user: JfId,
        provider: &str,
        rows: &[TasteRow],
    ) -> Result<()> {
        let ts = now();
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM streaming_taste_signals WHERE user_id = ? AND provider = ?")
            .bind(user.to_n())
            .bind(provider)
            .execute(&mut *tx)
            .await?;
        for r in rows {
            sqlx::query(
                "INSERT INTO streaming_taste_signals
                    (user_id, provider, kind, rank, external_id, isrc, title, artist,
                     item_id, method, score, at, refreshed_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(user.to_n())
            .bind(provider)
            .bind(&r.kind)
            .bind(r.rank)
            .bind(&r.external_id)
            .bind(&r.isrc)
            .bind(&r.title)
            .bind(&r.artist)
            .bind(r.item_id.map(|i| i.to_n()))
            .bind(&r.method)
            .bind(r.score)
            .bind(r.at.map(|a| a.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)))
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// A user's taste signals from every linked account, by provider,
    /// kind and rank.
    pub async fn taste_signals(&self, user: JfId) -> Result<Vec<TasteRow>> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            String,
            i64,
            String,
            Option<String>,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<f64>,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT provider, kind, rank, external_id, isrc, title, artist, item_id, method,
                    score, at
               FROM streaming_taste_signals WHERE user_id = ?
              ORDER BY provider, kind, rank",
        )
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| TasteRow {
                provider: r.0,
                kind: r.1,
                rank: r.2,
                external_id: r.3,
                isrc: r.4,
                title: r.5,
                artist: r.6,
                item_id: r.7.and_then(|s| s.parse().ok()),
                method: r.8,
                score: r.9,
                at: r.10.as_deref().map(parse_time),
            })
            .collect())
    }

    /// When an account's taste signals were last refreshed.
    pub async fn taste_refreshed_at(
        &self,
        user: JfId,
        provider: &str,
    ) -> Result<Option<DateTime<Utc>>> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT MAX(refreshed_at) FROM streaming_taste_signals
              WHERE user_id = ? AND provider = ?",
        )
        .bind(user.to_n())
        .bind(provider)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(t,)| t).as_deref().map(parse_time))
    }

    /// Library artists by name (case-insensitive), for artist signals.
    pub async fn music_artists_by_name(
        &self,
        names: &[String],
    ) -> Result<std::collections::HashMap<String, JfId>> {
        let mut out = std::collections::HashMap::new();
        for chunk in names.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT name, id FROM items WHERE kind = 'MusicArtist'
                   AND name COLLATE NOCASE IN ({marks})"
            );
            let mut q = sqlx::query_as::<_, (String, String)>(&sql);
            for n in chunk {
                q = q.bind(n);
            }
            for (name, id) in q.fetch_all(&self.pool).await? {
                if let Ok(id) = id.parse() {
                    out.entry(name.to_lowercase()).or_insert(id);
                }
            }
        }
        Ok(out)
    }
}

impl Db {
    /// Items of one kind carrying a provider id (an album by barcode).
    pub async fn items_by_external(
        &self,
        provider: &str,
        value: &str,
        kind: &str,
    ) -> Result<Vec<JfId>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT e.item_id FROM item_external_ids e JOIN items i ON i.id = e.item_id
              WHERE e.provider = ? AND e.value = ? AND i.kind = ?",
        )
        .bind(provider)
        .bind(value)
        .bind(kind)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(|(i,)| i.parse().ok()).collect())
    }

    /// The album of each track.
    pub async fn albums_of(
        &self,
        tracks: &[JfId],
    ) -> Result<std::collections::HashMap<JfId, JfId>> {
        let mut out = std::collections::HashMap::new();
        for chunk in tracks.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, album_id FROM items WHERE album_id IS NOT NULL AND id IN ({marks})"
            );
            let mut q = sqlx::query_as::<_, (String, String)>(&sql);
            for t in chunk {
                q = q.bind(t.to_n());
            }
            for (t, a) in q.fetch_all(&self.pool).await? {
                if let (Ok(t), Ok(a)) = (t.parse(), a.parse()) {
                    out.insert(t, a);
                }
            }
        }
        Ok(out)
    }

    /// An album's tracks with their names, in disc and track order.
    pub async fn album_track_names(&self, album: JfId) -> Result<Vec<(JfId, String)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, name FROM items WHERE album_id = ? AND kind = 'Audio'
              ORDER BY parent_index_number, index_number, sort_name",
        )
        .bind(album.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(i, n)| Some((i.parse().ok()?, n)))
            .collect())
    }
}
