use std::net::SocketAddr;

use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::auth::AdminUser;
use crate::error::AppError;
use crate::AppState;

/// `preview sleep-idle` runs every 5 minutes, so a shorter timeout can't be honoured.
pub const MIN_IDLE_TIMEOUT_MINUTES: i32 = 5;
pub const MAX_IDLE_TIMEOUT_MINUTES: i32 = 30 * 24 * 60;

#[derive(Debug, Serialize)]
pub struct PreviewSettingsResponse {
    /// Minutes without a request before a preview sleeps; `None` means never.
    pub idle_timeout_minutes: Option<i32>,
    pub updated_by: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SetPreviewSettingsRequest {
    pub idle_timeout_minutes: Option<i32>,
}

pub async fn load(pool: &PgPool) -> Result<PreviewSettingsResponse, AppError> {
    let row = sqlx::query_as::<_, (Option<i32>, Option<String>, String)>(
        "SELECT idle_timeout_minutes, updated_by, \
         TO_CHAR(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
         FROM preview_settings WHERE id = 1",
    )
    .fetch_optional(pool)
    .await?;

    Ok(match row {
        Some((idle_timeout_minutes, updated_by, updated_at)) => PreviewSettingsResponse {
            idle_timeout_minutes,
            updated_by,
            updated_at: Some(updated_at),
        },
        None => PreviewSettingsResponse {
            idle_timeout_minutes: None,
            updated_by: None,
            updated_at: None,
        },
    })
}

fn validate_idle_timeout(minutes: Option<i32>) -> Result<(), AppError> {
    match minutes {
        Some(m) if !(MIN_IDLE_TIMEOUT_MINUTES..=MAX_IDLE_TIMEOUT_MINUTES).contains(&m) => {
            Err(AppError::BadRequest(format!(
                "Idle timeout must be between {MIN_IDLE_TIMEOUT_MINUTES} and {MAX_IDLE_TIMEOUT_MINUTES} minutes, or empty to never sleep previews"
            )))
        }
        _ => Ok(()),
    }
}

/// GET /api/admin/settings/previews
pub async fn get_preview_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<PreviewSettingsResponse>, AppError> {
    Ok(Json(load(&state.db).await?))
}

/// PUT /api/admin/settings/previews
pub async fn put_preview_settings(
    admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<SetPreviewSettingsRequest>,
) -> Result<Json<PreviewSettingsResponse>, AppError> {
    validate_idle_timeout(req.idle_timeout_minutes)?;

    sqlx::query(
        "INSERT INTO preview_settings (id, idle_timeout_minutes, updated_by, updated_at)
         VALUES (1, $1, $2, NOW())
         ON CONFLICT (id) DO UPDATE SET idle_timeout_minutes = $1, updated_by = $2, updated_at = NOW()",
    )
    .bind(req.idle_timeout_minutes)
    .bind(&admin.0.sub)
    .execute(&state.db)
    .await?;

    crate::audit::log_event(
        &state.db,
        "admin.preview_settings_update",
        &admin.0.sub,
        None,
        serde_json::json!({ "idle_timeout_minutes": req.idle_timeout_minutes }),
        None,
    )
    .await;

    Ok(Json(load(&state.db).await?))
}

/// Whether a request came straight from this host rather than through Caddy.
/// Caddy proxies every dashboard path from localhost, so loopback alone isn't
/// enough: it also sets X-Forwarded-For, which a direct `curl` doesn't.
fn is_direct_local(addr: &SocketAddr, headers: &HeaderMap) -> bool {
    addr.ip().is_loopback() && !headers.contains_key("x-forwarded-for")
}

#[derive(Debug, Serialize)]
pub struct InternalPreviewSettings {
    /// Seconds without a request before a preview sleeps; `None` means never.
    pub idle_timeout_seconds: Option<i64>,
}

/// GET /internal/preview-settings
/// For `preview sleep-idle` on this host.
pub async fn internal_preview_settings(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<InternalPreviewSettings>, AppError> {
    if !is_direct_local(&addr, &headers) {
        return Err(AppError::Forbidden(
            "This endpoint is only accessible from localhost".into(),
        ));
    }
    let settings = load(&state.db).await?;
    Ok(Json(InternalPreviewSettings {
        idle_timeout_seconds: settings.idle_timeout_minutes.map(|m| i64::from(m) * 60),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn idle_timeout_accepts_none_and_the_allowed_range() {
        assert!(validate_idle_timeout(None).is_ok());
        assert!(validate_idle_timeout(Some(MIN_IDLE_TIMEOUT_MINUTES)).is_ok());
        assert!(validate_idle_timeout(Some(120)).is_ok());
        assert!(validate_idle_timeout(Some(MAX_IDLE_TIMEOUT_MINUTES)).is_ok());
    }

    #[test]
    fn idle_timeout_rejects_values_outside_the_range() {
        for m in [
            i32::MIN,
            -1,
            0,
            MIN_IDLE_TIMEOUT_MINUTES - 1,
            MAX_IDLE_TIMEOUT_MINUTES + 1,
        ] {
            assert!(validate_idle_timeout(Some(m)).is_err(), "{m}");
        }
    }

    #[test]
    fn internal_endpoint_only_trusts_direct_local_requests() {
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let local6: SocketAddr = "[::1]:5000".parse().unwrap();
        let remote: SocketAddr = "203.0.113.7:5000".parse().unwrap();
        let container: SocketAddr = "10.100.0.3:5000".parse().unwrap();
        let none = HeaderMap::new();
        let mut proxied = HeaderMap::new();
        proxied.insert("x-forwarded-for", HeaderValue::from_static("198.51.100.1"));

        assert!(is_direct_local(&local, &none));
        assert!(is_direct_local(&local6, &none));
        assert!(!is_direct_local(&local, &proxied), "through Caddy");
        assert!(!is_direct_local(&remote, &none));
        assert!(!is_direct_local(&container, &none));
    }
}
