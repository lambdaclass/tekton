use axum::extract::{Multipart, Path, Query, State};
use axum::Json;
use dashmap::DashMap;
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agent_report::{self, AgentReport, CloseAs, Outcome};
use crate::auth::{self, AuthUser, MemberUser};
use crate::config::Config;
use crate::error::AppError;
use crate::github_app::Access;
use crate::mirror;
use crate::models::{
    CreateTaskRequest, ListMessagesQuery, ListTasksQuery, PaginatedTasks, SendMessageRequest, Task,
    TaskAction, TaskLog, TaskMessage, TaskSource, TaskSourceChoice, UpdateTaskNameRequest,
};
use crate::policies;
use crate::runtime::{self, AgentRuntime};
use crate::secrets;
use crate::settings;
use crate::shared_prs;
use crate::shell;

/// Delegate to auth module's check_repo_permission.
async fn check_repo_permission(
    db: &PgPool,
    github_login: &str,
    repo: &str,
    role: &str,
    github_org: &str,
) -> Result<(), AppError> {
    auth::check_repo_permission(db, github_login, repo, role, github_org).await
}

/// Delegate to auth module's check_task_ownership.
async fn check_task_ownership(
    db: &PgPool,
    task_id: &str,
    github_login: &str,
    role: &str,
    github_org: &str,
) -> Result<(), AppError> {
    auth::check_task_ownership(db, task_id, github_login, role, github_org).await
}

/// Shared context threaded through the pipeline functions.
struct PipelineCtx<'a> {
    config: &'a Config,
    db: &'a PgPool,
    task_id: &'a str,
    short_id: &'a str,
    repo: &'a str,
    base_branch: &'a str,
    git_id: &'a GitIdentity,
}

/// Who a pipeline run works for: the agent's git author, and the co-author of the commits
/// Tekton pushes. GitHub access goes through the GitHub App, never this user's token.
#[derive(Clone)]
struct GitIdentity {
    login: String,
    name: String,
    email: String,
}

async fn get_git_identity(db: &PgPool, github_login: &str) -> Result<GitIdentity, AppError> {
    let (name, email) = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT name, email FROM users WHERE github_login = $1",
    )
    .bind(github_login)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::Auth(format!("User '{github_login}' not found in database")))?;

    let name = if name.trim().is_empty() {
        github_login.to_string()
    } else {
        name
    };
    let email = email.unwrap_or_else(|| format!("{github_login}@users.noreply.github.com"));

    Ok(GitIdentity {
        login: github_login.to_string(),
        name,
        email,
    })
}

/// Runs `op` with a GitHub App token for `repo`. Tokens are cached, and a cached one can stop
/// working before it expires (the installation was suspended, or its access changed), so if
/// GitHub rejects it, `op` runs once more with a new one.
pub(crate) async fn with_app_token<T, Fut>(
    config: &Config,
    repo: &str,
    access: Access,
    op: impl Fn(String) -> Fut,
) -> Result<T, AppError>
where
    Fut: std::future::Future<Output = Result<T, AppError>>,
{
    let app = config.github_app()?;
    let token = app.token(repo, access).await?;
    match op(token.clone()).await {
        Err(e) if token_rejected(&e) => {
            tracing::warn!("GitHub rejected the App token for {repo}, minting a new one: {e}");
            app.forget(repo, access, &token).await;
            op(app.token(repo, access).await?).await
        }
        result => result,
    }
}

/// Whether `e` is GitHub refusing the token itself: a 401 from the API, or git's wording
/// for one on a fetch.
fn token_rejected(e: &AppError) -> bool {
    let AppError::Internal(message) = e else {
        return false;
    };
    [
        "401 Unauthorized",
        "Bad credentials",
        "Authentication failed",
    ]
    .iter()
    .any(|sign| message.contains(sign))
}

/// Fails unless the GitHub App can reach `repo`, so a task that could never fetch or push
/// is refused before it gets a container. Skipped where no App is configured (local
/// development and e2e tests).
async fn require_app_access(config: &Config, repo: &str) -> Result<(), AppError> {
    let Some(app) = config.github_app.as_deref() else {
        return Ok(());
    };
    match app.token(repo, Access::PUSH).await {
        Ok(_) => Ok(()),
        Err(AppError::Internal(e)) => Err(AppError::BadRequest(format!(
            "Tekton's GitHub App can't access '{repo}'. Check that it is installed on that \
             repository. ({e})"
        ))),
        Err(e) => Err(e),
    }
}

/// Fails unless `login`'s own GitHub account can push to `repo`. The App pushes for every
/// task, so this is what keeps a member from changing a repo GitHub wouldn't let them. Run
/// on create, reopen and every follow-up (for its sender), and again before each push of a
/// dashboard task, so losing write access on GitHub also stops follow-ups.
async fn require_push_access(
    config: &Config,
    db: &PgPool,
    login: &str,
    repo: &str,
) -> Result<(), AppError> {
    let token = auth::load_github_token(db, &config.secrets_encryption_key, login).await?;
    auth::require_github_access(&config.github_api_url, &token, repo, auth::RepoAccess::Push).await
}

/// [`require_push_access`] for the pipeline, where failing means a failed task with
/// finished work left unpushed: a check that couldn't be made (GitHub timing out or
/// erroring) is tried again. A clear "no" isn't.
async fn require_push_access_retrying(
    config: &Config,
    db: &PgPool,
    login: &str,
    repo: &str,
) -> Result<(), AppError> {
    const DELAYS_SECS: [u64; 2] = [2, 5];
    for delay in DELAYS_SECS {
        match require_push_access(config, db, login, repo).await {
            Err(AppError::Internal(e)) => {
                tracing::warn!("Push access check for {login} on {repo} failed, retrying: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            }
            result => return result,
        }
    }
    require_push_access(config, db, login, repo).await
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct FileAddition {
    path: String,
    contents: String, // base64-encoded
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct FileDeletion {
    path: String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct FileChanges {
    additions: Vec<FileAddition>,
    deletions: Vec<FileDeletion>,
}

pub type TaskChannels = Arc<DashMap<String, broadcast::Sender<String>>>;

pub fn new_task_channels() -> TaskChannels {
    Arc::new(DashMap::new())
}

const MAX_UPLOAD_SIZE: usize = 10 * 1024 * 1024; // 10MB

pub async fn upload_image(
    _user: MemberUser,
    State(state): State<crate::AppState>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, AppError> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Invalid multipart data: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name != "image" {
            continue;
        }

        let content_type = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();

        let ext = match content_type.as_str() {
            "image/png" => "png",
            "image/jpeg" | "image/jpg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => {
                return Err(AppError::BadRequest(format!(
                    "Unsupported image type: {content_type}. Allowed: png, jpg, gif, webp"
                )));
            }
        };

        let data = field
            .bytes()
            .await
            .map_err(|e| AppError::BadRequest(format!("Failed to read upload: {e}")))?;

        if data.len() > MAX_UPLOAD_SIZE {
            return Err(AppError::BadRequest(format!(
                "Image too large ({} bytes). Max: {} bytes",
                data.len(),
                MAX_UPLOAD_SIZE
            )));
        }

        let filename = format!("{}.{}", Uuid::new_v4(), ext);
        let uploads_dir = format!("{}/uploads", state.config.static_dir);
        tokio::fs::create_dir_all(&uploads_dir)
            .await
            .map_err(|e| AppError::Internal(format!("Failed to create uploads dir: {e}")))?;

        let file_path = format!("{uploads_dir}/{filename}");
        tokio::fs::write(&file_path, &data)
            .await
            .map_err(|e| AppError::Internal(format!("Failed to save upload: {e}")))?;

        let url = format!("/uploads/{filename}");
        return Ok(Json(serde_json::json!({ "url": url })));
    }

    Err(AppError::BadRequest(
        "No 'image' field found in upload".into(),
    ))
}

/// The tasks `user` may list, as a condition on `tasks` and the values it binds from `$1` on:
/// those they created and those in repos they have access to. `None` for admins, who see all.
fn visible_tasks(user: &crate::models::Claims, org: &str) -> Option<(String, Vec<String>)> {
    let login = || user.sub.clone();
    match user.role.as_str() {
        "admin" => None,
        // Members can see tasks from any repo in the org, plus repos explicitly granted
        "member" => Some((
            "(created_by = $1 OR repo LIKE $2 OR repo IN \
             (SELECT repo FROM user_repo_permissions WHERE github_login = $3))"
                .into(),
            vec![login(), format!("{org}/%"), login()],
        )),
        // Viewers only see tasks from repos explicitly granted
        _ => Some((
            "(created_by = $1 OR repo IN \
             (SELECT repo FROM user_repo_permissions WHERE github_login = $2))"
                .into(),
            vec![login(), login()],
        )),
    }
}

/// GET /api/task-sources — the intake sources and cron jobs to filter the task list by: only
/// those with a task the user can see, since their names can give away repos they can't.
pub async fn list_task_sources(
    user: AuthUser,
    State(state): State<crate::AppState>,
) -> Result<Json<Vec<TaskSourceChoice>>, AppError> {
    let (visible, binds) = visible_tasks(&user.0, &state.config.github_org)
        .unwrap_or_else(|| ("TRUE".into(), Vec::new()));
    let sql = format!(
        "SELECT 'intake' AS kind, s.id, s.name FROM intake_sources s WHERE s.id IN \
         (SELECT i.source_id FROM intake_issues i WHERE i.id IN \
          (SELECT intake_issue_id FROM tasks WHERE {visible})) \
         UNION ALL \
         SELECT 'cron' AS kind, c.id, c.name FROM cron_jobs c WHERE c.id IN \
         (SELECT cron_job_id FROM tasks WHERE {visible}) \
         ORDER BY kind, name, id"
    );
    let mut query = sqlx::query_as(&sql);
    for value in &binds {
        query = query.bind(value);
    }
    Ok(Json(query.fetch_all(&state.db).await?))
}

pub async fn list_tasks(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Query(params): Query<ListTasksQuery>,
) -> Result<Json<PaginatedTasks>, AppError> {
    let page = params.page.unwrap_or(1).max(1);
    let per_page = params.per_page.unwrap_or(50).clamp(1, 200);
    let offset = ((page - 1) * per_page) as i64;
    let limit = per_page as i64;

    // Build dynamic WHERE clause
    let mut conditions: Vec<String> = Vec::new();
    let mut bind_idx = 1u32;

    // We'll collect bind values as strings for the dynamic query
    let mut bind_values: Vec<String> = Vec::new();

    if let Some((condition, binds)) = visible_tasks(&user.0, &state.config.github_org) {
        conditions.push(condition);
        bind_idx += binds.len() as u32;
        bind_values.extend(binds);
    }

    if let Some(ref status) = params.status {
        conditions.push(format!("status = ${bind_idx}"));
        bind_values.push(status.clone());
        bind_idx += 1;
    }
    if let Some(source) = params.source {
        let condition = match source {
            TaskSource::Intake(None) => "COALESCE(source_type, '') LIKE 'intake\\_%'".into(),
            TaskSource::Intake(Some(id)) => {
                format!("intake_issue_id IN (SELECT id FROM intake_issues WHERE source_id = {id})")
            }
            TaskSource::Cron(None) => "COALESCE(source_type, '') = 'cron'".into(),
            TaskSource::Cron(Some(id)) => format!("cron_job_id = {id}"),
            TaskSource::Manual => "COALESCE(source_type, '') NOT LIKE 'intake\\_%' \
                 AND COALESCE(source_type, '') <> 'cron'"
                .into(),
        };
        conditions.push(condition);
    }
    if let Some(ref repo) = params.repo {
        conditions.push(format!("repo = ${bind_idx}"));
        bind_values.push(repo.clone());
        bind_idx += 1;
    }
    if let Some(ref created_by) = params.created_by {
        conditions.push(format!("created_by = ${bind_idx}"));
        bind_values.push(created_by.clone());
        bind_idx += 1;
    }
    if let Some(ref search) = params.search {
        conditions.push(format!("prompt ILIKE ${bind_idx}"));
        bind_values.push(format!("%{search}%"));
        bind_idx += 1;
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };

    // Count query
    let count_sql = format!("SELECT COUNT(*) FROM tasks {where_clause}");
    let mut count_query = sqlx::query_scalar::<_, i64>(&count_sql);
    for val in &bind_values {
        count_query = count_query.bind(val);
    }
    let total = count_query.fetch_one(&state.db).await?;

    // Data query
    let data_sql = format!(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks {where_clause} ORDER BY created_at DESC LIMIT ${bind_idx} OFFSET ${next_idx}",
        bind_idx = bind_idx,
        next_idx = bind_idx + 1,
    );
    let mut data_query = sqlx::query_as::<_, Task>(&data_sql);
    for val in &bind_values {
        data_query = data_query.bind(val);
    }
    data_query = data_query.bind(limit).bind(offset);
    let tasks = data_query.fetch_all(&state.db).await?;

    Ok(Json(PaginatedTasks {
        tasks,
        total,
        page,
        per_page,
    }))
}

pub async fn get_task(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<Task>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("Task not found".into()))?;
    Ok(Json(task))
}

pub async fn get_subtasks(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Task>>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;

    // Verify parent exists
    let _ = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks WHERE id = $1")
        .bind(&id)
        .fetch_one(&state.db)
        .await?;

    let subtasks = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE parent_task_id = $1 ORDER BY created_at ASC"
    )
    .bind(&id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(subtasks))
}

pub(crate) struct SpawnTaskParams {
    pub prompt: String,
    pub repo: String,
    pub base_branch: String,
    pub created_by: String,
    /// The person the work is for, when not `created_by` (who moved an intake issue to pending)
    pub requested_by: Option<String>,
    pub source_type: Option<String>,
    pub intake_issue_id: Option<i64>,
    /// The agent source the task runs with (agent_sources.rs)
    pub agent_source_id: Option<i64>,
    /// The cron job the task is a run of (cron.rs)
    pub cron_job_id: Option<i64>,
}

/// Internal task spawning for both HTTP handler and intake daemon.
/// Returns the created Task.
pub(crate) async fn spawn_task_internal(
    config: Arc<Config>,
    db: PgPool,
    task_channels: TaskChannels,
    params: SpawnTaskParams,
) -> Result<Task, AppError> {
    let SpawnTaskParams {
        prompt,
        repo,
        base_branch,
        created_by,
        requested_by,
        source_type,
        intake_issue_id,
        agent_source_id,
        cron_job_id,
    } = params;
    let runtime = match agent_source_id {
        Some(source) => crate::agent_sources::harness(&db, source).await?,
        None => AgentRuntime::Claude,
    };
    // Before the insert, so a missing user doesn't leave the task stuck in pending.
    let git_id = get_git_identity(&db, &created_by).await?;

    let id = Uuid::new_v4().to_string();
    let short_id = id[..6].to_string();

    sqlx::query(
        "INSERT INTO tasks (id, prompt, repo, base_branch, status, created_by, source_type, intake_issue_id, requested_by, agent_runtime, agent_source_id, cron_job_id) \
         VALUES ($1, $2, $3, $4, 'pending', $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(&id)
    .bind(&prompt)
    .bind(&repo)
    .bind(&base_branch)
    .bind(&created_by)
    .bind(&source_type)
    .bind(intake_issue_id)
    .bind(&requested_by)
    .bind(runtime.as_str())
    .bind(agent_source_id)
    .bind(cron_job_id)
    .execute(&db)
    .await
    .map_err(task_insert_error)?;

    record_state_transition(&db, &id, None, "pending").await;

    crate::audit::log_event(
        &db,
        "task.created",
        &created_by,
        Some(&id),
        serde_json::json!({ "repo": &repo, "created_by": &created_by, "source_type": &source_type }),
        None,
    )
    .await;

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD HH24:MI:SS') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD HH24:MI:SS') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_one(&db)
    .await?;

    // Intake tasks get a preview only once they push something; it's recorded then.
    if !is_intake_task(&db, &id).await? {
        let preview_slug = format!("t-{short_id}");
        let preview_url = format!("https://{preview_slug}.{}", config.preview_domain);
        sqlx::query("UPDATE tasks SET preview_slug = $1, preview_url = $2 WHERE id = $3")
            .bind(&preview_slug)
            .bind(&preview_url)
            .bind(&id)
            .execute(&db)
            .await?;
    }

    let (tx, _) = broadcast::channel(1024);
    task_channels.insert(id.clone(), tx.clone());

    let task_id = id.clone();
    let channels = task_channels.clone();

    tokio::spawn(async move {
        let ctx = PipelineCtx {
            config: &config,
            db: &db,
            task_id: &task_id,
            short_id: &short_id,
            repo: &repo,
            base_branch: &base_branch,
            git_id: &git_id,
        };
        let result = run_task_pipeline(&ctx, &prompt, None, None, &created_by, tx.clone()).await;

        if let Err(e) = &result {
            let _ = update_task_status(&db, &task_id, "failed", Some(&e.to_string())).await;
            let _ = tx.send(format!("[ERROR] Task failed: {e}"));
            if let Ok(Some(name)) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT agent_name FROM tasks WHERE id = $1",
            )
            .bind(&task_id)
            .fetch_one(&db)
            .await
            {
                let _ = shell::destroy_agent(&config, &name).await;
            }
        }

        let channels2 = channels;
        let tid = task_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            channels2.remove(&tid);
        });
    });

    Ok(task)
}

/// A second unfinished run of a cron job is refused by the database (cron.rs).
fn task_insert_error(e: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db_err) = e {
        if db_err.constraint() == Some(crate::cron::ONE_ACTIVE_RUN_INDEX) {
            return AppError::UserError {
                code: crate::cron::RUN_IN_PROGRESS,
                message: "A run of this cron job is still going".into(),
            };
        }
    }
    e.into()
}

pub async fn create_task(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Json(req): Json<CreateTaskRequest>,
) -> Result<Json<Task>, AppError> {
    // Validate repo is allowed
    if !state.config.allowed_repos.is_empty() && !state.config.allowed_repos.contains(&req.repo) {
        return Err(AppError::BadRequest(format!(
            "Repo '{}' is not in the allowed list",
            req.repo
        )));
    }

    // Check per-user repo permission
    check_repo_permission(
        &state.db,
        &user.0.sub,
        &req.repo,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    require_push_access(&state.config, &state.db, &user.0.sub, &req.repo).await?;
    require_app_access(&state.config, &req.repo).await?;

    // Check budget limits before creating the task
    crate::cost::check_budget(&state.db, &user.0.sub, &state.config.github_org).await?;

    // Validate parent_task_id if provided
    if let Some(ref parent_id) = req.parent_task_id {
        let parent_exists =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks WHERE id = $1")
                .bind(parent_id)
                .fetch_one(&state.db)
                .await?;
        if parent_exists == 0 {
            return Err(AppError::BadRequest(format!(
                "Parent task '{}' does not exist",
                parent_id
            )));
        }
    }

    let runtime = match req.agent_source_id {
        Some(source) => crate::agent_sources::harness(&state.db, source).await?,
        None => AgentRuntime::Claude,
    };

    let id = Uuid::new_v4().to_string();
    let short_id = &id[..6];
    let base_branch = req.base_branch.as_deref().unwrap_or("main");
    let created_by = user.0.sub.clone();

    // Before the insert, so a missing user doesn't leave the task stuck in pending.
    let git_id = get_git_identity(&state.db, &created_by).await?;

    let image_url_json = req
        .image_urls
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| serde_json::to_string(v).unwrap());

    sqlx::query(
        "INSERT INTO tasks (id, prompt, repo, base_branch, status, parent_task_id, created_by, image_url, agent_runtime, agent_source_id) \
         VALUES ($1, $2, $3, $4, 'pending', $5, $6, $7, $8, $9)",
    )
    .bind(&id)
    .bind(&req.prompt)
    .bind(&req.repo)
    .bind(base_branch)
    .bind(&req.parent_task_id)
    .bind(&created_by)
    .bind(&image_url_json)
    .bind(runtime.as_str())
    .bind(req.agent_source_id)
    .execute(&state.db)
    .await?;

    // Record initial state transition
    record_state_transition(&state.db, &id, None, "pending").await;

    // Audit: task.created
    crate::audit::log_event(
        &state.db,
        "task.created",
        &created_by,
        Some(&id),
        serde_json::json!({ "repo": &req.repo, "created_by": &created_by, "agent_runtime": runtime.as_str(), "agent_source_id": req.agent_source_id }),
        None,
    )
    .await;

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await?;

    // Save preview_slug and preview_url to the DB right away so the frontend can show the link
    let preview_slug = format!("t-{short_id}");
    let preview_url = format!("https://{preview_slug}.{}", state.config.preview_domain);
    sqlx::query("UPDATE tasks SET preview_slug = $1, preview_url = $2 WHERE id = $3")
        .bind(&preview_slug)
        .bind(&preview_url)
        .bind(&id)
        .execute(&state.db)
        .await?;

    // Create broadcast channel for this task
    let (tx, _) = broadcast::channel(1024);
    state.task_channels.insert(id.clone(), tx.clone());

    // Spawn background task
    let config = state.config.clone();
    let db = state.db.clone();
    let task_id = id.clone();
    let short = short_id.to_string();
    let prompt = req.prompt.clone();
    let repo = req.repo.clone();
    let base = base_branch.to_string();
    let image_url_json2 = image_url_json.clone();
    let custom_branch = req.custom_branch_name.clone();
    let channels = state.task_channels.clone();

    tokio::spawn(async move {
        let ctx = PipelineCtx {
            config: &config,
            db: &db,
            task_id: &task_id,
            short_id: &short,
            repo: &repo,
            base_branch: &base,
            git_id: &git_id,
        };
        let result = run_task_pipeline(
            &ctx,
            &prompt,
            image_url_json2.as_deref(),
            custom_branch,
            &created_by,
            tx.clone(),
        )
        .await;

        if let Err(e) = &result {
            let _ = update_task_status(&db, &task_id, "failed", Some(&e.to_string())).await;
            let _ = tx.send(format!("[ERROR] Task failed: {e}"));
            // Clean up agent container on failure
            if let Ok(Some(name)) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT agent_name FROM tasks WHERE id = $1",
            )
            .bind(&task_id)
            .fetch_one(&db)
            .await
            {
                let _ = shell::destroy_agent(&config, &name).await;
            }
        }

        // Clean up channel after a delay so late WS subscribers can still read
        let channels2 = channels;
        let tid = task_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            channels2.remove(&tid);
        });
    });

    Ok(Json(task))
}

async fn run_task_pipeline(
    ctx: &PipelineCtx<'_>,
    prompt: &str,
    image_url_json: Option<&str>,
    custom_branch_name: Option<String>,
    created_by: &str,
    tx: broadcast::Sender<String>,
) -> Result<(), AppError> {
    let &PipelineCtx {
        config,
        db,
        task_id,
        short_id,
        repo,
        base_branch,
        ..
    } = ctx;
    let (runtime, ai) = task_agent(db, &config.secrets_encryption_key, task_id, created_by).await?;
    runtime::check_config(runtime, &ai)?;
    // Generate a short name for the task using Claude
    let task_name = match generate_task_name(
        db,
        &config.secrets_encryption_key,
        task_id,
        created_by,
        prompt,
    )
    .await
    {
        Ok(name) if !name.is_empty() => {
            tracing::info!("Generated task name for {task_id}: {name}");
            name
        }
        Ok(_) => {
            tracing::warn!("Empty task name generated for {task_id}, using fallback");
            format!("task-{short_id}")
        }
        Err(e) => {
            tracing::warn!("Failed to generate task name for {task_id}: {e}");
            format!("task-{short_id}")
        }
    };

    // Save the generated name to the DB
    let _ = sqlx::query("UPDATE tasks SET name = $1 WHERE id = $2")
        .bind(&task_name)
        .bind(task_id)
        .execute(db)
        .await;

    // Use custom branch name if provided, otherwise derive from the task name
    let branch_name = match custom_branch_name {
        Some(ref name) if !name.is_empty() => slugify_for_branch(name),
        _ => {
            let slug = slugify_for_branch(&task_name);
            format!("{slug}-{short_id}")
        }
    };

    // Load effective policy (org + repo merged) for branch protection and tool constraints
    let policy = policies::load_effective_policy(db, repo).await?;
    if let Some(ref pol) = policy {
        // Verify the feature branch name doesn't collide with a protected branch
        if pol.protected_branches.contains(&branch_name) {
            return Err(AppError::BadRequest(format!(
                "Branch '{}' is protected by repo policy. Choose a different branch name.",
                branch_name
            )));
        }
        log_and_send(
            db,
            task_id,
            &tx,
            &format!(
                "[POLICY] Loaded policy for {repo}: {} protected branch(es)",
                pol.protected_branches.len()
            ),
        );
    }

    // A cron run whose job shares its PRs gets the open ones from its earlier runs. Before the
    // container: without this list the run must not start.
    let protected = policy
        .as_ref()
        .map(|p| p.protected_branches.as_slice())
        .unwrap_or_default();
    let mut shared = shared_prs::load(config, db, task_id, repo, protected).await?;
    if let Some(prs) = &shared {
        log_and_send(
            db,
            task_id,
            &tx,
            &format!(
                "[STEP] {} open pull request(s) from this job's earlier runs, {} to change if needed",
                prs.len(),
                shared_prs::writable(prs).count()
            ),
        );
    }

    // Record pipeline start time for compute_seconds tracking
    let pipeline_start = std::time::Instant::now();

    // Step 1: Create agent container
    let agent_name = format!("task-{short_id}");
    update_task_status(db, task_id, "creating_agent", None).await?;
    log_and_send(
        db,
        task_id,
        &tx,
        &format!("[STEP] Creating agent container '{agent_name}'..."),
    );
    let create_start = std::time::Instant::now();
    shell::create_agent(config, &agent_name).await?;
    let create_ms = create_start.elapsed().as_millis();
    log_and_send(
        db,
        task_id,
        &tx,
        &format!("[STEP] Agent '{agent_name}' created in {create_ms}ms"),
    );
    update_task_field(db, task_id, "agent_name", &agent_name).await?;

    // Step 2: Clone repo and create branch
    update_task_status(db, task_id, "cloning", None).await?;
    log_and_send(
        db,
        task_id,
        &tx,
        &format!("[STEP] Cloning {repo} and creating branch {branch_name}..."),
    );

    let branches = shared_prs::branches(base_branch, shared.as_deref().unwrap_or_default());
    let branch_refs: Vec<&str> = branches.iter().map(String::as_str).collect();
    let heads = seed_agent_repo(ctx, &agent_name, &branch_refs, &tx).await?;
    if let Some(prs) = shared.as_mut().filter(|prs| !prs.is_empty()) {
        shared_prs::set_heads(prs, &branches, &heads);
        shared_prs::install(&agent_name, prs).await?;
    }
    let base_sha = &heads[0];
    let checkout_cmd = format!(
        "cd /home/agent/repo && git checkout -q --no-track -b {} {}",
        shq(&branch_name),
        shq(&format!("origin/{base_branch}"))
    );
    shell::agent_exec(&agent_name, &checkout_cmd, tx.clone()).await?;
    update_task_field(db, task_id, "branch_name", &branch_name).await?;

    // Step 2a: Push the empty branch to GitHub, then start the preview on it.
    // The branch has the same commit as base_branch — no code changes yet.
    let (branch, sha) = (&branch_name, base_sha);
    with_app_token(config, repo, Access::PUSH, |token| async move {
        create_github_branch(&token, repo, branch, sha).await
    })
    .await?;
    log_and_send(
        db,
        task_id,
        &tx,
        &format!("[STEP] Pushed branch '{branch_name}' to GitHub"),
    );

    // Intake tasks may end without changes (a triage that concludes "do nothing"), so their
    // preview is only created once something is pushed.
    let prewarm = !is_intake_task(db, task_id).await?;

    // Prewarm preview: create it on the feature branch so it's already on the right
    // branch when the agent finishes. Runs in background while Claude works.
    if prewarm {
        let config2 = config.clone();
        let repo2 = repo.to_string();
        let branch2 = branch_name.clone();
        let slug = format!("t-{short_id}");
        tokio::spawn(async move {
            if let Err(e) = shell::create_preview(&config2, &repo2, &branch2, Some(&slug)).await {
                tracing::warn!("Preview prewarm failed for {slug}: {e}");
            }
        });
    }

    // Step 2b: Load and inject secrets
    let repo_secrets =
        secrets::load_secrets_for_repo(db, &config.secrets_encryption_key, repo).await?;
    if !repo_secrets.is_empty() {
        log_and_send(
            db,
            task_id,
            &tx,
            &format!("[STEP] Injecting {} secret(s)...", repo_secrets.len()),
        );
        write_secrets_env_file(&agent_name, &repo_secrets, tx.clone()).await?;
    }

    // Step 2c: Apply network egress restrictions (if any)
    if let Some(ref pol) = policy {
        if let Some(ref egress) = pol.network_egress {
            log_and_send(
                db,
                task_id,
                &tx,
                "[POLICY] Applying network egress restrictions...",
            );
            if let Err(e) = shell::apply_egress_rules(&agent_name, egress).await {
                log_and_send(
                    db,
                    task_id,
                    &tx,
                    &format!("[WARN] Failed to apply egress rules: {e}"),
                );
            }
        }
    }

    // Step 3: Copy images and run Claude (streaming)
    let mut effective_prompt =
        augment_prompt_with_images(config, &agent_name, image_url_json, prompt, &tx).await?;
    let mut system_prompt = AGENT_SYSTEM_PROMPT;
    if let Some(prs) = &shared {
        effective_prompt.push_str(&shared_prs::prompt_section(prs, &branch_name));
        if shared_prs::writable(prs).next().is_some() {
            system_prompt = shared_prs::SYSTEM_PROMPT;
        }
    }

    // Inject policy constraints into the prompt so Claude knows its boundaries
    if let Some(ref pol) = policy {
        let mut constraints = Vec::new();
        if !pol.protected_branches.is_empty() {
            constraints.push(format!(
                "PROTECTED BRANCHES (do NOT push directly to these): {}",
                pol.protected_branches.join(", ")
            ));
        }
        if let Some(ref tools) = pol.allowed_tools {
            if let Some(deny) = tools.get("deny").and_then(|v| v.as_array()) {
                let names: Vec<&str> = deny.iter().filter_map(|v| v.as_str()).collect();
                if !names.is_empty() {
                    constraints.push(format!("DENIED TOOLS (do NOT use): {}", names.join(", ")));
                }
            }
            if let Some(allow) = tools.get("allow").and_then(|v| v.as_array()) {
                let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
                if !names.is_empty() {
                    constraints.push(format!(
                        "ALLOWED TOOLS (use ONLY these): {}",
                        names.join(", ")
                    ));
                }
            }
        }
        if !constraints.is_empty() {
            let policy_block = constraints.join("\n");
            effective_prompt =
                format!("REPO POLICY CONSTRAINTS:\n{policy_block}\n\n{effective_prompt}");
        }
    }

    update_task_status(db, task_id, "running_claude", None).await?;
    // Log which tools are blocked before running Claude so it's visible in the agent logs
    if let Some(ref pol) = policy {
        let denied = get_denied_tools(pol);
        if !denied.is_empty() {
            log_and_send(
                db,
                task_id,
                &tx,
                &format!(
                    "[POLICY] Blocked tools: {}. Claude will not have access to these.",
                    denied.join(", ")
                ),
            );
        }
    }
    log_and_send(
        db,
        task_id,
        &tx,
        &format!("[STEP] Running {}...", runtime.label()),
    );
    let result = match run_claude_streaming(
        runtime,
        &ai,
        &agent_name,
        &effective_prompt,
        system_prompt,
        tx.clone(),
        policy.as_ref(),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            // If a policy with denied tools is active, the CLI may exit non-zero because
            // it cannot fulfil the request. Don't fail the task — notify the user and
            // fall through to the follow-up loop so they can try a different prompt.
            if let Some(ref pol) = policy {
                let denied = get_denied_tools(pol);
                if !denied.is_empty() {
                    let msg = format!(
                        "Claude could not complete the request — the repo policy blocks these tools: {}.",
                        denied.join(", ")
                    );
                    log_and_send(db, task_id, &tx, &format!("[POLICY] {msg}"));
                    save_system_message(db, task_id, &msg).await?;
                    // Skip to commit/push/follow-up loop with an empty result
                    shell::ClaudeStreamResult {
                        text: String::new(),
                        actions: Vec::new(),
                        usage: shell::TokenUsage {
                            input_tokens: 0,
                            output_tokens: 0,
                            cost_usd: 0.0,
                        },
                    }
                } else {
                    return Err(e);
                }
            } else {
                return Err(e);
            }
        }
    };
    save_claude_response_as_message(db, task_id, &result.text).await?;
    persist_actions(db, task_id, &result.actions).await;
    if let Some(ref pol) = policy {
        check_policy_violations(db, task_id, &result.actions, pol, &tx).await;
    }
    increment_token_usage(db, task_id, &result.usage).await;

    // Check cost limit after initial run — just log a warning, follow-ups will be
    // individually rejected by the check inside the follow-up loop.
    if let Some(ref pol) = policy {
        if let Some(max_cost) = pol.max_cost_usd {
            if check_cost_limit(db, task_id, max_cost, &tx).await? {
                save_system_message(
                    db,
                    task_id,
                    "Cost limit reached — further follow-ups will be rejected by policy.",
                )
                .await?;
            }
        }
    }

    // Step 3a: Push what the agent committed on shared PRs' branches. This also puts its repo
    // back on the task's own branch, which the steps below deliver.
    let updated_prs = match &shared {
        Some(prs) => {
            update_task_status(db, task_id, "pushing", None).await?;
            let run = shared_prs::Run {
                config,
                db,
                task_id,
                repo,
                acting_user: created_by,
                tx: &tx,
            };
            shared_prs::deliver(&run, &agent_name, &branch_name, prs).await?
        }
        None => Vec::new(),
    };

    // Step 3b: Commit any changes (if Claude asked a question and made none, that's fine —
    // the user will see the question in chat and respond via the follow-up loop)
    let _ = commit_changes_in_agent(&agent_name, prompt, tx.clone()).await?;

    // Step 3c: Push changes and update preview
    let mut preview_created = prewarm;
    let mut branch_pushed = false;
    let outcome = push_and_preview(
        ctx,
        &agent_name,
        &branch_name,
        &mut branch_pushed,
        &mut preview_created,
        &tx,
    )
    .await?;
    if outcome == PushOutcome::Pushed {
        save_system_message(db, task_id, "Changes pushed and preview updated ✓").await?;
    }
    let turn_action =
        after_intake_turn(ctx, &agent_name, outcome, &updated_prs, created_by, &tx).await;

    // Step 4: Follow-up loop. A cron job's run ends with its turn instead, once its PR is
    // open, so the job's next tick can start a run (cron.rs).
    if is_cron_run(db, task_id).await? {
        if let Some(turn_action) = turn_action {
            let _ = turn_action.await;
        }
    } else {
        follow_up_loop(
            ctx,
            &agent_name,
            &branch_name,
            &mut branch_pushed,
            &mut preview_created,
            created_by,
            &tx,
            0,
        )
        .await?;
    }

    // Step 5: Destroy agent container
    log_and_send(db, task_id, &tx, "[STEP] Destroying agent container...");
    let _ = shell::destroy_agent(config, &agent_name).await;

    // Record compute time (wall-clock seconds from agent creation to destruction)
    let compute_secs = pipeline_start.elapsed().as_secs() as i32;
    let _ = sqlx::query("UPDATE tasks SET compute_seconds = $1 WHERE id = $2")
        .bind(compute_secs)
        .bind(task_id)
        .execute(db)
        .await;

    // Done
    update_task_status(db, task_id, "completed", None).await?;
    if preview_created {
        let preview_url = format!("https://t-{short_id}.{}", config.preview_domain);
        log_and_send(
            db,
            task_id,
            &tx,
            &format!("[DONE] Preview available at {preview_url}"),
        );
    } else {
        log_and_send(db, task_id, &tx, "[DONE] Task completed.");
    }

    Ok(())
}

/// The AI credentials a task runs on. An intake task runs on the global key, so a source's
/// `run_as_user` doesn't pay for its tasks without knowing it; any other task runs on its
/// creator's own key when they set one.
async fn task_ai_config(
    db: &PgPool,
    encryption_key: &str,
    task_id: &str,
    created_by: &str,
) -> Result<settings::UserAiConfig, AppError> {
    if !is_intake_task(db, task_id).await? {
        if let Some(cfg) = settings::get_user_ai_config(db, encryption_key, created_by).await? {
            return Ok(cfg);
        }
    }
    settings::get_global_ai_config(db, encryption_key)
        .await?
        .ok_or_else(|| {
            AppError::Internal(
                "No AI provider configured. Go to Settings → AI Provider to connect your account, or ask an admin to set up a global API key."
                    .into(),
            )
        })
}

/// The harness a task runs and the credentials it runs on: its agent source's, or Claude
/// Code on [`task_ai_config`].
async fn task_agent(
    db: &PgPool,
    encryption_key: &str,
    task_id: &str,
    created_by: &str,
) -> Result<(AgentRuntime, settings::UserAiConfig), AppError> {
    let source: Option<i64> = sqlx::query_scalar("SELECT agent_source_id FROM tasks WHERE id = $1")
        .bind(task_id)
        .fetch_one(db)
        .await?;
    match source {
        Some(id) => crate::agent_sources::load(db, encryption_key, id).await,
        None => Ok((
            AgentRuntime::Claude,
            task_ai_config(db, encryption_key, task_id, created_by).await?,
        )),
    }
}

/// The `KEY=value` assignments that give the Claude CLI `cfg`'s credentials. The model
/// goes in ANTHROPIC_MODEL rather than --model, which the CLI checks against Anthropic-only
/// names.
fn claude_auth_vars(cfg: &settings::UserAiConfig) -> Vec<String> {
    match cfg.provider.as_str() {
        "openrouter" => {
            let model = cfg
                .model
                .as_deref()
                .unwrap_or("anthropic/claude-sonnet-4.6");
            vec![
                "ANTHROPIC_BASE_URL=https://openrouter.ai/api".to_string(),
                format!("ANTHROPIC_AUTH_TOKEN={}", cfg.api_key),
                "ANTHROPIC_API_KEY=".to_string(),
                format!("ANTHROPIC_MODEL={model}"),
            ]
        }
        "anthropic-oauth" => vec![
            format!("CLAUDE_CODE_OAUTH_TOKEN={}", cfg.api_key),
            "ANTHROPIC_API_KEY=".to_string(),
        ],
        _ => vec![format!("ANTHROPIC_API_KEY={}", cfg.api_key)],
    }
}

/// The shell export fragment that sets `cfg`'s credentials for the Claude CLI.
fn claude_auth_env(cfg: &settings::UserAiConfig) -> String {
    let assignments: Vec<String> = claude_auth_vars(cfg)
        .iter()
        .filter_map(|var| var.split_once('='))
        .map(|(key, value)| format!("{key}={}", shq(value)))
        .collect();
    format!("export {}", assignments.join(" "))
}

/// Generate a short task name from the prompt using Claude CLI.
/// Runs as a non-root user since claude --dangerously-skip-permissions refuses root.
/// Returns Err when no AI config is available (neither the creator's own nor the global
/// one; intake tasks only ever use the global one) — the call site falls back gracefully.
async fn generate_task_name(
    db: &PgPool,
    encryption_key: &str,
    task_id: &str,
    created_by: &str,
    prompt: &str,
) -> Result<String, AppError> {
    let (_, cfg) = task_agent(db, encryption_key, task_id, created_by).await?;

    let naming_prompt = format!(
        "Generate a very short name (3-5 words, no quotes, no punctuation) that summarizes this coding task. \
         Reply with ONLY the name, nothing else.\n\nTask: {}", prompt
    );
    if cfg.provider == settings::OPENAI_COMPATIBLE {
        let name = runtime::complete_once(&cfg, &naming_prompt).await?;
        return Ok(name
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(60)
            .collect());
    }

    let mut env_args = claude_auth_vars(&cfg);
    env_args.push("HOME=/tmp".to_string());

    let mut cmd_args = vec!["-u".to_string(), "nobody".to_string(), "env".to_string()];
    cmd_args.extend(env_args);
    let mut claude_args = vec![
        "claude".to_string(),
        "--dangerously-skip-permissions".to_string(),
    ];
    claude_args.extend(["-p".to_string(), naming_prompt]);
    cmd_args.extend(claude_args);

    let output = tokio::process::Command::new("sudo")
        .args(&cmd_args)
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to run claude for naming: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal(format!(
            "Claude naming command failed (exit {}): {stderr}",
            output.status
        )));
    }

    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // Take at most 60 chars
    let name = if name.len() > 60 {
        name[..60].to_string()
    } else {
        name
    };
    Ok(name)
}

/// Convert a task name into a slug suitable for git branch names.
fn slugify_for_branch(name: &str) -> String {
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    // Collapse multiple dashes and trim
    let mut result = String::new();
    let mut prev_dash = false;
    for c in slug.chars() {
        if c == '-' {
            if !prev_dash && !result.is_empty() {
                result.push('-');
            }
            prev_dash = true;
        } else {
            result.push(c);
            prev_dash = false;
        }
    }
    result.trim_end_matches('-').to_string()
}

/// Extract the list of denied tool names from a policy.
fn get_denied_tools(policy: &crate::models::RepoPolicy) -> Vec<String> {
    let tools = match &policy.allowed_tools {
        Some(t) => t,
        None => return Vec::new(),
    };
    if let Some(deny) = tools.get("deny").and_then(|v| v.as_array()) {
        deny.iter()
            .filter_map(|v| v.as_str())
            .map(String::from)
            .collect()
    } else {
        Vec::new()
    }
}

/// Build a `--disallowedTools` CLI flag from the policy's deny list.
/// Returns an empty string if there is no policy or no denied tools.
fn build_disallowed_tools_flag(policy: Option<&crate::models::RepoPolicy>) -> String {
    let pol = match policy {
        Some(p) => p,
        None => return String::new(),
    };
    let tools = match &pol.allowed_tools {
        Some(t) => t,
        None => return String::new(),
    };

    let mut denied: Vec<&str> = Vec::new();

    // Explicit deny list
    if let Some(deny) = tools.get("deny").and_then(|v| v.as_array()) {
        denied.extend(deny.iter().filter_map(|v| v.as_str()));
    }

    if denied.is_empty() {
        return String::new();
    }

    // The Claude CLI accepts: --disallowedTools "Tool1,Tool2"
    format!("--disallowedTools '{}'", denied.join(","))
}

async fn run_claude_streaming(
    runtime: AgentRuntime,
    ai: &settings::UserAiConfig,
    agent_name: &str,
    prompt: &str,
    system_prompt: &str,
    tx: broadcast::Sender<String>,
    policy: Option<&crate::models::RepoPolicy>,
) -> Result<shell::ClaudeStreamResult, AppError> {
    run_agent(
        runtime,
        ai,
        agent_name,
        prompt,
        system_prompt,
        false,
        tx,
        policy,
    )
    .await
}

/// Run the agent with its continue flag to maintain conversation context for follow-ups.
async fn run_claude_continue(
    runtime: AgentRuntime,
    ai: &settings::UserAiConfig,
    agent_name: &str,
    prompt: &str,
    tx: broadcast::Sender<String>,
    policy: Option<&crate::models::RepoPolicy>,
) -> Result<shell::ClaudeStreamResult, AppError> {
    run_agent(
        runtime,
        ai,
        agent_name,
        prompt,
        AGENT_SYSTEM_PROMPT,
        true,
        tx,
        policy,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_agent(
    runtime: AgentRuntime,
    ai: &settings::UserAiConfig,
    agent_name: &str,
    prompt: &str,
    system_prompt: &str,
    resume: bool,
    tx: broadcast::Sender<String>,
    policy: Option<&crate::models::RepoPolicy>,
) -> Result<shell::ClaudeStreamResult, AppError> {
    runtime::check_config(runtime, ai)?;
    // A deny list names Claude Code's tools, and only Claude Code can enforce it.
    if runtime != AgentRuntime::Claude && policy.is_some_and(|p| !get_denied_tools(p).is_empty()) {
        return Err(AppError::BadRequest(format!(
            "This repo's policy denies tools, which only Claude Code can enforce; {} can't run here.",
            runtime.label()
        )));
    }
    // Written on every run, so a follow-up in a recreated container finds it too.
    if let Some(cmd) = runtime::write_config_command(runtime, ai) {
        shell::agent_exec(agent_name, &cmd, tx.clone()).await?;
    }
    let cmd = runtime::agent_command(
        runtime,
        ai,
        &claude_auth_env(ai),
        &build_disallowed_tools_flag(policy),
        system_prompt,
        prompt,
        resume,
    );
    let format = match runtime {
        AgentRuntime::Omp => shell::StreamFormat::Omp,
        AgentRuntime::Claude | AgentRuntime::Maki => shell::StreamFormat::Claude,
    };
    shell::agent_exec_claude_streaming(
        agent_name,
        &cmd,
        format,
        runtime::stdin_secret(runtime, ai),
        tx,
    )
    .await
}

/// How long the report may take. It took 6s on staging.
const REPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// Lines of `git diff --stat` shown to the report, counted from the end (the summary line).
const REPORT_DIFF_STAT_LINES: usize = 60;

/// The decrypted values of the repo's secrets. The agent and its reporter see them in
/// `.env.sh`, so they are redacted from anything Tekton posts from either.
pub(crate) async fn repo_secret_values(
    db: &PgPool,
    config: &Config,
    repo: &str,
) -> Result<Vec<String>, AppError> {
    Ok(
        secrets::load_secrets_for_repo(db, &config.secrets_encryption_key, repo)
            .await?
            .into_iter()
            .map(|(_, value)| value)
            .collect(),
    )
}

/// Ask a second Claude in the agent's container for a report on the turn (#208). It resumes
/// a fork of the agent's session, so it knows what was done, but it has no tools and saves
/// no session: the next `--continue` still resumes the agent's own.
async fn run_agent_report(
    ai: &settings::UserAiConfig,
    agent_name: &str,
    base_branch: &str,
    updated_prs: &[i32],
    repo_secrets: &[String],
) -> agent_report::ReportRun {
    // Context for the report only: it comes from the agent's container, so nothing is
    // decided on it.
    let diff_stat = match shell::agent_exec_capture(
        agent_name,
        &format!(
            "cd /home/agent/repo && git diff --stat {}",
            shq(&format!("origin/{base_branch}"))
        ),
    )
    .await
    {
        Ok(stat) => {
            let lines: Vec<&str> = stat.lines().collect();
            lines[lines.len().saturating_sub(REPORT_DIFF_STAT_LINES)..].join("\n")
        }
        Err(e) => {
            tracing::warn!("Could not read the diff stat for the agent report: {e}");
            String::new()
        }
    };

    let cmd = format!(
        "source /home/agent/.env.sh 2>/dev/null ; {} && cd /home/agent/repo && \
         claude --continue --fork-session --no-session-persistence --tools '' \
         --output-format json --json-schema {} -p {} < /dev/null",
        claude_auth_env(ai),
        shq(&agent_report::schema()),
        shq(&agent_report::prompt(&diff_stat, updated_prs)),
    );
    match shell::agent_exec_output(agent_name, &cmd, REPORT_TIMEOUT).await {
        Ok(out) if !out.stdout.is_empty() => {
            let mut secrets: Vec<&str> = repo_secrets.iter().map(String::as_str).collect();
            secrets.push(&ai.api_key);
            agent_report::parse_cli_output(&String::from_utf8_lossy(&out.stdout), &secrets)
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = stderr.lines().rev().take(5).collect();
            agent_report::ReportRun::failed(agent_report::ReportError::Exec(format!(
                "{}: {}",
                out.status,
                tail.into_iter().rev().collect::<Vec<_>>().join(" / ")
            )))
        }
        Err(e) => agent_report::ReportRun::failed(agent_report::ReportError::Exec(e.to_string())),
    }
}

/// Save Claude's text response as a chat message so it appears in the UI.
/// Full response is stored — no truncation.
async fn save_claude_response_as_message(
    db: &PgPool,
    task_id: &str,
    claude_text: &str,
) -> Result<(), AppError> {
    let text = claude_text.trim();
    if text.is_empty() {
        return Ok(());
    }
    sqlx::query("INSERT INTO task_messages (task_id, sender, content) VALUES ($1, 'claude', $2)")
        .bind(task_id)
        .bind(text)
        .execute(db)
        .await?;
    Ok(())
}

/// Save a system/status message to the chat so it appears inline in the UI.
pub(crate) async fn save_system_message(
    db: &PgPool,
    task_id: &str,
    content: &str,
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO task_messages (task_id, sender, content) VALUES ($1, 'system', $2)")
        .bind(task_id)
        .bind(content)
        .execute(db)
        .await?;
    Ok(())
}

/// Batch-insert structured actions into the task_actions table.
async fn persist_actions(db: &PgPool, task_id: &str, actions: &[shell::RawAction]) {
    for action in actions {
        let _ = sqlx::query(
            "INSERT INTO task_actions (task_id, action_type, tool_name, tool_input, summary) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(task_id)
        .bind(&action.action_type)
        .bind(&action.tool_name)
        .bind(&action.tool_input)
        .bind(&action.summary)
        .execute(db)
        .await;
    }
}

/// Check all tool_use actions against the policy and log violations only.
async fn check_policy_violations(
    db: &PgPool,
    task_id: &str,
    actions: &[shell::RawAction],
    policy: &crate::models::RepoPolicy,
    tx: &broadcast::Sender<String>,
) {
    for action in actions {
        if action.action_type != "tool_use" {
            continue;
        }
        let tool_name = match &action.tool_name {
            Some(n) => n,
            None => continue,
        };

        if let Some(reason) = policies::check_tool_denied(policy, tool_name) {
            let summary = format!("POLICY VIOLATION: {} — {}", tool_name, reason);
            let _ = sqlx::query(
                "INSERT INTO task_actions (task_id, action_type, tool_name, tool_input, summary) \
                 VALUES ($1, 'policy_violation', $2, $3, $4)",
            )
            .bind(task_id)
            .bind(tool_name)
            .bind(&action.tool_input)
            .bind(&summary)
            .execute(db)
            .await;
            let _ = tx.send(format!("[POLICY] {summary}"));
            tracing::warn!("Policy violation in task {task_id}: {summary}");
        }
    }
}

/// Increment the task's cumulative token usage counters and cost.
async fn increment_token_usage(db: &PgPool, task_id: &str, usage: &shell::TokenUsage) {
    if usage.input_tokens == 0 && usage.output_tokens == 0 && usage.cost_usd == 0.0 {
        return;
    }
    let _ = sqlx::query(
        "UPDATE tasks SET \
         total_input_tokens = COALESCE(total_input_tokens, 0) + $1, \
         total_output_tokens = COALESCE(total_output_tokens, 0) + $2, \
         total_cost_usd = COALESCE(total_cost_usd, 0) + $3, \
         updated_at = NOW() \
         WHERE id = $4",
    )
    .bind(usage.input_tokens)
    .bind(usage.output_tokens)
    .bind(usage.cost_usd)
    .bind(task_id)
    .execute(db)
    .await;
}

/// Check whether the task has exceeded its cost limit.
/// Uses the real cost reported by the Claude CLI (stored in total_cost_usd).
/// Returns `true` if the limit has been reached or exceeded.
async fn check_cost_limit(
    db: &PgPool,
    task_id: &str,
    max_cost_usd: f64,
    tx: &broadcast::Sender<String>,
) -> Result<bool, AppError> {
    let cost: f64 =
        sqlx::query_scalar("SELECT COALESCE(total_cost_usd, 0) FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(db)
            .await?;

    if cost >= max_cost_usd {
        let msg = format!(
            "[POLICY] Cost limit reached: ${:.4} spent >= ${:.4} limit",
            cost, max_cost_usd,
        );
        tracing::warn!("Task {task_id}: {msg}");
        let _ = tx.send(msg);
        return Ok(true);
    }

    Ok(false)
}

/// Record a state transition in the task_state_transitions table.
async fn record_state_transition(db: &PgPool, task_id: &str, from: Option<&str>, to: &str) {
    let _ = sqlx::query(
        "INSERT INTO task_state_transitions (task_id, from_status, to_status) VALUES ($1, $2, $3)",
    )
    .bind(task_id)
    .bind(from)
    .bind(to)
    .execute(db)
    .await;
}

/// Parse image_url JSON and copy all images into an agent container.
/// Returns a list of remote paths that were successfully copied.
async fn copy_images_to_agent(
    config: &Config,
    agent_name: &str,
    image_url_json: &str,
    tx: &broadcast::Sender<String>,
) -> Result<Vec<String>, AppError> {
    let urls: Vec<String> = serde_json::from_str(image_url_json).unwrap_or_default();
    if urls.is_empty() {
        return Ok(vec![]);
    }

    let _ = tx.send(format!(
        "[STEP] Copying {} image(s) to agent container...",
        urls.len()
    ));

    // Create uploads dir in agent
    if let Err(e) = shell::agent_exec(agent_name, "mkdir -p /home/agent/uploads", tx.clone()).await
    {
        let _ = tx.send(format!("[WARN] Failed to create uploads dir in agent: {e}"));
        return Ok(vec![]);
    }

    let mut remote_paths = Vec::new();
    for url in &urls {
        let filename = url.rsplit('/').next().unwrap_or("image.png");
        let local_path = format!("{}{}", config.static_dir, url);
        let remote_path = format!("/home/agent/uploads/{filename}");

        match shell::scp_to_agent(agent_name, &local_path, &remote_path).await {
            Ok(_) => remote_paths.push(remote_path),
            Err(e) => {
                let _ = tx.send(format!("[WARN] Failed to copy image {filename}: {e}"));
            }
        }
    }

    Ok(remote_paths)
}

/// Augment a prompt with image references if any images are present.
async fn augment_prompt_with_images(
    config: &Config,
    agent_name: &str,
    image_url_json: Option<&str>,
    prompt: &str,
    tx: &broadcast::Sender<String>,
) -> Result<String, AppError> {
    let json = match image_url_json {
        Some(j) if !j.is_empty() => j,
        _ => return Ok(prompt.to_string()),
    };

    let remote_paths = copy_images_to_agent(config, agent_name, json, tx).await?;
    if remote_paths.is_empty() {
        return Ok(prompt.to_string());
    }

    let paths_list = remote_paths
        .iter()
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>()
        .join("\n");

    Ok(format!(
        "I've attached {} reference image(s). Read them first to see what I'm referring to:\n{paths_list}\n\n{prompt}",
        remote_paths.len()
    ))
}

/// Check if the agent repo has uncommitted changes.
async fn agent_has_changes(agent_name: &str) -> Result<bool, AppError> {
    let ip = shell::agent_ip_public(agent_name)?;
    let output = tokio::process::Command::new("ssh")
        .args([
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            &format!("agent@{ip}"),
            "cd /home/agent/repo && git add -A && git diff --cached --quiet; echo $?",
        ])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to check changes: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // exit code 1 means there are differences (changes exist)
    Ok(stdout.ends_with('1'))
}

async fn commit_changes_in_agent(
    agent_name: &str,
    prompt: &str,
    tx: broadcast::Sender<String>,
) -> Result<bool, AppError> {
    let has_changes = agent_has_changes(agent_name).await?;
    if !has_changes {
        let _ = tx.send("[WARN] Claude made no file changes.".to_string());
        return Ok(false);
    }
    let escaped_prompt = prompt.replace('\'', "'\\''");
    let commit_cmd =
        format!("cd /home/agent/repo && git add -A && git commit -m 'Claude: {escaped_prompt}'");
    shell::agent_exec(agent_name, &commit_cmd, tx).await?;
    Ok(true)
}

#[derive(PartialEq)]
enum FollowUpOutcome {
    Done,
}

#[allow(clippy::too_many_arguments)]
async fn follow_up_loop(
    ctx: &PipelineCtx<'_>,
    agent_name: &str,
    branch_name: &str,
    branch_pushed: &mut bool,
    preview_created: &mut bool,
    created_by: &str,
    tx: &broadcast::Sender<String>,
    initial_last_seen_id: i64,
) -> Result<FollowUpOutcome, AppError> {
    let &PipelineCtx {
        config,
        db,
        task_id,
        short_id: _,
        repo,
        base_branch: _,
        git_id: _,
    } = ctx;
    let mut last_seen_id: i64 = initial_last_seen_id;

    // Track conversation history for context (used as fallback if --continue fails)
    let mut conversation_history: Vec<String> = Vec::new();

    // If the task has a preview, inject a preview-logs helper script into the agent container
    // so Claude can fetch live preview output on demand during follow-ups.
    let preview_slug: Option<String> =
        sqlx::query_scalar("SELECT preview_slug FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_optional(db)
            .await?
            .flatten();

    let has_preview_tool = if let Some(ref slug) = preview_slug {
        match shell::agent_host_ip(agent_name) {
            Ok(host_ip) => {
                let script = format!(
                    "#!/bin/sh\ncurl -sf \"http://{host_ip}:3200/internal/preview-logs/{slug}\" || echo \"Preview logs unavailable\"\n"
                );
                let escaped = script.replace('\'', "'\\''");
                let write_cmd = format!(
                    "mkdir -p /home/agent/bin && printf '%s' '{escaped}' > /home/agent/bin/preview-logs && chmod +x /home/agent/bin/preview-logs"
                );
                if let Err(e) = shell::agent_exec_capture(agent_name, &write_cmd).await {
                    tracing::warn!("Failed to inject preview-logs script: {e}");
                    false
                } else {
                    true
                }
            }
            Err(e) => {
                tracing::warn!("Could not get agent host IP for preview-logs tool: {e}");
                false
            }
        }
    } else {
        false
    };

    update_task_status(db, task_id, "awaiting_followup", None).await?;
    let _ = tx.send(
        "[STATUS] Waiting for follow-up messages (click 'Mark Done' to finish)...".to_string(),
    );

    loop {
        // Check for new messages IMMEDIATELY (no sleep before first check)
        // Filter out claude's own messages so we only process user messages
        let new_messages: Vec<TaskMessage> = sqlx::query_as::<_, TaskMessage>(
            "SELECT id, task_id, sender, content, \
             TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, image_url \
             FROM task_messages \
             WHERE task_id = $1 AND id > $2 AND sender NOT IN ('claude', 'system') \
             ORDER BY id ASC",
        )
        .bind(task_id)
        .bind(last_seen_id)
        .fetch_all(db)
        .await?;

        if new_messages.is_empty() {
            // Sleep 3s before checking again (reduced from 10s)
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            continue;
        }

        // Update last seen to latest message id
        last_seen_id = new_messages.last().unwrap().id;

        // Check for __done__ in any message
        if new_messages.iter().any(|m| m.content.trim() == "__done__") {
            let _ = tx.send("[STATUS] Received '__done__', finishing up.".to_string());
            return Ok(FollowUpOutcome::Done);
        }

        // Reload policy from DB each iteration so changes (add/remove/edit) take effect immediately
        let policy = policies::load_effective_policy(db, repo).await?;

        // Batch all pending messages into one prompt
        let mut combined_parts: Vec<String> = Vec::new();
        for msg in &new_messages {
            let effective = augment_prompt_with_images(
                config,
                agent_name,
                msg.image_url.as_deref(),
                &msg.content,
                tx,
            )
            .await?;
            combined_parts.push(effective);
            conversation_history.push(format!("{}: {}", msg.sender, msg.content));
        }
        let mut combined_prompt = combined_parts.join("\n\n---\n\n");
        if has_preview_tool {
            combined_prompt = format!(
                "Note: you have a `~/bin/preview-logs` command that prints the last 100 lines \
                 of the live preview app output. Use it when the user reports an error or \
                 something not working as expected.\n\n{combined_prompt}"
            );
        }

        // Check cost limit before running follow-up — reject this message but keep the task open
        if let Some(ref pol) = policy {
            if let Some(max_cost) = pol.max_cost_usd {
                if check_cost_limit(db, task_id, max_cost, tx).await? {
                    save_system_message(
                        db,
                        task_id,
                        "Cost limit reached — this follow-up was blocked by policy.",
                    )
                    .await?;
                    update_task_status(db, task_id, "awaiting_followup", None).await?;
                    continue;
                }
            }
        }

        // Run Claude with --continue to maintain conversation context
        save_system_message(db, task_id, "Running Claude with your follow-up...").await?;
        update_task_status(db, task_id, "running_claude", None).await?;
        let _ = tx.send("[FOLLOWUP] Running Claude with follow-up...".to_string());

        let (runtime, ai) =
            task_agent(db, &config.secrets_encryption_key, task_id, created_by).await?;
        let result = match run_claude_continue(
            runtime,
            &ai,
            agent_name,
            &combined_prompt,
            tx.clone(),
            policy.as_ref(),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                // Fallback: if --continue fails, use fresh session with full context
                let _ = tx.send(format!(
                    "[WARN] --continue failed ({e}), falling back to fresh session..."
                ));
                let original_prompt =
                    sqlx::query_scalar::<_, String>("SELECT prompt FROM tasks WHERE id = $1")
                        .bind(task_id)
                        .fetch_one(db)
                        .await?;
                let context_prompt = build_followup_prompt(
                    &original_prompt,
                    &conversation_history,
                    &combined_prompt,
                );
                run_claude_streaming(
                    runtime,
                    &ai,
                    agent_name,
                    &context_prompt,
                    AGENT_SYSTEM_PROMPT,
                    tx.clone(),
                    policy.as_ref(),
                )
                .await?
            }
        };
        save_claude_response_as_message(db, task_id, &result.text).await?;
        persist_actions(db, task_id, &result.actions).await;
        if let Some(ref pol) = policy {
            check_policy_violations(db, task_id, &result.actions, pol, tx).await;
        }
        increment_token_usage(db, task_id, &result.usage).await;

        let _ = commit_changes_in_agent(agent_name, &combined_parts[0], tx.clone()).await?;

        // Push and update preview
        let outcome = push_and_preview(
            ctx,
            agent_name,
            branch_name,
            branch_pushed,
            preview_created,
            tx,
        )
        .await?;
        if outcome == PushOutcome::Pushed {
            save_system_message(db, task_id, "Changes pushed and preview updated ✓").await?;
        }
        let _ = after_intake_turn(ctx, agent_name, outcome, &[], created_by, tx).await;

        update_task_status(db, task_id, "awaiting_followup", None).await?;
        let _ = tx.send("[STATUS] Waiting for more follow-up messages...".to_string());
        // Loop immediately — check for more messages right away (no sleep before next check)
    }
}

/// Build a follow-up prompt that includes the original task context and conversation history.
fn build_followup_prompt(original_prompt: &str, history: &[String], new_message: &str) -> String {
    let mut prompt = format!("ORIGINAL TASK:\n{original_prompt}\n\n");

    if !history.is_empty() {
        prompt.push_str("PREVIOUS FOLLOW-UP MESSAGES (already addressed):\n");
        for msg in history {
            prompt.push_str(&format!("- {msg}\n"));
        }
        prompt.push('\n');
    }

    prompt.push_str(&format!("NEW FOLLOW-UP (address this now):\n{new_message}"));
    prompt
}

/// Collect all file changes in the agent repo relative to a base ref.
///
/// Why Python: This function needs to run a multi-step operation (stage files, commit,
/// diff, read file contents, base64-encode them, produce JSON) inside a *remote* agent
/// container over SSH. We can't use Rust libraries like `git2` because the git repo
/// lives on the remote machine, not locally. We need to send a self-contained script
/// over SSH that does everything in one shot. Python is a good fit here because it has
/// `subprocess`, `base64`, `json`, and file I/O in its stdlib, making the script
/// compact and readable compared to an equivalent bash version. The script source lives
/// in `scripts/collect_file_changes.py` and is embedded at compile time.
async fn collect_file_changes(agent_name: &str, base_ref: &str) -> Result<FileChanges, AppError> {
    // Sanitize base_ref (should be like "origin/main" — never contains quotes)
    let safe_base_ref = base_ref.replace(['\'', '"'], "");
    let python_script =
        include_str!("../scripts/collect_file_changes.py").replace("__BASE_REF__", &safe_base_ref);

    let cmd = ["python3 -c '", python_script.trim(), "'"].concat();
    let output = shell::agent_exec_capture(agent_name, &cmd).await?;

    // The output may contain SSH warnings before the JSON; find the JSON line
    let json_line = output
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .unwrap_or(output.trim());

    let changes: FileChanges = serde_json::from_str(json_line).map_err(|e| {
        AppError::Internal(format!(
            "Failed to parse file changes JSON: {e}\nRaw output: {output}"
        ))
    })?;
    Ok(changes)
}

/// Send an HTTP request with retries and exponential backoff.
/// Retries on network errors and 5xx server errors up to `max_retries` times.
/// Returns the response on success or the last error after all retries are exhausted.
pub(crate) async fn send_with_retries(
    max_retries: u32,
    operation: &str,
    build_request: impl Fn() -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, AppError> {
    let mut last_err = None;

    for attempt in 0..=max_retries {
        match build_request().send().await {
            Ok(resp) if resp.status().is_server_error() => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                last_err = Some(format!("{operation} failed ({status}): {body}"));
            }
            Ok(resp) => return Ok(resp),
            Err(e) => {
                last_err = Some(format!("{operation} failed: {e}"));
            }
        }

        if attempt < max_retries {
            let delay = std::time::Duration::from_secs(1 << attempt);
            tracing::warn!(
                "{operation} (attempt {}/{}), retrying in {delay:?}: {}",
                attempt + 1,
                max_retries + 1,
                last_err.as_deref().unwrap_or("unknown"),
            );
            tokio::time::sleep(delay).await;
        }
    }

    Err(AppError::Internal(last_err.unwrap_or_else(|| {
        format!("{operation} failed after retries")
    })))
}

/// Create a branch on GitHub via REST API.
async fn create_github_branch(
    token: &str,
    repo: &str,
    branch_name: &str,
    sha: &str,
) -> Result<(), AppError> {
    let client = reqwest::Client::new();
    let url = format!("https://api.github.com/repos/{repo}/git/refs");
    let body = serde_json::json!({
        "ref": format!("refs/heads/{branch_name}"),
        "sha": sha,
    });

    let resp = send_with_retries(10, "GitHub create branch", || {
        client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "dashboard")
            .header("Accept", "application/vnd.github+json")
            .json(&body)
    })
    .await?;

    let status = resp.status();
    if !status.is_success() {
        // 422 = branch already exists, which is fine (e.g. we created it early for preview prewarm)
        if status.as_u16() == 422 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        return Err(AppError::Internal(format!(
            "GitHub create branch failed ({status}): {body}"
        )));
    }
    Ok(())
}

/// Create a verified commit on a GitHub branch via the GraphQL API.
/// Returns the new commit OID.
async fn github_create_commit(
    token: &str,
    repo: &str,
    branch_name: &str,
    expected_head_oid: &str,
    file_changes: &FileChanges,
    message: &str,
    trailers: &str,
) -> Result<String, AppError> {
    let client = reqwest::Client::new();

    let additions: Vec<serde_json::Value> = file_changes
        .additions
        .iter()
        .map(|a| {
            serde_json::json!({
                "path": a.path,
                "contents": a.contents,
            })
        })
        .collect();

    let deletions: Vec<serde_json::Value> = file_changes
        .deletions
        .iter()
        .map(|d| {
            serde_json::json!({
                "path": d.path,
            })
        })
        .collect();

    let query = "mutation($input: CreateCommitOnBranchInput!) { \
        createCommitOnBranch(input: $input) { \
            commit { oid url } \
        } \
    }";

    let variables = serde_json::json!({
        "input": {
            "branch": {
                "repositoryNameWithOwner": repo,
                "branchName": branch_name,
            },
            "message": { "headline": message, "body": trailers },
            "fileChanges": {
                "additions": additions,
                "deletions": deletions,
            },
            "expectedHeadOid": expected_head_oid,
        }
    });

    let body = serde_json::json!({
        "query": query,
        "variables": variables,
    });

    let resp = send_with_retries(10, "GitHub GraphQL request", || {
        client
            .post("https://api.github.com/graphql")
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "dashboard")
            .json(&body)
    })
    .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Internal(format!(
            "GitHub GraphQL failed ({status}): {text}"
        )));
    }

    let resp_json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to parse GraphQL response: {e}")))?;

    if let Some(errors) = resp_json.get("errors") {
        return Err(AppError::Internal(format!("GraphQL errors: {errors}")));
    }

    let oid = resp_json
        .pointer("/data/createCommitOnBranch/commit/oid")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Internal("Missing commit OID in GraphQL response".into()))?
        .to_string();

    Ok(oid)
}

/// Trailers that tie a commit to its task, to the person it was made for when there is one,
/// and to the intake issue it came from. The GitHub App authors the commit, so this is what
/// keeps the requester on it.
fn commit_trailers(
    co_author: Option<&GitIdentity>,
    source_url: Option<&str>,
    task_id: &str,
) -> String {
    let clean = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control() && !matches!(c, '<' | '>'))
            .collect::<String>()
            .trim()
            .to_string()
    };
    let mut lines = Vec::new();
    if let Some(id) = co_author {
        lines.push(format!(
            "Co-authored-by: {} <{}>",
            clean(&id.name),
            clean(&id.email)
        ));
    }
    if let Some(url) = source_url.filter(|u| safe_url(u)) {
        lines.push(format!("Tekton-Source: {url}"));
    }
    lines.push(format!("Tekton-Task: {task_id}"));
    lines.join("\n")
}

/// An https URL that can sit in a commit trailer or bare in Markdown without changing either.
fn safe_url(url: &str) -> bool {
    url.starts_with("https://")
        && !url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>()[]`".contains(c))
}

/// Where an intake task came from: the issue, and the person who moved it to pending on the
/// intake board, if anyone did. Its `created_by` is the source's `run_as_user`, who didn't
/// ask for the work, so it isn't credited.
struct IntakeOrigin {
    requested_by: Option<String>,
    source_url: Option<String>,
    /// The source issue's number in the task's repo, when it is a GitHub issue there.
    issue_number: Option<u64>,
    /// Whether the source lets the agent close an issue that needs no change.
    allow_close_issue: bool,
}

/// `None` for tasks a person started. A cron job's run has an origin with no source issue.
async fn intake_origin(db: &PgPool, task_id: &str) -> Result<Option<IntakeOrigin>, AppError> {
    let row = sqlx::query_as::<
        _,
        (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            bool,
        ),
    >(
        "SELECT t.source_type, t.requested_by, i.external_url, \
         CASE WHEN s.provider = 'github' AND s.target_repo = t.repo THEN i.external_id END, \
         COALESCE(s.allow_close_issue, false) \
         FROM tasks t \
         LEFT JOIN intake_issues i ON i.id = t.intake_issue_id \
         LEFT JOIN intake_sources s ON s.id = i.source_id \
         WHERE t.id = $1",
    )
    .bind(task_id)
    .fetch_optional(db)
    .await?;
    Ok(match row {
        Some((source_type, requested_by, source_url, issue, allow_close_issue))
            if is_automated_source_type(source_type.as_deref()) =>
        {
            Some(IntakeOrigin {
                requested_by,
                source_url,
                issue_number: issue.and_then(|n| n.parse().ok()).filter(|&n| n > 0),
                allow_close_issue,
            })
        }
        _ => None,
    })
}

/// Whether the task came from an intake source or a cron job rather than a person. Nobody is
/// around to click Create PR on these, so their PR is opened automatically.
async fn is_intake_task(db: &PgPool, task_id: &str) -> Result<bool, AppError> {
    Ok(intake_origin(db, task_id).await?.is_some())
}

/// Intake tasks and cron job runs: started by a source or a schedule an admin set up, not
/// by a person.
fn is_automated_source_type(source_type: Option<&str>) -> bool {
    source_type.is_some_and(|t| t.starts_with("intake_") || t == crate::cron::SOURCE_TYPE)
}

/// Whether the task is a cron job's run, which ends after its turn (cron.rs).
async fn is_cron_run(db: &PgPool, task_id: &str) -> Result<bool, AppError> {
    let source_type: Option<String> =
        sqlx::query_scalar("SELECT source_type FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(db)
            .await?;
    Ok(source_type.as_deref() == Some(crate::cron::SOURCE_TYPE))
}

/// Single-quotes `s` for a shell command run in the agent.
pub(crate) fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Appended to Claude's system prompt. The agent has no GitHub credentials, so a repo's own
/// instructions to push or open a PR would only fail.
const AGENT_SYSTEM_PROMPT: &str = "You have no GitHub credentials. When you finish, the \
platform commits what you leave in /home/agent/repo, pushes it to the current branch and \
handles the pull request. Don't push, pull, fetch, create other branches or open pull \
requests, even if the repository's instructions say to. To deliver nothing, leave the files \
unchanged.";

/// Creates the agent's /home/agent/repo with an `origin` that has no credentials, then fills
/// `origin/<b>` for each of `branches` from the host mirror and returns their head commits.
async fn seed_agent_repo(
    ctx: &PipelineCtx<'_>,
    agent_name: &str,
    branches: &[&str],
    tx: &broadcast::Sender<String>,
) -> Result<Vec<String>, AppError> {
    let &PipelineCtx {
        config,
        repo,
        git_id,
        ..
    } = ctx;
    let init_cmd = format!(
        "cd /home/agent && git -c init.defaultBranch=main init -q repo && cd repo && \
         git remote add origin {} && git config user.name {} && git config user.email {}",
        shq(&mirror::public_url(repo)),
        shq(&git_id.name),
        shq(&git_id.email)
    );
    shell::agent_exec(agent_name, &init_cmd, tx.clone()).await?;
    with_app_token(config, repo, Access::READ, |token| async move {
        mirror::sync_to_agent(config, repo, &token, agent_name, branches).await
    })
    .await
}

/// Sync the agent's local repo to match the remote branch after an API push.
async fn sync_agent_to_remote(
    ctx: &PipelineCtx<'_>,
    agent_name: &str,
    branch_name: &str,
) -> Result<(), AppError> {
    let (config, repo) = (ctx.config, ctx.repo);
    with_app_token(config, repo, Access::READ, |token| async move {
        mirror::sync_to_agent(config, repo, &token, agent_name, &[branch_name]).await
    })
    .await?;
    let cmd = format!(
        "cd /home/agent/repo && git reset -q --hard {}",
        shq(&format!("origin/{branch_name}"))
    );
    shell::agent_exec_capture(agent_name, &cmd).await?;
    Ok(())
}

/// Fetch the task branch from GitHub into the agent repo (through the host mirror) and
/// return its head commit, or `None` if it doesn't exist on GitHub yet.
async fn fetch_remote_branch(
    ctx: &PipelineCtx<'_>,
    agent_name: &str,
    branch_name: &str,
) -> Result<Option<String>, AppError> {
    let (config, repo) = (ctx.config, ctx.repo);
    with_app_token(config, repo, Access::READ, |token| async move {
        mirror::sync_branch_if_exists(config, repo, &token, agent_name, branch_name).await
    })
    .await
    .inspect_err(|e| tracing::error!("Could not fetch {branch_name} for {agent_name}: {e}"))
}

/// Rebase the agent's local branch onto `remote_head` unless it already contains it, and
/// return whether a rebase happened. Pushes upload every file that differs from the remote
/// branch, so commits someone else added there (a reviewer's fix, GitHub's "Update branch")
/// would otherwise be silently reverted.
async fn rebase_onto_remote_head(agent_name: &str, remote_head: &str) -> Result<bool, AppError> {
    let ancestry = shell::agent_exec_capture(
        agent_name,
        &format!(
            "cd /home/agent/repo && if git merge-base --is-ancestor {remote_head} HEAD; then echo contained; else echo diverged; fi"
        ),
    )
    .await?;
    if ancestry.trim_end().ends_with("contained") {
        return Ok(false);
    }

    shell::agent_exec_capture(
        agent_name,
        &format!(
            "cd /home/agent/repo && git rebase --autostash {remote_head} || {{ git rebase --abort; exit 1; }}"
        ),
    )
    .await
    .map_err(|e| {
        AppError::Internal(format!(
            "The task branch has commits that conflict with Claude's changes; resolve them on the branch and ask Claude to continue. ({e})"
        ))
    })?;
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    NoChanges,
    Pushed,
}

async fn push_and_preview(
    ctx: &PipelineCtx<'_>,
    agent_name: &str,
    branch_name: &str,
    branch_pushed: &mut bool,
    preview_created: &mut bool,
    tx: &broadcast::Sender<String>,
) -> Result<PushOutcome, AppError> {
    let &PipelineCtx {
        db,
        task_id,
        repo,
        base_branch,
        git_id,
        ..
    } = ctx;

    // Diff against the branch as it is on GitHub right now: someone may have pushed to it,
    // and a stale ref makes createCommitOnBranch fail with STALE_DATA.
    let remote_head = fetch_remote_branch(ctx, agent_name, branch_name).await?;
    if let Some(oid) = &remote_head {
        if rebase_onto_remote_head(agent_name, oid).await? {
            log_and_send(
                db,
                task_id,
                tx,
                "[STEP] Rebased onto new commits on the task branch.",
            );
        }
    }
    let base_ref = if remote_head.is_some() || *branch_pushed {
        format!("origin/{branch_name}")
    } else {
        format!("origin/{base_branch}")
    };

    // Collect file changes via Python script in the agent container
    update_task_status(db, task_id, "pushing", None).await?;
    log_and_send(db, task_id, tx, "[STEP] Collecting file changes...");
    let file_changes = collect_file_changes(agent_name, &base_ref).await?;

    if file_changes.additions.is_empty() && file_changes.deletions.is_empty() {
        log_and_send(db, task_id, tx, "[WARN] No file changes to push.");
        return Ok(PushOutcome::NoChanges);
    }

    // Intake tasks run for a source an admin set up, not a person, so they don't depend on
    // anyone's GitHub access (#181 item 0.6 guards their run_as_user).
    let origin = intake_origin(db, task_id).await?;
    if origin.is_none() {
        require_push_access_retrying(ctx.config, db, &git_id.login, repo).await?;
    }
    let trailers = match &origin {
        None => commit_trailers(Some(git_id), None, task_id),
        Some(o) => {
            let co_author = match &o.requested_by {
                Some(login) => get_git_identity(db, login).await.ok(),
                None => None,
            };
            commit_trailers(co_author.as_ref(), o.source_url.as_deref(), task_id)
        }
    };

    save_system_message(db, task_id, "Deploying changes to preview...").await?;

    log_and_send(
        db,
        task_id,
        tx,
        &format!(
            "[STEP] Pushing {} addition(s) and {} deletion(s) via GitHub API...",
            file_changes.additions.len(),
            file_changes.deletions.len()
        ),
    );

    // On first push: get base SHA and create the branch on GitHub
    let expected_oid = if let Some(oid) = remote_head {
        oid
    } else if !*branch_pushed {
        let base_sha = shell::agent_exec_capture(
            agent_name,
            &format!("cd /home/agent/repo && git rev-parse '{base_ref}'"),
        )
        .await?
        .trim()
        .to_string();

        let sha = &base_sha;
        with_app_token(ctx.config, repo, Access::PUSH, |token| async move {
            create_github_branch(&token, repo, branch_name, sha).await
        })
        .await?;
        log_and_send(
            db,
            task_id,
            tx,
            &format!("[STEP] Created branch {branch_name} on GitHub."),
        );
        base_sha
    } else {
        shell::agent_exec_capture(
            agent_name,
            &format!("cd /home/agent/repo && git rev-parse 'origin/{branch_name}'"),
        )
        .await?
        .trim()
        .to_string()
    };

    // Build commit message from the task prompt, prefixed with the agent that wrote it
    let commit_msg = sqlx::query_as::<_, (String, String)>(
        "SELECT prompt, agent_runtime FROM tasks WHERE id = $1",
    )
    .bind(task_id)
    .fetch_one(db)
    .await
    .map(|(p, runtime)| {
        let label = AgentRuntime::parse(&runtime).map_or("Claude", AgentRuntime::label);
        let truncated: String = p.chars().take(72).collect();
        format!("{label}: {truncated}")
    })
    .unwrap_or_else(|_| format!("Agent: {}", &task_id[..6]));

    // Create verified commit via GitHub GraphQL API
    let (expected, changes, message, trailers) =
        (&expected_oid, &file_changes, &commit_msg, &trailers);
    let oid = with_app_token(ctx.config, repo, Access::PUSH, |token| async move {
        github_create_commit(
            &token,
            repo,
            branch_name,
            expected,
            changes,
            message,
            trailers,
        )
        .await
    })
    .await?;
    log_and_send(
        db,
        task_id,
        tx,
        &format!("[STEP] Created verified commit {oid}"),
    );

    // Sync local repo to match the API-created commit
    sync_agent_to_remote(ctx, agent_name, branch_name).await?;
    *branch_pushed = true;

    update_task_preview(ctx, branch_name, preview_created, tx).await?;
    Ok(PushOutcome::Pushed)
}

/// Create the task's preview on its branch, or update it if it already exists, then take a
/// screenshot in the background.
async fn update_task_preview(
    ctx: &PipelineCtx<'_>,
    branch_name: &str,
    preview_created: &mut bool,
    tx: &broadcast::Sender<String>,
) -> Result<(), AppError> {
    let &PipelineCtx {
        config,
        db,
        task_id,
        short_id,
        repo,
        ..
    } = ctx;
    let preview_slug = format!("t-{short_id}");

    if !*preview_created {
        update_task_status(db, task_id, "creating_preview", None).await?;
        log_and_send(
            db,
            task_id,
            tx,
            &format!("[STEP] Creating preview '{preview_slug}'..."),
        );

        shell::create_preview(config, repo, branch_name, Some(&preview_slug)).await?;

        let preview_url = format!("https://{preview_slug}.{}", config.preview_domain);
        update_task_field(db, task_id, "preview_slug", &preview_slug).await?;
        update_task_field(db, task_id, "preview_url", &preview_url).await?;
        *preview_created = true;
    } else {
        log_and_send(
            db,
            task_id,
            tx,
            &format!("[STEP] Updating preview '{preview_slug}'..."),
        );
        let _ = shell::update_preview(config, &preview_slug).await;
    }

    // Screenshot (fire-and-forget so it doesn't block the follow-up loop)
    let preview_url = format!("https://{preview_slug}.{}", config.preview_domain);
    let config2 = config.clone();
    let db2 = db.clone();
    let task_id2 = task_id.to_string();
    let preview_slug2 = preview_slug.clone();
    let preview_url2 = preview_url.clone();
    let tx2 = tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        take_screenshot(
            &config2,
            &db2,
            &task_id2,
            &preview_slug2,
            &preview_url2,
            &tx2,
        )
        .await;
    });

    Ok(())
}

async fn take_screenshot(
    config: &Config,
    db: &PgPool,
    task_id: &str,
    preview_slug: &str,
    preview_url: &str,
    tx: &broadcast::Sender<String>,
) {
    let screenshots_dir = format!("{}/screenshots", config.static_dir);
    if let Err(e) = std::fs::create_dir_all(&screenshots_dir) {
        let _ = tx.send(format!("[WARN] Could not create screenshots dir: {e}"));
        return;
    }

    let screenshot_path = format!("{screenshots_dir}/{preview_slug}.png");
    let screenshot_url = format!("/screenshots/{preview_slug}.png");

    let _ = tx.send(format!("[STEP] Taking screenshot of {preview_url}..."));

    let output = tokio::process::Command::new(&config.chromium_bin)
        .args([
            "--headless",
            "--disable-gpu",
            "--no-sandbox",
            &format!("--screenshot={screenshot_path}"),
            "--window-size=1280,720",
            preview_url,
        ])
        .output()
        .await;

    match output {
        Ok(o) if o.status.success() => {
            let _ = sqlx::query(
                "UPDATE tasks SET screenshot_url = $1, updated_at = NOW() WHERE id = $2",
            )
            .bind(&screenshot_url)
            .bind(task_id)
            .execute(db)
            .await;
            let _ = tx.send(format!("[STEP] Screenshot saved: {screenshot_url}"));
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            let _ = tx.send(format!("[WARN] Screenshot failed: {stderr}"));
        }
        Err(e) => {
            let _ = tx.send(format!("[WARN] Could not run chromium: {e}"));
        }
    }
}

// ── Repos ──

pub async fn list_repos(
    _user: AuthUser,
    State(state): State<crate::AppState>,
) -> Result<Json<Vec<String>>, AppError> {
    let rows = sqlx::query_scalar::<_, String>("SELECT DISTINCT repo FROM tasks ORDER BY repo")
        .fetch_all(&state.db)
        .await?;

    Ok(Json(rows))
}

// ── Branches ──

pub async fn list_branches(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path((owner, repo)): Path<(String, String)>,
) -> Result<Json<Vec<String>>, AppError> {
    let full_repo = format!("{owner}/{repo}");
    check_repo_permission(
        &state.db,
        &user.0.sub,
        &full_repo,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    let user_token = auth::github_token_for(&state, &user.0.sub).await?;

    let client = reqwest::Client::new();
    let mut branches = Vec::new();
    let mut page = 1u32;

    loop {
        let resp = client
            .get(format!(
                "https://api.github.com/repos/{owner}/{repo}/branches?per_page=100&page={page}"
            ))
            .header("Authorization", format!("token {user_token}"))
            .header("User-Agent", "tekton-dashboard")
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("GitHub API request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "GitHub API returned {status}: {text}"
            )));
        }

        let items: Vec<serde_json::Value> = resp
            .json()
            .await
            .map_err(|e| AppError::Internal(format!("Failed to parse branches response: {e}")))?;

        if items.is_empty() {
            break;
        }

        for item in &items {
            if let Some(name) = item["name"].as_str() {
                branches.push(name.to_string());
            }
        }

        if items.len() < 100 {
            break;
        }
        page += 1;
    }

    Ok(Json(branches))
}

// ── Messages ──

pub async fn list_messages(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
    Query(params): Query<ListMessagesQuery>,
) -> Result<Json<Vec<TaskMessage>>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;

    let messages = if let Some(before_id) = params.before_id {
        let limit = params.limit.unwrap_or(100);
        sqlx::query_as::<_, TaskMessage>(
            "SELECT id, task_id, sender, content, \
             TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, image_url \
             FROM task_messages WHERE task_id = $1 AND id < $2 \
             ORDER BY created_at ASC LIMIT $3",
        )
        .bind(&id)
        .bind(before_id)
        .bind(limit)
        .fetch_all(&state.db)
        .await?
    } else if let Some(limit) = params.limit {
        sqlx::query_as::<_, TaskMessage>(
            "SELECT id, task_id, sender, content, \
             TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, image_url \
             FROM task_messages WHERE task_id = $1 \
             ORDER BY created_at ASC LIMIT $2",
        )
        .bind(&id)
        .bind(limit)
        .fetch_all(&state.db)
        .await?
    } else {
        sqlx::query_as::<_, TaskMessage>(
            "SELECT id, task_id, sender, content, \
             TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, image_url \
             FROM task_messages WHERE task_id = $1 \
             ORDER BY created_at ASC",
        )
        .bind(&id)
        .fetch_all(&state.db)
        .await?
    };

    Ok(Json(messages))
}

pub async fn send_message(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> Result<Json<TaskMessage>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;

    // Verify task exists
    let task_exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks WHERE id = $1")
        .bind(&id)
        .fetch_one(&state.db)
        .await?;
    if task_exists == 0 {
        return Err(AppError::NotFound("Task not found".into()));
    }

    let has_images = req.image_urls.as_ref().is_some_and(|v| !v.is_empty());
    if req.content.trim().is_empty() && !has_images {
        return Err(AppError::BadRequest(
            "Message content cannot be empty".into(),
        ));
    }

    // The App pushes whatever a follow-up makes Claude write, so the sender needs push access
    // of their own, whoever started the task. Marking it done pushes nothing.
    let task_repo = sqlx::query_scalar::<_, String>("SELECT repo FROM tasks WHERE id = $1")
        .bind(&id)
        .fetch_one(&state.db)
        .await?;
    if req.content.trim() != "__done__" {
        require_push_access(&state.config, &state.db, &user.0.sub, &task_repo).await?;
    }

    let image_url_json = req
        .image_urls
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| serde_json::to_string(v).unwrap());

    let sender = &user.0.sub;

    sqlx::query(
        "INSERT INTO task_messages (task_id, sender, content, image_url) VALUES ($1, $2, $3, $4)",
    )
    .bind(&id)
    .bind(sender)
    .bind(&req.content)
    .bind(&image_url_json)
    .execute(&state.db)
    .await?;

    let message = sqlx::query_as::<_, TaskMessage>(
        "SELECT id, task_id, sender, content, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, image_url \
         FROM task_messages WHERE task_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await?;

    // Audit: task.message_sent
    crate::audit::log_event(
        &state.db,
        "task.message_sent",
        &user.0.sub,
        Some(&id),
        serde_json::json!({ "message_id": message.id }),
        None,
    )
    .await;

    Ok(Json(message))
}

// ── Actions endpoint ──

pub async fn list_actions(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TaskAction>>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    let actions = sqlx::query_as::<_, TaskAction>(
        "SELECT id, task_id, action_type, tool_name, tool_input, summary, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at \
         FROM task_actions WHERE task_id = $1 ORDER BY id ASC",
    )
    .bind(&id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(actions))
}

// ── Helpers ──

/// Write a .env.sh script with exported secrets into the agent container.
async fn write_secrets_env_file(
    agent_name: &str,
    repo_secrets: &[(String, String)],
    tx: broadcast::Sender<String>,
) -> Result<(), AppError> {
    let env_lines: Vec<String> = repo_secrets
        .iter()
        .map(|(name, value)| format!("export {}='{}'", name, value.replace('\'', "'\\''")))
        .collect();
    let env_script = env_lines.join("\n");
    let escaped_script = env_script.replace('\'', "'\\''");
    shell::agent_exec(
        agent_name,
        &format!("printf '%s\\n' '{escaped_script}' > /home/agent/.env.sh"),
        tx,
    )
    .await
}

/// Replace any occurrence of secret values in a log message with [REDACTED].
#[allow(dead_code)]
pub fn scrub_secrets(msg: &str, repo_secrets: &[(String, String)]) -> String {
    let mut result = msg.to_string();
    for (_, value) in repo_secrets {
        if !value.is_empty() {
            result = result.replace(value.as_str(), "[REDACTED]");
        }
    }
    result
}

pub(crate) fn log_and_send(db: &PgPool, task_id: &str, tx: &broadcast::Sender<String>, msg: &str) {
    let _ = tx.send(msg.to_string());
    // Fire-and-forget DB persist
    let db = db.clone();
    let task_id = task_id.to_string();
    let msg = msg.to_string();
    tokio::spawn(async move {
        let _ = sqlx::query("INSERT INTO task_logs (task_id, line) VALUES ($1, $2)")
            .bind(&task_id)
            .bind(&msg)
            .execute(&db)
            .await;
    });
}

async fn update_task_status(
    db: &PgPool,
    task_id: &str,
    status: &str,
    error: Option<&str>,
) -> Result<(), AppError> {
    // Get the current status and created_by for the state transition record / audit
    let prev: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT status, created_by FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_optional(db)
            .await?;
    let (current_status, created_by) = match prev {
        Some((s, c)) => (Some(s), c),
        None => (None, None),
    };

    sqlx::query(
        "UPDATE tasks SET status = $1, error_message = $2, updated_at = NOW() WHERE id = $3",
    )
    .bind(status)
    .bind(error)
    .bind(task_id)
    .execute(db)
    .await?;

    // Record state transition
    record_state_transition(db, task_id, current_status.as_deref(), status).await;

    // Audit: task.completed / task.failed
    if status == "completed" || status == "failed" {
        let actor = created_by.as_deref().unwrap_or("system");
        let event_type = if status == "completed" {
            "task.completed"
        } else {
            "task.failed"
        };
        let mut detail = serde_json::json!({ "status": status });
        if let Some(err) = error {
            detail["error"] = serde_json::Value::String(err.to_string());
        }
        crate::audit::log_event(db, event_type, actor, Some(task_id), detail, None).await;
    }

    Ok(())
}

async fn update_task_field(
    db: &PgPool,
    task_id: &str,
    field: &str,
    value: &str,
) -> Result<(), AppError> {
    // Safe because field is always a hardcoded string from our code
    let query = format!("UPDATE tasks SET {field} = $1, updated_at = NOW() WHERE id = $2");
    sqlx::query(&query)
        .bind(value)
        .bind(task_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn reopen_task(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<Task>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("Task not found".into()))?;

    if task.status != "completed" && task.status != "failed" {
        return Err(AppError::BadRequest(format!(
            "Can only reopen completed or failed tasks, current status: {}",
            task.status
        )));
    }

    // A cron job's runs never overlap (cron.rs). The database refuses it anyway; this says why.
    let other_run: Option<String> = sqlx::query_scalar(
        "SELECT o.id FROM tasks t JOIN tasks o ON o.cron_job_id = t.cron_job_id AND o.id <> t.id \
         WHERE t.id = $1 AND o.status NOT IN ('completed', 'failed') LIMIT 1",
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?;
    if let Some(other) = other_run {
        return Err(AppError::BadRequest(format!(
            "Another run of this task's cron job is still going (task {other}). Reopen this \
             one when it finishes."
        )));
    }

    // A cron job's run may be working on this task's PR. Checked again when taking hold of it.
    if let Some(number) = task.pr_number {
        shared_prs::require_free(&state.db, &id, &task.repo, number).await?;
    }

    let branch_name = task
        .branch_name
        .as_deref()
        .ok_or_else(|| AppError::BadRequest("Task has no branch — cannot reopen".into()))?;

    let short_id = &id[..6];

    require_push_access(&state.config, &state.db, &user.0.sub, &task.repo).await?;
    require_app_access(&state.config, &task.repo).await?;
    // Get the reopening user's git identity
    let git_id = get_git_identity(&state.db, &user.0.sub).await?;

    // Reset status and error, and keep cron runs off the task's PR
    shared_prs::reopen(&state.db, &id, &task.repo, task.pr_number).await?;
    record_state_transition(&state.db, &id, Some(&task.status), "creating_agent").await;

    // Audit: task.reopened
    crate::audit::log_event(
        &state.db,
        "task.reopened",
        &user.0.sub,
        Some(&id),
        serde_json::json!({ "previous_status": &task.status }),
        None,
    )
    .await;

    // Create broadcast channel
    let (tx, _) = broadcast::channel(1024);
    state.task_channels.insert(id.clone(), tx.clone());

    // Spawn background pipeline
    let config = state.config.clone();
    let db = state.db.clone();
    let task_id = id.clone();
    let short = short_id.to_string();
    let repo = task.repo.clone();
    let branch = branch_name.to_string();
    let base = task.base_branch.clone();
    let has_preview = task.preview_url.is_some();
    let channels = state.task_channels.clone();
    let created_by = user.0.sub.clone();

    tokio::spawn(async move {
        let ctx = PipelineCtx {
            config: &config,
            db: &db,
            task_id: &task_id,
            short_id: &short,
            repo: &repo,
            base_branch: &base,
            git_id: &git_id,
        };
        let result = run_reopen_pipeline(&ctx, &branch, has_preview, &created_by, tx.clone()).await;

        if let Err(e) = &result {
            let _ = update_task_status(&db, &task_id, "failed", Some(&e.to_string())).await;
            let _ = tx.send(format!("[ERROR] Reopen failed: {e}"));
            if let Ok(Some(name)) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT agent_name FROM tasks WHERE id = $1",
            )
            .bind(&task_id)
            .fetch_one(&db)
            .await
            {
                let _ = shell::destroy_agent(&config, &name).await;
            }
        }

        let channels2 = channels;
        let tid = task_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            channels2.remove(&tid);
        });
    });

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(task))
}

pub async fn get_task_diff(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1",
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await?;

    let Some(branch_name) = task.branch_name.as_deref().filter(|b| !b.is_empty()) else {
        return Ok(Json(serde_json::json!({ "diff": "" })));
    };

    let user_token = auth::github_token_for(&state, &user.0.sub).await?;
    let client = reqwest::Client::new();
    let diff = match client
        .get(format!(
            "https://api.github.com/repos/{}/compare/{}...{}",
            task.repo, task.base_branch, branch_name
        ))
        .header("Authorization", format!("token {user_token}"))
        .header("User-Agent", "tekton-dashboard")
        .header("Accept", "application/vnd.github.v3.diff")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp.text().await.unwrap_or_default(),
        _ => String::new(),
    };

    Ok(Json(serde_json::json!({ "diff": diff })))
}

pub async fn update_task_name(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateTaskNameRequest>,
) -> Result<Json<Task>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    let _ = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("Task not found".into()))?;

    sqlx::query("UPDATE tasks SET name = $1, updated_at = NOW() WHERE id = $2")
        .bind(&req.name)
        .bind(&id)
        .execute(&state.db)
        .await?;

    // Audit: task.renamed
    crate::audit::log_event(
        &state.db,
        "task.renamed",
        &user.0.sub,
        Some(&id),
        serde_json::json!({ "new_name": &req.name }),
        None,
    )
    .await;

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(task))
}

async fn run_reopen_pipeline(
    ctx: &PipelineCtx<'_>,
    branch_name: &str,
    had_preview: bool,
    created_by: &str,
    tx: broadcast::Sender<String>,
) -> Result<(), AppError> {
    let &PipelineCtx {
        config,
        db,
        task_id,
        short_id,
        repo,
        base_branch,
        ..
    } = ctx;
    // Check if the previous agent container is still alive (e.g. server crashed mid-run).
    // Look up the last-known agent_name from the DB.
    let prev_agent =
        sqlx::query_scalar::<_, Option<String>>("SELECT agent_name FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(db)
            .await
            .ok()
            .flatten();

    let container_exists = prev_agent
        .as_deref()
        .map(|n| shell::agent_ip_public(n).is_ok())
        .unwrap_or(false);

    let agent_name = if container_exists {
        let name = prev_agent.unwrap();
        log_and_send(
            db,
            task_id,
            &tx,
            &format!("[STEP] Reusing existing agent container '{name}'..."),
        );
        update_task_field(db, task_id, "agent_name", &name).await?;
        name
    } else {
        // Step 1: Create agent container
        let name = format!("task-{short_id}");
        log_and_send(
            db,
            task_id,
            &tx,
            &format!("[STEP] Creating agent container '{name}' (reopen)..."),
        );
        let create_start = std::time::Instant::now();
        shell::create_agent(config, &name).await?;
        let create_ms = create_start.elapsed().as_millis();
        log_and_send(
            db,
            task_id,
            &tx,
            &format!("[STEP] Agent '{name}' created in {create_ms}ms"),
        );
        update_task_field(db, task_id, "agent_name", &name).await?;

        // Step 2: Clone repo and checkout existing branch
        update_task_status(db, task_id, "cloning", None).await?;
        log_and_send(
            db,
            task_id,
            &tx,
            &format!("[STEP] Cloning {repo} and checking out existing branch {branch_name}..."),
        );

        seed_agent_repo(ctx, &name, &[branch_name], &tx).await?;
        // The base branch is only context for Claude (e.g. `git diff origin/main`).
        let agent = &name;
        let synced = with_app_token(config, repo, Access::READ, |token| async move {
            mirror::sync_to_agent(config, repo, &token, agent, &[base_branch]).await
        })
        .await;
        if let Err(e) = synced {
            tracing::warn!("Could not fetch base branch {base_branch} for {name}: {e}");
        }
        let checkout_cmd = format!(
            "cd /home/agent/repo && git checkout -q -b {} {}",
            shq(branch_name),
            shq(&format!("origin/{branch_name}"))
        );
        shell::agent_exec(&name, &checkout_cmd, tx.clone()).await?;

        // Step 2b: Load and inject secrets
        let repo_secrets =
            secrets::load_secrets_for_repo(db, &config.secrets_encryption_key, repo).await?;
        if !repo_secrets.is_empty() {
            log_and_send(
                db,
                task_id,
                &tx,
                &format!("[STEP] Injecting {} secret(s)...", repo_secrets.len()),
            );
            write_secrets_env_file(&name, &repo_secrets, tx.clone()).await?;
        }
        name
    };

    // Load effective policy for enforcement during follow-ups
    let policy = policies::load_effective_policy(db, repo).await?;

    // Apply network egress restrictions (if any)
    if let Some(ref pol) = policy {
        if let Some(ref egress) = pol.network_egress {
            log_and_send(
                db,
                task_id,
                &tx,
                "[POLICY] Applying network egress restrictions...",
            );
            if let Err(e) = shell::apply_egress_rules(&agent_name, egress).await {
                log_and_send(
                    db,
                    task_id,
                    &tx,
                    &format!("[WARN] Failed to apply egress rules: {e}"),
                );
            }
        }
    }

    // Step 3: Go straight into follow-up loop
    // branch_pushed starts as true since the branch already exists on GitHub
    let mut branch_pushed = true;
    let mut preview_created = had_preview;
    follow_up_loop(
        ctx,
        &agent_name,
        branch_name,
        &mut branch_pushed,
        &mut preview_created,
        created_by,
        &tx,
        0,
    )
    .await?;

    // Step 4: Destroy agent container
    log_and_send(db, task_id, &tx, "[STEP] Destroying agent container...");
    let _ = shell::destroy_agent(config, &agent_name).await;

    update_task_status(db, task_id, "completed", None).await?;
    log_and_send(db, task_id, &tx, "[DONE] Task completed.");

    Ok(())
}

/// Reconnect to an existing live container and re-enter the follow-up loop.
///
/// Used during dashboard restart recovery for tasks that already have a container
/// with the repo checked out. Does NOT create containers or invoke Claude — zero
/// AI tokens are consumed until the user sends a follow-up message.
async fn recover_to_followup(
    ctx: &PipelineCtx<'_>,
    branch_name: &str,
    had_preview: bool,
    created_by: &str,
    tx: broadcast::Sender<String>,
) -> Result<(), AppError> {
    let &PipelineCtx {
        config,
        db,
        task_id,
        short_id: _,
        repo,
        base_branch: _,
        git_id: _,
    } = ctx;

    // Look up agent_name from DB
    let agent_name =
        sqlx::query_scalar::<_, Option<String>>("SELECT agent_name FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(db)
            .await?
            .ok_or_else(|| AppError::Internal("No agent_name for recovered task".into()))?;

    // Check container liveness
    if shell::agent_ip_public(&agent_name).is_err() {
        return Err(AppError::Internal(format!(
            "Agent container '{agent_name}' is no longer reachable"
        )));
    }

    log_and_send(
        db,
        task_id,
        &tx,
        &format!("[STEP] Reconnected to existing agent container '{agent_name}'"),
    );

    // Containers from before host-side mirroring have a token in their remote URL; drop it.
    // The backend fetches through the host mirror, so the agent needs no credentials.
    let remote_cmd = format!(
        "cd /home/agent/repo && git remote set-url origin {}",
        shq(&mirror::public_url(repo))
    );
    if let Err(e) = shell::agent_exec_capture(&agent_name, &remote_cmd).await {
        tracing::warn!("Failed to reset git remote URL: {e}");
    }

    // Load effective policy for enforcement during follow-ups
    let policy = policies::load_effective_policy(db, repo).await?;

    // Apply network egress restrictions (if any)
    if let Some(ref pol) = policy {
        if let Some(ref egress) = pol.network_egress {
            log_and_send(
                db,
                task_id,
                &tx,
                "[POLICY] Applying network egress restrictions...",
            );
            if let Err(e) = shell::apply_egress_rules(&agent_name, egress).await {
                log_and_send(
                    db,
                    task_id,
                    &tx,
                    &format!("[WARN] Failed to apply egress rules: {e}"),
                );
            }
        }
    }

    // Skip all messages that existed before recovery so we don't replay them
    let max_msg_id: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM task_messages WHERE task_id = $1")
            .bind(task_id)
            .fetch_one(db)
            .await?;

    // Enter follow-up loop — branch already pushed, preview may already exist
    let mut branch_pushed = true;
    let mut preview_created = had_preview;
    follow_up_loop(
        ctx,
        &agent_name,
        branch_name,
        &mut branch_pushed,
        &mut preview_created,
        created_by,
        &tx,
        max_msg_id,
    )
    .await?;

    // Destroy agent container after follow-up loop completes
    log_and_send(db, task_id, &tx, "[STEP] Destroying agent container...");
    let _ = shell::destroy_agent(config, &agent_name).await;

    update_task_status(db, task_id, "completed", None).await?;
    log_and_send(db, task_id, &tx, "[DONE] Task completed.");

    Ok(())
}

pub async fn recover_interrupted_tasks(
    config: Arc<Config>,
    db: PgPool,
    task_channels: TaskChannels,
) {
    let tasks = match sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE status NOT IN ('completed', 'failed')",
    )
    .fetch_all(&db)
    .await
    {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("Failed to query interrupted tasks: {e}");
            return;
        }
    };

    if tasks.is_empty() {
        return;
    }
    tracing::info!("Recovering {} interrupted task(s)...", tasks.len());

    for task in tasks {
        match task.status.as_str() {
            "awaiting_followup" => {
                let Some(branch_name) = task.branch_name.clone() else {
                    let _ = update_task_status(
                        &db,
                        &task.id,
                        "failed",
                        Some("Interrupted by dashboard restart: missing branch name"),
                    )
                    .await;
                    continue;
                };
                let Some(ref created_by) = task.created_by else {
                    let _ = update_task_status(
                        &db,
                        &task.id,
                        "failed",
                        Some("Interrupted by dashboard restart: missing created_by"),
                    )
                    .await;
                    continue;
                };
                let git_id = match get_git_identity(&db, created_by).await {
                    Ok(g) => g,
                    Err(e) => {
                        let _ = update_task_status(
                            &db,
                            &task.id,
                            "failed",
                            Some(&format!("Interrupted by dashboard restart: {e}")),
                        )
                        .await;
                        continue;
                    }
                };
                let short_id = task.id[..6].to_string();
                let had_preview = task.preview_url.is_some();
                let (tx, _) = broadcast::channel(1024);
                task_channels.insert(task.id.clone(), tx.clone());

                let (cfg, db2, channels) = (config.clone(), db.clone(), task_channels.clone());
                let (task_id, repo, base, created_by) = (
                    task.id.clone(),
                    task.repo.clone(),
                    task.base_branch.clone(),
                    created_by.clone(),
                );
                tokio::spawn(async move {
                    tracing::info!("Recovering awaiting_followup task {task_id}");
                    let ctx = PipelineCtx {
                        config: &cfg,
                        db: &db2,
                        task_id: &task_id,
                        short_id: &short_id,
                        repo: &repo,
                        base_branch: &base,
                        git_id: &git_id,
                    };
                    let result = recover_to_followup(
                        &ctx,
                        &branch_name,
                        had_preview,
                        &created_by,
                        tx.clone(),
                    )
                    .await;
                    if let Err(e) = result {
                        let _ = update_task_status(
                            &db2,
                            &task_id,
                            "failed",
                            Some(&format!("Recovery failed: {e}")),
                        )
                        .await;
                        let _ = tx.send(format!("[ERROR] Recovery failed: {e}"));
                    }
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        channels.remove(&task_id);
                    });
                });
            }
            // Nobody is waiting on a cron run to send a follow-up, and while it sat in
            // awaiting_followup its job would skip every tick: it fails, and a person can
            // Reopen it.
            "running_claude" if task.source_type.as_deref() == Some(crate::cron::SOURCE_TYPE) => {
                tracing::info!(
                    "Cron run {} was interrupted mid-turn, marking failed",
                    task.id
                );
                let _ = update_task_status(
                    &db,
                    &task.id,
                    "failed",
                    Some("Interrupted by dashboard restart. Use Reopen to continue."),
                )
                .await;
                if let Some(ref name) = task.agent_name {
                    let _ = shell::destroy_agent(&config, name).await;
                }
            }
            "running_claude" => {
                let Some(branch_name) = task.branch_name.clone() else {
                    let _ = update_task_status(
                        &db,
                        &task.id,
                        "failed",
                        Some("Interrupted by dashboard restart: missing branch name"),
                    )
                    .await;
                    continue;
                };
                let Some(ref created_by) = task.created_by else {
                    let _ = update_task_status(
                        &db,
                        &task.id,
                        "failed",
                        Some("Interrupted by dashboard restart: missing created_by"),
                    )
                    .await;
                    continue;
                };
                let git_id = match get_git_identity(&db, created_by).await {
                    Ok(g) => g,
                    Err(e) => {
                        let _ = update_task_status(
                            &db,
                            &task.id,
                            "failed",
                            Some(&format!("Interrupted by dashboard restart: {e}")),
                        )
                        .await;
                        continue;
                    }
                };

                // Insert system message explaining the interruption
                let _ = save_system_message(
                    &db,
                    &task.id,
                    "Dashboard restarted while Claude was working. Send a follow-up message to continue the conversation.",
                ).await;

                // Transition to awaiting_followup so the user can resume
                let _ = update_task_status(&db, &task.id, "awaiting_followup", None).await;

                let short_id = task.id[..6].to_string();
                let had_preview = task.preview_url.is_some();
                let (tx, _) = broadcast::channel(1024);
                task_channels.insert(task.id.clone(), tx.clone());

                let (cfg, db2, channels) = (config.clone(), db.clone(), task_channels.clone());
                let (task_id, repo, base, created_by) = (
                    task.id.clone(),
                    task.repo.clone(),
                    task.base_branch.clone(),
                    created_by.clone(),
                );
                tokio::spawn(async move {
                    tracing::info!(
                        "Recovering running_claude task {task_id} (→ awaiting_followup)"
                    );
                    let ctx = PipelineCtx {
                        config: &cfg,
                        db: &db2,
                        task_id: &task_id,
                        short_id: &short_id,
                        repo: &repo,
                        base_branch: &base,
                        git_id: &git_id,
                    };
                    let result = recover_to_followup(
                        &ctx,
                        &branch_name,
                        had_preview,
                        &created_by,
                        tx.clone(),
                    )
                    .await;
                    if let Err(e) = result {
                        let _ = update_task_status(
                            &db2,
                            &task_id,
                            "failed",
                            Some(&format!("Recovery failed: {e}")),
                        )
                        .await;
                        let _ = tx.send(format!("[ERROR] Recovery failed: {e}"));
                    }
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        channels.remove(&task_id);
                    });
                });
            }
            "pending" => {
                tracing::info!("Task {} was pending at restart, marking failed", task.id);
                let _ = update_task_status(
                    &db,
                    &task.id,
                    "failed",
                    Some("Interrupted by dashboard restart. Please create a new task."),
                )
                .await;
            }
            "creating_agent" | "cloning" | "pushing" | "creating_preview" => {
                tracing::info!(
                    "Task {} was interrupted during '{}', marking failed",
                    task.id,
                    task.status
                );
                let _ = update_task_status(
                    &db,
                    &task.id,
                    "failed",
                    Some(&format!(
                        "Interrupted by dashboard restart during {}. Use Reopen to continue.",
                        task.status
                    )),
                )
                .await;
            }
            other => {
                tracing::info!(
                    "Task {} was interrupted in state '{other}', marking failed",
                    task.id
                );
                let _ = update_task_status(
                    &db,
                    &task.id,
                    "failed",
                    Some("Interrupted by dashboard restart. Use Reopen to continue."),
                )
                .await;
            }
        }
    }
}

// ── PR Creation ──

/// Generate a rich PR description using Claude, based on conversation history and diff.
async fn generate_pr_body(
    db: &PgPool,
    encryption_key: &str,
    github_token: &str,
    task: &Task,
    created_by: &str,
) -> Result<String, AppError> {
    // 1. Fetch conversation messages
    let messages = sqlx::query_as::<_, TaskMessage>(
        "SELECT id, task_id, sender, content, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, image_url \
         FROM task_messages WHERE task_id = $1 ORDER BY id",
    )
    .bind(&task.id)
    .fetch_all(db)
    .await
    .unwrap_or_default();

    let conversation = messages
        .iter()
        .filter(|m| m.sender == "claude" || m.sender == "user")
        .map(|m| format!("[{}]: {}", m.sender, m.content))
        .collect::<Vec<_>>()
        .join("\n\n");

    // 2. Fetch diff from GitHub API (file list + stats)
    let branch_name = task.branch_name.as_deref().unwrap_or("");
    let client = reqwest::Client::new();
    let diff_summary = match client
        .get(format!(
            "https://api.github.com/repos/{}/compare/{}...{}",
            task.repo, task.base_branch, branch_name
        ))
        .header("Authorization", format!("token {github_token}"))
        .header("User-Agent", "tekton-dashboard")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let data: serde_json::Value = resp.json().await.unwrap_or_default();
            let files = data["files"].as_array();
            match files {
                Some(files) => files
                    .iter()
                    .map(|f| {
                        let name = f["filename"].as_str().unwrap_or("?");
                        let adds = f["additions"].as_i64().unwrap_or(0);
                        let dels = f["deletions"].as_i64().unwrap_or(0);
                        let status = f["status"].as_str().unwrap_or("modified");
                        format!("- `{name}` ({status}, +{adds} -{dels})")
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                None => String::from("(no file changes found)"),
            }
        }
        _ => String::from("(could not fetch diff)"),
    };

    // 3. Build prompt for Claude
    let context = format!(
        "You are writing a GitHub Pull Request description. Write a clear, well-structured PR description in markdown.\n\n\
         Include these sections:\n\
         - **Summary**: A concise description of what this PR does (2-4 bullet points)\n\
         - **Changes**: Brief description of the key changes made\n\
         - **Test plan**: How to verify the changes work\n\n\
         Do NOT include a title line — just the body content.\n\n\
         Here is the context:\n\n\
         **Task prompt**: {}\n\n\
         **Conversation between user and Claude**:\n{}\n\n\
         **Files changed**:\n{}\n",
        task.prompt,
        if conversation.is_empty() { "(no conversation)" } else { &conversation },
        diff_summary
    );

    // 4. Call Claude to generate the description
    let (_, cfg) = task_agent(db, encryption_key, &task.id, created_by).await?;
    if cfg.provider == settings::OPENAI_COMPATIBLE {
        return runtime::complete_once(&cfg, &context).await;
    }

    let mut env_args = claude_auth_vars(&cfg);
    env_args.push("HOME=/tmp".to_string());

    let mut cmd_args = vec!["-u".to_string(), "nobody".to_string(), "env".to_string()];
    cmd_args.extend(env_args);
    let mut claude_args = vec![
        "claude".to_string(),
        "--dangerously-skip-permissions".to_string(),
    ];
    claude_args.extend(["-p".to_string(), context.clone()]);
    cmd_args.extend(claude_args);

    let output = tokio::process::Command::new("sudo")
        .args(&cmd_args)
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to run claude for PR body: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal(format!(
            "Claude PR body generation failed (exit {}): {stderr}",
            output.status
        )));
    }

    let body = String::from_utf8_lossy(&output.stdout).trim().to_string();

    Ok(body)
}

pub async fn create_pr(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<Task>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;

    let task = fetch_task(&state.db, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("Task not found".into()))?;

    if task.pr_url.is_some() {
        return Err(AppError::BadRequest(
            "PR already exists for this task".into(),
        ));
    }

    // The person who clicks Create PR opens it with their own token, so GitHub won't let
    // them approve it themselves.
    let token = auth::github_token_for(&state, &user.0.sub).await?;
    open_pr_for_task(
        &state.db,
        &state.config,
        &token,
        &task,
        &user.0.sub,
        None,
        false,
    )
    .await?;

    let updated_task = fetch_task(&state.db, &id)
        .await?
        .ok_or_else(|| AppError::NotFound("Task not found".into()))?;

    Ok(Json(updated_task))
}

async fn fetch_task(db: &PgPool, id: &str) -> Result<Option<Task>, AppError> {
    Ok(sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

#[derive(Debug, PartialEq)]
enum PrCreateRejection {
    AlreadyExists,
    NoCommits,
    Other,
}

fn classify_pr_create_error(status: u16, body: &str) -> PrCreateRejection {
    if status != 422 {
        return PrCreateRejection::Other;
    }
    if body.contains("A pull request already exists") {
        PrCreateRejection::AlreadyExists
    } else if body.contains("No commits between") {
        PrCreateRejection::NoCommits
    } else {
        PrCreateRejection::Other
    }
}

/// Find the open PR whose head is `branch_name` in `repo`.
async fn find_open_pr_for_branch(
    token: &str,
    repo: &str,
    branch_name: &str,
) -> Result<Option<serde_json::Value>, AppError> {
    let owner = repo.split('/').next().unwrap_or(repo);
    let resp = reqwest::Client::new()
        .get(format!("https://api.github.com/repos/{repo}/pulls"))
        .query(&[
            ("head", format!("{owner}:{branch_name}")),
            ("state", "open".to_string()),
        ])
        .header("Authorization", format!("token {token}"))
        .header("User-Agent", "tekton-dashboard")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("GitHub API request failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Internal(format!(
            "GitHub API returned {status}: {text}"
        )));
    }
    let prs: Vec<serde_json::Value> = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to parse PR list: {e}")))?;
    Ok(prs.into_iter().next())
}

/// Open a PR for the task's branch with `token` (the clicking user's, or the App's for
/// intake tasks) and record it on the task, audited as `acting_user`. If GitHub reports that
/// the branch already has a PR (e.g. the agent opened one), that PR is recorded. With
/// `report`, the agent's report (#208) sets the PR's title and body. With `by_app`, the App
/// opened it, so Tekton remembers the text it wrote and may update it later.
async fn open_pr_for_task(
    db: &PgPool,
    config: &Config,
    token: &str,
    task: &Task,
    acting_user: &str,
    report: Option<&AgentReport>,
    by_app: bool,
) -> Result<(String, i32), AppError> {
    let branch_name = task
        .branch_name
        .as_deref()
        .ok_or_else(|| AppError::BadRequest("Task has no branch".into()))?;

    // The App's PRs come from issue text nobody vetted, so the fallback is cleaned like a
    // report is. A person's Create PR keeps its references.
    let repo_secrets = if by_app {
        repo_secret_values(db, config, &task.repo).await?
    } else {
        Vec::new()
    };
    let secrets: Vec<&str> = repo_secrets.iter().map(String::as_str).collect();
    let clean = |text: String| {
        if by_app {
            agent_report::clean_untrusted(&text, &secrets)
        } else {
            text
        }
    };
    let title = match report {
        Some(r) => r.title.clone(),
        None => clean(default_pr_title(task)),
    };
    let body = match report.filter(|r| !r.body.is_empty()) {
        Some(r) => r.body.clone(),
        // No report: gather context and ask Claude to write the description
        None => clean(
            generate_pr_body(db, &config.secrets_encryption_key, token, task, acting_user)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("Failed to generate PR body via Claude: {e}, using fallback");
                    format!("## Task\n\n{}", task.prompt)
                }),
        ),
    };
    let body = finish_pr_body(db, config, task, body).await?;

    // Create PR via GitHub API
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("https://api.github.com/repos/{}/pulls", task.repo))
        .header("Authorization", format!("token {token}"))
        .header("User-Agent", "tekton-dashboard")
        .header("Accept", "application/vnd.github+json")
        .json(&serde_json::json!({
            "title": title,
            "body": body,
            "head": branch_name,
            "base": task.base_branch,
        }))
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("GitHub API request failed: {e}")))?;

    let (pr_data, existing): (serde_json::Value, bool) = if resp.status().is_success() {
        let data = resp
            .json()
            .await
            .map_err(|e| AppError::Internal(format!("Failed to parse PR response: {e}")))?;
        (data, false)
    } else {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        match classify_pr_create_error(status.as_u16(), &text) {
            PrCreateRejection::AlreadyExists => {
                let pr = find_open_pr_for_branch(token, &task.repo, branch_name)
                    .await?
                    .ok_or_else(|| {
                        AppError::Internal(format!("GitHub API returned {status}: {text}"))
                    })?;
                (pr, true)
            }
            PrCreateRejection::NoCommits => {
                return Err(AppError::BadRequest("Branch has no changes yet".into()));
            }
            PrCreateRejection::Other => {
                return Err(AppError::Internal(format!(
                    "GitHub API returned {status}: {text}"
                )));
            }
        }
    };

    let pr_url = pr_data["html_url"].as_str().unwrap_or("").to_string();
    let pr_number = pr_data["number"].as_i64().unwrap_or(0) as i32;

    // Only the first writer records the PR (the Create PR button can race the auto-PR).
    let updated = sqlx::query(
        "UPDATE tasks SET pr_url = $1, pr_number = $2, pr_tekton_hash = $4, updated_at = NOW() \
         WHERE id = $3 AND pr_url IS NULL",
    )
    .bind(&pr_url)
    .bind(pr_number)
    .bind(&task.id)
    .bind((by_app && !existing).then(|| pr_text_hash(&title, &body)))
    .execute(db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::BadRequest(
            "PR already exists for this task".into(),
        ));
    }

    // Audit: task.pr_created
    crate::audit::log_event(
        db,
        "task.pr_created",
        acting_user,
        Some(&task.id),
        serde_json::json!({ "pr_url": &pr_url, "pr_number": pr_number, "existing": existing }),
        None,
    )
    .await;

    Ok((pr_url, pr_number))
}

/// The PR title when there is no report: the task's name, or the start of its prompt.
fn default_pr_title(task: &Task) -> String {
    task.name
        .as_deref()
        .unwrap_or(&task.prompt)
        .chars()
        .take(72)
        .collect()
}

/// Add what Tekton itself vouches for to a PR body: the source issue the PR closes, the
/// footer naming the requester and the task, and the preview link.
async fn finish_pr_body(
    db: &PgPool,
    config: &Config,
    task: &Task,
    body: String,
) -> Result<String, AppError> {
    let origin = intake_origin(db, &task.id).await?;
    let issue_number = origin.as_ref().and_then(|o| o.issue_number);
    let (requester, source_url) = match origin {
        Some(o) => (o.requested_by, o.source_url),
        None => (task.created_by.clone(), None),
    };
    let footer = pr_footer(
        &config.dashboard_url(),
        &task.id,
        requester.as_deref(),
        source_url.as_deref(),
    );
    Ok(assemble_pr_body(
        body,
        issue_number,
        &footer,
        task.preview_url.as_deref(),
    ))
}

/// The preview webhook (`server-config/preview-webhook`) owns the PR body from this marker to
/// the end: it adds its preview link there whenever a PR with a preview lacks the marker.
const PREVIEW_LINK_MARKER: &str = "<!-- preview-link -->";

/// The body, `Closes #N`, the footer, then the preview link last and in the webhook's format,
/// so the webhook finds its marker and leaves the PR alone.
fn assemble_pr_body(
    mut body: String,
    issue_number: Option<u64>,
    footer: &str,
    preview_url: Option<&str>,
) -> String {
    if let Some(n) = issue_number {
        body.push_str(&format!("\n\nCloses #{n}"));
    }
    body.push_str(footer);
    if let Some(url) = preview_url {
        body.push_str(&format!(
            "\n\n{PREVIEW_LINK_MARKER}\n---\n**Preview:** {url}"
        ));
    }
    body
}

/// `body` without the webhook's preview block, and that block (empty without one).
fn split_preview_link(body: &str) -> (&str, &str) {
    match body.find(PREVIEW_LINK_MARKER) {
        Some(i) => (body[..i].trim_end(), &body[i..]),
        None => (body, ""),
    }
}

/// Names the requester and links the task, so a PR the App opened can be traced to them.
fn pr_footer(
    dashboard_url: &str,
    task_id: &str,
    requester: Option<&str>,
    source_url: Option<&str>,
) -> String {
    // Only a real GitHub login, so nothing else can add mentions or Markdown to the PR.
    let is_login = |l: &&str| {
        !l.is_empty()
            && l.len() <= 39
            && !l.starts_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let requester = requester
        .filter(is_login)
        .map(|login| format!("Requested by @{login} · "))
        .unwrap_or_default();
    let source = source_url
        .filter(|u| safe_url(u))
        .map(|url| format!("From {url} · "))
        .unwrap_or_default();
    format!(
        "\n\n---\n\n{requester}{source}Tekton task [`{}`]({dashboard_url}/tasks/{task_id})",
        &task_id[..task_id.len().min(6)],
    )
}

/// What Tekton does after an intake task's turn, from what the push did and the agent's
/// report (#208). Without a usable report it does what it did before there were reports.
#[derive(Debug, PartialEq)]
enum TurnAction {
    /// Open the PR, with the report's title and body when there is one.
    OpenPr(Option<AgentReport>),
    /// Rewrite the open PR's title and body from the report.
    UpdatePr(AgentReport),
    /// Comment the reason on the source issue and close it.
    CloseIssue {
        close_as: CloseAs,
        reason: String,
    },
    /// Leave the issue for a person, with the agent's reason in the task chat.
    Note(String),
    Nothing,
}

/// Facts from Tekton's own records and from GitHub, never from the agent's container or the
/// report; the report only picks among what they allow.
#[derive(Debug, Clone, Copy)]
struct TurnState {
    pushed: bool,
    has_pr: bool,
    branch_has_changes: bool,
    /// A GitHub issue in the task's repo, from a source that lets the agent close issues.
    may_close_issue: bool,
}

fn decide_turn_action(state: TurnState, report: Option<&AgentReport>) -> TurnAction {
    let Some(report) = report else {
        return match state {
            TurnState {
                pushed: true,
                has_pr: false,
                ..
            } => TurnAction::OpenPr(None),
            _ => TurnAction::Nothing,
        };
    };
    match report.outcome {
        // Also on a turn that pushed nothing: the PR still holds the earlier changes.
        Outcome::Changes if state.has_pr => TurnAction::UpdatePr(report.clone()),
        Outcome::Changes if state.pushed => TurnAction::OpenPr(Some(report.clone())),
        // Pushed changes belong in a PR whatever the report says.
        _ if state.pushed && !state.has_pr => TurnAction::OpenPr(None),
        _ if state.pushed => TurnAction::Nothing,
        Outcome::CloseIssue(close_as)
            if state.may_close_issue && !state.has_pr && !state.branch_has_changes =>
        {
            TurnAction::CloseIssue {
                close_as,
                reason: report.reason.clone(),
            }
        }
        // A close the source doesn't allow, or that the branch or PR contradicts, still
        // explains itself to a person, and the issue stays open.
        Outcome::NoChanges | Outcome::CloseIssue(_) => TurnAction::Note(report.reason.clone()),
        // Claims changes, but nothing was pushed and there is no PR to describe them.
        Outcome::Changes => TurnAction::Nothing,
    }
}

/// After an intake task's or cron run's turn: ask the agent for its report, then open or
/// update the PR or close the source issue (#208). Failures are reported on the task but never
/// fail it. Returns the GitHub work, which runs in the background, for a caller that has to
/// wait for it.
async fn after_intake_turn(
    ctx: &PipelineCtx<'_>,
    agent_name: &str,
    outcome: PushOutcome,
    updated_prs: &[i32],
    acting_user: &str,
    tx: &broadcast::Sender<String>,
) -> Option<tokio::task::JoinHandle<()>> {
    let &PipelineCtx {
        config,
        db,
        task_id,
        ..
    } = ctx;
    let origin = match intake_origin(db, task_id).await {
        Ok(Some(origin)) => origin,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!("Could not tell whether task {task_id} is an intake task: {e}");
            return None;
        }
    };
    let task = match fetch_task(db, task_id).await {
        Ok(Some(task)) => task,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!("Could not load task {task_id} after its turn: {e}");
            return None;
        }
    };

    // The report forks the agent's Claude Code session, which maki and omp don't have: their
    // tasks keep the behavior from before reports (#208).
    let runtime = AgentRuntime::parse(&task.agent_runtime).unwrap_or(AgentRuntime::Claude);
    let run = if runtime == AgentRuntime::Claude {
        log_and_send(db, task_id, tx, "[STEP] Asking the agent for its report...");
        Some(
            match (
                task_ai_config(db, &config.secrets_encryption_key, task_id, acting_user).await,
                repo_secret_values(db, config, &task.repo).await,
            ) {
                (Ok(ai), Ok(repo_secrets)) => {
                    run_agent_report(
                        &ai,
                        agent_name,
                        &task.base_branch,
                        updated_prs,
                        &repo_secrets,
                    )
                    .await
                }
                // Without the secrets nothing from the report can be published safely.
                (Err(e), _) | (_, Err(e)) => {
                    tracing::warn!("Task {task_id}: could not prepare the agent report: {e}");
                    agent_report::ReportRun::failed(agent_report::ReportError::Exec(
                        "could not load the task's AI config or the repo's secrets".into(),
                    ))
                }
            },
        )
    } else {
        log_and_send(
            db,
            task_id,
            tx,
            &format!(
                "[STEP] No agent report for {} tasks, using defaults.",
                runtime.label()
            ),
        );
        None
    };
    if let Some(usage) = run.as_ref().and_then(|r| r.usage.as_ref()) {
        increment_token_usage(db, task_id, usage).await;
    }
    let report = match run.as_ref().map(|r| &r.report) {
        Some(Ok(report)) => {
            log_and_send(
                db,
                task_id,
                tx,
                &format!("[STEP] Agent report: {:?}", report.outcome),
            );
            Some(report)
        }
        Some(Err(e)) => {
            log_and_send(
                db,
                task_id,
                tx,
                &format!(
                    "[WARN] No usable agent report ({}), using defaults.",
                    e.summary()
                ),
            );
            None
        }
        None => None,
    };
    let pushed = outcome == PushOutcome::Pushed;
    let has_pr = task.pr_url.is_some();
    // Only a close needs it, and an unknown answer blocks the close.
    let branch_has_changes = match report.map(|r| r.outcome) {
        Some(Outcome::CloseIssue(_)) if !pushed && !has_pr => {
            match branch_ahead_of_base(config, &task).await {
                Ok(ahead) => ahead,
                Err(e) => {
                    log_and_send(
                        db,
                        task_id,
                        tx,
                        &format!("[WARN] Could not compare the branch with its base: {e}"),
                    );
                    true
                }
            }
        }
        _ => true,
    };
    let state = TurnState {
        pushed,
        has_pr,
        branch_has_changes,
        may_close_issue: origin.issue_number.is_some() && origin.allow_close_issue,
    };
    let action = decide_turn_action(state, report);
    if let (Some(r), TurnAction::Nothing | TurnAction::OpenPr(None)) = (report, &action) {
        log_and_send(
            db,
            task_id,
            tx,
            &format!(
                "[WARN] Agent report says {:?}, which doesn't match the branch; ignoring it.",
                r.outcome
            ),
        );
    }

    let issue_number = origin.issue_number;
    let db = db.clone();
    let config = config.clone();
    let acting_user = acting_user.to_string();
    let tx = tx.clone();
    Some(tokio::spawn(async move {
        apply_turn_action(&db, &config, &task, &acting_user, &tx, action, issue_number).await;
    }))
}

/// Carry out `action` on GitHub as the App: nobody asked for intake work in person, so it
/// keeps working whatever happens to the source's run_as_user token.
async fn apply_turn_action(
    db: &PgPool,
    config: &Config,
    task: &Task,
    acting_user: &str,
    tx: &broadcast::Sender<String>,
    action: TurnAction,
    issue_number: Option<u64>,
) {
    let task_id = task.id.as_str();
    match action {
        TurnAction::Nothing => {}
        TurnAction::Note(reason) => {
            let _ = save_system_message(db, task_id, &format!("Agent: {reason}")).await;
        }
        TurnAction::OpenPr(report) => {
            log_and_send(db, task_id, tx, "[STEP] Opening pull request...");
            let report = report.as_ref();
            let opened = with_app_token(config, &task.repo, Access::OPEN_PR, |token| async move {
                open_pr_for_task(db, config, &token, task, acting_user, report, true).await
            })
            .await;
            match opened {
                Ok((pr_url, _)) => {
                    log_and_send(db, task_id, tx, &format!("[STEP] Pull request: {pr_url}"));
                    let _ =
                        save_system_message(db, task_id, &format!("Pull request: {pr_url}")).await;
                }
                // No commits yet, or a PR was recorded in the meantime: nothing to do.
                Err(AppError::BadRequest(msg)) => {
                    log_and_send(db, task_id, tx, &format!("[STEP] Skipped auto PR: {msg}"));
                }
                Err(e) => {
                    log_and_send(
                        db,
                        task_id,
                        tx,
                        &format!("[WARN] Auto PR creation failed: {e}"),
                    );
                    let _ = save_system_message(
                        db,
                        task_id,
                        &format!("Automatic PR creation failed: {e}. Use Create PR to retry."),
                    )
                    .await;
                }
            }
        }
        TurnAction::UpdatePr(report) => {
            let report = &report;
            let updated = with_app_token(config, &task.repo, Access::OPEN_PR, |token| async move {
                update_pr_for_task(db, config, &token, task, report).await
            })
            .await;
            match updated {
                Ok(()) => log_and_send(db, task_id, tx, "[STEP] Updated the pull request."),
                Err(AppError::BadRequest(why)) => log_and_send(
                    db,
                    task_id,
                    tx,
                    &format!("[STEP] Left the pull request as it is: {why}."),
                ),
                Err(e) => log_and_send(
                    db,
                    task_id,
                    tx,
                    &format!("[WARN] Could not update the pull request: {e}"),
                ),
            }
        }
        TurnAction::CloseIssue { close_as, reason } => {
            let Some(number) = issue_number else { return };
            log_and_send(
                db,
                task_id,
                tx,
                &format!("[STEP] Closing issue #{number}..."),
            );
            let closed = close_source_issue(db, config, task, number, close_as, &reason).await;
            match closed {
                Ok(()) => {
                    log_and_send(db, task_id, tx, &format!("[STEP] Closed issue #{number}."));
                    let _ = save_system_message(
                        db,
                        task_id,
                        &format!("Closed issue #{number}: {reason}"),
                    )
                    .await;
                    crate::audit::log_event(
                        db,
                        "task.issue_closed",
                        acting_user,
                        Some(task_id),
                        serde_json::json!({
                            "repo": &task.repo,
                            "issue": number,
                            "state_reason": close_as.state_reason(),
                        }),
                        None,
                    )
                    .await;
                }
                // Rechecked just before closing: leave it open and say why.
                Err(AppError::BadRequest(why)) => {
                    log_and_send(
                        db,
                        task_id,
                        tx,
                        &format!("[STEP] Left issue #{number} open: {why}."),
                    );
                    let _ = save_system_message(db, task_id, &format!("Agent: {reason}")).await;
                }
                Err(e) => {
                    log_and_send(
                        db,
                        task_id,
                        tx,
                        &format!("[WARN] Could not close issue #{number}: {e}"),
                    );
                    let _ = save_system_message(
                        db,
                        task_id,
                        &format!("Agent: {reason}\n\nClosing issue #{number} failed: {e}"),
                    )
                    .await;
                }
            }
        }
    }
}

/// Rewrite the task's PR title, and its body when the report has one, keeping Tekton's own
/// parts of the body. Only a PR the App opened, and only while its title and body are still
/// what Tekton last wrote: a PR a person opened, linked or edited is left alone
/// (`AppError::BadRequest`).
async fn update_pr_for_task(
    db: &PgPool,
    config: &Config,
    token: &str,
    task: &Task,
    report: &AgentReport,
) -> Result<(), AppError> {
    let number = task
        .pr_number
        .filter(|&n| n > 0)
        .ok_or_else(|| AppError::BadRequest("the task has no PR number".into()))?;
    let written: Option<String> =
        sqlx::query_scalar("SELECT pr_tekton_hash FROM tasks WHERE id = $1")
            .bind(&task.id)
            .fetch_one(db)
            .await?;
    let Some(written) = written else {
        return Err(AppError::BadRequest(
            "Tekton didn't open this pull request".into(),
        ));
    };
    let url = format!("https://api.github.com/repos/{}/pulls/{number}", task.repo);
    let pr = github_get(&url, token).await?;
    let current_body = pr["body"].as_str().unwrap_or_default();
    if pr_text_hash(pr["title"].as_str().unwrap_or_default(), current_body) != written {
        return Err(AppError::BadRequest(
            "the pull request was edited on GitHub".into(),
        ));
    }

    let body = if report.body.is_empty() {
        current_body.to_string()
    } else {
        let body = finish_pr_body(db, config, task, report.body.clone()).await?;
        // Keep the preview block already on the PR: the webhook may have added more URLs.
        match split_preview_link(current_body) {
            (_, "") => body,
            (_, block) => format!("{}\n\n{block}", split_preview_link(&body).0),
        }
    };
    github_send(
        reqwest::Client::new()
            .patch(&url)
            .json(&serde_json::json!({ "title": &report.title, "body": &body })),
        token,
    )
    .await?;
    sqlx::query("UPDATE tasks SET pr_tekton_hash = $1 WHERE id = $2 AND pr_tekton_hash = $3")
        .bind(pr_text_hash(&report.title, &body))
        .bind(&task.id)
        .bind(&written)
        .execute(db)
        .await?;
    Ok(())
}

/// Identifies the PR text Tekton last wrote, so it can tell whether someone edited it since.
/// Line endings and surrounding whitespace don't count, in case GitHub normalizes them, and
/// neither does the preview webhook's block, which the webhook rewrites on its own.
fn pr_text_hash(title: &str, body: &str) -> String {
    use sha2::{Digest, Sha256};
    let normalize = |s: &str| s.replace("\r\n", "\n").trim().to_string();
    let mut hasher = Sha256::new();
    hasher.update(normalize(title));
    hasher.update([0u8]);
    hasher.update(normalize(split_preview_link(body).0));
    format!("{:x}", hasher.finalize())
}

/// Comment `reason` on the task's source issue and close it. The issue is always the one the
/// task came from: `number` comes from the intake record, never from the report.
async fn close_source_issue(
    db: &PgPool,
    config: &Config,
    task: &Task,
    number: u64,
    close_as: CloseAs,
    reason: &str,
) -> Result<(), AppError> {
    // The report took a while: check again that the source still allows closing and that
    // nobody opened or linked a PR in the meantime.
    let origin = intake_origin(db, &task.id).await?;
    let pr_url: Option<String> = sqlx::query_scalar("SELECT pr_url FROM tasks WHERE id = $1")
        .bind(&task.id)
        .fetch_one(db)
        .await?;
    let Some(origin) = origin.filter(|o| o.allow_close_issue) else {
        return Err(AppError::BadRequest(
            "the intake source doesn't allow closing issues".into(),
        ));
    };
    if pr_url.is_some() {
        return Err(AppError::BadRequest(
            "a pull request was linked to the task".into(),
        ));
    }
    let (requester, source_url) = (origin.requested_by, origin.source_url);
    let comment = format!(
        "{reason}{}",
        pr_footer(
            &config.dashboard_url(),
            &task.id,
            requester.as_deref(),
            source_url.as_deref(),
        )
    );
    let (repo, comment) = (&task.repo, &comment);
    with_app_token(config, repo, Access::CLOSE_ISSUE, |token| async move {
        let client = reqwest::Client::new();
        github_send(
            client
                .post(format!(
                    "https://api.github.com/repos/{repo}/issues/{number}/comments"
                ))
                .json(&serde_json::json!({ "body": comment })),
            &token,
        )
        .await?;
        github_send(
            client
                .patch(format!(
                    "https://api.github.com/repos/{repo}/issues/{number}"
                ))
                .json(&serde_json::json!({
                    "state": "closed",
                    "state_reason": close_as.state_reason(),
                })),
            &token,
        )
        .await
    })
    .await?;

    // Frees the issue's intake slot; the poller only fetches open issues.
    sqlx::query(
        "UPDATE intake_issues SET status = 'done', updated_at = NOW() \
         WHERE id = (SELECT intake_issue_id FROM tasks WHERE id = $1)",
    )
    .bind(&task.id)
    .execute(db)
    .await?;
    Ok(())
}

/// Whether the task's branch on GitHub has commits its base doesn't, asked with the App's
/// token rather than inside the agent's container.
async fn branch_ahead_of_base(config: &Config, task: &Task) -> Result<bool, AppError> {
    let Some(branch) = task.branch_name.as_deref() else {
        return Ok(false);
    };
    let (repo, base) = (&task.repo, &task.base_branch);
    let compare = with_app_token(config, repo, Access::READ, |token| async move {
        github_get(
            &format!("https://api.github.com/repos/{repo}/compare/{base}...{branch}"),
            &token,
        )
        .await
    })
    .await?;
    Ok(compare["ahead_by"].as_u64() != Some(0))
}

/// GET a GitHub REST resource with `token`, failing on a non-success status.
async fn github_get(url: &str, token: &str) -> Result<serde_json::Value, AppError> {
    let resp = reqwest::Client::new()
        .get(url)
        .header("Authorization", format!("token {token}"))
        .header("User-Agent", "tekton-dashboard")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("GitHub API request failed: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Internal(format!(
            "GitHub API returned {status}: {text}"
        )));
    }
    resp.json()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to parse GitHub response: {e}")))
}

/// Send a GitHub REST request with `token`, failing on a non-success status.
async fn github_send(request: reqwest::RequestBuilder, token: &str) -> Result<(), AppError> {
    let resp = request
        .header("Authorization", format!("token {token}"))
        .header("User-Agent", "tekton-dashboard")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("GitHub API request failed: {e}")))?;
    if resp.status().is_success() {
        return Ok(());
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Err(AppError::Internal(format!(
        "GitHub API returned {status}: {text}"
    )))
}

pub async fn link_pr(
    user: MemberUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
    Json(req): Json<crate::models::LinkPrRequest>,
) -> Result<Json<Task>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    // Extract PR number from URL (e.g. https://github.com/owner/repo/pull/123)
    let pr_number: Option<i32> = req.pr_url.rsplit('/').next().and_then(|s| s.parse().ok());

    sqlx::query(
        "UPDATE tasks SET pr_url = $1, pr_number = $2, pr_tekton_hash = NULL, updated_at = NOW() \
         WHERE id = $3",
    )
    .bind(&req.pr_url)
    .bind(pr_number)
    .bind(&id)
    .execute(&state.db)
    .await?;

    // Audit: task.pr_linked
    crate::audit::log_event(
        &state.db,
        "task.pr_linked",
        &user.0.sub,
        Some(&id),
        serde_json::json!({ "pr_url": &req.pr_url }),
        None,
    )
    .await;

    let task = sqlx::query_as::<_, Task>(
        "SELECT id, prompt, repo, base_branch, branch_name, agent_name, status, \
         preview_slug, preview_url, error_message, \
         TO_CHAR(created_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
         TO_CHAR(updated_at, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
         parent_task_id, created_by, screenshot_url, image_url, \
         total_input_tokens, total_output_tokens, total_cost_usd, name, pr_url, pr_number, compute_seconds, \
         intake_issue_id, source_type, agent_runtime, agent_source_id \
         FROM tasks WHERE id = $1"
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("Task not found".into()))?;

    Ok(Json(task))
}

pub async fn get_task_logs(
    user: AuthUser,
    State(state): State<crate::AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TaskLog>>, AppError> {
    check_task_ownership(
        &state.db,
        &id,
        &user.0.sub,
        &user.0.role,
        &state.config.github_org,
    )
    .await?;
    let logs = sqlx::query_as::<_, TaskLog>(
        "SELECT id, task_id, TO_CHAR(timestamp, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as timestamp, line \
         FROM task_logs WHERE task_id = $1 ORDER BY id ASC",
    )
    .bind(&id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(logs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(outcome: Outcome) -> AgentReport {
        AgentReport {
            outcome,
            title: "Fix the thing".into(),
            body: "Body".into(),
            reason: "Because".into(),
        }
    }

    fn state(pushed: bool, has_pr: bool, branch_has_changes: bool) -> TurnState {
        TurnState {
            pushed,
            has_pr,
            branch_has_changes,
            may_close_issue: true,
        }
    }

    #[test]
    fn pr_body_puts_the_preview_link_last_in_the_webhooks_format() {
        let body = assemble_pr_body(
            "Body".into(),
            Some(32),
            "\n\n---\n\nfooter",
            Some("https://t-1.example"),
        );
        assert_eq!(
            body,
            "Body\n\nCloses #32\n\n---\n\nfooter\n\n<!-- preview-link -->\n---\n**Preview:** https://t-1.example"
        );
        assert_eq!(
            split_preview_link(&body),
            (
                "Body\n\nCloses #32\n\n---\n\nfooter",
                "<!-- preview-link -->\n---\n**Preview:** https://t-1.example"
            )
        );
        assert_eq!(assemble_pr_body("Body".into(), None, "", None), "Body",);
    }

    #[test]
    fn pr_text_hash_ignores_the_preview_webhooks_block() {
        // What happened on staging: the webhook appended its block after Tekton's update.
        let written = pr_text_hash("T", "Body\n\nfooter");
        assert_eq!(
            written,
            pr_text_hash(
                "T",
                "Body\n\nfooter\n\n<!-- preview-link -->\n---\n**Preview:** https://t-1.example"
            )
        );
        assert_ne!(
            written,
            pr_text_hash(
                "T",
                "Body edited\n\n<!-- preview-link -->\n---\n**Preview:** x"
            )
        );
    }

    #[test]
    fn pr_text_hash_spots_edits_but_not_line_endings() {
        let h = pr_text_hash("Title", "Line one\nLine two\n");
        assert_eq!(h, pr_text_hash(" Title ", "Line one\r\nLine two"));
        assert_ne!(h, pr_text_hash("Title", "Line one\nLine 2"));
        assert_ne!(h, pr_text_hash("Title!", "Line one\nLine two"));
        // Title and body can't trade text.
        assert_ne!(pr_text_hash("ab", "c"), pr_text_hash("a", "bc"));
    }

    #[test]
    fn turn_action_after_a_push() {
        let changes = report(Outcome::Changes);
        let close = report(Outcome::CloseIssue(CloseAs::Completed));
        let none = report(Outcome::NoChanges);
        let pushed = state(true, false, true);
        let pushed_with_pr = state(true, true, true);

        assert_eq!(
            decide_turn_action(pushed, Some(&changes)),
            TurnAction::OpenPr(Some(changes.clone()))
        );
        assert_eq!(
            decide_turn_action(pushed_with_pr, Some(&changes)),
            TurnAction::UpdatePr(changes.clone())
        );
        // No report, or one that contradicts the push: today's PR, and never a close.
        for r in [None, Some(&close), Some(&none)] {
            assert_eq!(
                decide_turn_action(pushed, r),
                TurnAction::OpenPr(None),
                "{r:?}"
            );
            assert_eq!(
                decide_turn_action(pushed_with_pr, r),
                TurnAction::Nothing,
                "{r:?}"
            );
        }
    }

    #[test]
    fn turn_action_without_a_push() {
        let close = report(Outcome::CloseIssue(CloseAs::NotPlanned));
        let quiet = state(false, false, false);
        assert_eq!(
            decide_turn_action(quiet, Some(&close)),
            TurnAction::CloseIssue {
                close_as: CloseAs::NotPlanned,
                reason: "Because".into()
            }
        );
        assert_eq!(
            decide_turn_action(quiet, Some(&report(Outcome::NoChanges))),
            TurnAction::Note("Because".into())
        );
        assert_eq!(decide_turn_action(quiet, None), TurnAction::Nothing);
        // A follow-up that pushed nothing: the open PR still describes the branch.
        assert_eq!(
            decide_turn_action(state(false, true, true), Some(&report(Outcome::Changes))),
            TurnAction::UpdatePr(report(Outcome::Changes))
        );
        assert_eq!(
            decide_turn_action(quiet, Some(&report(Outcome::Changes))),
            TurnAction::Nothing
        );
    }

    #[test]
    fn close_only_when_nothing_contradicts_it() {
        let close = report(Outcome::CloseIssue(CloseAs::Completed));
        let blocked = [
            state(false, true, false), // a PR is open
            state(false, false, true), // the branch has changes
            TurnState {
                may_close_issue: false, // the source doesn't allow it, or not a GitHub issue in the task's repo
                ..state(false, false, false)
            },
        ];
        for s in blocked {
            assert_eq!(
                decide_turn_action(s, Some(&close)),
                TurnAction::Note("Because".into()),
                "{s:?}"
            );
        }
    }

    #[test]
    fn claude_auth_vars_per_provider() {
        let cfg = |provider: &str, model: Option<&str>| settings::UserAiConfig {
            provider: provider.into(),
            api_key: "secret".into(),
            model: model.map(Into::into),
            base_url: None,
            context_window: None,
        };
        assert_eq!(
            claude_auth_vars(&cfg("openrouter", None)),
            [
                "ANTHROPIC_BASE_URL=https://openrouter.ai/api",
                "ANTHROPIC_AUTH_TOKEN=secret",
                "ANTHROPIC_API_KEY=",
                "ANTHROPIC_MODEL=anthropic/claude-sonnet-4.6",
            ]
        );
        assert_eq!(
            claude_auth_vars(&cfg("openrouter", Some("openai/gpt-5")))[3],
            "ANTHROPIC_MODEL=openai/gpt-5"
        );
        assert_eq!(
            claude_auth_vars(&cfg("anthropic-oauth", None)),
            ["CLAUDE_CODE_OAUTH_TOKEN=secret", "ANTHROPIC_API_KEY="]
        );
        assert_eq!(
            claude_auth_vars(&cfg("anthropic", None)),
            ["ANTHROPIC_API_KEY=secret"]
        );
        assert_eq!(
            claude_auth_env(&cfg("anthropic-oauth", None)),
            "export CLAUDE_CODE_OAUTH_TOKEN='secret' ANTHROPIC_API_KEY=''"
        );
        // A quote in a stored key or model can't break out of the export
        let quoted = settings::UserAiConfig {
            provider: "openrouter".into(),
            api_key: "k'; touch /tmp/pwn #".into(),
            model: Some("m'x".into()),
            base_url: None,
            context_window: None,
        };
        assert_eq!(
            claude_auth_env(&quoted),
            "export ANTHROPIC_BASE_URL='https://openrouter.ai/api' \
             ANTHROPIC_AUTH_TOKEN='k'\\''; touch /tmp/pwn #' ANTHROPIC_API_KEY='' \
             ANTHROPIC_MODEL='m'\\''x'"
        );
    }

    #[test]
    fn automated_source_types() {
        assert!(!is_automated_source_type(None));
        assert!(!is_automated_source_type(Some("manual")));
        assert!(!is_automated_source_type(Some("cronjob")));
        assert!(is_automated_source_type(Some("intake_github")));
        assert!(is_automated_source_type(Some("intake_linear")));
        assert!(is_automated_source_type(Some("cron")));
    }

    #[test]
    fn commit_trailers_name_the_requester_and_task() {
        let id = GitIdentity {
            login: "ada".into(),
            name: "Ada <Lovelace>\nX".into(),
            email: "ada@example.com".into(),
        };
        assert_eq!(
            commit_trailers(Some(&id), None, "abc123-full-id"),
            "Co-authored-by: Ada LovelaceX <ada@example.com>\nTekton-Task: abc123-full-id"
        );
    }

    #[test]
    fn intake_commit_trailers_link_the_source() {
        let id = GitIdentity {
            login: "ada".into(),
            name: "Ada".into(),
            email: "ada@example.com".into(),
        };
        let issue = "https://github.com/o/r/issues/17";
        assert_eq!(
            commit_trailers(Some(&id), Some(issue), "t1"),
            "Co-authored-by: Ada <ada@example.com>\nTekton-Source: https://github.com/o/r/issues/17\nTekton-Task: t1"
        );
        // Nobody moved it on the board: no co-author.
        assert_eq!(
            commit_trailers(None, Some(issue), "t1"),
            "Tekton-Source: https://github.com/o/r/issues/17\nTekton-Task: t1"
        );
        // Anything that isn't a plain https URL is left out.
        assert_eq!(
            commit_trailers(None, Some("https://x\nCo-authored-by: Eve <e@x>"), "t1"),
            "Tekton-Task: t1"
        );
    }

    #[test]
    fn pr_footer_links_requester_and_task() {
        assert_eq!(
            pr_footer("https://tekton.example.com", "abc123-full-id", Some("ada"), None),
            "\n\n---\n\nRequested by @ada · Tekton task [`abc123`](https://tekton.example.com/tasks/abc123-full-id)"
        );
        assert_eq!(
            pr_footer(
                "https://t.example",
                "abc",
                Some("x) [y](https://evil"),
                None
            ),
            "\n\n---\n\nTekton task [`abc`](https://t.example/tasks/abc)"
        );
        assert_eq!(
            pr_footer("https://t.example", "abc", None, None),
            "\n\n---\n\nTekton task [`abc`](https://t.example/tasks/abc)"
        );
        assert_eq!(
            pr_footer("https://t.example", "abc", None, Some("https://github.com/o/r/issues/17")),
            "\n\n---\n\nFrom https://github.com/o/r/issues/17 · Tekton task [`abc`](https://t.example/tasks/abc)"
        );
        assert_eq!(
            pr_footer(
                "https://t.example",
                "abc",
                None,
                Some("https://x)[y](https://evil")
            ),
            "\n\n---\n\nTekton task [`abc`](https://t.example/tasks/abc)"
        );
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(shq("main"), "'main'");
        assert_eq!(shq("O'Brien"), "'O'\\''Brien'");
    }

    #[test]
    fn pr_create_error_classification() {
        let exists = r#"{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"A pull request already exists for lambdaclass:task-1."}]}"#;
        let no_commits = r#"{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"No commits between main and task-1"}]}"#;
        assert_eq!(
            classify_pr_create_error(422, exists),
            PrCreateRejection::AlreadyExists
        );
        assert_eq!(
            classify_pr_create_error(422, no_commits),
            PrCreateRejection::NoCommits
        );
        assert_eq!(
            classify_pr_create_error(422, "{}"),
            PrCreateRejection::Other
        );
        assert_eq!(
            classify_pr_create_error(403, exists),
            PrCreateRejection::Other
        );
    }
}
