use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

pub async fn init_pool(database_url: &str, secrets_key: &str) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(database_url)
        .await?;

    run_migrations(&pool).await?;
    encrypt_legacy_github_tokens(&pool, secrets_key).await?;
    Ok(pool)
}

/// Moves plaintext `users.github_token` values into `github_token_encrypted`.
/// Each row is one conditional UPDATE, so an interrupted run leaves every row
/// either done or untouched, and the next start picks up the rest. Once done,
/// no row has a plaintext token and this is a no-op.
async fn encrypt_legacy_github_tokens(pool: &PgPool, key: &str) -> anyhow::Result<()> {
    sqlx::query("UPDATE users SET github_token = NULL WHERE github_token = ''")
        .execute(pool)
        .await?;

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT github_login, github_token FROM users WHERE github_token IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;

    for (login, token) in &rows {
        let encrypted = crate::secrets::encrypt_secret(key, token)
            .map_err(|e| anyhow::anyhow!("encrypting GitHub token for {login}: {e}"))?;
        // Matching on the old value never clobbers a token written meanwhile.
        sqlx::query(
            "UPDATE users SET github_token_encrypted = $1, github_token = NULL
             WHERE github_login = $2 AND github_token = $3",
        )
        .bind(&encrypted)
        .bind(login)
        .bind(token)
        .execute(pool)
        .await?;
    }
    if rows.is_empty() {
        return Ok(());
    }
    tracing::info!("Encrypted {} stored GitHub token(s)", rows.len());

    // An UPDATE leaves the old row version, plaintext token included, in the
    // table file until the space is reused. VACUUM FULL rewrites the table
    // without them. It can't run in a transaction, hence raw_sql (simple
    // protocol). Failing it doesn't undo the encryption, so it isn't fatal.
    match sqlx::raw_sql("VACUUM FULL users").execute(pool).await {
        Ok(_) => tracing::info!("Rewrote the users table to drop plaintext row versions"),
        Err(e) => tracing::warn!(
            "VACUUM FULL users failed ({e}); run it by hand to drop the plaintext row versions"
        ),
    }
    Ok(())
}

async fn run_migrations(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS tasks (
            id TEXT PRIMARY KEY,
            prompt TEXT NOT NULL,
            repo TEXT NOT NULL,
            base_branch TEXT NOT NULL DEFAULT 'main',
            branch_name TEXT,
            agent_name TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            preview_slug TEXT,
            preview_url TEXT,
            error_message TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            parent_task_id TEXT,
            created_by TEXT,
            screenshot_url TEXT,
            image_url TEXT,
            total_input_tokens BIGINT DEFAULT 0,
            total_output_tokens BIGINT DEFAULT 0
        )",
    )
    .execute(pool)
    .await?;

    // Add new columns to existing tasks table if they don't exist (for upgrades)
    for col_sql in &[
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS parent_task_id TEXT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS created_by TEXT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS screenshot_url TEXT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS image_url TEXT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS total_input_tokens BIGINT DEFAULT 0",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS total_output_tokens BIGINT DEFAULT 0",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS name TEXT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS pr_url TEXT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS pr_number INTEGER",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS total_cost_usd DOUBLE PRECISION DEFAULT 0",
    ] {
        let _ = sqlx::query(col_sql).execute(pool).await;
    }

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS task_logs (
            id BIGSERIAL PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES tasks(id),
            timestamp TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            line TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS task_messages (
            id BIGSERIAL PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES tasks(id),
            sender TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            image_url TEXT
        )",
    )
    .execute(pool)
    .await?;

    // Add new columns to task_messages if they don't exist (for upgrades)
    for col_sql in &["ALTER TABLE task_messages ADD COLUMN IF NOT EXISTS image_url TEXT"] {
        let _ = sqlx::query(col_sql).execute(pool).await;
    }

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS users (
            github_login TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            email TEXT,
            github_token TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS task_actions (
            id BIGSERIAL PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES tasks(id),
            action_type TEXT NOT NULL,
            tool_name TEXT,
            tool_input JSONB,
            summary TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS task_state_transitions (
            id BIGSERIAL PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES tasks(id),
            from_status TEXT,
            to_status TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // Add role column to users table
    let _ = sqlx::query(
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS role TEXT NOT NULL DEFAULT 'member'",
    )
    .execute(pool)
    .await;

    // GitHub tokens are stored encrypted. The plaintext column is emptied at
    // startup (see encrypt_legacy_github_tokens) and can be dropped in a later release.
    sqlx::query("ALTER TABLE users ADD COLUMN IF NOT EXISTS github_token_encrypted TEXT")
        .execute(pool)
        .await?;
    // Fails once github_token is dropped, which is fine.
    let _ = sqlx::query("ALTER TABLE users ALTER COLUMN github_token DROP NOT NULL")
        .execute(pool)
        .await;

    // Ensure at least one admin exists — promote the earliest user if none
    let admin_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users WHERE role = 'admin'")
        .fetch_one(pool)
        .await?;
    if admin_count.0 == 0 {
        let _ = sqlx::query(
            "UPDATE users SET role = 'admin' WHERE github_login = (SELECT github_login FROM users ORDER BY created_at ASC LIMIT 1)",
        )
        .execute(pool)
        .await;
    }

    // Create user_repo_permissions table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS user_repo_permissions (
            github_login TEXT NOT NULL REFERENCES users(github_login),
            repo TEXT NOT NULL,
            PRIMARY KEY (github_login, repo)
        )",
    )
    .execute(pool)
    .await?;

    // Create secrets table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS secrets (
            id BIGSERIAL PRIMARY KEY,
            repo TEXT NOT NULL,
            name TEXT NOT NULL,
            encrypted_value TEXT NOT NULL,
            created_by TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            UNIQUE(repo, name)
        )",
    )
    .execute(pool)
    .await?;

    // Add ssh_public_key column to users table
    let _ = sqlx::query("ALTER TABLE users ADD COLUMN IF NOT EXISTS ssh_public_key TEXT")
        .execute(pool)
        .await;

    // Create repo_policies table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS repo_policies (
            id BIGSERIAL PRIMARY KEY,
            repo TEXT NOT NULL UNIQUE,
            protected_branches TEXT[] NOT NULL DEFAULT '{main,master}',
            allowed_tools JSONB,
            network_egress JSONB,
            max_cost_usd DOUBLE PRECISION,
            require_approval_above_usd DOUBLE PRECISION,
            created_by TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // Create org_policies table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS org_policies (
            id BIGSERIAL PRIMARY KEY,
            org TEXT NOT NULL UNIQUE,
            protected_branches TEXT[] NOT NULL DEFAULT '{main,master}',
            allowed_tools JSONB,
            network_egress JSONB,
            max_cost_usd DOUBLE PRECISION,
            require_approval_above_usd DOUBLE PRECISION,
            created_by TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // Add AI provider columns to users table
    for col_sql in &[
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS ai_provider TEXT",
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS ai_api_key_encrypted TEXT",
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS ai_model TEXT",
    ] {
        let _ = sqlx::query(col_sql).execute(pool).await;
    }

    // Create audit_log table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS audit_log (
            id BIGSERIAL PRIMARY KEY,
            event_type TEXT NOT NULL,
            actor TEXT NOT NULL,
            target TEXT,
            detail JSONB,
            ip_address TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // Indexes for audit_log queries
    let _ = sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_audit_log_event_type_created \
         ON audit_log (event_type, created_at)",
    )
    .execute(pool)
    .await;
    let _ = sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_audit_log_actor_created \
         ON audit_log (actor, created_at)",
    )
    .execute(pool)
    .await;

    // Add compute_seconds column to tasks table
    let _ = sqlx::query("ALTER TABLE tasks ADD COLUMN IF NOT EXISTS compute_seconds INTEGER")
        .execute(pool)
        .await;

    // Create preview_settings table (singleton – read by `preview sleep-idle`)
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS preview_settings (
            id INTEGER PRIMARY KEY DEFAULT 1 CHECK (id = 1),
            idle_timeout_minutes INTEGER,
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_by TEXT
        )",
    )
    .execute(pool)
    .await?;

    // Create global_ai_config table (singleton – stores org-wide fallback AI key)
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS global_ai_config (
            id INTEGER PRIMARY KEY DEFAULT 1 CHECK (id = 1),
            ai_provider TEXT NOT NULL,
            ai_api_key_encrypted TEXT NOT NULL,
            ai_model TEXT,
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_by TEXT
        )",
    )
    .execute(pool)
    .await?;

    // Create budgets table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS budgets (
            id BIGSERIAL PRIMARY KEY,
            scope TEXT NOT NULL,
            scope_type TEXT NOT NULL CHECK (scope_type IN ('user', 'org')),
            monthly_limit_usd DOUBLE PRECISION NOT NULL,
            alert_threshold_pct INTEGER NOT NULL DEFAULT 80,
            created_by TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            UNIQUE(scope, scope_type)
        )",
    )
    .execute(pool)
    .await?;

    // Add intake columns to tasks table
    for col_sql in &[
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS intake_issue_id BIGINT",
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS source_type TEXT DEFAULT 'manual'",
        // For intake tasks: who moved the issue to pending on the board, if anyone
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS requested_by TEXT",
        // Hash of the PR title and body the App last wrote (#208); NULL when it didn't open the PR
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS pr_tekton_hash TEXT",
        // The agent CLI the task runs on (runtime.rs)
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS agent_runtime TEXT NOT NULL DEFAULT 'claude'",
        // The agent source it runs with, if any (agent_sources.rs). No foreign key: a task
        // whose source was deleted says so instead of quietly running on the default.
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS agent_source_id BIGINT",
    ] {
        let _ = sqlx::query(col_sql).execute(pool).await;
    }

    // Agent sources: a harness plus the endpoint, model and key it runs on (agent_sources.rs)
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS agent_sources (
            id BIGSERIAL PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            harness TEXT NOT NULL,
            provider TEXT NOT NULL,
            base_url TEXT,
            model TEXT,
            context_window INTEGER,
            api_key_encrypted TEXT NOT NULL,
            created_by TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // Create intake_sources table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS intake_sources (
            id BIGSERIAL PRIMARY KEY,
            name TEXT NOT NULL,
            provider TEXT NOT NULL,
            enabled BOOLEAN NOT NULL DEFAULT true,
            config JSONB NOT NULL DEFAULT '{}',
            api_token_encrypted TEXT,
            target_repo TEXT NOT NULL,
            target_base_branch TEXT NOT NULL DEFAULT 'main',
            label_filter TEXT[] NOT NULL DEFAULT '{}',
            prompt_template TEXT,
            run_as_user TEXT NOT NULL,
            poll_interval_secs INTEGER NOT NULL DEFAULT 300,
            max_concurrent_tasks INTEGER NOT NULL DEFAULT 3,
            max_tasks_per_poll INTEGER NOT NULL DEFAULT 5,
            auto_create_pr BOOLEAN NOT NULL DEFAULT false,
            created_by TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // Create intake_issues table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS intake_issues (
            id BIGSERIAL PRIMARY KEY,
            source_id BIGINT NOT NULL REFERENCES intake_sources(id) ON DELETE CASCADE,
            external_id TEXT NOT NULL,
            external_url TEXT,
            external_title TEXT NOT NULL,
            external_body TEXT,
            external_labels TEXT[] NOT NULL DEFAULT '{}',
            external_updated_at TIMESTAMPTZ,
            task_id TEXT REFERENCES tasks(id),
            status TEXT NOT NULL DEFAULT 'backlog',
            error_message TEXT,
            prompt TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            UNIQUE(source_id, external_id)
        )",
    )
    .execute(pool)
    .await?;

    // Make api_token_encrypted nullable for existing installs (token now comes from users table)
    let _ =
        sqlx::query("ALTER TABLE intake_sources ALTER COLUMN api_token_encrypted DROP NOT NULL")
            .execute(pool)
            .await;

    // auto_create_pr is no longer read or written: intake tasks always push their changes
    // and open a PR. The column can be dropped in a later release.
    let _ = sqlx::query("ALTER TABLE intake_sources ALTER COLUMN auto_create_pr SET DEFAULT true")
        .execute(pool)
        .await;

    // Add prompt column and migrate status defaults for existing installs
    for col_sql in &[
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS prompt TEXT",
        "ALTER TABLE intake_issues ALTER COLUMN status SET DEFAULT 'backlog'",
    ] {
        let _ = sqlx::query(col_sql).execute(pool).await;
    }
    // Slack notifications: a source posts to one channel with its own bot token;
    // each issue remembers its thread and what was last announced there
    for col_sql in &[
        "ALTER TABLE intake_sources ADD COLUMN IF NOT EXISTS slack_channel_id TEXT",
        "ALTER TABLE intake_sources ADD COLUMN IF NOT EXISTS slack_bot_token_encrypted TEXT",
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS slack_channel TEXT",
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS slack_thread_ts TEXT",
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS slack_notified_task_id TEXT",
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS slack_notified_status TEXT",
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS slack_notified_pr_url TEXT",
        // The admin who last moved the issue to pending on the board
        "ALTER TABLE intake_issues ADD COLUMN IF NOT EXISTS promoted_by TEXT",
        // New issues go straight to pending instead of waiting in the backlog
        "ALTER TABLE intake_sources ADD COLUMN IF NOT EXISTS auto_launch BOOLEAN NOT NULL DEFAULT false",
        // The agent may close an issue that needs no change (#208); off unless an admin opts in
        "ALTER TABLE intake_sources ADD COLUMN IF NOT EXISTS allow_close_issue BOOLEAN NOT NULL DEFAULT false",
        // The agent source its tasks run with; NULL is the global key with Claude Code
        "ALTER TABLE intake_sources ADD COLUMN IF NOT EXISTS agent_source_id BIGINT \
         REFERENCES agent_sources(id) ON DELETE SET NULL",
    ] {
        sqlx::query(col_sql).execute(pool).await?;
    }

    // Create intake_poll_log table
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS intake_poll_log (
            id BIGSERIAL PRIMARY KEY,
            source_id BIGINT NOT NULL REFERENCES intake_sources(id) ON DELETE CASCADE,
            polled_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            issues_found INTEGER NOT NULL DEFAULT 0,
            issues_created INTEGER NOT NULL DEFAULT 0,
            issues_skipped INTEGER NOT NULL DEFAULT 0,
            error_message TEXT,
            duration_ms INTEGER
        )",
    )
    .execute(pool)
    .await?;

    // Create sentry_sources table: Sentry projects polled to open GitHub issues
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS sentry_sources (
            id BIGSERIAL PRIMARY KEY,
            name TEXT NOT NULL,
            enabled BOOLEAN NOT NULL DEFAULT true,
            sentry_org TEXT NOT NULL,
            sentry_projects TEXT[] NOT NULL DEFAULT '{}',
            environments TEXT[] NOT NULL DEFAULT '{production}',
            auth_token_encrypted TEXT NOT NULL,
            target_repo TEXT NOT NULL,
            labels TEXT[] NOT NULL DEFAULT '{Sentry Alert}',
            run_as_user TEXT NOT NULL,
            last_polled_at TIMESTAMPTZ,
            last_error TEXT,
            created_by TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // One row per Sentry issue that already has a GitHub issue; the UNIQUE
    // constraint is what keeps a Sentry issue from being filed twice
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS sentry_issues (
            id BIGSERIAL PRIMARY KEY,
            source_id BIGINT NOT NULL REFERENCES sentry_sources(id) ON DELETE CASCADE,
            sentry_issue_id TEXT NOT NULL,
            sentry_short_id TEXT NOT NULL,
            sentry_url TEXT NOT NULL,
            title TEXT NOT NULL,
            github_issue_number INTEGER NOT NULL,
            github_issue_url TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            UNIQUE(source_id, sentry_issue_id)
        )",
    )
    .execute(pool)
    .await?;

    // Cron jobs: a schedule that starts a task with a fixed prompt (cron.rs). Times are UTC.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS cron_jobs (
            id BIGSERIAL PRIMARY KEY,
            name TEXT NOT NULL,
            enabled BOOLEAN NOT NULL DEFAULT true,
            schedule TEXT NOT NULL,
            prompt TEXT NOT NULL,
            target_repo TEXT NOT NULL,
            target_base_branch TEXT NOT NULL DEFAULT 'main',
            run_as_user TEXT NOT NULL,
            agent_source_id BIGINT REFERENCES agent_sources(id) ON DELETE SET NULL,
            next_run_at TIMESTAMPTZ,
            created_by TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;

    // One row per tick or Run now: the task it started, or why it didn't start one
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS cron_job_runs (
            id BIGSERIAL PRIMARY KEY,
            job_id BIGINT NOT NULL REFERENCES cron_jobs(id) ON DELETE CASCADE,
            trigger TEXT NOT NULL,
            outcome TEXT NOT NULL,
            task_id TEXT REFERENCES tasks(id),
            message TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS cron_job_runs_job ON cron_job_runs (job_id, created_at DESC)",
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "ALTER TABLE tasks ADD COLUMN IF NOT EXISTS cron_job_id BIGINT \
         REFERENCES cron_jobs(id) ON DELETE SET NULL",
    )
    .execute(pool)
    .await?;
    // Its runs may read and push to the open PRs of its earlier runs (shared_prs.rs)
    sqlx::query(
        "ALTER TABLE cron_jobs ADD COLUMN IF NOT EXISTS shared_prs BOOLEAN NOT NULL DEFAULT false",
    )
    .execute(pool)
    .await?;
    // The task working on each PR. The key is what keeps two tasks off the same one; a row
    // counts only while its task is unfinished.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS pr_holds (
            repo TEXT NOT NULL,
            pr_number INTEGER NOT NULL,
            task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
            held_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            PRIMARY KEY (repo, pr_number)
        )",
    )
    .execute(pool)
    .await?;
    // At most one unfinished task per cron job, enforced by the database, so a tick that
    // races a Run now or another dashboard can't start a second run.
    sqlx::query(&format!(
        "CREATE UNIQUE INDEX IF NOT EXISTS {} ON tasks (cron_job_id) \
         WHERE cron_job_id IS NOT NULL AND status NOT IN ('completed', 'failed')",
        crate::cron::ONE_ACTIVE_RUN_INDEX
    ))
    .execute(pool)
    .await?;

    Ok(())
}
