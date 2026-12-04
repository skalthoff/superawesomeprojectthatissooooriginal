use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use sqlx::FromRow;

use crate::{Db, DbError, Result, now, parse_time};

/// A user account.
#[derive(Debug, Clone)]
pub struct User {
    pub id: JfId,
    pub name: String,
    pub password_hash: Option<String>,
    /// Jellyfin `UserPolicy` JSON.
    pub policy: serde_json::Value,
    /// Jellyfin `UserConfiguration` JSON.
    pub configuration: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub last_activity_at: Option<DateTime<Utc>>,
    /// The profile picture, when one was uploaded or imported.
    pub image_path: Option<String>,
    pub image_modified_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct UserRow {
    id: String,
    name: String,
    password_hash: Option<String>,
    policy: String,
    configuration: String,
    created_at: String,
    last_login_at: Option<String>,
    last_activity_at: Option<String>,
    image_path: Option<String>,
    image_modified_at: Option<String>,
}

impl TryFrom<UserRow> for User {
    type Error = DbError;

    fn try_from(r: UserRow) -> Result<Self> {
        Ok(Self {
            id: r.id.parse().unwrap_or_default(),
            name: r.name,
            password_hash: r.password_hash,
            policy: serde_json::from_str(&r.policy)?,
            configuration: serde_json::from_str(&r.configuration)?,
            created_at: parse_time(&r.created_at),
            last_login_at: r.last_login_at.as_deref().map(parse_time),
            last_activity_at: r.last_activity_at.as_deref().map(parse_time),
            image_path: r.image_path,
            image_modified_at: r.image_modified_at.as_deref().map(parse_time),
        })
    }
}

const COLUMNS: &str = "id, name, password_hash, policy, configuration, created_at, last_login_at, \
     last_activity_at, image_path, image_modified_at";

fn map_unique(e: sqlx::Error) -> DbError {
    match &e {
        sqlx::Error::Database(d) if d.is_unique_violation() => DbError::DuplicateName,
        _ => DbError::Sqlx(e),
    }
}

impl Db {
    pub async fn user_count(&self) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?;
        Ok(n)
    }

    /// Create a user. `policy` and `configuration` are Jellyfin JSON objects.
    pub async fn create_user(
        &self,
        name: &str,
        password_hash: Option<&str>,
        policy: &serde_json::Value,
        configuration: &serde_json::Value,
    ) -> Result<User> {
        let id = JfId::new_random();
        sqlx::query(
            "INSERT INTO users (id, name, password_hash, policy, configuration, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(id.to_n())
        .bind(name)
        .bind(password_hash)
        .bind(policy.to_string())
        .bind(configuration.to_string())
        .bind(now())
        .execute(&self.pool)
        .await
        .map_err(map_unique)?;
        self.user_by_id(id)
            .await?
            .ok_or(DbError::Sqlx(sqlx::Error::RowNotFound))
    }

    pub async fn user_by_id(&self, id: JfId) -> Result<Option<User>> {
        let row: Option<UserRow> =
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM users WHERE id = ?"))
                .bind(id.to_n())
                .fetch_optional(&self.pool)
                .await?;
        row.map(User::try_from).transpose()
    }

    /// Case-insensitive lookup by user name.
    pub async fn user_by_name(&self, name: &str) -> Result<Option<User>> {
        let row: Option<UserRow> =
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM users WHERE name = ?"))
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        row.map(User::try_from).transpose()
    }

    /// All users, oldest first (the first is the setup wizard's admin).
    pub async fn users(&self) -> Result<Vec<User>> {
        let rows: Vec<UserRow> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM users ORDER BY created_at, rowid"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(User::try_from).collect()
    }

    pub async fn rename_user(&self, id: JfId, name: &str) -> Result<()> {
        sqlx::query("UPDATE users SET name = ? WHERE id = ?")
            .bind(name)
            .bind(id.to_n())
            .execute(&self.pool)
            .await
            .map_err(map_unique)?;
        Ok(())
    }

    pub async fn set_password_hash(&self, id: JfId, hash: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(hash)
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Replace a user's `UserPolicy`.
    pub async fn set_user_policy(&self, id: JfId, policy: &serde_json::Value) -> Result<()> {
        sqlx::query("UPDATE users SET policy = ? WHERE id = ?")
            .bind(policy.to_string())
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Replace a user's `UserConfiguration`.
    pub async fn set_user_configuration(&self, id: JfId, config: &serde_json::Value) -> Result<()> {
        sqlx::query("UPDATE users SET configuration = ? WHERE id = ?")
            .bind(config.to_string())
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete a user, with their sessions. Their watch history goes too.
    pub async fn delete_user(&self, id: JfId) -> Result<()> {
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Sign a user out everywhere except `keep`. Returns the tokens removed.
    pub async fn end_user_sessions(&self, id: JfId, keep: Option<&str>) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "DELETE FROM sessions WHERE user_id = ? AND token IS NOT ? RETURNING token",
        )
        .bind(id.to_n())
        .bind(keep)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(t,)| t).collect())
    }

    /// Set or clear a user's profile picture; returns the file it replaced.
    pub async fn set_user_image(&self, id: JfId, path: Option<&str>) -> Result<Option<String>> {
        let old: Option<(Option<String>,)> =
            sqlx::query_as("SELECT image_path FROM users WHERE id = ?")
                .bind(id.to_n())
                .fetch_optional(&self.pool)
                .await?;
        sqlx::query("UPDATE users SET image_path = ?, image_modified_at = ? WHERE id = ?")
            .bind(path)
            .bind(path.map(|_| now()))
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(old.and_then(|(p,)| p))
    }

    /// The name an admin gave a device, if any.
    pub async fn device_name(&self, device_id: &str) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT custom_name FROM device_options WHERE device_id = ?")
                .bind(device_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(n,)| n))
    }

    /// Every custom device name, by device id.
    pub async fn device_names(&self) -> Result<std::collections::HashMap<String, String>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT device_id, custom_name FROM device_options WHERE custom_name IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Name a device; an empty or missing name clears it.
    pub async fn set_device_name(&self, device_id: &str, name: Option<&str>) -> Result<()> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        sqlx::query(
            "INSERT INTO device_options (device_id, custom_name) VALUES (?, ?)
             ON CONFLICT(device_id) DO UPDATE SET custom_name = excluded.custom_name",
        )
        .bind(device_id)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_login(&self, id: JfId) -> Result<()> {
        let t = now();
        sqlx::query("UPDATE users SET last_login_at = ?, last_activity_at = ? WHERE id = ?")
            .bind(&t)
            .bind(&t)
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn create_and_find_case_insensitively() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user(
                "Soren",
                Some("hash"),
                &json!({"IsAdministrator": true}),
                &json!({}),
            )
            .await
            .unwrap();
        let found = db.user_by_name("soren").await.unwrap().unwrap();
        assert_eq!(found.id, u.id);
        assert_eq!(found.policy["IsAdministrator"], true);
        assert_eq!(db.user_count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn duplicate_names_rejected() {
        let db = Db::open_in_memory().await.unwrap();
        db.create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        let err = db
            .create_user("A", None, &json!({}), &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::DuplicateName));
    }
}
