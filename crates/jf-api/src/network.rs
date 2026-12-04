//! Telling local clients from remote ones, for the "allow remote access"
//! setting.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

/// True for loopback, private (RFC 1918 / ULA) and link-local addresses.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_local_v4(v4),
            None => is_local_v6(v6),
        },
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback()
        || (first & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (first & 0xffc0) == 0xfe80 // link-local fe80::/10
}

/// The real client address. When the peer is a trusted proxy, walk
/// `X-Forwarded-For` from the right, skipping other trusted proxies.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, known_proxies: &[IpAddr]) -> IpAddr {
    if !known_proxies.contains(&peer) {
        return peer;
    }
    let forwarded: Vec<IpAddr> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    forwarded
        .into_iter()
        .rev()
        .find(|ip| !known_proxies.contains(ip))
        .unwrap_or(peer)
}

/// Reject non-local clients while remote access is turned off.
pub async fn enforce_remote_access(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if !state.settings().await.enable_remote_access {
        // No connection info means an in-process call (tests); allow it.
        if let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
            let ip = client_ip(peer.ip(), req.headers(), &state.config.known_proxies);
            if !is_local(ip) {
                tracing::info!(%ip, "rejected remote client: remote access is disabled");
                return StatusCode::FORBIDDEN.into_response();
            }
        }
    }
    next.run(req).await
}

/// The caller's address (behind trusted proxies), for the activity log.
/// `None` for in-process calls (tests).
pub struct ClientIp(pub Option<String>);

impl axum::extract::FromRequestParts<crate::state::AppState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &crate::state::AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|c| {
                    client_ip(c.0.ip(), &parts.headers, &state.config.known_proxies).to_string()
                }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn classifies_addresses() {
        for local in [
            "127.0.0.1",
            "192.168.1.20",
            "10.0.0.5",
            "172.20.0.3",
            "169.254.1.1",
            "::1",
            "fd12::1",
            "fe80::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(is_local(ip(local)), "{local} should be local");
        }
        for remote in ["8.8.8.8", "100.64.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!is_local(ip(remote)), "{remote} should be remote");
        }
    }

    #[test]
    fn forwarded_for_only_trusted_from_known_proxies() {
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 172.18.0.5"),
        );
        let proxies = [ip("172.18.0.2"), ip("172.18.0.5")];
        assert_eq!(client_ip(ip("172.18.0.2"), &h, &proxies), ip("203.0.113.9"));
        // An untrusted peer can't spoof its address with the header.
        assert_eq!(
            client_ip(ip("203.0.113.1"), &h, &proxies),
            ip("203.0.113.1")
        );
    }
}
