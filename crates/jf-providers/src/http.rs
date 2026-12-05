//! A shared HTTP client that keeps to each service's rate limit.
//!
//! Every request names a [`Limit`]. Requests under the same limit are
//! spaced at least its interval apart, across all tasks, so a library
//! refresh running many lookups at once still sends MusicBrainz one
//! request a second. A `429` or `503` answer is retried after the
//! `Retry-After` delay the service asks for (or a short backoff).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::ProviderError;

/// Sent with every request. MusicBrainz and Discogs require a
/// User-Agent that names the application and a way to reach its authors.
pub const USER_AGENT: &str = concat!(
    "jellyfin-rs/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/skalthoff/superawesomeprojectthatissooooriginal )"
);

/// Retries after a 429/503 or a connection error, before giving up.
const MAX_RETRIES: u32 = 5;
/// Longest `Retry-After` delay honoured; longer asks fail the request.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// A named rate limit: requests under it are at least `interval` apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub name: &'static str,
    pub interval: Duration,
}

impl Limit {
    /// TMDB allows about 50 requests a second; stay well under it.
    pub const TMDB: Self = Self {
        name: "tmdb",
        interval: Duration::from_millis(50),
    };
    /// MusicBrainz allows one request a second per client, on average.
    pub const MUSICBRAINZ: Self = Self {
        name: "musicbrainz",
        interval: Duration::from_millis(1100),
    };
    /// Cover Art Archive has no published limit; be polite.
    pub const COVER_ART: Self = Self {
        name: "coverart",
        interval: Duration::from_millis(250),
    };
    /// Discogs allows 60 authenticated requests a minute.
    pub const DISCOGS: Self = Self {
        name: "discogs",
        interval: Duration::from_millis(1100),
    };
    /// ListenBrainz asks clients to keep to its `X-RateLimit` headers
    /// (about 30 requests per 10 s); stay well under.
    pub const LISTENBRAINZ: Self = Self {
        name: "listenbrainz",
        interval: Duration::from_millis(700),
    };
    /// Image downloads from CDNs.
    pub const IMAGES: Self = Self {
        name: "images",
        interval: Duration::from_millis(20),
    };
}

/// Each limit's next free time, shared by every clone.
type Slots = Arc<Mutex<HashMap<&'static str, Arc<tokio::sync::Mutex<Instant>>>>>;

/// Cheap to clone; clones share the rate limits.
#[derive(Clone)]
pub struct Http {
    client: reqwest::Client,
    slots: Slots,
    /// Overrides every limit's interval; tests set it to zero.
    interval_override: Option<Duration>,
}

impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Http").finish_non_exhaustive()
    }
}

impl Http {
    /// # Errors
    /// If the TLS backend can't be set up.
    pub fn new() -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            client,
            slots: Arc::new(Mutex::new(HashMap::new())),
            interval_override: None,
        })
    }

    /// No spacing between requests. For tests against a local server.
    #[must_use]
    pub fn without_rate_limits(mut self) -> Self {
        self.interval_override = Some(Duration::ZERO);
        self
    }

    /// Wait for this limit's next free slot.
    async fn acquire(&self, limit: Limit) {
        let interval = self.interval_override.unwrap_or(limit.interval);
        if interval.is_zero() {
            return;
        }
        let slot = {
            let mut slots = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slots
                .entry(limit.name)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(Instant::now())))
                .clone()
        };
        let mut next = slot.lock().await;
        tokio::time::sleep_until(*next).await;
        *next = Instant::now() + interval;
    }

    /// Push this limit's next slot back, after the service said to slow
    /// down, so every task waits, not just the one that was refused.
    async fn back_off(&self, limit: Limit, delay: Duration) {
        let slot = {
            let slots = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slots.get(limit.name).cloned()
        };
        if let Some(slot) = slot {
            let mut next = slot.lock().await;
            *next = (*next).max(Instant::now() + delay);
        }
    }

    /// Send a request built by `build`, retrying when rate-limited.
    /// Returns `None` for 404.
    ///
    /// # Errors
    /// On a network error, or any status other than success or 404.
    pub async fn send(
        &self,
        limit: Limit,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<Option<reqwest::Response>, ProviderError> {
        let mut attempt = 0;
        loop {
            self.acquire(limit).await;
            let result = build(&self.client).send().await;
            let retry_in = match result {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(Some(resp));
                    }
                    if status == reqwest::StatusCode::NOT_FOUND {
                        return Ok(None);
                    }
                    let retryable = status == reqwest::StatusCode::TOO_MANY_REQUESTS
                        || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                        || status == reqwest::StatusCode::BAD_GATEWAY
                        || status == reqwest::StatusCode::GATEWAY_TIMEOUT;
                    if !retryable || attempt >= MAX_RETRIES {
                        return Err(ProviderError::Status {
                            status: status.as_u16(),
                            url: redact(resp.url()),
                        });
                    }
                    let delay = retry_after(&resp).unwrap_or_else(|| backoff(attempt));
                    if delay > MAX_RETRY_AFTER {
                        return Err(ProviderError::Status {
                            status: status.as_u16(),
                            url: redact(resp.url()),
                        });
                    }
                    delay
                }
                Err(e) if (e.is_connect() || e.is_timeout()) && attempt < MAX_RETRIES => {
                    backoff(attempt)
                }
                Err(e) => return Err(ProviderError::Http(e.without_url())),
            };
            tracing::debug!(limit = limit.name, ?retry_in, attempt, "retrying request");
            self.back_off(limit, retry_in).await;
            if self.interval_override.is_none() {
                tokio::time::sleep(retry_in).await;
            }
            attempt += 1;
        }
    }

    /// GET JSON. `None` for 404.
    ///
    /// # Errors
    /// As [`Http::send`], or if the body isn't the expected JSON.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        limit: Limit,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<Option<T>, ProviderError> {
        let Some(resp) = self.send(limit, build).await? else {
            return Ok(None);
        };
        let url = redact(resp.url());
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ProviderError::Http(e.without_url()))?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|source| ProviderError::Decode { url, source })
    }
}

fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    let v = resp.headers().get(reqwest::header::RETRY_AFTER)?;
    let secs: u64 = v.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs))
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(2u64.saturating_pow(attempt + 1))
}

/// A URL for logs and errors, without query parameters that may hold an
/// API key.
fn redact(url: &reqwest::Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_drops_query() {
        let u = reqwest::Url::parse("https://api.themoviedb.org/3/movie/1?api_key=secret").unwrap();
        assert_eq!(redact(&u), "https://api.themoviedb.org/3/movie/1");
    }

    #[tokio::test]
    async fn spaces_requests_under_one_limit() {
        tokio::time::pause();
        let http = Http::new().unwrap();
        let limit = Limit {
            name: "test",
            interval: Duration::from_secs(1),
        };
        let start = Instant::now();
        for _ in 0..3 {
            http.acquire(limit).await;
        }
        // First slot is immediate, then one per second.
        assert!(start.elapsed() >= Duration::from_secs(2));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
