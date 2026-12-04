//! Guard for the `/internal/*` routes, which are meant for callers on this host
//! (`preview.sh`) or in agent containers, never for the internet.
//!
//! Caddy reverse-proxies every path on `dashboard.DOMAIN` to `localhost:3200`, so
//! a request from the internet also arrives from 127.0.0.1. The peer address
//! alone can't tell them apart: a proxied request is recognised by the
//! forwarding headers Caddy always sets.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

use crate::error::AppError;

/// Who may call an internal route.
#[derive(Clone, Copy, Debug)]
pub enum InternalCallers {
    /// Processes on this host only.
    Loopback,
    /// Processes on this host, or agent containers on 10.100.0.0/16.
    LoopbackOrContainers,
}

/// Headers a reverse proxy adds. Caddy always sets the `X-Forwarded-*` ones;
/// the rest are refused too, so another proxy in front can't slip through.
const PROXY_HEADERS: &[&str] = &[
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "forwarded",
    "x-real-ip",
    "via",
];

/// Allows a request only when it comes straight from an allowed address and
/// carries no proxy header.
pub fn require_internal_caller(
    addr: SocketAddr,
    headers: &HeaderMap,
    callers: InternalCallers,
) -> Result<(), AppError> {
    let forbidden = || {
        AppError::Forbidden(match callers {
            InternalCallers::Loopback => "This endpoint is only accessible from localhost".into(),
            InternalCallers::LoopbackOrContainers => {
                "This endpoint is only accessible from localhost or agent containers".into()
            }
        })
    };

    if PROXY_HEADERS.iter().any(|h| headers.contains_key(*h)) {
        return Err(forbidden());
    }

    let ip = addr.ip().to_canonical();
    let allowed = ip.is_loopback()
        || match callers {
            InternalCallers::Loopback => false,
            InternalCallers::LoopbackOrContainers => is_container(ip),
        };
    if allowed {
        Ok(())
    } else {
        Err(forbidden())
    }
}

fn is_container(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.octets()[..2] == [10, 100])
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::connect_info::{ConnectInfo, MockConnectInfo};
    use axum::routing::get;
    use axum::Router;
    use reqwest::StatusCode;

    async fn guarded(
        ConnectInfo(addr): ConnectInfo<SocketAddr>,
        headers: HeaderMap,
    ) -> Result<&'static str, AppError> {
        require_internal_caller(addr, &headers, InternalCallers::Loopback)?;
        Ok("ok")
    }

    fn router() -> Router {
        Router::new().route("/internal/probe", get(guarded))
    }

    /// Serves `router()` with the real peer address, like `main.rs` does.
    async fn serve_real() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router().into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        format!("http://{addr}/internal/probe")
    }

    /// Serves `router()` as if every request came from `peer`.
    async fn serve_from(peer: &str) -> String {
        let app = router().layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}/internal/probe")
    }

    #[tokio::test]
    async fn direct_loopback_request_is_allowed() {
        let url = serve_real().await;
        let res = reqwest::get(&url).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.text().await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn proxied_loopback_request_is_refused() {
        let url = serve_real().await;
        let client = reqwest::Client::new();
        for header in PROXY_HEADERS {
            let res = client
                .get(&url)
                .header(*header, "203.0.113.5")
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{header}");
        }
    }

    #[tokio::test]
    async fn non_loopback_request_is_refused() {
        for peer in ["203.0.113.5:4000", "10.100.0.2:4000", "[2001:db8::1]:4000"] {
            let url = serve_from(peer).await;
            let res = reqwest::get(&url).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{peer}");
        }
    }

    fn check(peer: &str, callers: InternalCallers) -> bool {
        require_internal_caller(peer.parse().unwrap(), &HeaderMap::new(), callers).is_ok()
    }

    #[test]
    fn loopback_callers() {
        assert!(check("127.0.0.1:1", InternalCallers::Loopback));
        assert!(check("[::1]:1", InternalCallers::Loopback));
        assert!(check("[::ffff:127.0.0.1]:1", InternalCallers::Loopback));
        assert!(!check("10.100.0.2:1", InternalCallers::Loopback));
        assert!(!check("0.0.0.0:1", InternalCallers::Loopback));
    }

    #[test]
    fn container_callers() {
        assert!(check("127.0.0.1:1", InternalCallers::LoopbackOrContainers));
        assert!(check("10.100.0.2:1", InternalCallers::LoopbackOrContainers));
        assert!(check(
            "[::ffff:10.100.3.4]:1",
            InternalCallers::LoopbackOrContainers
        ));
        assert!(!check(
            "10.101.0.2:1",
            InternalCallers::LoopbackOrContainers
        ));
        assert!(!check(
            "192.168.1.2:1",
            InternalCallers::LoopbackOrContainers
        ));
    }

    #[test]
    fn proxied_container_request_is_refused() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.5".parse().unwrap());
        assert!(require_internal_caller(
            "10.100.0.2:1".parse().unwrap(),
            &headers,
            InternalCallers::LoopbackOrContainers,
        )
        .is_err());
    }
}
