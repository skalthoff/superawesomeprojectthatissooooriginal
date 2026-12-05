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

pub mod favourites;
pub mod matcher;
pub mod oauth;
pub mod provider;
pub mod resolve;
mod services;
pub mod share;
pub mod taste;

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
    /// MusicBrainz `/ws/2` root for ISRC lookups; `None` turns them off.
    musicbrainz: Option<String>,
    /// When the last MusicBrainz request went out (1 per second).
    mb_last: tokio::sync::Mutex<Option<std::time::Instant>>,
    /// App-only (client credentials) tokens, for catalog lookups that
    /// don't need a user.
    app_tokens: tokio::sync::Mutex<HashMap<Provider, (String, DateTime<Utc>)>>,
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
                musicbrainz: Some(MUSICBRAINZ.to_owned()),
                mb_last: tokio::sync::Mutex::new(None),
                app_tokens: tokio::sync::Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Point a service at other endpoints (tests).
    #[must_use]
    pub fn with_endpoints(self, p: Provider, endpoints: Endpoints) -> Self {
        let mut inner = self.into_inner();
        if let Some(app) = inner.apps.get_mut(&p) {
            app.endpoints = endpoints;
        }
        Self {
            inner: Arc::new(inner),
        }
    }

    /// Where ISRCs are looked up on MusicBrainz (a mirror's `/ws/2`), or
    /// `None` to only match on what the library has.
    #[must_use]
    pub fn with_musicbrainz(self, url: Option<String>) -> Self {
        let mut inner = self.into_inner();
        inner.musicbrainz = url.map(trim_url);
        Self {
            inner: Arc::new(inner),
        }
    }

    fn into_inner(self) -> Inner {
        Arc::try_unwrap(self.inner).unwrap_or_else(|a| Inner {
            db: a.db.clone(),
            http: a.http.clone(),
            apps: a.apps.clone(),
            public_url: a.public_url.clone(),
            share_url: a.share_url.clone(),
            musicbrainz: a.musicbrainz.clone(),
            mb_last: tokio::sync::Mutex::new(None),
            app_tokens: tokio::sync::Mutex::new(HashMap::new()),
        })
    }

    /// The library, indexed for matching. Read once per sync run.
    pub async fn library_index(&self) -> Result<matcher::LibraryIndex> {
        Ok(matcher::LibraryIndex::new(
            self.inner.db.audio_match_rows().await?,
        ))
    }

    /// Match service tracks to library tracks, reusing stored results.
    /// Manual picks and earlier matches stand; misses are tried again
    /// (the library may have grown). Every result is stored. Returns one
    /// entry per input track, in order.
    pub async fn match_tracks(
        &self,
        p: Provider,
        index: &matcher::LibraryIndex,
        tracks: &[matcher::ExternalTrack],
    ) -> Result<Vec<Option<matcher::Match>>> {
        let ids: Vec<String> = tracks.iter().map(|t| t.id.clone()).collect();
        let known: HashMap<String, jf_db::StoredMatch> = self
            .inner
            .db
            .streaming_matches(p.key(), &ids)
            .await?
            .into_iter()
            .map(|m| (m.external_id.clone(), m))
            .collect();
        let mut out = Vec::with_capacity(tracks.len());
        for t in tracks {
            // Pinned by hand to "not in the library".
            if known
                .get(&t.id)
                .is_some_and(|k| k.manual && k.item_id.is_none())
            {
                out.push(None);
                continue;
            }
            if let Some(k) = known.get(&t.id)
                && let Some(item) = k.item_id
            {
                #[allow(clippy::cast_possible_truncation)]
                out.push(Some(matcher::Match {
                    item,
                    method: method_of(k.method.as_deref()),
                    score: k.score.unwrap_or(1.0) as f32,
                }));
                continue;
            }
            let m = self.match_one(index, t).await;
            self.inner
                .db
                .save_streaming_match(&jf_db::StoredMatch {
                    provider: p.key().to_owned(),
                    external_id: t.id.clone(),
                    item_id: m.map(|m| m.item),
                    method: m.map(|m| m.method.key().to_owned()),
                    score: m.map(|m| f64::from(m.score)),
                    isrc: t.isrc.clone(),
                    title: t.title.clone(),
                    artist: t.artists.join(", "),
                    album: t.album.clone(),
                    duration_ms: t.duration_ms,
                    manual: false,
                })
                .await?;
            out.push(m);
        }
        Ok(out)
    }

    /// Pin a service track to a library track (or to nothing), by hand.
    /// The matcher never changes it afterwards.
    pub async fn set_match(
        &self,
        p: Provider,
        track: &matcher::ExternalTrack,
        item: Option<JfId>,
    ) -> Result<()> {
        self.inner
            .db
            .save_streaming_match(&jf_db::StoredMatch {
                provider: p.key().to_owned(),
                external_id: track.id.clone(),
                item_id: item,
                method: Some(matcher::Method::Manual.key().to_owned()),
                score: Some(1.0),
                isrc: track.isrc.clone(),
                title: track.title.clone(),
                artist: track.artists.join(", "),
                album: track.album.clone(),
                duration_ms: track.duration_ms,
                manual: true,
            })
            .await?;
        Ok(())
    }

    async fn match_one(
        &self,
        index: &matcher::LibraryIndex,
        t: &matcher::ExternalTrack,
    ) -> Option<matcher::Match> {
        if let Some(isrc) = &t.isrc {
            if let Some(m) = index.by_isrc(isrc) {
                return Some(m);
            }
            match self.recordings_for(isrc).await {
                Ok(recs) => {
                    if let Some(m) = index.by_recordings(&recs) {
                        return Some(m);
                    }
                }
                Err(e) => tracing::debug!(isrc, error = %e, "MusicBrainz ISRC lookup"),
            }
        }
        index.fuzzy(t)
    }

    /// MusicBrainz recordings for an ISRC: cached, else looked up (one
    /// request a second, as MusicBrainz asks).
    async fn recordings_for(&self, isrc: &str) -> Result<Vec<String>> {
        if let Some(r) = self.inner.db.isrc_recordings(isrc).await? {
            return Ok(r);
        }
        let Some(base) = &self.inner.musicbrainz else {
            return Ok(Vec::new());
        };
        {
            let mut last = self.inner.mb_last.lock().await;
            if let Some(t) = *last {
                let wait = std::time::Duration::from_millis(1100).saturating_sub(t.elapsed());
                tokio::time::sleep(wait).await;
            }
            *last = Some(std::time::Instant::now());
        }
        let resp = self
            .inner
            .http
            .get(format!("{base}/isrc/{isrc}?fmt=json"))
            .header(reqwest::header::USER_AGENT, MB_USER_AGENT)
            .send()
            .await?;
        let recs = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            Vec::new()
        } else if resp.status().is_success() {
            let v: Value = resp.json().await?;
            v["recordings"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|r| r["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            // Busy or down: try again next time, don't cache.
            return Err(StreamingError::Service(format!(
                "MusicBrainz {}",
                resp.status()
            )));
        };
        self.inner.db.save_isrc_recordings(isrc, &recs).await?;
        Ok(recs)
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

    /// The server's public address (for "Open in Jellyfin"), if set.
    #[must_use]
    pub fn public_url(&self) -> Option<&str> {
        self.inner.public_url.as_deref()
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

    /// Read the service's catalog (tracks, albums, artists, playlists):
    /// as `viewer` when they linked the service, else as the server's app
    /// (client credentials, which needs the app's secret).
    pub async fn catalog(&self, p: Provider, viewer: Option<JfId>, path: &str) -> Result<Value> {
        if let Some(user) = viewer
            && self
                .inner
                .db
                .streaming_account(user, p.key())
                .await?
                .is_some()
        {
            match self.api(user, p, reqwest::Method::GET, path, None).await {
                Err(StreamingError::Relink(_)) => {}
                other => return other,
            }
        }
        let app = self.app(p)?;
        let url = if path.starts_with("http") {
            path.to_owned()
        } else {
            format!("{}{path}", app.endpoints.api)
        };
        let token = self.app_token(p).await?;
        self.send(p, reqwest::Method::GET, &url, &token, None).await
    }

    async fn app_token(&self, p: Provider) -> Result<String> {
        let mut tokens = self.inner.app_tokens.lock().await;
        if let Some((t, exp)) = tokens.get(&p)
            && *exp - Utc::now() > Duration::seconds(REFRESH_MARGIN_SECONDS)
        {
            return Ok(t.clone());
        }
        let app = self.app(p)?;
        if app.client_secret.is_none() {
            return Err(StreamingError::NotLinked(p));
        }
        let t = self
            .token_request(app, &[("grant_type", "client_credentials")])
            .await?;
        tokens.insert(
            p,
            (
                t.access_token.clone(),
                Utc::now() + Duration::seconds(t.expires_in),
            ),
        );
        Ok(t.access_token)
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

const MUSICBRAINZ: &str = "https://musicbrainz.org/ws/2";
const MB_USER_AGENT: &str = concat!(
    "jellyfin-rs/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/skalthoff/superawesomeprojectthatissooooriginal )"
);

fn method_of(s: Option<&str>) -> matcher::Method {
    match s {
        Some("isrc") => matcher::Method::Isrc,
        Some("mbid") => matcher::Method::MusicBrainz,
        Some("manual") => matcher::Method::Manual,
        _ => matcher::Method::Fuzzy,
    }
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
