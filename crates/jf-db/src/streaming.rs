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
        let r = sqlx::query("DELETE FROM streaming_accounts WHERE user_id = ? AND provider = ?")
            .bind(user.to_n())
            .bind(provider)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }
}
