//! The dashboard's activity log, and the bookkeeping behind the "User data
//! cleanup" task.

use jf_core::id::JfId;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Db, Result, now, parse_time};

/// One activity log entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub id: i64,
    pub name: String,
    pub overview: Option<String>,
    pub short_overview: Option<String>,
    /// What happened: `AuthenticationSucceeded`, `VideoPlayback`,
    /// `TaskFailed`, ...
    pub kind: String,
    pub item_id: Option<String>,
    /// `None` for entries about no user.
    pub user_id: Option<JfId>,
    pub date: chrono::DateTime<chrono::Utc>,
    /// `Information`, `Warning` or `Error`.
    pub severity: String,
}

/// An entry to add.
#[derive(Debug, Clone, Default)]
pub struct NewActivity {
    pub name: String,
    pub overview: Option<String>,
    pub short_overview: Option<String>,
    pub kind: String,
    pub item_id: Option<String>,
    pub user_id: Option<JfId>,
    /// Defaults to `Information`.
    pub severity: Option<String>,
    /// Defaults to now (the importer passes the original time).
    pub date: Option<chrono::DateTime<chrono::Utc>>,
}

/// Columns `/System/ActivityLog/Entries` can sort by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivitySort {
    Name,
    Overview,
    ShortOverview,
    Type,
    DateCreated,
    Username,
    LogSeverity,
}

/// Filters and paging for the activity log; all optional.
#[derive(Debug, Clone, Default)]
pub struct ActivityQuery {
    pub start: Option<i64>,
    pub limit: Option<i64>,
    pub min_date: Option<chrono::DateTime<chrono::Utc>>,
    pub max_date: Option<chrono::DateTime<chrono::Utc>>,
    pub has_user_id: Option<bool>,
    /// Substring matches, as Jellyfin's `Contains`.
    pub name: Option<String>,
    pub overview: Option<String>,
    pub short_overview: Option<String>,
    pub username: Option<String>,
    /// Exact matches.
    pub kind: Option<String>,
    pub item_id: Option<String>,
    pub severity: Option<String>,
    /// Newest first when empty.
    pub order: Vec<(ActivitySort, bool)>,
}

const NIL: &str = "00000000000000000000000000000000";

type Row = (
    i64,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    String,
);

fn activity(r: Row) -> Activity {
    let (id, name, overview, short_overview, kind, item_id, user_id, date, severity) = r;
    Activity {
        id,
        name,
        overview,
        short_overview,
        kind,
        item_id,
        user_id: (user_id != NIL).then(|| user_id.parse().ok()).flatten(),
        date: parse_time(&date),
        severity,
    }
}

fn like(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

impl ActivityQuery {
    fn filter<'a>(&'a self, q: &mut QueryBuilder<'a, Sqlite>) {
        q.push(" FROM activity_log a LEFT JOIN users u ON u.id = a.user_id WHERE 1 = 1");
        let stamp = |d: &chrono::DateTime<chrono::Utc>| {
            d.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
        };
        if let Some(d) = &self.min_date {
            q.push(" AND a.date >= ").push_bind(stamp(d));
        }
        if let Some(d) = &self.max_date {
            q.push(" AND a.date <= ").push_bind(stamp(d));
        }
        match self.has_user_id {
            Some(true) => {
                q.push(" AND a.user_id <> ").push_bind(NIL);
            }
            Some(false) => {
                q.push(" AND a.user_id = ").push_bind(NIL);
            }
            None => {}
        }
        for (col, v) in [
            ("a.name", &self.name),
            ("a.overview", &self.overview),
            ("a.short_overview", &self.short_overview),
            ("u.name", &self.username),
        ] {
            if let Some(v) = v {
                q.push(format!(" AND {col} LIKE "))
                    .push_bind(like(v))
                    .push(" ESCAPE '\\'");
            }
        }
        for (col, v) in [
            ("a.type", &self.kind),
            ("a.item_id", &self.item_id),
            ("a.severity", &self.severity),
        ] {
            if let Some(v) = v {
                q.push(format!(" AND {col} = ")).push_bind(v);
            }
        }
    }
}

impl Db {
    /// Add an entry; returns its id.
    pub async fn add_activity(&self, a: &NewActivity) -> Result<i64> {
        let date = a.date.map_or_else(now, |d| {
            d.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
        });
        let id = sqlx::query_scalar(
            "INSERT INTO activity_log
                 (name, overview, short_overview, type, item_id, user_id, date, severity)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(&a.name)
        .bind(&a.overview)
        .bind(&a.short_overview)
        .bind(&a.kind)
        .bind(&a.item_id)
        .bind(a.user_id.map_or_else(|| NIL.to_owned(), |u| u.to_n()))
        .bind(date)
        .bind(a.severity.as_deref().unwrap_or("Information"))
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Add an entry carried over from an old server, unless the same
    /// entry (time, type, text) is already there: re-running an import
    /// adds nothing twice. Returns whether it was added.
    pub async fn import_activity(&self, a: &NewActivity) -> Result<bool> {
        let Some(date) = a.date else {
            return Ok(false);
        };
        let stamp = date.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM activity_log WHERE date = ? AND type = ? AND name = ? LIMIT 1",
        )
        .bind(&stamp)
        .bind(&a.kind)
        .bind(&a.name)
        .fetch_optional(&self.pool)
        .await?;
        if exists.is_some() {
            return Ok(false);
        }
        self.add_activity(a).await?;
        Ok(true)
    }

    /// One page of entries and the total that match.
    pub async fn activity(&self, query: &ActivityQuery) -> Result<(Vec<Activity>, i64)> {
        let mut q = QueryBuilder::<Sqlite>::new("SELECT COUNT(*)");
        query.filter(&mut q);
        let total: i64 = q.build_query_scalar().fetch_one(&self.pool).await?;

        let mut q = QueryBuilder::<Sqlite>::new(
            "SELECT a.id, a.name, a.overview, a.short_overview, a.type, a.item_id,
                    a.user_id, a.date, a.severity",
        );
        query.filter(&mut q);
        q.push(" ORDER BY ");
        if query.order.is_empty() {
            q.push("a.date DESC, a.id DESC");
        } else {
            for (i, (by, asc)) in query.order.iter().enumerate() {
                if i > 0 {
                    q.push(", ");
                }
                q.push(match by {
                    ActivitySort::Name => "a.name",
                    ActivitySort::Overview => "a.overview",
                    ActivitySort::ShortOverview => "a.short_overview",
                    ActivitySort::Type => "a.type",
                    ActivitySort::DateCreated => "a.date",
                    ActivitySort::Username => "u.name",
                    ActivitySort::LogSeverity => {
                        "CASE a.severity WHEN 'Trace' THEN 0 WHEN 'Debug' THEN 1 \
                         WHEN 'Information' THEN 2 WHEN 'Warning' THEN 3 \
                         WHEN 'Error' THEN 4 WHEN 'Critical' THEN 5 ELSE 6 END"
                    }
                });
                q.push(if *asc { " ASC" } else { " DESC" });
            }
            q.push(", a.id DESC");
        }
        q.push(" LIMIT ")
            .push_bind(query.limit.filter(|l| *l >= 0).unwrap_or(-1))
            .push(" OFFSET ")
            .push_bind(query.start.unwrap_or(0).max(0));
        let rows: Vec<Row> = q.build_query_as().fetch_all(&self.pool).await?;
        Ok((rows.into_iter().map(activity).collect(), total))
    }

    /// Delete entries older than `before`; returns how many.
    pub async fn delete_activity_before(
        &self,
        before: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64> {
        let r = sqlx::query("DELETE FROM activity_log WHERE date < ?")
            .bind(before.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected())
    }

    /// Note which items with user data are gone (and which came back), then
    /// forget user data of items gone since before `cutoff`. Returns
    /// (items gone, user data rows deleted). Play history is kept.
    pub async fn clean_detached_user_data(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<(i64, u64)> {
        let mut tx = self.write_tx().await?;
        sqlx::query(
            "DELETE FROM user_data_detached
             WHERE item_id IN (SELECT id FROM items)
                OR item_id NOT IN (SELECT item_id FROM user_item_data)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO user_data_detached (item_id, since)
             SELECT DISTINCT d.item_id, ? FROM user_item_data d
             WHERE NOT EXISTS (SELECT 1 FROM items i WHERE i.id = d.item_id)",
        )
        .bind(now())
        .execute(&mut *tx)
        .await?;
        let gone: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_data_detached")
            .fetch_one(&mut *tx)
            .await?;
        let cutoff = cutoff.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let deleted = sqlx::query(
            "DELETE FROM user_item_data WHERE item_id IN
                 (SELECT item_id FROM user_data_detached WHERE since < ?)",
        )
        .bind(&cutoff)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query("DELETE FROM user_data_detached WHERE since < ?")
            .bind(&cutoff)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok((gone, deleted))
    }

    /// `PRAGMA optimize`, `VACUUM` and a WAL checkpoint, as Jellyfin's
    /// "Optimize database" task runs them.
    pub async fn optimize(&self) -> Result<()> {
        for stmt in [
            "PRAGMA wal_checkpoint(TRUNCATE)",
            "PRAGMA optimize",
            "VACUUM",
            "PRAGMA wal_checkpoint(TRUNCATE)",
        ] {
            sqlx::query(stmt).execute(&self.pool).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pages_filters_and_sorts() {
        let db = Db::open_in_memory().await.unwrap();
        let user = db
            .create_user(
                "alice",
                None,
                &serde_json::json!({}),
                &serde_json::json!({}),
            )
            .await
            .unwrap();
        for (name, kind, uid) in [
            ("alice is playing A on TV", "VideoPlayback", Some(user.id)),
            ("Scan failed", "TaskFailed", None),
            (
                "alice successfully authenticated",
                "AuthenticationSucceeded",
                Some(user.id),
            ),
        ] {
            db.add_activity(&NewActivity {
                name: name.into(),
                kind: kind.into(),
                user_id: uid,
                ..NewActivity::default()
            })
            .await
            .unwrap();
        }
        let (all, total) = db.activity(&ActivityQuery::default()).await.unwrap();
        assert_eq!(total, 3);
        assert_eq!(all[0].kind, "AuthenticationSucceeded", "newest first");
        let (some, total) = db
            .activity(&ActivityQuery {
                has_user_id: Some(true),
                limit: Some(1),
                ..ActivityQuery::default()
            })
            .await
            .unwrap();
        assert_eq!((some.len(), total), (1, 2));
        let (by_user, _) = db
            .activity(&ActivityQuery {
                username: Some("ALI".into()),
                kind: Some("VideoPlayback".into()),
                ..ActivityQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(by_user.len(), 1);
        assert_eq!(by_user[0].user_id, Some(user.id));
        let (sorted, _) = db
            .activity(&ActivityQuery {
                order: vec![(ActivitySort::Name, true)],
                ..ActivityQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(sorted[0].name, "Scan failed");
        assert_eq!(sorted[2].name, "alice successfully authenticated");
        let gone = db
            .delete_activity_before(chrono::Utc::now() + chrono::Duration::seconds(1))
            .await
            .unwrap();
        assert_eq!(gone, 3);
    }
}
