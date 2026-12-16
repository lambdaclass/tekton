use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, Utc};

use crate::auth::AdminUser;
use crate::cron::{sql_time, RunOutcome, Trigger, JOB_COLUMNS};
use crate::error::AppError;
use crate::models::{CronJob, CronJobRequest, CronJobRun};

const RUN_COLUMNS: &str = "r.id, r.job_id, r.trigger, r.outcome, r.task_id, \
     t.name AS task_name, t.status AS task_status, t.pr_url, r.message, \
     TO_CHAR(r.created_at, 'YYYY-MM-DD HH24:MI:SS') AS created_at";

/// Checks a job's fields and returns its first run time.
async fn validate(
    state: &crate::AppState,
    req: &CronJobRequest,
) -> Result<DateTime<Utc>, AppError> {
    if req.name.trim().is_empty() {
        return Err(AppError::BadRequest("Name is required".into()));
    }
    if req.prompt.trim().is_empty() {
        return Err(AppError::BadRequest("Prompt is required".into()));
    }
    crate::intake::parse_owner_repo(&req.target_repo)?;
    crate::cron::check_repo_allowed(&state.config, &req.target_repo)?;
    crate::mirror::validate_branch(&base_branch(req))?;
    crate::intake_admin::run_as_user_token(state, &req.run_as_user).await?;
    if let Some(agent_source) = req.agent_source_id {
        crate::agent_sources::harness(&state.db, agent_source).await?;
    }
    crate::cron::validate_schedule(req.schedule.trim())
}

fn base_branch(req: &CronJobRequest) -> String {
    match req.target_base_branch.as_deref().map(str::trim) {
        Some(b) if !b.is_empty() => b.to_string(),
        _ => "main".into(),
    }
}

/// What a run does and as whom, for the audit log. The prompt itself stays out of it.
fn audit_details(job: &CronJob) -> serde_json::Value {
    serde_json::json!({
        "job_id": job.id,
        "name": &job.name,
        "schedule": &job.schedule,
        "target_base_branch": &job.target_base_branch,
        "run_as_user": &job.run_as_user,
        "agent_source_id": job.agent_source_id,
        "shared_prs": job.shared_prs,
    })
}

/// The fields an edit changed.
fn changed_fields(before: &CronJob, after: &CronJob) -> Vec<&'static str> {
    [
        ("name", before.name != after.name),
        ("schedule", before.schedule != after.schedule),
        ("prompt", before.prompt != after.prompt),
        ("target_repo", before.target_repo != after.target_repo),
        (
            "target_base_branch",
            before.target_base_branch != after.target_base_branch,
        ),
        ("run_as_user", before.run_as_user != after.run_as_user),
        (
            "agent_source_id",
            before.agent_source_id != after.agent_source_id,
        ),
        ("shared_prs", before.shared_prs != after.shared_prs),
    ]
    .into_iter()
    .filter_map(|(field, changed)| changed.then_some(field))
    .collect()
}

async fn fetch_job(db: &sqlx::PgPool, id: i64) -> Result<CronJob, AppError> {
    sqlx::query_as::<_, CronJob>(&format!(
        "SELECT {JOB_COLUMNS} FROM cron_jobs j WHERE j.id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::NotFound("Cron job not found".into()))
}

/// GET /api/admin/cron/jobs
pub async fn list_jobs(
    _admin: AdminUser,
    State(state): State<crate::AppState>,
) -> Result<Json<Vec<CronJob>>, AppError> {
    let jobs = sqlx::query_as::<_, CronJob>(&format!(
        "SELECT {JOB_COLUMNS} FROM cron_jobs j ORDER BY j.created_at DESC"
    ))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(jobs))
}

/// POST /api/admin/cron/jobs
pub async fn create_job(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Json(req): Json<CronJobRequest>,
) -> Result<Json<CronJob>, AppError> {
    let next_run_at = validate(&state, &req).await?;

    let job = sqlx::query_as::<_, CronJob>(&format!(
        "INSERT INTO cron_jobs AS j \
         (name, schedule, prompt, target_repo, target_base_branch, run_as_user, \
          agent_source_id, next_run_at, created_by, shared_prs) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9, $10) \
         RETURNING {JOB_COLUMNS}"
    ))
    .bind(req.name.trim())
    .bind(req.schedule.trim())
    .bind(&req.prompt)
    .bind(&req.target_repo)
    .bind(base_branch(&req))
    .bind(&req.run_as_user)
    .bind(req.agent_source_id)
    .bind(sql_time(next_run_at))
    .bind(&admin.0.sub)
    .bind(req.shared_prs)
    .fetch_one(&state.db)
    .await?;

    crate::audit::log_event(
        &state.db,
        "admin.cron_job_create",
        &admin.0.sub,
        Some(&job.target_repo),
        audit_details(&job),
        None,
    )
    .await;

    Ok(Json(job))
}

/// PUT /api/admin/cron/jobs/{id} — replaces every field; a run already going is left alone
pub async fn update_job(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
    Json(req): Json<CronJobRequest>,
) -> Result<Json<CronJob>, AppError> {
    let next_run_at = validate(&state, &req).await?;
    let before = fetch_job(&state.db, id).await?;

    let job = sqlx::query_as::<_, CronJob>(&format!(
        "UPDATE cron_jobs j SET \
         name = $2, schedule = $3, prompt = $4, target_repo = $5, target_base_branch = $6, \
         run_as_user = $7, agent_source_id = $8, shared_prs = $10, \
         next_run_at = CASE WHEN enabled THEN $9::timestamptz END, updated_at = NOW() \
         WHERE id = $1 RETURNING {JOB_COLUMNS}"
    ))
    .bind(id)
    .bind(req.name.trim())
    .bind(req.schedule.trim())
    .bind(&req.prompt)
    .bind(&req.target_repo)
    .bind(base_branch(&req))
    .bind(&req.run_as_user)
    .bind(req.agent_source_id)
    .bind(sql_time(next_run_at))
    .bind(req.shared_prs)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::NotFound("Cron job not found".into()))?;

    let mut details = audit_details(&job);
    details["changed"] = serde_json::json!(changed_fields(&before, &job));
    crate::audit::log_event(
        &state.db,
        "admin.cron_job_update",
        &admin.0.sub,
        Some(&job.target_repo),
        details,
        None,
    )
    .await;

    Ok(Json(job))
}

/// DELETE /api/admin/cron/jobs/{id} — a run already going finishes on its own
pub async fn delete_job(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, AppError> {
    let name: String = sqlx::query_scalar("DELETE FROM cron_jobs WHERE id = $1 RETURNING name")
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Cron job not found".into()))?;

    crate::audit::log_event(
        &state.db,
        "admin.cron_job_delete",
        &admin.0.sub,
        None,
        serde_json::json!({ "job_id": id, "name": name }),
        None,
    )
    .await;

    Ok(Json(serde_json::json!({ "deleted": true })))
}

/// POST /api/admin/cron/jobs/{id}/toggle — enabling schedules the next tick from now, so
/// ticks missed while disabled don't fire
pub async fn toggle_job(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
) -> Result<Json<CronJob>, AppError> {
    let job = fetch_job(&state.db, id).await?;
    let next_run_at = if job.enabled {
        None
    } else {
        Some(sql_time(crate::cron::validate_schedule(&job.schedule)?))
    };

    let job = sqlx::query_as::<_, CronJob>(&format!(
        "UPDATE cron_jobs j SET enabled = NOT enabled, next_run_at = $2::timestamptz, \
         updated_at = NOW() WHERE id = $1 AND enabled = $3 RETURNING {JOB_COLUMNS}"
    ))
    .bind(id)
    .bind(next_run_at)
    .bind(job.enabled)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::BadRequest("The job changed meanwhile; try again".into()))?;

    crate::audit::log_event(
        &state.db,
        "admin.cron_job_toggle",
        &admin.0.sub,
        Some(&job.target_repo),
        serde_json::json!({ "job_id": job.id, "enabled": job.enabled }),
        None,
    )
    .await;

    Ok(Json(job))
}

/// POST /api/admin/cron/jobs/{id}/run — start a run now, unless one is still going. Leaves
/// the schedule as it is.
pub async fn run_job(
    admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, AppError> {
    let job = fetch_job(&state.db, id).await?;
    let outcome = crate::cron::start_run(
        &state.config,
        &state.db,
        &state.task_channels,
        &job,
        Trigger::Manual,
    )
    .await?;

    let (kind, task_id, message) = match outcome {
        RunOutcome::Started(task) => ("started", Some(task.id), None),
        RunOutcome::Skipped { running_task_id } => (
            "skipped",
            running_task_id,
            Some("The previous run is still going".to_string()),
        ),
        RunOutcome::Failed(e) => ("failed", None, Some(e)),
    };
    crate::audit::log_event(
        &state.db,
        "admin.cron_job_run",
        &admin.0.sub,
        Some(&job.target_repo),
        serde_json::json!({ "job_id": job.id, "outcome": kind, "task_id": &task_id }),
        None,
    )
    .await;

    Ok(Json(serde_json::json!({
        "outcome": kind,
        "task_id": task_id,
        "message": message,
    })))
}

/// GET /api/admin/cron/jobs/{id}/runs — the latest ticks and Run nows, newest first
pub async fn list_runs(
    _admin: AdminUser,
    State(state): State<crate::AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<CronJobRun>>, AppError> {
    let runs = sqlx::query_as::<_, CronJobRun>(&format!(
        "SELECT {RUN_COLUMNS} FROM cron_job_runs r LEFT JOIN tasks t ON t.id = r.task_id \
         WHERE r.job_id = $1 ORDER BY r.created_at DESC, r.id DESC LIMIT 100"
    ))
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(runs))
}
