//! The `/internal/*` routes, meant for callers on this host (`preview.sh`) or in
//! containers, never for the internet.
//!
//! Caddy reverse-proxies other paths on `dashboard.DOMAIN` to `localhost:3200`,
//! so a request from the internet also arrives from 127.0.0.1. The peer address
//! alone can't tell them apart: a proxied request is recognised by the
//! forwarding headers Caddy always sets.
//!
//! Loopback alone isn't treated as proof of a trusted caller, so
//! `/internal/secrets` also requires a token the dashboard creates at startup
//! and writes to a root-only file, which `preview.sh` reads and sends as
//! `Authorization: Bearer <token>`.

use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use rand::RngCore;

use crate::error::AppError;
use crate::{secrets, ws, AppState};

/// Where the token goes unless `INTERNAL_TOKEN_FILE` says otherwise.
pub const DEFAULT_TOKEN_FILE: &str = "/run/dashboard/internal-token";

/// The internal routes, each behind its caller guard. Guards are route layers,
/// so they cover every route added above them in the same router.
pub fn routes(state: &AppState) -> Router<AppState> {
    let secrets = Router::new()
        .route(
            "/internal/secrets/{owner}/{repo}",
            get(secrets::internal_list_secrets),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token))
        .route_layer(middleware::from_fn(loopback_only));

    // No token: agent containers call this (see tasks.rs), and they can't be
    // given a host secret.
    let preview_logs = Router::new()
        .route(
            "/internal/preview-logs/{slug}",
            get(ws::internal_preview_logs),
        )
        .route_layer(middleware::from_fn(loopback_or_containers));

    secrets.merge(preview_logs)
}

async fn loopback_only(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    require_internal_caller(addr, request.headers(), InternalCallers::Loopback)?;
    Ok(next.run(request).await)
}

async fn loopback_or_containers(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    require_internal_caller(
        addr,
        request.headers(),
        InternalCallers::LoopbackOrContainers,
    )?;
    Ok(next.run(request).await)
}

async fn require_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    if !bearer_matches(request.headers(), &state.config.internal_token) {
        return Err(AppError::Forbidden(
            "Missing or invalid internal token".into(),
        ));
    }
    Ok(next.run(request).await)
}

/// Who may call an internal route.
#[derive(Clone, Copy, Debug)]
pub enum InternalCallers {
    /// Processes on this host only.
    Loopback,
    /// Processes on this host, or containers on 10.100.0.0/16.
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
                "This endpoint is only accessible from localhost or containers".into()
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

/// 32 random bytes, hex-encoded.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn bearer_matches(headers: &HeaderMap, expected: &str) -> bool {
    let Some(given) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    !expected.is_empty() && constant_time_eq(given.trim().as_bytes(), expected.as_bytes())
}

/// Compares without stopping at the first differing byte. The length isn't
/// secret: every token is 64 hex characters.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Writes the token to `path`, mode 0600, creating its directory (0700) if
/// missing. The file is created with its mode before anything is written to
/// it, then renamed into place, so a reader never sees a partial token.
pub fn write_token_file(path: &Path, token: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;

    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other(format!("{} isn't a file path", path.display())))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);

    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::config::Config;
    use axum::extract::connect_info::MockConnectInfo;
    use reqwest::StatusCode;

    fn test_state() -> AppState {
        let db = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(500))
            // Nothing listens on port 1: a request that gets past the guards
            // fails on the database instead of reading anything.
            .connect_lazy("postgres://tekton:tekton@127.0.0.1:1/unused")
            .unwrap();
        AppState {
            config: Arc::new(Config::for_tests()),
            db,
            task_channels: crate::tasks::new_task_channels(),
        }
    }

    /// Serves the real internal routes. With `peer`, every request appears to
    /// come from it; without, the real peer address is used, like `main.rs`.
    /// Returns the base URL and the token the server expects.
    async fn serve(peer: Option<&str>) -> (String, String) {
        let state = test_state();
        let token = state.config.internal_token.clone();
        let app = routes(&state).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        match peer {
            None => tokio::spawn(async move {
                axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                .unwrap()
            }),
            Some(peer) => {
                let app = app.layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()));
                tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
            }
        };
        (format!("http://{addr}"), token)
    }

    async fn get_status(url: &str, headers: &[(&str, &str)]) -> StatusCode {
        let mut req = reqwest::Client::new().get(url);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        req.send().await.unwrap().status()
    }

    #[tokio::test]
    async fn secrets_refuse_proxied_requests_even_with_the_token() {
        let (base, token) = serve(None).await;
        let auth = format!("Bearer {token}");
        for header in PROXY_HEADERS {
            let status = get_status(
                &format!("{base}/internal/secrets/o/r"),
                &[("authorization", &auth), (header, "203.0.113.5")],
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{header}");
        }
    }

    #[tokio::test]
    async fn secrets_refuse_non_loopback_peers_even_with_the_token() {
        for peer in ["203.0.113.5:4000", "10.100.0.2:4000", "[2001:db8::1]:4000"] {
            let (base, token) = serve(Some(peer)).await;
            let status = get_status(
                &format!("{base}/internal/secrets/o/r"),
                &[("authorization", &format!("Bearer {token}"))],
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{peer}");
        }
    }

    #[tokio::test]
    async fn secrets_refuse_loopback_without_the_token() {
        let (base, _) = serve(None).await;
        let status = get_status(&format!("{base}/internal/secrets/o/r"), &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn secrets_refuse_loopback_with_a_wrong_token() {
        let (base, token) = serve(None).await;
        let url = format!("{base}/internal/secrets/o/r");
        let wrong = generate_token();
        for auth in [
            format!("Bearer {wrong}"),
            format!("Bearer {}", &token[..63]),
            "Bearer ".to_string(),
            // Not a bearer credential
            token.clone(),
            format!("Basic {token}"),
        ] {
            let status = get_status(&url, &[("authorization", &auth)]).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{auth}");
        }
    }

    #[tokio::test]
    async fn secrets_with_the_token_from_loopback_reach_the_handler() {
        let (base, token) = serve(None).await;
        let status = get_status(
            &format!("{base}/internal/secrets/o/r"),
            &[("authorization", &format!("Bearer {token}"))],
        )
        .await;
        // The handler ran and failed on the missing database.
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn preview_logs_refuse_proxied_requests() {
        let (base, _) = serve(None).await;
        for header in PROXY_HEADERS {
            let status = get_status(
                &format!("{base}/internal/preview-logs/s"),
                &[(header, "203.0.113.5")],
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{header}");
        }
    }

    #[tokio::test]
    async fn preview_logs_refuse_outside_peers() {
        for peer in ["203.0.113.5:4000", "10.101.0.2:4000", "[2001:db8::1]:4000"] {
            let (base, _) = serve(Some(peer)).await;
            let status = get_status(&format!("{base}/internal/preview-logs/s"), &[]).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{peer}");
        }
    }

    #[tokio::test]
    async fn preview_logs_allow_loopback_and_containers_without_a_token() {
        let (base, _) = serve(None).await;
        let status = get_status(&format!("{base}/internal/preview-logs/s"), &[]).await;
        // The handler ran and failed on the missing `preview` binary.
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

        let (base, _) = serve(Some("10.100.0.2:4000")).await;
        let status = get_status(&format!("{base}/internal/preview-logs/s"), &[]).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn bearer_token_comparison() {
        let token = generate_token();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(token, generate_token());

        let headers = |value: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::AUTHORIZATION, value.parse().unwrap());
            h
        };
        assert!(bearer_matches(&headers(&format!("Bearer {token}")), &token));
        assert!(!bearer_matches(&HeaderMap::new(), &token));
        assert!(!bearer_matches(
            &headers(&format!("Bearer {token}x")),
            &token
        ));
        assert!(!bearer_matches(&headers(&format!("bearer{token}")), &token));
        assert!(!bearer_matches(&headers("Bearer "), ""));

        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn token_file_is_root_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "dashboard-internal-token-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("run").join("internal-token");

        write_token_file(&path, "first").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");

        // A restart replaces the token, and leaves no temp file behind.
        write_token_file(&path, "second").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        let entries = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(entries, 1);

        std::fs::remove_dir_all(&dir).unwrap();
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
