//! Client identification and authentication.
//!
//! Jellyfin clients identify themselves with an `Authorization` (or legacy
//! `X-Emby-Authorization`) header of the form
//! `MediaBrowser Client="…", Device="…", DeviceId="…", Version="…", Token="…"`.
//! The token may instead arrive as `X-Emby-Token`, `X-MediaBrowser-Token`, or
//! an `api_key` / `ApiKey` query parameter.

use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use jf_core::id::JfId;
use jf_db::{Session, User};

use crate::error::ApiError;
use crate::state::AppState;

/// What the client said about itself. All fields optional.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientInfo {
    pub client: Option<String>,
    pub device: Option<String>,
    pub device_id: Option<String>,
    pub version: Option<String>,
    pub token: Option<String>,
}

impl ClientInfo {
    pub fn from_parts(parts: &Parts) -> Self {
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let mut info = header("authorization")
            .and_then(|h| parse_authorization(&h))
            .or_else(|| header("x-emby-authorization").and_then(|h| parse_authorization(&h)))
            .unwrap_or_default();
        if info.token.is_none() {
            info.token = header("x-emby-token")
                .or_else(|| header("x-mediabrowser-token"))
                .or_else(|| query_token(parts.uri.query().unwrap_or("")));
        }
        info
    }
}

/// Parse a `MediaBrowser`/`Emby` authorization header. Returns `None` for
/// other schemes (e.g. `Basic`).
pub fn parse_authorization(header: &str) -> Option<ClientInfo> {
    let (scheme, rest) = header.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("mediabrowser") && !scheme.eq_ignore_ascii_case("emby") {
        return None;
    }
    let mut info = ClientInfo::default();
    for pair in split_params(rest) {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let v = percent_decode(v.trim().trim_matches('"'));
        let v = (!v.is_empty()).then_some(v);
        match k.trim().to_ascii_lowercase().as_str() {
            "client" => info.client = v,
            "device" => info.device = v,
            "deviceid" => info.device_id = v,
            "version" => info.version = v,
            "token" => info.token = v,
            _ => {}
        }
    }
    Some(info)
}

/// Split on commas that are not inside quotes.
fn split_params(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn query_token(query: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.eq_ignore_ascii_case("api_key") || k.eq_ignore_ascii_case("apikey"))
            .then(|| percent_decode(v))
            .filter(|v| !v.is_empty())
    })
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl<S: Send + Sync> FromRequestParts<S> for ClientInfo {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_parts(parts))
    }
}

/// An authenticated request: a valid user session or a server API key.
#[derive(Debug, Clone)]
pub struct Authed {
    #[allow(dead_code, reason = "used by playback endpoints in Phase 1")]
    pub client: ClientInfo,
    /// The user and session, or `None` when authenticated by API key.
    pub user: Option<(User, Session)>,
}

impl Authed {
    pub fn is_admin(&self) -> bool {
        match &self.user {
            None => true, // API keys are admin-level, as upstream.
            Some((u, _)) => is_admin(u),
        }
    }

    pub fn user_id(&self) -> Option<JfId> {
        self.user.as_ref().map(|(u, _)| u.id)
    }
}

pub fn is_admin(user: &User) -> bool {
    user.policy
        .get("IsAdministrator")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

impl<S> FromRequestParts<S> for Authed
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let client = ClientInfo::from_parts(parts);
        let token = client.token.as_deref().ok_or(ApiError::Unauthorized)?;
        if let Some(session) = state.db.touch_session(token).await? {
            let user = state
                .db
                .user_by_id(session.user_id)
                .await?
                .ok_or(ApiError::Unauthorized)?;
            if user
                .policy
                .get("IsDisabled")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return Err(ApiError::Forbidden);
            }
            crate::policy::check_request(&user, crate::policy::is_remote(&state, parts))?;
            return Ok(Self {
                client,
                user: Some((user, session)),
            });
        }
        if state.db.is_api_key(token).await? {
            return Ok(Self { client, user: None });
        }
        Err(ApiError::Unauthorized)
    }
}

/// An authenticated administrator.
#[derive(Debug, Clone)]
pub struct Admin(#[allow(dead_code, reason = "used by admin endpoints in Phase 1")] pub Authed);

impl<S> FromRequestParts<S> for Admin
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let a = Authed::from_request_parts(parts, state).await?;
        if a.is_admin() {
            Ok(Self(a))
        } else {
            Err(ApiError::Forbidden)
        }
    }
}

/// Upstream's "FirstTimeSetupOrElevated" policy: anyone may call while the
/// setup wizard is unfinished; afterwards only administrators.
#[derive(Debug, Clone)]
pub struct SetupOrAdmin;

impl<S> FromRequestParts<S> for SetupOrAdmin
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let app = AppState::from_ref(state);
        if !app.settings().await.startup_wizard_completed {
            return Ok(Self);
        }
        Admin::from_request_parts(parts, state).await.map(|_| Self)
    }
}

/// Argon2 is deliberately slow (tens of milliseconds and ~19 MB per call), so
/// it runs on the blocking pool, at most this many at once. Without the cap a
/// burst of login attempts could exhaust memory or starve other requests.
const MAX_CONCURRENT_HASHES: usize = 4;

static HASH_PERMITS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_HASHES));

async fn run_hashing<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    let _permit = HASH_PERMITS
        .acquire()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))
}

/// Hash a password with Argon2id, off the async workers.
pub async fn hash_password(password: String) -> Result<String, ApiError> {
    run_hashing(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| ApiError::Internal(e.to_string()))
    })
    .await?
}

/// Check `password` against the user's stored hash, off the async workers.
/// A user with no password accepts only the empty password, matching
/// upstream.
pub async fn verify_password(user: &User, password: String) -> Result<bool, ApiError> {
    let Some(hash) = user.password_hash.clone() else {
        return Ok(password.is_empty());
    };
    run_hashing(move || {
        if is_legacy_hash(&hash) {
            return verify_jellyfin_hash(&hash, &password);
        }
        PasswordHash::new(&hash)
            .map(|h| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &h)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
}

/// A hash imported from Jellyfin (`$PBKDF2-SHA512$iterations=…$salt$hash`).
/// Logging in with one upgrades it to Argon2.
pub fn is_legacy_hash(hash: &str) -> bool {
    hash.starts_with("$PBKDF2$") || hash.starts_with("$PBKDF2-SHA512$")
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Upstream's `CryptographyProvider.Verify`: PBKDF2 with SHA-1 (32-byte
/// output) or SHA-512 (64-byte output) over the UTF-8 password.
fn verify_jellyfin_hash(stored: &str, password: &str) -> bool {
    let mut parts = stored.split('$').skip(1);
    let Some(id) = parts.next() else {
        return false;
    };
    let rest: Vec<&str> = parts.collect();
    let (params, salt, hash) = match rest.as_slice() {
        [p, s, h] if p.contains('=') => (*p, *s, *h),
        [s, h] => ("", *s, *h),
        _ => return false,
    };
    let iterations: u32 = params
        .split(',')
        .find_map(|kv| kv.strip_prefix("iterations="))
        .and_then(|n| n.parse().ok())
        .unwrap_or(1000);
    let (Some(salt), Some(expected)) = (from_hex(salt), from_hex(hash)) else {
        return false;
    };
    let mut out = vec![0u8; expected.len()];
    match id {
        "PBKDF2" if expected.len() == 32 => {
            pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), &salt, iterations, &mut out);
        }
        "PBKDF2-SHA512" if expected.len() == 64 => {
            pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password.as_bytes(), &salt, iterations, &mut out);
        }
        _ => return false,
    }
    // Constant time.
    out.iter()
        .zip(&expected)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// A new random access token.
pub fn new_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn verifies_jellyfin_pbkdf2_hashes() {
        // The published PBKDF2-HMAC-SHA512 vector (password "password",
        // salt "salt", one iteration), in Jellyfin's stored format.
        let stored = "$PBKDF2-SHA512$iterations=1$73616C74$867F70CF1ADE02CFF3752599A3A53DC4AF34C7A669815AE5D513554E1C8CF252C02D470A285A0501BAD999BFE943C08F050235D7D68B1DA55E63F73B60A57FCE";
        assert!(is_legacy_hash(stored));
        assert!(verify_jellyfin_hash(stored, "password"));
        assert!(!verify_jellyfin_hash(stored, "Password"));
        assert!(!verify_jellyfin_hash("$PBKDF2-SHA512$garbage", "x"));
        // The SHA-1 form older servers wrote (RFC 6070, 2 iterations,
        // first 20 bytes extended to Jellyfin's 32).
        let mut out = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(b"password", b"salt", 2, &mut out);
        assert_eq!(
            out[..20],
            from_hex("EA6C014DC72D6F8CCD1ED92ACE1D41F0D8DE8957").unwrap()[..]
        );
    }

    use super::*;

    #[test]
    fn parses_mediabrowser_header() {
        let h = r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="TW96aWxsYQ%3D%3D", Version="10.11.0", Token="abc""#;
        let info = parse_authorization(h).unwrap();
        assert_eq!(info.client.as_deref(), Some("Jellyfin Web"));
        assert_eq!(info.device_id.as_deref(), Some("TW96aWxsYQ=="));
        assert_eq!(info.token.as_deref(), Some("abc"));
    }

    #[test]
    fn empty_token_is_none_and_other_schemes_ignored() {
        let info = parse_authorization(r#"Emby Client="x", Token="""#).unwrap();
        assert_eq!(info.token, None);
        assert!(parse_authorization("Basic dXNlcjpwYXNz").is_none());
    }

    #[test]
    fn query_token_accepts_both_names() {
        assert_eq!(query_token("a=1&api_key=xyz").as_deref(), Some("xyz"));
        assert_eq!(query_token("ApiKey=q").as_deref(), Some("q"));
        assert_eq!(query_token("a=1"), None);
    }

    #[test]
    fn percent_decode_handles_edges() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%2"), "%2");
        assert_eq!(percent_decode("%é1"), "%é1");
    }
}
