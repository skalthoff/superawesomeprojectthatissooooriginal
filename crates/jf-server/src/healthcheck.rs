//! `jellyfin-rs healthcheck`: a tiny HTTP client for the Docker HEALTHCHECK,
//! so the image needs no curl or wget.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, bail};
use jf_core::config::Config;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// GET `{base_url}/health` on the configured port and require `200 Healthy`.
pub async fn check(config: &Config, timeout: Duration) -> anyhow::Result<()> {
    tokio::time::timeout(timeout, get_health(config))
        .await
        .context("timed out")?
}

async fn get_health(config: &Config) -> anyhow::Result<()> {
    let addr = target(config.bind);
    let mut stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("connecting to {addr}"))?;
    let request = format!(
        "GET {}/health HTTP/1.1\r\nHost: localhost\r\nUser-Agent: jellyfin-rs-healthcheck\r\nConnection: close\r\n\r\n",
        config.base_url
    );
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream
        .take(64 * 1024)
        .read_to_end(&mut response)
        .await
        .context("reading response")?;
    let text = String::from_utf8_lossy(&response);
    let status = text.lines().next().unwrap_or_default();
    if !status.split_whitespace().nth(1).is_some_and(|c| c == "200") {
        bail!("server answered {status:?}");
    }
    if !text.contains("Healthy") {
        bail!("server answered 200 without \"Healthy\"");
    }
    Ok(())
}

/// The address to dial: the bind address, with a wildcard IP swapped for
/// loopback.
fn target(bind: SocketAddr) -> SocketAddr {
    let ip = match bind.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, bind.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_binds_dial_loopback() {
        assert_eq!(
            target("0.0.0.0:8096".parse().unwrap()),
            "127.0.0.1:8096".parse().unwrap()
        );
        assert_eq!(
            target("[::]:8096".parse().unwrap()),
            "[::1]:8096".parse().unwrap()
        );
        assert_eq!(
            target("10.0.0.5:9000".parse().unwrap()),
            "10.0.0.5:9000".parse().unwrap()
        );
    }

    #[tokio::test]
    async fn reports_healthy_and_unhealthy() {
        use tokio::net::TcpListener;

        async fn one_shot(reply: &'static str) -> Config {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bind = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                s.write_all(reply.as_bytes()).await.unwrap();
            });
            Config {
                bind,
                ..Config::default()
            }
        }

        let ok = one_shot("HTTP/1.1 200 OK\r\ncontent-length: 7\r\n\r\nHealthy").await;
        check(&ok, Duration::from_secs(5)).await.unwrap();

        let bad =
            one_shot("HTTP/1.1 503 Service Unavailable\r\ncontent-length: 9\r\n\r\nUnhealthy")
                .await;
        assert!(check(&bad, Duration::from_secs(5)).await.is_err());

        // Nothing listening.
        let closed = Config {
            bind: "127.0.0.1:1".parse().unwrap(),
            ..Config::default()
        };
        assert!(check(&closed, Duration::from_secs(5)).await.is_err());
    }
}
