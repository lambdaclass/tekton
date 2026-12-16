use serde::{Deserialize, Serialize};

// ── Auth ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String, // github_login
    pub name: String,
    pub role: String,
    pub exp: usize,
}

#[derive(Debug, Serialize)]
pub struct UserInfo {
    pub login: String,
    pub name: String,
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub struct SetUserRoleRequest {
    pub role: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SecretEntry {
    pub id: i64,
    pub repo: String,
    pub name: String,
    pub created_by: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateSecretRequest {
    pub repo: String,
    pub name: String,
    pub value: String,
}

#[derive(Debug, Deserialize)]
pub struct GitHubTokenResponse {
    pub access_token: String,
}

#[derive(Debug, Deserialize)]
pub struct GitHubUserInfo {
    pub login: String,
    pub name: Option<String>,
    pub email: Option<String>,
}

// ── Previews ──

#[derive(Debug, Serialize, Clone)]
pub struct Preview {
    pub slug: String,
    pub repo: String,
    pub branch: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct CreatePreviewRequest {
    pub repo: String,
    pub branch: String,
    pub slug: Option<String>,
}

// ── Tasks ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct Task {
    pub id: String,
    pub prompt: String,
    pub repo: String,
    pub base_branch: String,
    pub branch_name: Option<String>,
    pub agent_name: Option<String>,
    pub status: String,
    pub preview_slug: Option<String>,
    pub preview_url: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub parent_task_id: Option<String>,
    pub created_by: Option<String>,
    pub screenshot_url: Option<String>,
    pub image_url: Option<String>,
    pub total_input_tokens: Option<i64>,
    pub total_output_tokens: Option<i64>,
    pub total_cost_usd: Option<f64>,
    pub name: Option<String>,
    pub pr_url: Option<String>,
    pub pr_number: Option<i32>,
    pub compute_seconds: Option<i32>,
    pub intake_issue_id: Option<i64>,
    pub source_type: Option<String>,
    /// The agent CLI: `claude`, `maki` or `omp` (runtime.rs)
    pub agent_runtime: String,
    /// The agent source it runs with (agent_sources.rs); `None` runs Claude Code on the
    /// creator's or the global settings
    pub agent_source_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateTaskRequest {
    pub prompt: String,
    pub repo: String,
    pub base_branch: Option<String>,
    pub parent_task_id: Option<String>,
    pub image_urls: Option<Vec<String>>,
    pub custom_branch_name: Option<String>,
    /// The agent source to run with (agent_sources.rs); missing runs Claude Code on the
    /// creator's or the global settings
    pub agent_source_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateTaskNameRequest {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct LinkPrRequest {
    pub pr_url: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TaskLog {
    pub id: i64,
    pub task_id: String,
    pub timestamp: String,
    pub line: String,
}

// ── Task Messages ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct TaskMessage {
    pub id: i64,
    pub task_id: String,
    pub sender: String,
    pub content: String,
    pub created_at: String,
    pub image_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SendMessageRequest {
    pub content: String,
    pub image_urls: Option<Vec<String>>,
}

// ── Task Actions ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct TaskAction {
    pub id: i64,
    pub task_id: String,
    pub action_type: String,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    pub summary: Option<String>,
    pub created_at: String,
}

// ── Query params ──

/// What started a task: `manual`, `intake` or `cron`, or one intake source or cron job by
/// its id (`intake:3`, `cron:7`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub enum TaskSource {
    /// A person, or an agent splitting off a subtask
    Manual,
    Intake(Option<i64>),
    Cron(Option<i64>),
}

impl TryFrom<String> for TaskSource {
    type Error = String;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        let (kind, id) = match s.split_once(':') {
            Some((kind, id)) => (kind, Some(id.parse().ok())),
            None => (s.as_str(), None),
        };
        match (kind, id) {
            ("manual", None) => Ok(Self::Manual),
            ("intake", None) => Ok(Self::Intake(None)),
            ("cron", None) => Ok(Self::Cron(None)),
            ("intake", Some(Some(id))) => Ok(Self::Intake(Some(id))),
            ("cron", Some(Some(id))) => Ok(Self::Cron(Some(id))),
            _ => Err(format!(
                "unknown source '{s}', expected manual, intake, cron, intake:<id> or cron:<id>"
            )),
        }
    }
}

/// An intake source or cron job the task list can be filtered by.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TaskSourceChoice {
    /// `intake` or `cron`
    pub kind: String,
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct ListTasksQuery {
    pub status: Option<String>,
    pub source: Option<TaskSource>,
    pub repo: Option<String>,
    pub created_by: Option<String>,
    pub search: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct ListMessagesQuery {
    pub limit: Option<i64>,
    pub before_id: Option<i64>,
}

// ── Repo Policies ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct RepoPolicy {
    pub id: i64,
    pub repo: String,
    pub protected_branches: Vec<String>,
    pub allowed_tools: Option<serde_json::Value>,
    pub network_egress: Option<serde_json::Value>,
    pub max_cost_usd: Option<f64>,
    pub require_approval_above_usd: Option<f64>,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateRepoPolicyRequest {
    pub repo: String,
    pub protected_branches: Option<Vec<String>>,
    pub allowed_tools: Option<serde_json::Value>,
    pub network_egress: Option<serde_json::Value>,
    pub max_cost_usd: Option<f64>,
    pub require_approval_above_usd: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRepoPolicyRequest {
    pub protected_branches: Option<Vec<String>>,
    pub allowed_tools: Option<serde_json::Value>,
    pub network_egress: Option<serde_json::Value>,
    pub max_cost_usd: Option<f64>,
    pub require_approval_above_usd: Option<f64>,
}

// ── Org Policies ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct OrgPolicy {
    pub id: i64,
    pub org: String,
    pub protected_branches: Vec<String>,
    pub allowed_tools: Option<serde_json::Value>,
    pub network_egress: Option<serde_json::Value>,
    pub max_cost_usd: Option<f64>,
    pub require_approval_above_usd: Option<f64>,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateOrgPolicyRequest {
    pub org: String,
    pub protected_branches: Option<Vec<String>>,
    pub allowed_tools: Option<serde_json::Value>,
    pub network_egress: Option<serde_json::Value>,
    pub max_cost_usd: Option<f64>,
    pub require_approval_above_usd: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateOrgPolicyRequest {
    pub protected_branches: Option<Vec<String>>,
    pub allowed_tools: Option<serde_json::Value>,
    pub network_egress: Option<serde_json::Value>,
    pub max_cost_usd: Option<f64>,
    pub require_approval_above_usd: Option<f64>,
}

// ── Cost & Budgets ──

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct CostSummaryRow {
    pub group_key: String,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_compute_seconds: i64,
    pub cost_usd: f64,
}

#[derive(Debug, Deserialize)]
pub struct CostByQuery {
    pub period: Option<String>,
    pub days: Option<i32>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct DailyCostRow {
    pub day: String,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_compute_seconds: i64,
    pub cost_usd: f64,
    pub task_count: i64,
}

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct Budget {
    pub id: i64,
    pub scope: String,
    pub scope_type: String,
    pub monthly_limit_usd: f64,
    pub alert_threshold_pct: i32,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateBudgetRequest {
    pub scope: String,
    pub scope_type: String,
    pub monthly_limit_usd: f64,
    pub alert_threshold_pct: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateBudgetRequest {
    pub monthly_limit_usd: Option<f64>,
    pub alert_threshold_pct: Option<i32>,
}

// ── Audit Log ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct AuditLogEntry {
    pub id: i64,
    pub event_type: String,
    pub actor: String,
    pub target: Option<String>,
    pub detail: Option<serde_json::Value>,
    pub ip_address: Option<String>,
    pub created_at: String,
}

// ── Paginated response ──

#[derive(Debug, Serialize)]
pub struct PaginatedTasks {
    pub tasks: Vec<Task>,
    pub total: i64,
    pub page: u32,
    pub per_page: u32,
}

// ── Intake Sources ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct IntakeSource {
    pub id: i64,
    pub name: String,
    pub provider: String,
    pub enabled: bool,
    pub config: serde_json::Value,
    pub target_repo: String,
    pub target_base_branch: String,
    pub label_filter: Vec<String>,
    pub prompt_template: Option<String>,
    pub run_as_user: String,
    pub poll_interval_secs: i32,
    pub max_concurrent_tasks: i32,
    pub max_tasks_per_poll: i32,
    /// New issues go straight to pending instead of the backlog
    pub auto_launch: bool,
    /// The agent may close an issue that needs no change, with its reason as a comment
    pub allow_close_issue: bool,
    /// The agent source its tasks run with; `None` is the global key with Claude Code
    pub agent_source_id: Option<i64>,
    pub slack_channel_id: Option<String>,
    pub has_slack_token: bool,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateIntakeSourceRequest {
    pub name: String,
    pub provider: String,
    pub config: Option<serde_json::Value>,
    pub target_repo: String,
    pub target_base_branch: Option<String>,
    pub label_filter: Option<Vec<String>>,
    pub prompt_template: Option<String>,
    pub run_as_user: String,
    pub poll_interval_secs: Option<i32>,
    pub max_concurrent_tasks: Option<i32>,
    pub max_tasks_per_poll: Option<i32>,
    pub auto_launch: Option<bool>,
    pub allow_close_issue: Option<bool>,
    /// The agent source its tasks run with; missing runs them on the global key
    pub agent_source_id: Option<i64>,
    /// Empty or missing leaves Slack off for the source
    pub slack_channel_id: Option<String>,
    /// Write-only; required with a channel, and rejected without one
    pub slack_bot_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateIntakeSourceRequest {
    pub name: Option<String>,
    pub provider: Option<String>,
    pub config: Option<serde_json::Value>,
    pub target_repo: Option<String>,
    pub target_base_branch: Option<String>,
    pub label_filter: Option<Vec<String>>,
    pub prompt_template: Option<String>,
    pub run_as_user: Option<String>,
    pub poll_interval_secs: Option<i32>,
    pub max_concurrent_tasks: Option<i32>,
    pub max_tasks_per_poll: Option<i32>,
    pub auto_launch: Option<bool>,
    pub allow_close_issue: Option<bool>,
    /// Missing keeps the current agent source; 0 goes back to the global key with Claude Code
    pub agent_source_id: Option<i64>,
    /// Missing keeps the current channel; empty turns Slack off for the
    /// source and drops its token
    pub slack_channel_id: Option<String>,
    /// Write-only; empty or missing keeps the stored token
    pub slack_bot_token: Option<String>,
}

// ── Intake Issues ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct IntakeIssue {
    pub id: i64,
    pub source_id: i64,
    pub external_id: String,
    pub external_url: Option<String>,
    pub external_title: String,
    pub external_body: Option<String>,
    pub external_labels: Vec<String>,
    pub external_updated_at: Option<String>,
    pub task_id: Option<String>,
    pub status: String,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// ── Intake Issue (with joined fields for Kanban board) ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct IntakeIssueWithDetails {
    pub id: i64,
    pub source_id: i64,
    pub external_id: String,
    pub external_url: Option<String>,
    pub external_title: String,
    pub external_body: Option<String>,
    pub external_labels: Vec<String>,
    pub external_updated_at: Option<String>,
    pub task_id: Option<String>,
    pub status: String,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub source_name: String,
    pub source_repo: String,
    pub task_status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateIntakeIssueStatusRequest {
    pub status: String,
}

// ── Intake Poll Log ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct IntakePollLog {
    pub id: i64,
    pub source_id: i64,
    pub polled_at: String,
    pub issues_found: i32,
    pub issues_created: i32,
    pub issues_skipped: i32,
    pub error_message: Option<String>,
    pub duration_ms: Option<i32>,
}

// ── Sentry Sources ──

/// Never carries the auth token; `has_token` only says whether one is stored.
#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct SentrySource {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub sentry_org: String,
    pub sentry_projects: Vec<String>,
    pub environments: Vec<String>,
    pub has_token: bool,
    pub target_repo: String,
    pub labels: Vec<String>,
    pub run_as_user: String,
    pub last_polled_at: Option<String>,
    pub last_error: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateSentrySourceRequest {
    pub name: String,
    pub sentry_org: String,
    pub sentry_projects: Vec<String>,
    pub environments: Option<Vec<String>>,
    pub auth_token: String,
    pub target_repo: String,
    pub labels: Option<Vec<String>>,
    pub run_as_user: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateSentrySourceRequest {
    pub name: Option<String>,
    pub sentry_org: Option<String>,
    pub sentry_projects: Option<Vec<String>>,
    pub environments: Option<Vec<String>>,
    /// Empty or absent keeps the stored token
    pub auth_token: Option<String>,
    pub target_repo: Option<String>,
    pub labels: Option<Vec<String>>,
    pub run_as_user: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct SentryIssue {
    pub id: i64,
    pub source_id: i64,
    pub sentry_issue_id: String,
    pub sentry_short_id: String,
    pub sentry_url: String,
    pub title: String,
    pub github_issue_number: i32,
    pub github_issue_url: String,
    pub created_at: String,
}

// ── Cron Jobs ──

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct CronJob {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    /// Five-field cron expression, in UTC (cron.rs)
    pub schedule: String,
    pub prompt: String,
    pub target_repo: String,
    pub target_base_branch: String,
    pub run_as_user: String,
    /// The agent source its tasks run with; `None` is the global key with Claude Code
    pub agent_source_id: Option<i64>,
    /// Whether its runs may read and push to the open PRs of its earlier runs (shared_prs.rs)
    pub shared_prs: bool,
    /// `None` while the job is disabled
    pub next_run_at: Option<String>,
    /// The run still going, if any: while there is one, ticks are skipped
    pub active_task_id: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Creates a job, or replaces every field of one.
#[derive(Debug, Deserialize)]
pub struct CronJobRequest {
    pub name: String,
    pub schedule: String,
    pub prompt: String,
    pub target_repo: String,
    pub target_base_branch: Option<String>,
    pub run_as_user: String,
    pub agent_source_id: Option<i64>,
    #[serde(default)]
    pub shared_prs: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, sqlx::FromRow)]
pub struct CronJobRun {
    pub id: i64,
    pub job_id: i64,
    /// `schedule` or `manual`
    pub trigger: String,
    /// `started`, `skipped` (a run was still going) or `failed` (the task couldn't start)
    pub outcome: String,
    pub task_id: Option<String>,
    pub task_name: Option<String>,
    pub task_status: Option<String>,
    pub pr_url: Option<String>,
    pub message: Option<String>,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_source_parsing() {
        let parse = |s: &str| TaskSource::try_from(s.to_string());
        assert_eq!(parse("manual"), Ok(TaskSource::Manual));
        assert_eq!(parse("intake"), Ok(TaskSource::Intake(None)));
        assert_eq!(parse("cron"), Ok(TaskSource::Cron(None)));
        assert_eq!(parse("intake:3"), Ok(TaskSource::Intake(Some(3))));
        assert_eq!(parse("cron:7"), Ok(TaskSource::Cron(Some(7))));
        for bad in [
            "",
            "nope",
            "manual:1",
            "cron:",
            "cron:x",
            "cron:1:2",
            "intake:1 OR 1=1",
        ] {
            assert!(parse(bad).is_err(), "accepted '{bad}'");
        }
    }
}
