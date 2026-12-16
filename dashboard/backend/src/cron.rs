//! Cron jobs: a schedule that starts a task with a fixed prompt in a fresh checkout of a repo.
//!
//! A job never has two runs at once. A tick that finds the last run still going is skipped and
//! recorded as such, so two runs can't pick the same work. The database enforces it too: a
//! unique index allows one unfinished task per job ([`ONE_ACTIVE_RUN_INDEX`]).
//!
//! A run is one agent turn. Like an intake task, the agent's report (#208) opens the PR, then
//! the container goes away and the task completes, which frees the job for its next tick. A
//! person can Reopen a run to keep working on it; the job's ticks are skipped meanwhile.
//!
//! A job with `shared_prs` also gives each run the open PRs of its earlier runs, to read and
//! push to (shared_prs.rs).

use std::sync::Arc;

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use sqlx::PgPool;

use crate::config::Config;
use crate::error::AppError;
use crate::models::{CronJob, Task};
use crate::tasks::TaskChannels;

/// The partial unique index on `tasks (cron_job_id)` over unfinished tasks.
pub const ONE_ACTIVE_RUN_INDEX: &str = "tasks_one_active_run_per_cron_job";

/// `AppError::UserError` code for a task that couldn't start because its job has a run going.
pub const RUN_IN_PROGRESS: &str = "cron_run_in_progress";

/// The `source_type` of a cron job's tasks.
pub const SOURCE_TYPE: &str = "cron";

/// How often the daemon looks for due jobs, so a run starts at most this late.
const TICK_SECS: u64 = 30;

/// Columns for a [`CronJob`]; the job's table is aliased `j`.
pub const JOB_COLUMNS: &str = "j.id, j.name, j.enabled, j.schedule, j.prompt, j.target_repo, \
     j.target_base_branch, j.run_as_user, j.agent_source_id, j.shared_prs, \
     TO_CHAR(j.next_run_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS next_run_at, \
     (SELECT t.id FROM tasks t WHERE t.cron_job_id = j.id \
      AND t.status NOT IN ('completed', 'failed') LIMIT 1) AS active_task_id, \
     j.created_by, \
     TO_CHAR(j.created_at, 'YYYY-MM-DD HH24:MI:SS') AS created_at, \
     TO_CHAR(j.updated_at, 'YYYY-MM-DD HH24:MI:SS') AS updated_at";

// ── Schedule ──

/// A five-field cron expression (minute, hour, day of month, month, day of week) in UTC.
/// Each field takes `*`, a number, a range `a-b`, a step `*/n`, `a-b/n` or `a/n`, or a comma
/// list of those. Day of week runs 0-7, both 0 and 7 being Sunday. As in Vixie cron, when
/// both day fields are restricted a day matching either one runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    minutes: u64,
    hours: u64,
    days_of_month: u64,
    months: u64,
    days_of_week: u64,
    /// Whether the day of month field starts with `*`
    any_day_of_month: bool,
    any_day_of_week: bool,
}

impl Schedule {
    pub fn parse(expr: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        let [minute, hour, dom, month, dow] = fields[..] else {
            return Err(format!(
                "expected 5 fields (minute hour day-of-month month day-of-week), got {}",
                fields.len()
            ));
        };
        let mut days_of_week = parse_field(dow, 0, 7).map_err(|e| format!("day of week: {e}"))?;
        // 7 is Sunday too
        if days_of_week & (1 << 7) != 0 {
            days_of_week = (days_of_week | 1) & !(1 << 7);
        }
        let schedule = Schedule {
            minutes: parse_field(minute, 0, 59).map_err(|e| format!("minute: {e}"))?,
            hours: parse_field(hour, 0, 23).map_err(|e| format!("hour: {e}"))?,
            days_of_month: parse_field(dom, 1, 31).map_err(|e| format!("day of month: {e}"))?,
            months: parse_field(month, 1, 12).map_err(|e| format!("month: {e}"))?,
            days_of_week,
            any_day_of_month: dom.starts_with('*'),
            any_day_of_week: dow.starts_with('*'),
        };
        Ok(schedule)
    }

    fn day_matches(&self, t: &DateTime<Utc>) -> bool {
        let dom = self.days_of_month & (1 << t.day()) != 0;
        let dow = self.days_of_week & (1 << t.weekday().num_days_from_sunday()) != 0;
        if self.any_day_of_month || self.any_day_of_week {
            dom && dow
        } else {
            dom || dow
        }
    }

    /// The first time after `after`, to the minute; `None` when there is none in the next
    /// eight years (`0 0 30 2 *`). Eight years covers a Feb 29 across a skipped leap year.
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut t = after.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
        let limit = t + Duration::days(8 * 366);
        while t < limit {
            if self.months & (1 << t.month()) == 0 {
                let (y, m) = if t.month() == 12 {
                    (t.year() + 1, 1)
                } else {
                    (t.year(), t.month() + 1)
                };
                t = Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0).single()?;
            } else if !self.day_matches(&t) {
                t = Utc
                    .with_ymd_and_hms(t.year(), t.month(), t.day(), 0, 0, 0)
                    .single()?
                    + Duration::days(1);
            } else if self.hours & (1 << t.hour()) == 0 {
                t = t.with_minute(0)? + Duration::hours(1);
            } else if self.minutes & (1 << t.minute()) == 0 {
                t += Duration::minutes(1);
            } else {
                return Some(t);
            }
        }
        None
    }
}

/// The values a field allows, as bits.
fn parse_field(field: &str, min: u32, max: u32) -> Result<u64, String> {
    let mut bits = 0u64;
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .map_err(|_| format!("'{part}' has an invalid step"))?;
                if step == 0 {
                    return Err(format!("'{part}' has a step of 0"));
                }
                (range, Some(step))
            }
            None => (part, None),
        };
        let number = |s: &str| -> Result<u32, String> {
            let n: u32 = s
                .parse()
                .map_err(|_| format!("'{s}' is not a number or '*'"))?;
            if n < min || n > max {
                return Err(format!("{n} is outside {min}-{max}"));
            }
            Ok(n)
        };
        let (from, to) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (number(a)?, number(b)?);
            if a > b {
                return Err(format!("'{range}' runs backwards"));
            }
            (a, b)
        } else {
            let a = number(range)?;
            // `5/15` means from 5 to the end, every 15
            (a, if step.is_some() { max } else { a })
        };
        for n in (from..=to).step_by(step.unwrap_or(1) as usize) {
            bits |= 1 << n;
        }
    }
    Ok(bits)
}

/// Checks `expr` and returns its next time after now, for an admin saving a job.
pub fn validate_schedule(expr: &str) -> Result<DateTime<Utc>, AppError> {
    let schedule = Schedule::parse(expr)
        .map_err(|e| AppError::BadRequest(format!("Invalid schedule '{expr}': {e}")))?;
    schedule
        .next_after(Utc::now())
        .ok_or_else(|| AppError::BadRequest(format!("Schedule '{expr}' never runs")))
}

/// Bound as `$n::timestamptz`.
pub fn sql_time(t: DateTime<Utc>) -> String {
    t.to_rfc3339()
}

// ── Runs ──

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Trigger {
    Schedule,
    Manual,
}

impl Trigger {
    fn as_str(self) -> &'static str {
        match self {
            Trigger::Schedule => "schedule",
            Trigger::Manual => "manual",
        }
    }
}

#[derive(Debug)]
pub enum RunOutcome {
    Started(Box<Task>),
    /// The job's last run is still going.
    Skipped {
        running_task_id: Option<String>,
    },
    /// The task couldn't be created.
    Failed(String),
}

/// The job's unfinished task, if any.
pub async fn active_run(db: &PgPool, job_id: i64) -> Result<Option<String>, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM tasks WHERE cron_job_id = $1 \
         AND status NOT IN ('completed', 'failed') LIMIT 1",
    )
    .bind(job_id)
    .fetch_optional(db)
    .await?)
}

/// Fails when `ALLOWED_REPOS` is set and doesn't list `repo`.
pub fn check_repo_allowed(config: &Config, repo: &str) -> Result<(), AppError> {
    let allowed = &config.allowed_repos;
    if allowed.is_empty() || allowed.iter().any(|r| r == repo) {
        return Ok(());
    }
    Err(AppError::BadRequest(format!(
        "Repo '{repo}' is not in the allowed list"
    )))
}

/// What can have changed since the job was saved: the repo allowlist, the run_as_user's
/// account, and the org's spend this month. The user's own budget doesn't apply, since runs
/// use the global key.
async fn check_may_run(config: &Config, db: &PgPool, job: &CronJob) -> Result<(), AppError> {
    check_repo_allowed(config, &job.target_repo)?;
    crate::auth::load_run_as_user_token(
        db,
        &config.secrets_encryption_key,
        &job.run_as_user,
        AppError::BadRequest,
    )
    .await?;
    crate::cost::check_org_budget(db, &config.github_org).await
}

async fn spawn_run(
    config: &Arc<Config>,
    db: &PgPool,
    task_channels: &TaskChannels,
    job: &CronJob,
) -> Result<Task, AppError> {
    check_may_run(config, db, job).await?;
    crate::tasks::spawn_task_internal(
        config.clone(),
        db.clone(),
        task_channels.clone(),
        crate::tasks::SpawnTaskParams {
            prompt: job.prompt.clone(),
            repo: job.target_repo.clone(),
            base_branch: job.target_base_branch.clone(),
            created_by: job.run_as_user.clone(),
            requested_by: None,
            source_type: Some(SOURCE_TYPE.into()),
            intake_issue_id: None,
            agent_source_id: job.agent_source_id,
            cron_job_id: Some(job.id),
        },
    )
    .await
}

/// Start a run of `job` unless its last one is still going, and record what happened.
pub async fn start_run(
    config: &Arc<Config>,
    db: &PgPool,
    task_channels: &TaskChannels,
    job: &CronJob,
    trigger: Trigger,
) -> Result<RunOutcome, AppError> {
    let outcome = match active_run(db, job.id).await? {
        Some(task_id) => RunOutcome::Skipped {
            running_task_id: Some(task_id),
        },
        None => match spawn_run(config, db, task_channels, job).await {
            Ok(task) => RunOutcome::Started(Box::new(task)),
            // Another run started between the check and the insert.
            Err(AppError::UserError { code, .. }) if code == RUN_IN_PROGRESS => {
                RunOutcome::Skipped {
                    running_task_id: active_run(db, job.id).await?,
                }
            }
            Err(AppError::BadRequest(why)) => RunOutcome::Failed(why),
            Err(e) => RunOutcome::Failed(e.to_string()),
        },
    };

    let (kind, task_id, message) = match &outcome {
        RunOutcome::Started(task) => ("started", Some(task.id.clone()), None),
        RunOutcome::Skipped { running_task_id } => (
            "skipped",
            running_task_id.clone(),
            Some("The previous run was still going".to_string()),
        ),
        RunOutcome::Failed(e) => ("failed", None, Some(e.clone())),
    };
    sqlx::query(
        "INSERT INTO cron_job_runs (job_id, trigger, outcome, task_id, message) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(job.id)
    .bind(trigger.as_str())
    .bind(kind)
    .bind(&task_id)
    .bind(&message)
    .execute(db)
    .await?;

    match &outcome {
        RunOutcome::Started(task) => tracing::info!(
            "Cron: job '{}' (id={}) started task {}",
            job.name,
            job.id,
            task.id
        ),
        RunOutcome::Skipped { running_task_id } => tracing::info!(
            "Cron: job '{}' (id={}) skipped, task {} is still running",
            job.name,
            job.id,
            running_task_id.as_deref().unwrap_or("?")
        ),
        RunOutcome::Failed(e) => tracing::error!(
            "Cron: job '{}' (id={}) could not start a task: {e}",
            job.name,
            job.id
        ),
    }
    Ok(outcome)
}

// ── Daemon ──

pub async fn start_cron_daemon(config: Arc<Config>, db: PgPool, task_channels: TaskChannels) {
    if !config.cron_enabled {
        tracing::info!("Cron daemon disabled (CRON_ENABLED=false)");
        return;
    }
    tracing::info!("Starting cron daemon");
    tokio::spawn(async move {
        loop {
            if let Err(e) = run_due_jobs(&config, &db, &task_channels).await {
                tracing::error!("Cron cycle failed: {e}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(TICK_SECS)).await;
        }
    });
}

/// Fire each enabled job whose time has come. Ticks missed while the dashboard was down
/// fire once, not once each.
pub async fn run_due_jobs(
    config: &Arc<Config>,
    db: &PgPool,
    task_channels: &TaskChannels,
) -> Result<(), AppError> {
    let due: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, schedule FROM cron_jobs WHERE enabled AND next_run_at <= NOW() \
         ORDER BY next_run_at",
    )
    .fetch_all(db)
    .await?;

    for (id, schedule) in due {
        let next = Schedule::parse(&schedule)
            .ok()
            .and_then(|s| s.next_after(Utc::now()));
        if next.is_none() {
            tracing::error!("Cron: job {id} has schedule '{schedule}', which never runs");
        }
        // Moving next_run_at claims the tick: another dashboard that read the same row finds
        // it in the future and leaves it.
        let claimed = sqlx::query_as::<_, CronJob>(&format!(
            "UPDATE cron_jobs j SET next_run_at = $2::timestamptz \
             WHERE id = $1 AND enabled AND next_run_at <= NOW() RETURNING {JOB_COLUMNS}"
        ))
        .bind(id)
        .bind(next.map(sql_time))
        .fetch_optional(db)
        .await?;
        if let Some(job) = claimed {
            start_run(config, db, task_channels, &job, Trigger::Schedule).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn next(expr: &str, after: &str) -> String {
        Schedule::parse(expr)
            .unwrap()
            .next_after(at(after))
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "never".into())
    }

    #[test]
    fn every_minute_is_the_next_whole_minute() {
        assert_eq!(
            next("* * * * *", "2026-12-15T10:00:00Z"),
            "2026-12-15T10:01:00+00:00"
        );
        assert_eq!(
            next("* * * * *", "2026-12-15T10:00:59Z"),
            "2026-12-15T10:01:00+00:00"
        );
    }

    #[test]
    fn steps_ranges_and_lists() {
        assert_eq!(
            next("*/15 * * * *", "2026-12-15T10:07:00Z"),
            "2026-12-15T10:15:00+00:00"
        );
        assert_eq!(
            next("*/15 * * * *", "2026-12-15T10:45:00Z"),
            "2026-12-15T11:00:00+00:00"
        );
        assert_eq!(
            next("5/20 * * * *", "2026-12-15T10:30:00Z"),
            "2026-12-15T10:45:00+00:00"
        );
        assert_eq!(
            next("0 9-17/4 * * *", "2026-12-15T10:00:00Z"),
            "2026-12-15T13:00:00+00:00"
        );
        assert_eq!(
            next("0,30 8,20 * * *", "2026-12-15T08:30:00Z"),
            "2026-12-15T20:00:00+00:00"
        );
    }

    #[test]
    fn rolls_over_days_months_and_years() {
        assert_eq!(
            next("0 9 * * *", "2026-12-15T09:00:00Z"),
            "2026-12-16T09:00:00+00:00"
        );
        assert_eq!(
            next("0 0 1 * *", "2026-12-15T00:00:00Z"),
            "2027-01-01T00:00:00+00:00"
        );
        assert_eq!(
            next("0 0 31 * *", "2027-01-31T00:00:00Z"),
            "2027-03-31T00:00:00+00:00"
        );
        assert_eq!(
            next("0 0 29 2 *", "2026-12-15T00:00:00Z"),
            "2028-02-29T00:00:00+00:00"
        );
    }

    #[test]
    fn day_of_week() {
        // 2026-12-15 is a Tuesday
        assert_eq!(
            next("0 9 * * 1-5", "2026-12-18T10:00:00Z"),
            "2026-12-21T09:00:00+00:00"
        );
        assert_eq!(
            next("0 0 * * 0", "2026-12-15T00:00:00Z"),
            "2026-12-20T00:00:00+00:00"
        );
        assert_eq!(
            next("0 0 * * 7", "2026-12-15T00:00:00Z"),
            "2026-12-20T00:00:00+00:00"
        );
    }

    #[test]
    fn both_day_fields_restricted_means_either() {
        // The 1st of the month or a Monday, whichever comes first
        assert_eq!(
            next("0 0 1 * 1", "2026-12-15T00:00:00Z"),
            "2026-12-21T00:00:00+00:00"
        );
        assert_eq!(
            next("0 0 1 * 1", "2026-12-28T00:00:00Z"),
            "2027-01-01T00:00:00+00:00"
        );
        // A `*` day field means both must match
        assert_eq!(
            next("0 0 */2 * 1", "2026-12-15T00:00:00Z"),
            "2026-12-21T00:00:00+00:00"
        );
    }

    #[test]
    fn impossible_dates_never_run() {
        assert_eq!(next("0 0 30 2 *", "2026-12-15T00:00:00Z"), "never");
        assert!(validate_schedule("0 0 31 4 *").is_err());
    }

    #[test]
    fn rejects_malformed_expressions() {
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "a * * * *",
            "1,,2 * * * *",
            "-1 * * * *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "accepted '{bad}'");
        }
    }
}
