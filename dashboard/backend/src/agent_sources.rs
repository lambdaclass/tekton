//! Agent sources: named bundles of a harness (the agent CLI, runtime.rs) and the provider,
//! endpoint, model and key it runs on. Admins manage them. An intake source, or a member
//! creating a task, picks one; without one a task runs Claude Code on the usual settings.

use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::auth::{AdminUser, MemberUser};
use crate::error::AppError;
use crate::runtime::{self, AgentRuntime};
use crate::secrets::{decrypt_secret, encrypt_secret};
use crate::settings::{UserAiConfig, OPENAI_COMPATIBLE};

/// An agent source as admins see it. The key is write-only.
#[derive(Serialize, sqlx::FromRow)]
pub struct AgentSource {
    pub id: i64,
    pub name: String,
    pub harness: String,
    pub provider: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<i32>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// An agent source as members see it, to pick one for a task.
#[derive(Serialize, sqlx::FromRow)]
pub struct AgentSourceChoice {
    pub id: i64,
    pub name: String,
    pub harness: String,
}

#[derive(Deserialize)]
pub struct AgentSourceRequest {
    pub name: String,
    pub harness: String,
    pub provider: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<i32>,
    /// Required to create; missing or empty keeps the stored key on update
    pub api_key: Option<String>,
}

const COLUMNS: &str = "id, name, harness, provider, base_url, model, context_window, created_by, \
     TO_CHAR(created_at, 'YYYY-MM-DD HH24:MI:SS') as created_at, \
     TO_CHAR(updated_at, 'YYYY-MM-DD HH24:MI:SS') as updated_at";

const PROVIDERS: [&str; 4] = [
    "anthropic",
    "anthropic-oauth",
    "openrouter",
    OPENAI_COMPATIBLE,
];

/// A request's fields, checked. The base URL and context window are kept only for an
/// OpenAI-compatible provider. They and the model end up in config files and command lines
/// in the agent container, so they're held to a strict character set.
#[derive(Debug, PartialEq)]
struct Checked<'a> {
    name: &'a str,
    harness: AgentRuntime,
    provider: &'a str,
    base_url: Option<&'a str>,
    model: Option<&'a str>,
    context_window: Option<i32>,
}

fn check_request(req: &AgentSourceRequest) -> Result<Checked<'_>, AppError> {
    let bad = |msg: String| Err(AppError::BadRequest(msg));
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return bad("Name the agent source (up to 100 characters)".into());
    }
    let Some(harness) = AgentRuntime::parse(&req.harness) else {
        return bad(format!("Unknown harness '{}'", req.harness));
    };
    if !PROVIDERS.contains(&req.provider.as_str()) {
        return bad(format!(
            "Unknown provider '{}'. Use one of: {}",
            req.provider,
            PROVIDERS.join(", ")
        ));
    }
    fn trimmed(v: &Option<String>) -> Option<&str> {
        v.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    let mut model = trimmed(&req.model);
    if let Some(m) = model {
        let ok = m.len() <= 200
            && m.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._:/@".contains(c));
        if !ok {
            return bad(format!("Invalid model id '{m}'"));
        }
    }
    let (mut base_url, mut context_window) = (None, None);
    if req.provider == OPENAI_COMPATIBLE {
        let Some(url) = trimmed(&req.base_url).map(|u| u.trim_end_matches('/')) else {
            return bad("An OpenAI-compatible provider needs a base URL".into());
        };
        let ok = (url.starts_with("https://") || url.starts_with("http://"))
            && url.len() <= 300
            && url
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&()*+,;=%".contains(c));
        if !ok {
            return bad(format!("Invalid base URL '{url}'"));
        }
        if model.is_none() {
            return bad("An OpenAI-compatible provider needs a model id".into());
        }
        if let Some(cw) = req.context_window {
            if !(4_096..=4_000_000).contains(&cw) {
                return bad("Context window must be between 4096 and 4000000 tokens".into());
            }
        }
        base_url = Some(url);
        context_window = req.context_window;
    } else if req.provider == "anthropic-oauth" {
        model = None;
    }
    let checked = Checked {
        name,
        harness,
        provider: &req.provider,
        base_url,
        model,
        context_window,
    };
    runtime::check_config(harness, &checked.config(String::new()))?;
    Ok(checked)
}

impl Checked<'_> {
    fn config(&self, api_key: String) -> UserAiConfig {
        UserAiConfig {
            provider: self.provider.to_string(),
            api_key,
            model: self.model.map(String::from),
            base_url: self.base_url.map(String::from),
            context_window: self.context_window,
        }
    }
}

/// The harness and credentials of agent source `id`.
pub async fn load(
    db: &PgPool,
    encryption_key: &str,
    id: i64,
) -> Result<(AgentRuntime, UserAiConfig), AppError> {
    type Row = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<i32>,
        String,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT harness, provider, base_url, model, context_window, api_key_encrypted \
         FROM agent_sources WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some((harness, provider, base_url, model, context_window, encrypted)) = row else {
        return Err(AppError::BadRequest(format!(
            "Agent source {id} no longer exists"
        )));
    };
    let harness = AgentRuntime::parse(&harness)
        .ok_or_else(|| AppError::Internal(format!("Agent source {id} has harness '{harness}'")))?;
    Ok((
        harness,
        UserAiConfig {
            provider,
            api_key: decrypt_secret(encryption_key, &encrypted)?,
            model,
            base_url,
            context_window,
        },
    ))
}

/// The harness of agent source `id`, without decrypting its key.
pub async fn harness(db: &PgPool, id: i64) -> Result<AgentRuntime, AppError> {
    let name: Option<String> =
        sqlx::query_scalar("SELECT harness FROM agent_sources WHERE id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?;
    let name = name.ok_or_else(|| AppError::BadRequest(format!("No agent source {id}")))?;
    AgentRuntime::parse(&name)
        .ok_or_else(|| AppError::Internal(format!("Agent source {id} has harness '{name}'")))
}

async fn name_taken(db: &PgPool, name: &str, except: Option<i64>) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agent_sources WHERE name = $1 AND id IS DISTINCT FROM $2)",
    )
    .bind(name)
    .bind(except)
    .fetch_one(db)
    .await?)
}

fn need_encryption(state: &crate::AppState) -> Result<(), AppError> {
    if state.config.secrets_encryption_key.is_empty() {
        return Err(AppError::BadRequest(
            "SECRETS_ENCRYPTION_KEY is not configured".into(),
        ));
    }
    Ok(())
}

/// GET /api/admin/agent-sources
pub async fn list(
    _admin: AdminUser,
    State(state): State<crate::AppState>,
) -> Result<Json<Vec<AgentSource>>, AppError> {
    Ok(Json(
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM agent_sources ORDER BY name"
        ))
        .fetch_all(&state.db)
        .await?,
    ))
}

/// GET /api/agent-sources
pub async fn list_choices(
    _user: MemberUser,
    State(state): State<crate::AppState>,
) -> Result<Json<Vec<AgentSourceChoice>>, AppError> {
    Ok(Json(
        sqlx::query_as("SELECT id, name, harness FROM agent_sources ORDER BY name")
            .fetch_all(&state.db)
            .await?,
    ))
}

/// POST /api/admin/agent-sources
pub async fn create(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Json(req): Json<AgentSourceRequest>,
) -> Result<Json<AgentSource>, AppError> {
    need_encryption(&state)?;
    let c = check_request(&req)?;
    let key = req.api_key.as_deref().map(str::trim).unwrap_or_default();
    if key.is_empty() {
        return Err(AppError::BadRequest("An API key is required".into()));
    }
    if name_taken(&state.db, c.name, None).await? {
        return Err(AppError::BadRequest(format!(
            "There's already an agent source named '{}'",
            c.name
        )));
    }
    let encrypted = encrypt_secret(&state.config.secrets_encryption_key, key)?;
    let source: AgentSource = sqlx::query_as(&format!(
        "INSERT INTO agent_sources \
         (name, harness, provider, base_url, model, context_window, api_key_encrypted, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {COLUMNS}"
    ))
    .bind(c.name)
    .bind(c.harness.as_str())
    .bind(c.provider)
    .bind(c.base_url)
    .bind(c.model)
    .bind(c.context_window)
    .bind(&encrypted)
    .bind(&admin.0.sub)
    .fetch_one(&state.db)
    .await?;
    crate::audit::log_event(
        &state.db,
        "admin.agent_source_create",
        &admin.0.sub,
        None,
        serde_json::json!({ "agent_source_id": source.id, "name": &source.name, "harness": &source.harness }),
        None,
    )
    .await;
    Ok(Json(source))
}

/// PUT /api/admin/agent-sources/{id}
pub async fn update(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
    Json(req): Json<AgentSourceRequest>,
) -> Result<Json<AgentSource>, AppError> {
    need_encryption(&state)?;
    let c = check_request(&req)?;
    if name_taken(&state.db, c.name, Some(id)).await? {
        return Err(AppError::BadRequest(format!(
            "There's already an agent source named '{}'",
            c.name
        )));
    }
    let key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    let encrypted = key
        .map(|k| encrypt_secret(&state.config.secrets_encryption_key, k))
        .transpose()?;
    let source: Option<AgentSource> = sqlx::query_as(&format!(
        "UPDATE agent_sources SET name = $2, harness = $3, provider = $4, base_url = $5, \
         model = $6, context_window = $7, \
         api_key_encrypted = COALESCE($8, api_key_encrypted), updated_at = NOW() \
         WHERE id = $1 RETURNING {COLUMNS}"
    ))
    .bind(id)
    .bind(c.name)
    .bind(c.harness.as_str())
    .bind(c.provider)
    .bind(c.base_url)
    .bind(c.model)
    .bind(c.context_window)
    .bind(&encrypted)
    .fetch_optional(&state.db)
    .await?;
    let source = source.ok_or_else(|| AppError::NotFound("Agent source not found".into()))?;
    crate::audit::log_event(
        &state.db,
        "admin.agent_source_update",
        &admin.0.sub,
        None,
        serde_json::json!({ "agent_source_id": id, "key_changed": encrypted.is_some() }),
        None,
    )
    .await;
    Ok(Json(source))
}

/// DELETE /api/admin/agent-sources/{id}. Intake sources that used it go back to the
/// default; tasks that ran with it keep its id and refuse follow-ups.
pub async fn delete(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, AppError> {
    let deleted = sqlx::query("DELETE FROM agent_sources WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if deleted == 0 {
        return Err(AppError::NotFound("Agent source not found".into()));
    }
    crate::audit::log_event(
        &state.db,
        "admin.agent_source_delete",
        &admin.0.sub,
        None,
        serde_json::json!({ "agent_source_id": id }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(harness: &str, provider: &str) -> AgentSourceRequest {
        AgentSourceRequest {
            name: " Lambda Qwen · maki ".into(),
            harness: harness.into(),
            provider: provider.into(),
            base_url: Some("https://llm.example.com/v1/".into()),
            model: Some("qwen4-35b-a3b".into()),
            context_window: Some(98_304),
            api_key: Some("k".into()),
        }
    }

    #[test]
    fn openai_compatible_sources_keep_their_endpoint() {
        let r = req("maki", OPENAI_COMPATIBLE);
        let c = check_request(&r).unwrap();
        assert_eq!(c.name, "Lambda Qwen · maki");
        assert_eq!(c.harness, AgentRuntime::Maki);
        assert_eq!(c.base_url, Some("https://llm.example.com/v1"));
        assert_eq!(c.model, Some("qwen4-35b-a3b"));
        assert_eq!(c.context_window, Some(98_304));
    }

    #[test]
    fn other_providers_drop_the_endpoint() {
        let r = req("claude", "openrouter");
        let c = check_request(&r).unwrap();
        assert_eq!((c.base_url, c.context_window), (None, None));
        assert_eq!(c.model, Some("qwen4-35b-a3b"));
        assert_eq!(
            check_request(&req("claude", "anthropic-oauth"))
                .unwrap()
                .model,
            None
        );
    }

    #[test]
    fn bad_requests_are_refused() {
        // Harnesses that can't use the provider
        assert!(check_request(&req("claude", OPENAI_COMPATIBLE)).is_err());
        assert!(check_request(&req("omp", "anthropic")).is_err());
        assert!(check_request(&req("codex", OPENAI_COMPATIBLE)).is_err());
        assert!(check_request(&req("maki", "azure")).is_err());
        let mut r = req("omp", OPENAI_COMPATIBLE);
        r.base_url = Some("file:///etc/passwd".into());
        assert!(check_request(&r).is_err());
        let mut r = req("omp", OPENAI_COMPATIBLE);
        r.model = Some("m'; rm -rf /".into());
        assert!(check_request(&r).is_err());
        let mut r = req("omp", OPENAI_COMPATIBLE);
        r.model = None;
        assert!(check_request(&r).is_err());
        let mut r = req("omp", OPENAI_COMPATIBLE);
        r.context_window = Some(10);
        assert!(check_request(&r).is_err());
        let mut r = req("omp", OPENAI_COMPATIBLE);
        r.name = "  ".into();
        assert!(check_request(&r).is_err());
    }
}
