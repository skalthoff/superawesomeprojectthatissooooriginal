//! Spotify and Tidal for jellyfin-rs.
//!
//! Each Jellyfin user links their own account on each service (OAuth
//! authorization code with PKCE). Tokens stay in the database and are
//! refreshed here, so the rest of the server just asks for an API call
//! on a user's behalf. The server owner registers one app per service and
//! sets its client id (and secret) in the config or environment.
//!
//! Spotify only grants personal-use ("development mode") apps now: at
//! most 5 allow-listed users per app, and a sign-in lasts 6 months before
//! the user has to link again.

pub mod oauth;
pub mod provider;

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use jf_core::config::{Secret, StreamingConfig};
use jf_core::id::JfId;
use jf_db::{Db, StreamingAccount};
use serde_json::Value;

pub use provider::{Endpoints, Provider};

/// How long before a Spotify sign-in stops working, counted from when it
/// was made. Refreshing the access token does not extend it.
pub const SPOTIFY_SIGN_IN_DAYS: i64 = 182;

/// Refresh an access token this long before it expires.
const REFRESH_MARGIN_SECONDS: i64 = 120;

/// What went wrong talking to a service.
#[derive(Debug, thiserror::Error)]
pub enum StreamingError {
    #[error("{0} is not set up on this server")]
    NotConfigured(Provider),
    #[error("no linked {0} account")]
    NotLinked(Provider),
    #[error("the sign-in expired or was already used; try linking again")]
    BadState,
    #[error("{0} needs the account to be linked again")]
    Relink(Provider),
    #[error("{provider} is rate limiting requests")]
    RateLimited {
        provider: Provider,
        /// Seconds, when the service said.
        retry_after: Option<u64>,
    },
    #[error("{0}")]
    Service(String),
    #[error(transparent)]
    Db(#[from] jf_db::DbError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

pub type Result<T> = std::result::Result<T, StreamingError>;

/// A registered app on one service.
#[derive(Debug, Clone)]
struct App {
    client_id: String,
    client_secret: Option<Secret>,
    endpoints: Endpoints,
}

/// Linking and API access for every service that is set up. Cheap to
/// clone.
#[derive(Clone)]
pub struct Streaming {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    http: reqwest::Client,
    apps: HashMap<Provider, App>,
    public_url: Option<String>,
    share_url: Option<String>,
}

impl Streaming {
    #[must_use]
    pub fn new(db: Db, cfg: &StreamingConfig) -> Self {
        let mut apps = HashMap::new();
        let mut add = |p: Provider, id: &Option<String>, secret: &Option<Secret>| {
            if let Some(id) = id.as_ref().filter(|s| !s.trim().is_empty()) {
                apps.insert(
                    p,
                    App {
                        client_id: id.trim().to_owned(),
                        client_secret: secret.clone(),
                        endpoints: p.endpoints(),
                    },
                );
            }
        };
        add(
            Provider::Spotify,
            &cfg.spotify_client_id,
            &cfg.spotify_client_secret,
        );
        add(
            Provider::Tidal,
            &cfg.tidal_client_id,
            &cfg.tidal_client_secret,
        );
        let http = reqwest::Client::builder()
            .user_agent(concat!("jellyfin-rs/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self {
            inner: Arc::new(Inner {
                db,
                http,
                apps,
                public_url: cfg.public_url.clone().map(trim_url),
                share_url: cfg.share_url.clone().map(trim_url),
            }),
        }
    }

    /// Point a service at other endpoints (tests).
    #[must_use]
    pub fn with_endpoints(self, p: Provider, endpoints: Endpoints) -> Self {
        let mut inner = Arc::try_unwrap(self.inner).unwrap_or_else(|a| Inner {
            db: a.db.clone(),
            http: a.http.clone(),
            apps: a.apps.clone(),
            public_url: a.public_url.clone(),
            share_url: a.share_url.clone(),
        });
        if let Some(app) = inner.apps.get_mut(&p) {
            app.endpoints = endpoints;
        }
        Self {
            inner: Arc::new(inner),
        }
    }

    /// The service has an app set up.
    #[must_use]
    pub fn configured(&self, p: Provider) -> bool {
        self.inner.apps.contains_key(&p)
    }

    /// The public address of share pages, if set.
    #[must_use]
    pub fn share_url(&self) -> Option<&str> {
        self.inner.share_url.as_deref()
    }

    /// The sign-in redirect URL to register with a service: under the
    /// configured public URL, or else under `origin` (the request's own
    /// scheme, host and base path).
    #[must_use]
    pub fn redirect_uri(&self, p: Provider, origin: &str) -> String {
        let base = self
            .inner
            .public_url
            .clone()
            .unwrap_or_else(|| trim_url(origin.to_owned()));
        format!("{base}/streaming/callback/{p}")
    }

    /// Whether the redirect URL comes from config (stable) or from the
    /// request (may differ per hostname).
    #[must_use]
    pub fn has_public_url(&self) -> bool {
        self.inner.public_url.is_some()
    }

    fn app(&self, p: Provider) -> Result<&App> {
        self.inner
            .apps
            .get(&p)
            .ok_or(StreamingError::NotConfigured(p))
    }

    /// Start linking: remember the sign-in and return the service's
    /// sign-in page to send the user to.
    pub async fn begin_link(&self, user: JfId, p: Provider, redirect_uri: &str) -> Result<String> {
        let app = self.app(p)?;
        let state = oauth::random_token();
        let verifier = oauth::random_token();
        self.inner
            .db
            .start_streaming_link(&state, user, p.key(), &verifier, redirect_uri)
            .await?;
        let scopes = p.scopes().join(" ");
        Ok(format!(
            "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}\
             &code_challenge_method=S256&code_challenge={}",
            app.endpoints.authorize,
            oauth::encode(&app.client_id),
            oauth::encode(redirect_uri),
            oauth::encode(&scopes),
            oauth::encode(&state),
            oauth::challenge(&verifier),
        ))
    }

    /// Finish linking when the service sends the user back with `code`.
    pub async fn finish_link(
        &self,
        p: Provider,
        code: &str,
        state: &str,
    ) -> Result<StreamingAccount> {
        let app = self.app(p)?;
        let req = self
            .inner
            .db
            .take_streaming_link(state)
            .await?
            .filter(|r| r.provider == p.key())
            .ok_or(StreamingError::BadState)?;
        let tokens = self
            .token_request(
                app,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &req.redirect_uri),
                    ("client_id", &app.client_id),
                    ("code_verifier", &req.verifier),
                ],
            )
            .await?;
        let (external_id, display_name) = self
            .profile(app, p, &tokens.access_token)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(provider = %p, error = %e, "could not read the linked profile");
                (None, None)
            });
        let now = Utc::now();
        let account = StreamingAccount {
            user_id: req.user_id,
            provider: p.key().to_owned(),
            external_id,
            display_name,
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: now + Duration::seconds(tokens.expires_in),
            scopes: tokens.scope.unwrap_or_default(),
            linked_at: now,
        };
        self.inner.db.save_streaming_account(&account).await?;
        tracing::info!(provider = %p, user = %req.user_id, "streaming account linked");
        Ok(account)
    }

    /// A user's linked accounts.
    pub async fn accounts(&self, user: JfId) -> Result<Vec<StreamingAccount>> {
        Ok(self.inner.db.streaming_accounts(user).await?)
    }

    /// Unlink a service. The service keeps its own data.
    pub async fn unlink(&self, user: JfId, p: Provider) -> Result<bool> {
        Ok(self
            .inner
            .db
            .delete_streaming_account(user, p.key())
            .await?)
    }

    /// A current access token for a user, refreshed when about to expire.
    pub async fn access_token(&self, user: JfId, p: Provider) -> Result<String> {
        let account = self
            .inner
            .db
            .streaming_account(user, p.key())
            .await?
            .ok_or(StreamingError::NotLinked(p))?;
        if account.expires_at - Utc::now() > Duration::seconds(REFRESH_MARGIN_SECONDS) {
            return Ok(account.access_token);
        }
        self.refresh(user, p, &account).await
    }

    async fn refresh(&self, user: JfId, p: Provider, account: &StreamingAccount) -> Result<String> {
        let app = self.app(p)?;
        let refresh = account
            .refresh_token
            .as_deref()
            .ok_or(StreamingError::Relink(p))?;
        let tokens = match self
            .token_request(
                app,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("client_id", &app.client_id),
                ],
            )
            .await
        {
            Ok(t) => t,
            // invalid_grant: the sign-in expired or was revoked.
            Err(StreamingError::Service(m)) if m.contains("invalid_grant") => {
                return Err(StreamingError::Relink(p));
            }
            Err(e) => return Err(e),
        };
        self.inner
            .db
            .update_streaming_tokens(
                user,
                p.key(),
                &tokens.access_token,
                tokens.refresh_token.as_deref(),
                Utc::now() + Duration::seconds(tokens.expires_in),
            )
            .await?;
        Ok(tokens.access_token)
    }

    async fn token_request(
        &self,
        app: &App,
        form: &[(&str, &str)],
    ) -> Result<oauth::TokenResponse> {
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", oauth::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut req = self
            .inner
            .http
            .post(&app.endpoints.token)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body);
        if let Some(secret) = &app.client_secret {
            req = req.basic_auth(&app.client_id, Some(secret.expose()));
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(StreamingError::Service(format!(
                "token request failed ({status}): {}",
                truncate(&text)
            )));
        }
        serde_json::from_str(&text)
            .map_err(|e| StreamingError::Service(format!("unreadable token response: {e}")))
    }

    async fn profile(
        &self,
        app: &App,
        p: Provider,
        token: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        let v = self
            .send(
                p,
                reqwest::Method::GET,
                &format!("{}{}", app.endpoints.api, profile_path(p)),
                token,
                None,
            )
            .await?;
        Ok(match p {
            Provider::Spotify => (
                v["id"].as_str().map(str::to_owned),
                v["display_name"]
                    .as_str()
                    .or_else(|| v["id"].as_str())
                    .map(str::to_owned),
            ),
            Provider::Tidal => (
                v["data"]["id"].as_str().map(str::to_owned),
                v["data"]["attributes"]["username"]
                    .as_str()
                    .or_else(|| v["data"]["attributes"]["firstName"].as_str())
                    .map(str::to_owned),
            ),
        })
    }

    /// Call a service's API for a user. `path` is relative to the API
    /// root (`/me/tracks?limit=50`) or a full URL (a `next` link). An
    /// expired token is refreshed and the call tried once more.
    pub async fn api(
        &self,
        user: JfId,
        p: Provider,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let app = self.app(p)?;
        let url = if path.starts_with("http") {
            path.to_owned()
        } else {
            format!("{}{path}", app.endpoints.api)
        };
        let token = self.access_token(user, p).await?;
        match self.send(p, method.clone(), &url, &token, body).await {
            Err(StreamingError::Service(m)) if m.starts_with("401") => {
                let account = self
                    .inner
                    .db
                    .streaming_account(user, p.key())
                    .await?
                    .ok_or(StreamingError::NotLinked(p))?;
                let token = self.refresh(user, p, &account).await?;
                self.send(p, method, &url, &token, body).await
            }
            other => other,
        }
    }

    async fn send(
        &self,
        p: Provider,
        method: reqwest::Method,
        url: &str,
        token: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let accept = match p {
            Provider::Spotify => "application/json",
            Provider::Tidal => "application/vnd.api+json",
        };
        let mut req = self
            .inner
            .http
            .request(method, url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, accept);
        if let Some(b) = body {
            req = req
                .header(reqwest::header::CONTENT_TYPE, accept)
                .body(b.to_string());
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok());
            return Err(StreamingError::RateLimited {
                provider: p,
                retry_after,
            });
        }
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(StreamingError::Service(format!(
                "{} {}: {}",
                status.as_u16(),
                p.display_name(),
                truncate(&text)
            )));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .map_err(|e| StreamingError::Service(format!("unreadable {p} response: {e}")))
    }
}

/// When a linked account stops working and must be linked again, if the
/// service limits sign-ins (Spotify: 6 months).
#[must_use]
pub fn relink_by(account: &StreamingAccount) -> Option<DateTime<Utc>> {
    (account.provider == Provider::Spotify.key())
        .then(|| account.linked_at + Duration::days(SPOTIFY_SIGN_IN_DAYS))
}

fn profile_path(p: Provider) -> &'static str {
    match p {
        Provider::Spotify => "/me",
        Provider::Tidal => "/users/me",
    }
}

fn trim_url(s: String) -> String {
    s.trim().trim_end_matches('/').to_owned()
}

fn truncate(s: &str) -> String {
    s.chars().take(300).collect()
}
