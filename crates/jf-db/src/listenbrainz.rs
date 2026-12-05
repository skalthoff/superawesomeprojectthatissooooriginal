//! ListenBrainz similar artists and popularity, cached by MusicBrainz id
//! (migration 0175). The refresh task fills these; the recommender reads
//! them.

use std::collections::HashMap;

use crate::{Db, Result, now};

/// What a cached ListenBrainz answer is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LbKind {
    /// An artist's similar artists.
    Similar,
    /// An artist's listens and listeners.
    Artist,
    /// A recording's listens and listeners.
    Recording,
}

impl LbKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Similar => "similar",
            Self::Artist => "artist",
            Self::Recording => "recording",
        }
    }
}

/// Split Jellyfin's `/`-joined provider values into lowercase ids.
fn split_ids(v: &str) -> impl Iterator<Item = String> + '_ {
    v.split('/')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.len() == 36)
}

impl Db {
    /// MusicBrainz ids in the library's tags, most played first:
    /// artist ids for [`LbKind::Similar`] and [`LbKind::Artist`], recording
    /// ids for [`LbKind::Recording`].
    pub async fn lb_library_ids(&self, kind: LbKind) -> Result<Vec<String>> {
        let providers = match kind {
            LbKind::Similar | LbKind::Artist => "'MusicBrainzArtist', 'MusicBrainzAlbumArtist'",
            LbKind::Recording => "'MusicBrainzRecording'",
        };
        let rows: Vec<(String, i64)> = sqlx::query_as(&format!(
            "SELECT e.value, (SELECT COUNT(*) FROM play_events p WHERE p.item_id = e.item_id)
             FROM item_external_ids e
             WHERE e.provider IN ({providers})"
        ))
        .fetch_all(&self.pool)
        .await?;
        let mut plays: HashMap<String, i64> = HashMap::new();
        for (v, n) in rows {
            for id in split_ids(&v) {
                *plays.entry(id).or_insert(0) += n;
            }
        }
        let mut ids: Vec<(String, i64)> = plays.into_iter().collect();
        ids.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(ids.into_iter().map(|(id, _)| id).collect())
    }

    /// Of `ids`, those not asked about since `since` (RFC 3339), in order.
    pub async fn lb_due(&self, kind: LbKind, ids: &[String], since: &str) -> Result<Vec<String>> {
        let fresh: Vec<(String,)> =
            sqlx::query_as("SELECT mbid FROM lb_fetched WHERE kind = ? AND fetched_at >= ?")
                .bind(kind.as_str())
                .bind(since)
                .fetch_all(&self.pool)
                .await?;
        let fresh: std::collections::HashSet<String> = fresh.into_iter().map(|(m,)| m).collect();
        Ok(ids
            .iter()
            .filter(|i| !fresh.contains(*i))
            .cloned()
            .collect())
    }

    /// Record that `ids` were asked about just now.
    pub async fn lb_mark_fetched(&self, kind: LbKind, ids: &[String]) -> Result<()> {
        let at = now();
        let mut tx = self.write_tx().await?;
        for id in ids {
            sqlx::query(
                "INSERT INTO lb_fetched (kind, mbid, fetched_at) VALUES (?, ?, ?)
                 ON CONFLICT (kind, mbid) DO UPDATE SET fetched_at = excluded.fetched_at",
            )
            .bind(kind.as_str())
            .bind(id)
            .bind(&at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Replace an artist's similar artists. Scores are scaled so the best
    /// is 1.
    pub async fn lb_set_similar(&self, artist: &str, similar: &[(String, f64)]) -> Result<()> {
        let best = similar.iter().map(|s| s.1).fold(0.0, f64::max);
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM lb_similar_artists WHERE artist_mbid = ?")
            .bind(artist)
            .execute(&mut *tx)
            .await?;
        if best > 0.0 {
            for (m, s) in similar {
                sqlx::query(
                    "INSERT OR REPLACE INTO lb_similar_artists (artist_mbid, similar_mbid, score)
                     VALUES (?, ?, ?)",
                )
                .bind(artist)
                .bind(m)
                .bind(s / best)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Store listens and listeners for artists or recordings.
    pub async fn lb_set_popularity(&self, kind: LbKind, rows: &[(String, i64, i64)]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        for (m, listens, listeners) in rows {
            sqlx::query(
                "INSERT INTO lb_popularity (kind, mbid, listens, listeners) VALUES (?, ?, ?, ?)
                 ON CONFLICT (kind, mbid) DO UPDATE
                 SET listens = excluded.listens, listeners = excluded.listeners",
            )
            .bind(kind.as_str())
            .bind(m)
            .bind(listens)
            .bind(listeners)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Every cached similar-artist pair: (artist, similar, 0 to 1).
    pub async fn rec_lb_similar(&self) -> Result<Vec<(String, String, f32)>> {
        let rows: Vec<(String, String, f64)> =
            sqlx::query_as("SELECT artist_mbid, similar_mbid, score FROM lb_similar_artists")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|(a, b, s)| (a, b, s as f32)).collect())
    }

    /// Cached listeners per id, for artists or recordings.
    pub async fn rec_lb_listeners(&self, kind: LbKind) -> Result<Vec<(String, i64)>> {
        Ok(
            sqlx::query_as("SELECT mbid, listeners FROM lb_popularity WHERE kind = ?")
                .bind(kind.as_str())
                .fetch_all(&self.pool)
                .await?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const B: &str = "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11";

    #[tokio::test]
    async fn similar_lists_replace_and_scale() {
        let db = Db::open_in_memory().await.unwrap();
        db.lb_set_similar(A, &[(B.into(), 40.0), ("x".into(), 10.0)])
            .await
            .unwrap();
        db.lb_set_similar(A, &[(B.into(), 8.0)]).await.unwrap();
        assert_eq!(
            db.rec_lb_similar().await.unwrap(),
            vec![(A.to_owned(), B.to_owned(), 1.0)]
        );
    }

    #[tokio::test]
    async fn due_skips_recently_fetched() {
        let db = Db::open_in_memory().await.unwrap();
        let ids = vec![A.to_owned(), B.to_owned()];
        db.lb_mark_fetched(LbKind::Similar, &ids[..1])
            .await
            .unwrap();
        let due = db
            .lb_due(LbKind::Similar, &ids, "2000-01-01T00:00:00Z")
            .await
            .unwrap();
        assert_eq!(due, vec![B.to_owned()]);
        // Other kinds keep their own dates.
        let due = db
            .lb_due(LbKind::Artist, &ids, "2000-01-01T00:00:00Z")
            .await
            .unwrap();
        assert_eq!(due.len(), 2);
        db.lb_set_popularity(LbKind::Artist, &[(A.into(), 100, 7)])
            .await
            .unwrap();
        assert_eq!(
            db.rec_lb_listeners(LbKind::Artist).await.unwrap(),
            vec![(A.to_owned(), 7)]
        );
    }
}
