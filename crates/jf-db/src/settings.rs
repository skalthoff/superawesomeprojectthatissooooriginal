use jf_core::id::JfId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Db, Result};

/// Settings an admin changes at runtime. Stored as one JSON document so new
/// fields only need a default, not a migration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSettings {
    pub server_id: JfId,
    pub server_name: String,
    pub ui_culture: String,
    pub metadata_country_code: String,
    pub preferred_metadata_language: String,
    pub enable_remote_access: bool,
    pub startup_wizard_completed: bool,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            server_id: JfId::nil(),
            server_name: String::new(),
            ui_culture: "en-US".to_owned(),
            metadata_country_code: "US".to_owned(),
            preferred_metadata_language: "en".to_owned(),
            enable_remote_access: true,
            startup_wizard_completed: false,
        }
    }
}

const SERVER_SETTINGS_KEY: &str = "server";

impl Db {
    async fn get_setting<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(v,)| serde_json::from_str(&v)).transpose()?)
    }

    async fn put_setting<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(serde_json::to_string(value)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Load server settings, creating them (with a fresh server id and the
    /// given default name) on first run.
    pub async fn server_settings(&self, default_name: &str) -> Result<ServerSettings> {
        if let Some(s) = self.get_setting(SERVER_SETTINGS_KEY).await? {
            return Ok(s);
        }
        let s = ServerSettings {
            server_id: JfId::new_random(),
            server_name: default_name.to_owned(),
            ..ServerSettings::default()
        };
        self.put_setting(SERVER_SETTINGS_KEY, &s).await?;
        Ok(s)
    }

    /// A stored configuration document (`ServerConfiguration` or a named
    /// section such as `network`), if one was saved.
    pub async fn config_document(&self, key: &str) -> Result<Option<serde_json::Value>> {
        self.get_setting(&format!("config:{key}")).await
    }

    pub async fn save_config_document(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.put_setting(&format!("config:{key}"), value).await
    }

    pub async fn save_server_settings(&self, settings: &ServerSettings) -> Result<()> {
        self.put_setting(SERVER_SETTINGS_KEY, settings).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn first_load_creates_stable_id() {
        let db = Db::open_in_memory().await.unwrap();
        let a = db.server_settings("kenmore").await.unwrap();
        assert_ne!(a.server_id, JfId::nil());
        assert_eq!(a.server_name, "kenmore");
        let b = db.server_settings("other").await.unwrap();
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn save_round_trips() {
        let db = Db::open_in_memory().await.unwrap();
        let mut s = db.server_settings("kenmore").await.unwrap();
        s.startup_wizard_completed = true;
        s.ui_culture = "de".into();
        db.save_server_settings(&s).await.unwrap();
        assert_eq!(db.server_settings("x").await.unwrap(), s);
    }
}
