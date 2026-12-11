use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::auth::{AdminUser, MemberUser};
use crate::error::AppError;
use crate::secrets::{decrypt_secret, encrypt_secret};

// ── Data model ──

pub struct UserAiConfig {
    pub provider: String,
    pub api_key: String,
    pub model: Option<String>,
    /// For [`OPENAI_COMPATIBLE`] only: the endpoint, e.g. `https://llm.example.com/v1`.
    pub base_url: Option<String>,
    /// For [`OPENAI_COMPATIBLE`] only: the model's context window in tokens.
    pub context_window: Option<i32>,
}

/// A provider that speaks the OpenAI chat completions API at a base URL of the user's
/// choosing. Only the maki and omp runtimes can use it.
pub const OPENAI_COMPATIBLE: &str = "openai-compatible";

/// The provider fields a settings request may set, checked.
pub struct ProviderFields<'a> {
    pub provider: &'a str,
    pub model: Option<&'a str>,
    pub base_url: Option<&'a str>,
    pub context_window: Option<i32>,
}

/// Checks a settings request. `providers` lists the providers this endpoint accepts. The
/// base URL and context window are kept only for an OpenAI-compatible provider. They and the
/// model end up in config files and command lines in the agent container, so they're held to
/// a strict character set.
pub fn check_provider_fields<'a>(
    req: &'a SetAiSettingsRequest,
    providers: &[&str],
) -> Result<ProviderFields<'a>, AppError> {
    if !providers.contains(&req.provider.as_str()) {
        return Err(AppError::BadRequest(format!(
            "Invalid provider '{}'. Use one of: {}",
            req.provider,
            providers.join(", ")
        )));
    }
    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    if req.provider != OPENAI_COMPATIBLE {
        return Ok(ProviderFields {
            provider: &req.provider,
            model,
            base_url: None,
            context_window: None,
        });
    }
    let base_url = req
        .base_url
        .as_deref()
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| !u.is_empty())
        .ok_or_else(|| {
            AppError::BadRequest("An OpenAI-compatible provider needs a base URL".into())
        })?;
    let url_ok = (base_url.starts_with("https://") || base_url.starts_with("http://"))
        && base_url.len() <= 300
        && base_url
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&()*+,;=%".contains(c));
    if !url_ok {
        return Err(AppError::BadRequest(format!(
            "Invalid base URL '{base_url}'"
        )));
    }
    let model = model.ok_or_else(|| {
        AppError::BadRequest("An OpenAI-compatible provider needs a model id".into())
    })?;
    let model_ok = model.len() <= 200
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._:/@".contains(c));
    if !model_ok {
        return Err(AppError::BadRequest(format!("Invalid model id '{model}'")));
    }
    if let Some(cw) = req.context_window {
        if !(4_096..=4_000_000).contains(&cw) {
            return Err(AppError::BadRequest(
                "Context window must be between 4096 and 4000000 tokens".into(),
            ));
        }
    }
    Ok(ProviderFields {
        provider: &req.provider,
        model: Some(model),
        base_url: Some(base_url),
        context_window: req.context_window,
    })
}

// ── CRUD helpers ──

pub async fn get_user_ai_config(
    pool: &PgPool,
    encryption_key: &str,
    login: &str,
) -> Result<Option<UserAiConfig>, AppError> {
    let row = sqlx::query_as::<
        _,
        (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i32>,
        ),
    >(
        "SELECT ai_provider, ai_api_key_encrypted, ai_model, ai_base_url, ai_context_window \
         FROM users WHERE github_login = $1",
    )
    .bind(login)
    .fetch_optional(pool)
    .await?;

    match row {
        Some((Some(provider), Some(encrypted_key), model, base_url, context_window)) => {
            let api_key = decrypt_secret(encryption_key, &encrypted_key)?;
            Ok(Some(UserAiConfig {
                provider,
                api_key,
                model,
                base_url,
                context_window,
            }))
        }
        _ => Ok(None),
    }
}

pub async fn set_user_ai_config(
    pool: &PgPool,
    encryption_key: &str,
    login: &str,
    fields: &ProviderFields<'_>,
    api_key: &str,
) -> Result<(), AppError> {
    let encrypted = encrypt_secret(encryption_key, api_key)?;
    sqlx::query(
        "UPDATE users SET ai_provider = $1, ai_api_key_encrypted = $2, ai_model = $3, \
         ai_base_url = $4, ai_context_window = $5 WHERE github_login = $6",
    )
    .bind(fields.provider)
    .bind(&encrypted)
    .bind(fields.model)
    .bind(fields.base_url)
    .bind(fields.context_window)
    .bind(login)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn clear_user_ai_config(pool: &PgPool, login: &str) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE users SET ai_provider = NULL, ai_api_key_encrypted = NULL, ai_model = NULL, \
         ai_base_url = NULL, ai_context_window = NULL WHERE github_login = $1",
    )
    .bind(login)
    .execute(pool)
    .await?;
    Ok(())
}

// ── Global AI config CRUD helpers ──

pub async fn get_global_ai_config(
    pool: &PgPool,
    encryption_key: &str,
) -> Result<Option<UserAiConfig>, AppError> {
    let row = sqlx::query_as::<_, (String, String, Option<String>, Option<String>, Option<i32>)>(
        "SELECT ai_provider, ai_api_key_encrypted, ai_model, ai_base_url, ai_context_window \
         FROM global_ai_config WHERE id = 1",
    )
    .fetch_optional(pool)
    .await?;

    match row {
        Some((provider, encrypted_key, model, base_url, context_window)) => {
            let api_key = decrypt_secret(encryption_key, &encrypted_key)?;
            Ok(Some(UserAiConfig {
                provider,
                api_key,
                model,
                base_url,
                context_window,
            }))
        }
        None => Ok(None),
    }
}

pub async fn set_global_ai_config(
    pool: &PgPool,
    encryption_key: &str,
    fields: &ProviderFields<'_>,
    api_key: &str,
    updated_by: &str,
) -> Result<(), AppError> {
    let encrypted = encrypt_secret(encryption_key, api_key)?;
    sqlx::query(
        "INSERT INTO global_ai_config (id, ai_provider, ai_api_key_encrypted, ai_model, ai_base_url, ai_context_window, updated_by, updated_at)
         VALUES (1, $1, $2, $3, $4, $5, $6, NOW())
         ON CONFLICT (id) DO UPDATE SET ai_provider = $1, ai_api_key_encrypted = $2, ai_model = $3, ai_base_url = $4, ai_context_window = $5, updated_by = $6, updated_at = NOW()",
    )
    .bind(fields.provider)
    .bind(&encrypted)
    .bind(fields.model)
    .bind(fields.base_url)
    .bind(fields.context_window)
    .bind(updated_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn clear_global_ai_config(pool: &PgPool) -> Result<(), AppError> {
    sqlx::query("DELETE FROM global_ai_config WHERE id = 1")
        .execute(pool)
        .await?;
    Ok(())
}

// ── HTTP handlers ──

#[derive(Serialize, Default)]
pub struct AiSettingsResponse {
    pub provider: Option<String>,
    pub has_api_key: bool,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub context_window: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_global_fallback: Option<bool>,
}

#[derive(Deserialize)]
pub struct SetAiSettingsRequest {
    pub provider: String,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub context_window: Option<i32>,
}

impl AiSettingsResponse {
    fn configured(cfg: UserAiConfig) -> Self {
        AiSettingsResponse {
            provider: Some(cfg.provider),
            has_api_key: true,
            model: cfg.model,
            base_url: cfg.base_url,
            context_window: cfg.context_window,
            has_global_fallback: None,
        }
    }

    fn saved(fields: &ProviderFields<'_>) -> Self {
        AiSettingsResponse {
            provider: Some(fields.provider.to_string()),
            has_api_key: true,
            model: fields.model.map(String::from),
            base_url: fields.base_url.map(String::from),
            context_window: fields.context_window,
            has_global_fallback: None,
        }
    }
}

/// GET /api/settings/ai
pub async fn get_ai_settings(
    user: MemberUser,
    State(state): State<crate::AppState>,
) -> Result<Json<AiSettingsResponse>, AppError> {
    if state.config.secrets_encryption_key.is_empty() {
        return Ok(Json(AiSettingsResponse::default()));
    }

    match get_user_ai_config(&state.db, &state.config.secrets_encryption_key, &user.0.sub).await? {
        Some(cfg) => Ok(Json(AiSettingsResponse::configured(cfg))),
        None => {
            // Check if a global fallback key exists
            let has_global = get_global_ai_config(&state.db, &state.config.secrets_encryption_key)
                .await?
                .is_some();
            Ok(Json(AiSettingsResponse {
                has_global_fallback: Some(has_global),
                ..Default::default()
            }))
        }
    }
}

/// PUT /api/settings/ai
pub async fn put_ai_settings(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Json(req): Json<SetAiSettingsRequest>,
) -> Result<Json<AiSettingsResponse>, AppError> {
    if state.config.secrets_encryption_key.is_empty() {
        return Err(AppError::BadRequest(
            "SECRETS_ENCRYPTION_KEY is not configured".into(),
        ));
    }

    let fields = check_provider_fields(&req, &["anthropic", "openrouter", OPENAI_COMPATIBLE])?;
    let api_key = req.api_key.as_deref().unwrap_or("").trim().to_string();

    if api_key.is_empty() {
        // No new key supplied — only update the provider fields, keep existing key.
        sqlx::query(
            "UPDATE users SET ai_provider = $1, ai_model = $2, ai_base_url = $3, \
             ai_context_window = $4 WHERE github_login = $5",
        )
        .bind(fields.provider)
        .bind(fields.model)
        .bind(fields.base_url)
        .bind(fields.context_window)
        .bind(&user.0.sub)
        .execute(&state.db)
        .await?;
    } else {
        set_user_ai_config(
            &state.db,
            &state.config.secrets_encryption_key,
            &user.0.sub,
            &fields,
            &api_key,
        )
        .await?;
    }

    // Audit: admin.ai_settings_update
    crate::audit::log_event(
        &state.db,
        "admin.ai_settings_update",
        &user.0.sub,
        None,
        serde_json::json!({ "provider": fields.provider }),
        None,
    )
    .await;

    Ok(Json(AiSettingsResponse::saved(&fields)))
}

/// DELETE /api/settings/ai
pub async fn delete_ai_settings(
    user: MemberUser,
    State(state): State<crate::AppState>,
) -> Result<Json<serde_json::Value>, AppError> {
    clear_user_ai_config(&state.db, &user.0.sub).await?;

    // Audit: admin.ai_settings_delete
    crate::audit::log_event(
        &state.db,
        "admin.ai_settings_delete",
        &user.0.sub,
        None,
        serde_json::json!({}),
        None,
    )
    .await;

    Ok(Json(serde_json::json!({ "deleted": true })))
}

// ── Admin: Global AI settings endpoints ──

/// GET /api/admin/settings/ai
pub async fn get_global_ai_settings(
    AdminUser(_claims): AdminUser,
    State(state): State<crate::AppState>,
) -> Result<Json<AiSettingsResponse>, AppError> {
    if state.config.secrets_encryption_key.is_empty() {
        return Ok(Json(AiSettingsResponse::default()));
    }

    match get_global_ai_config(&state.db, &state.config.secrets_encryption_key).await? {
        Some(cfg) => Ok(Json(AiSettingsResponse::configured(cfg))),
        None => Ok(Json(AiSettingsResponse::default())),
    }
}

/// PUT /api/admin/settings/ai
pub async fn put_global_ai_settings(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Json(req): Json<SetAiSettingsRequest>,
) -> Result<Json<AiSettingsResponse>, AppError> {
    if state.config.secrets_encryption_key.is_empty() {
        return Err(AppError::BadRequest(
            "SECRETS_ENCRYPTION_KEY is not configured".into(),
        ));
    }

    let fields = check_provider_fields(
        &req,
        &[
            "anthropic",
            "anthropic-oauth",
            "openrouter",
            OPENAI_COMPATIBLE,
        ],
    )?;
    let api_key = req.api_key.as_deref().unwrap_or("").trim().to_string();

    if api_key.is_empty() {
        // No new key supplied — only update the provider fields, keep existing key.
        sqlx::query(
            "UPDATE global_ai_config SET ai_provider = $1, ai_model = $2, ai_base_url = $3, \
             ai_context_window = $4, updated_by = $5, updated_at = NOW() WHERE id = 1",
        )
        .bind(fields.provider)
        .bind(fields.model)
        .bind(fields.base_url)
        .bind(fields.context_window)
        .bind(&admin.0.sub)
        .execute(&state.db)
        .await?;
    } else {
        set_global_ai_config(
            &state.db,
            &state.config.secrets_encryption_key,
            &fields,
            &api_key,
            &admin.0.sub,
        )
        .await?;
    }

    crate::audit::log_event(
        &state.db,
        "admin.global_ai_settings_update",
        &admin.0.sub,
        None,
        serde_json::json!({ "provider": fields.provider }),
        None,
    )
    .await;

    Ok(Json(AiSettingsResponse::saved(&fields)))
}

/// DELETE /api/admin/settings/ai
pub async fn delete_global_ai_settings(
    admin: AdminUser,
    State(state): State<crate::AppState>,
) -> Result<Json<serde_json::Value>, AppError> {
    clear_global_ai_config(&state.db).await?;

    crate::audit::log_event(
        &state.db,
        "admin.global_ai_settings_delete",
        &admin.0.sub,
        None,
        serde_json::json!({}),
        None,
    )
    .await;

    Ok(Json(serde_json::json!({ "deleted": true })))
}
