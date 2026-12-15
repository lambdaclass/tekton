use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::broadcast;

use crate::config::Config;
use crate::error::AppError;
use crate::models::Preview;

/// A structured action extracted from Claude's stream-json output.
#[derive(Debug, Clone)]
pub struct RawAction {
    pub action_type: String, // "tool_use", "text", "result"
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    pub summary: Option<String>,
}

/// Token usage extracted from Claude's result event.
#[derive(Debug, Clone, Default)]
pub struct TokenUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Cost reported by the Claude CLI (from the `result` event's `total_cost_usd` field).
    pub cost_usd: f64,
}

/// Return value from Claude streaming: text output, structured actions, and token usage.
pub struct ClaudeStreamResult {
    pub text: String,
    pub actions: Vec<RawAction>,
    pub usage: TokenUsage,
}

/// The event format an agent CLI writes to stdout.
pub enum StreamFormat {
    /// Claude Code's `stream-json`, which maki writes too.
    Claude,
    /// omp's `--mode json`, translated to `stream-json` by `runtime::PiAdapter`.
    Omp,
    /// pi's `--mode json`, translated the same way.
    Pi,
}

/// Run a command and return its stdout.
async fn run_cmd(cmd: &str, args: &[&str]) -> Result<String, AppError> {
    run_cmd_with_env(cmd, args, &[]).await
}

/// Run a command with extra environment variables and return its stdout.
async fn run_cmd_with_env(
    cmd: &str,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<String, AppError> {
    tracing::info!("Running: {cmd} {}", args.join(" "));
    let output = Command::new(cmd)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to execute {cmd}: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::error!("{cmd} failed: {stderr}");
        return Err(AppError::Internal(format!("{cmd} failed: {stderr}")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// How long a streamed command's process group gets to exit after SIGTERM before it is
/// SIGKILLed. `su` (inside `nixos-container run`) waits 2s before SIGKILLing its child.
const STREAM_KILL_GRACE: Duration = Duration::from_secs(5);

/// Owns a child spawned as a process-group leader and, unless the child has already been
/// reaped, kills the whole group when dropped.
///
/// Killing only the child is not enough: `preview logs --follow` is bash → `nixos-container
/// run` → nsenter → su → journalctl, and an orphaned journalctl keeps the preview's container
/// from shutting down cleanly (#201). `su -c` moves journalctl into a new session, out of
/// the group, but su's parent stays in the group and kills journalctl when it gets SIGTERM.
struct ProcessGroupGuard {
    child: Option<Child>,
}

impl ProcessGroupGuard {
    fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("child is only taken on drop")
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // `id()` is None once the child has been reaped, and then its group id may be reused.
        let Some(pid) = child.id() else {
            return;
        };
        let pgid = pid as libc::pid_t;
        // SAFETY: kill(2) has no memory-safety preconditions.
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    tokio::time::sleep(STREAM_KILL_GRACE).await;
                    // The leader is reaped only by the `wait` below, so the group id is still ours.
                    // SAFETY: as above.
                    unsafe { libc::kill(-pgid, libc::SIGKILL) };
                    let _ = child.wait().await;
                });
            }
            Err(_) => {
                // SAFETY: as above.
                unsafe { libc::kill(-pgid, libc::SIGKILL) };
            }
        }
    }
}

/// Forward each line read from `reader` to `tx` until EOF or a read error.
async fn forward_lines<R: AsyncRead + Unpin>(reader: R, tx: broadcast::Sender<String>) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let _ = tx.send(line);
    }
}

/// Run a command and stream its stdout and stderr lines to a broadcast channel.
/// Returns when the command exits.
///
/// Dropping the returned future (e.g. aborting the task running it) kills the command's whole
/// process group, so long-running commands like `preview logs --follow` don't outlive it.
pub async fn run_cmd_streaming(
    cmd: &str,
    args: &[&str],
    tx: broadcast::Sender<String>,
) -> Result<(), AppError> {
    tracing::info!("Streaming: {cmd} {}", args.join(" "));
    let child = Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| AppError::Internal(format!("Failed to spawn {cmd}: {e}")))?;
    let mut guard = ProcessGroupGuard { child: Some(child) };

    let stdout = guard.child().stdout.take().unwrap();
    let stderr = guard.child().stderr.take().unwrap();

    // Read both pipes in this future rather than in spawned tasks, so that dropping it
    // also closes them.
    tokio::join!(forward_lines(stdout, tx.clone()), forward_lines(stderr, tx));

    let status = guard
        .child()
        .wait()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to wait on {cmd}: {e}")))?;

    if !status.success() {
        return Err(AppError::Internal(format!(
            "{cmd} exited with status {status}"
        )));
    }
    Ok(())
}

// ── Preview operations ──

/// Strip ANSI escape sequences from a string.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_escape = false;
    for c in s.chars() {
        if in_escape {
            if c.is_ascii_alphabetic() {
                in_escape = false;
            }
            continue;
        }
        if c == '\x1b' {
            in_escape = true;
            continue;
        }
        out.push(c);
    }
    out
}

pub async fn list_previews(config: &Config) -> Result<Vec<Preview>, AppError> {
    let output = run_cmd(&config.preview_bin, &["list"]).await?;
    let clean = strip_ansi(&output);
    parse_preview_list(&clean, &config.preview_domain)
}

fn parse_preview_list(output: &str, _domain: &str) -> Result<Vec<Preview>, AppError> {
    let mut previews = Vec::new();
    let preview_dir = "/var/lib/preview-deploys";

    for line in output.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with("SLUG")
            || line.starts_with("No active")
            || line.starts_with("---")
        {
            continue;
        }

        // Format: "SLUG                STATUS          BRANCH                          URL"
        // Columns are fixed-width, but split_whitespace works since values have no spaces
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 {
            let slug = parts[0].to_string();
            // parts[1] = status (running/stopped), parts[2] = branch, parts[3] = url
            let branch = parts[2].to_string();
            let url = parts[3].to_string();

            // Read repo and type from tracking files
            let repo = std::fs::read_to_string(format!("{preview_dir}/{slug}"))
                .ok()
                .and_then(|content| {
                    // Format: "slot host_ip local_ip repo branch"
                    content.split_whitespace().nth(3).map(String::from)
                })
                .unwrap_or_default();

            previews.push(Preview {
                slug,
                repo,
                branch,
                url,
            });
        }
    }

    Ok(previews)
}

/// `preview` reads the repo with the preview webhook's GitHub App token, on the host, so no
/// user token is passed to it (or reaches the preview container).
pub async fn create_preview(
    config: &Config,
    repo: &str,
    branch: &str,
    slug: Option<&str>,
) -> Result<String, AppError> {
    let mut args = vec!["create", repo, branch];
    if let Some(s) = slug {
        args.push("--slug");
        args.push(s);
    }
    run_cmd(&config.preview_bin, &args).await
}

pub async fn destroy_preview(config: &Config, slug: &str) -> Result<String, AppError> {
    run_cmd(&config.preview_bin, &["destroy", slug]).await
}

/// The repo a preview was created from, read from its tracking file. `None` if the slug isn't
/// one `preview create` could have made, or there's no such preview.
pub fn preview_repo(slug: &str) -> Option<String> {
    let valid = !slug.is_empty()
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return None;
    }
    let content = std::fs::read_to_string(format!("/var/lib/preview-deploys/{slug}")).ok()?;
    // Format: "slot host_ip local_ip repo branch"
    content.split_whitespace().nth(3).map(String::from)
}

pub async fn update_preview(config: &Config, slug: &str) -> Result<String, AppError> {
    run_cmd(&config.preview_bin, &["update", slug]).await
}

// ── Agent operations ──

pub async fn create_agent(config: &Config, name: &str) -> Result<String, AppError> {
    run_cmd(&config.agent_bin, &["create", name]).await
}

pub async fn destroy_agent(config: &Config, name: &str) -> Result<String, AppError> {
    // Clean up any egress rules before destroying the container
    let _ = remove_egress_rules(name).await;
    run_cmd(&config.agent_bin, &["destroy", name]).await
}

/// Apply network egress restrictions to an agent container using iptables FORWARD rules.
///
/// The rules are applied to the FORWARD chain for traffic from the container's IP.
/// We use a dedicated chain named "AGENT-{name}" for easy cleanup.
/// Always allows: DNS (53/udp, 53/tcp), traffic to host veth IP (for API access).
pub async fn apply_egress_rules(
    name: &str,
    egress_policy: &serde_json::Value,
) -> Result<(), AppError> {
    let container_ip = agent_ip(name)?;
    let host_ip = agent_host_ip(name)?;
    let chain_name = format!("AGENT-{name}");

    // Create a dedicated iptables chain for this agent
    let mut cmds = vec![
        format!("iptables -N {chain_name} 2>/dev/null || iptables -F {chain_name}"),
        // Always allow DNS
        format!("iptables -A {chain_name} -p udp --dport 53 -j ACCEPT"),
        format!("iptables -A {chain_name} -p tcp --dport 53 -j ACCEPT"),
        // Always allow traffic to the host veth IP (for dashboard API, postgres, etc.)
        format!("iptables -A {chain_name} -d {host_ip} -j ACCEPT"),
        // Always allow established/related connections
        format!("iptables -A {chain_name} -m state --state ESTABLISHED,RELATED -j ACCEPT"),
    ];

    if let Some(allow_list) = egress_policy.get("allow").and_then(|v| v.as_array()) {
        // Allow-list mode: resolve each domain and add ACCEPT rules, then DROP all else
        let domains: Vec<&str> = allow_list.iter().filter_map(|v| v.as_str()).collect();
        for domain in &domains {
            // Use the domain directly — iptables can resolve hostnames
            cmds.push(format!("iptables -A {chain_name} -d {domain} -j ACCEPT"));
        }
        // Drop everything else
        cmds.push(format!("iptables -A {chain_name} -j DROP"));
    } else if let Some(deny_list) = egress_policy.get("deny").and_then(|v| v.as_array()) {
        // Deny-list mode: block specific domains, allow everything else
        let domains: Vec<&str> = deny_list.iter().filter_map(|v| v.as_str()).collect();
        for domain in &domains {
            cmds.push(format!("iptables -A {chain_name} -d {domain} -j DROP"));
        }
        // Accept everything else (implicit by falling through to FORWARD default)
        cmds.push(format!("iptables -A {chain_name} -j ACCEPT"));
    } else {
        // No restrictions, just accept all
        cmds.push(format!("iptables -A {chain_name} -j ACCEPT"));
    }

    // Jump from FORWARD to our chain for traffic from this container
    cmds.push(format!(
        "iptables -I FORWARD -s {container_ip} -j {chain_name}"
    ));

    let script = cmds.join(" && ");
    run_cmd("bash", &["-c", &script]).await?;
    Ok(())
}

/// Remove network egress rules for an agent container.
pub async fn remove_egress_rules(name: &str) -> Result<(), AppError> {
    let container_ip = match agent_ip(name) {
        Ok(ip) => ip,
        Err(_) => return Ok(()), // Agent tracking file already gone, nothing to clean
    };
    let chain_name = format!("AGENT-{name}");

    // Remove the FORWARD jump rule, flush and delete the chain
    let script = format!(
        "iptables -D FORWARD -s {container_ip} -j {chain_name} 2>/dev/null; \
         iptables -F {chain_name} 2>/dev/null; \
         iptables -X {chain_name} 2>/dev/null; \
         true"
    );
    run_cmd("bash", &["-c", &script]).await?;
    Ok(())
}

/// Get the container IP for an agent from its tracking file (public for use in tasks.rs).
pub fn agent_ip_public(name: &str) -> Result<String, AppError> {
    agent_ip(name)
}

/// Get the host-side veth IP for an agent container from its tracking file.
pub fn agent_host_ip(name: &str) -> Result<String, AppError> {
    let path = format!("/var/lib/claude-agents/{name}");
    let content = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Internal(format!("Cannot read agent tracking file {path}: {e}")))?;
    // Format: "slot host_ip container_ip"
    content
        .split_whitespace()
        .nth(1)
        .map(String::from)
        .ok_or_else(|| AppError::Internal(format!("Bad format in agent tracking file {path}")))
}

/// Fetch the last `max_lines` lines of logs from a preview container.
pub async fn get_preview_logs(
    config: &Config,
    slug: &str,
    max_lines: usize,
) -> Result<String, AppError> {
    let output = tokio::process::Command::new(&config.preview_bin)
        .args(["logs", slug])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to run preview logs: {e}")))?;
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let lines: Vec<&str> = text.lines().collect();
    let tail = if lines.len() > max_lines {
        &lines[lines.len() - max_lines..]
    } else {
        &lines[..]
    };
    Ok(tail.join("\n"))
}

/// Get the container IP for an agent from its tracking file.
fn agent_ip(name: &str) -> Result<String, AppError> {
    let path = format!("/var/lib/claude-agents/{name}");
    let content = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Internal(format!("Cannot read agent tracking file {path}: {e}")))?;
    // Format: "slot host_ip container_ip"
    content
        .split_whitespace()
        .nth(2)
        .map(String::from)
        .ok_or_else(|| AppError::Internal(format!("Bad format in agent tracking file {path}")))
}

/// Copy a local file into an agent container via SCP.
pub async fn scp_to_agent(name: &str, local_path: &str, remote_path: &str) -> Result<(), AppError> {
    let ip = agent_ip(name)?;
    run_cmd(
        "scp",
        &[
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            local_path,
            &format!("agent@{ip}:{remote_path}"),
        ],
    )
    .await?;
    Ok(())
}

/// Run a command inside an agent container via SSH and capture stdout.
pub async fn agent_exec_capture(name: &str, cmd_line: &str) -> Result<String, AppError> {
    let ip = agent_ip(name)?;
    run_cmd(
        "ssh",
        &[
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            &format!("agent@{ip}"),
            cmd_line,
        ],
    )
    .await
}

/// Run `cmd_line` in an agent container and return its output whatever its exit status, for
/// commands whose stdout says how they failed. The command line is not logged, since it can
/// carry credentials. Stdin is closed, and the run is killed after `timeout`.
pub async fn agent_exec_output(
    name: &str,
    cmd_line: &str,
    timeout: Duration,
) -> Result<std::process::Output, AppError> {
    let ip = agent_ip(name)?;
    let run = Command::new("ssh")
        .args([
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            &format!("agent@{ip}"),
            cmd_line,
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| AppError::Internal(format!("timed out after {}s", timeout.as_secs())))?
        .map_err(|e| AppError::Internal(format!("Failed to run ssh: {e}")))
}

/// Run a command inside an agent container via SSH.
pub async fn agent_exec(
    name: &str,
    cmd_line: &str,
    tx: broadcast::Sender<String>,
) -> Result<(), AppError> {
    let ip = agent_ip(name)?;
    run_cmd_streaming(
        "ssh",
        &[
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            &format!("agent@{ip}"),
            cmd_line,
        ],
        tx,
    )
    .await
}

/// Run Claude in an agent container with stream-json output, parsing events into readable log lines.
/// Returns Claude's accumulated text output, structured actions, and token usage.
pub async fn agent_exec_claude_streaming(
    name: &str,
    cmd_line: &str,
    format: StreamFormat,
    stdin_secret: Option<String>,
    tx: broadcast::Sender<String>,
) -> Result<ClaudeStreamResult, AppError> {
    let ip = agent_ip(name)?;

    tracing::info!("Streaming Claude JSON: ssh agent@{ip}");
    let mut child = Command::new("ssh")
        .args([
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            &format!("agent@{ip}"),
            cmd_line,
        ])
        .stdin(if stdin_secret.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            AppError::Internal(format!("Failed to spawn ssh for Claude streaming: {e}"))
        })?;
    // One line, then EOF: the command reads it with `read`.
    if let (Some(secret), Some(mut stdin)) = (stdin_secret, child.stdin.take()) {
        stdin
            .write_all(format!("{secret}\n").as_bytes())
            .await
            .map_err(|e| AppError::Internal(format!("Failed to send the agent its key: {e}")))?;
    }

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let claude_text = Arc::new(tokio::sync::Mutex::new(String::new()));
    let claude_text_clone = claude_text.clone();

    let actions = Arc::new(tokio::sync::Mutex::new(Vec::<RawAction>::new()));
    let actions_clone = actions.clone();

    let usage = Arc::new(tokio::sync::Mutex::new(TokenUsage::default()));
    let usage_clone = usage.clone();

    let tx2 = tx.clone();
    let stdout_handle = tokio::spawn(async move {
        let reader = BufReader::new(stdout);
        let mut lines = reader.lines();
        let mut adapter = match format {
            StreamFormat::Omp | StreamFormat::Pi => Some(crate::runtime::PiAdapter::default()),
            StreamFormat::Claude => None,
        };
        loop {
            let raw = match lines.next_line().await {
                Ok(Some(line)) => Some(line),
                _ => None,
            };
            let events = match (&mut adapter, raw) {
                (None, Some(line)) => vec![line],
                (Some(adapter), Some(line)) => adapter.feed(&line),
                // The stream closed: a run that never sent its last event still reports usage.
                (Some(adapter), None) => match adapter.result() {
                    Some(result) => vec![result],
                    None => break,
                },
                (None, None) => break,
            };
            for line in events {
                // Capture Claude's text responses
                if let Some(text) = extract_claude_text(&line) {
                    let mut buf = claude_text_clone.lock().await;
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&text);
                }
                // Extract structured actions
                actions_clone.lock().await.extend(extract_actions(&line));
                // Extract token usage and cost from result events
                if let Some(u) = extract_token_usage(&line) {
                    let mut usage = usage_clone.lock().await;
                    usage.input_tokens += u.input_tokens;
                    usage.output_tokens += u.output_tokens;
                    usage.cost_usd += u.cost_usd;
                }
                for formatted in format_claude_events(&line) {
                    let _ = tx.send(formatted);
                }
            }
        }
        match format {
            StreamFormat::Pi => adapter.and_then(|a| a.failure().map(String::from)),
            StreamFormat::Claude | StreamFormat::Omp => None,
        }
    });

    let stderr_lines = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let stderr_lines_clone = stderr_lines.clone();
    let stderr_handle = tokio::spawn(async move {
        let reader = BufReader::new(stderr);
        let mut lines = reader.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // Skip noisy SSH warnings
            if line.contains("Warning: Permanently added") {
                continue;
            }
            stderr_lines_clone.lock().await.push(line.clone());
            let _ = tx2.send(line);
        }
    });

    let failure = stdout_handle.await.ok().flatten();
    let _ = stderr_handle.await;

    let status = child
        .wait()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to wait on ssh: {e}")))?;

    if !status.success() {
        let stderr_output = stderr_lines.lock().await.join("\n");
        let detail = if stderr_output.is_empty() {
            String::new()
        } else {
            format!(": {stderr_output}")
        };
        return Err(AppError::Internal(format!(
            "Claude streaming exited with status {status}{detail}"
        )));
    }
    if let Some(failure) = failure {
        return Err(AppError::Internal(format!("The agent failed: {failure}")));
    }

    let text = claude_text.lock().await.clone();
    let actions = actions.lock().await.clone();
    let usage = usage.lock().await.clone();

    Ok(ClaudeStreamResult {
        text,
        actions,
        usage,
    })
}

/// Extract raw text from a Claude stream-json "assistant" message.
/// Returns the concatenated text blocks (if any) for saving as a chat message.
fn extract_claude_text(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("type")?.as_str()? != "assistant" {
        return None;
    }
    let content = v.pointer("/message/content")?.as_array()?;
    let mut texts = Vec::new();
    for block in content {
        if block.get("type").and_then(|t| t.as_str()) == Some("text") {
            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    texts.push(trimmed.to_string());
                }
            }
        }
    }
    if texts.is_empty() {
        None
    } else {
        Some(texts.join("\n"))
    }
}

/// The structured actions in a stream-json line: one per tool_use or non-empty text block of
/// an assistant message (maki, omp and pi put several in one message), or one for a result.
fn extract_actions(line: &str) -> Vec<RawAction> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Vec::new();
    };
    match v.get("type").and_then(|t| t.as_str()) {
        Some("assistant") => assistant_blocks(&v)
            .filter_map(|block| match block.get("type")?.as_str()? {
                "tool_use" => Some(RawAction {
                    action_type: "tool_use".into(),
                    tool_name: block.get("name").and_then(|n| n.as_str()).map(String::from),
                    tool_input: block.get("input").cloned(),
                    summary: format_tool_use_summary(block),
                }),
                "text" => {
                    let text = block.get("text")?.as_str()?;
                    if text.trim().is_empty() {
                        return None;
                    }
                    Some(RawAction {
                        action_type: "text".into(),
                        tool_name: None,
                        tool_input: None,
                        summary: Some(text.chars().take(200).collect()),
                    })
                }
                _ => None,
            })
            .collect(),
        Some("result") => vec![RawAction {
            action_type: "result".into(),
            tool_name: None,
            tool_input: None,
            summary: Some("Agent finished".into()),
        }],
        _ => Vec::new(),
    }
}

/// The content blocks of an assistant message line.
fn assistant_blocks(v: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    v.pointer("/message/content")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
}

/// Extract token usage and cost from a Claude stream-json "result" event. The event comes
/// from inside the agent's container, so negative or non-finite values count as zero.
pub fn extract_token_usage(line: &str) -> Option<TokenUsage> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("type")?.as_str()? != "result" {
        return None;
    }
    let input = v
        .pointer("/usage/input_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        .max(0);
    let output = v
        .pointer("/usage/output_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        .max(0);
    let cost = v
        .get("total_cost_usd")
        .and_then(|v| v.as_f64())
        .filter(|c| c.is_finite() && *c > 0.0)
        .unwrap_or(0.0);
    if input == 0 && output == 0 && cost == 0.0 {
        return None;
    }
    Some(TokenUsage {
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
    })
}

/// A tool_use block as an icon and a short description. Claude Code names its tools `Read`,
/// `Bash`, ... and takes `file_path`; maki, omp and pi name them `read`, `bash`, ... and
/// take `path`.
fn describe_tool_use(block: &serde_json::Value) -> Option<(&'static str, String)> {
    let name = block.get("name")?.as_str()?;
    let input = block.get("input").unwrap_or(&serde_json::Value::Null);
    let arg = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
            .unwrap_or("...")
            .to_string()
    };
    let path = || arg(&["file_path", "path"]);
    Some(match name.to_ascii_lowercase().as_str() {
        "read" => ("⚡", format!("Reading {}", path())),
        "edit" => ("✏️", format!("Editing {}", path())),
        "write" => ("✏️", format!("Writing {}", path())),
        "grep" => ("🔍", format!("Searching for \"{}\"", arg(&["pattern"]))),
        "glob" | "find" => ("🔍", format!("Globbing \"{}\"", arg(&["pattern"]))),
        "bash" => {
            let truncated: String = arg(&["command"]).chars().take(100).collect();
            ("🖥️", format!("Running: {truncated}"))
        }
        "task" => ("🚀", "Spawning sub-agent".to_string()),
        _ => ("🔧", format!("Using tool: {name}")),
    })
}

/// Generate a human-readable summary for a tool_use block.
fn format_tool_use_summary(block: &serde_json::Value) -> Option<String> {
    describe_tool_use(block).map(|(_, text)| text)
}

/// A stream-json line as human-readable log lines: one per tool_use or text block.
fn format_claude_events(line: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Vec::new();
    };
    match v.get("type").and_then(|t| t.as_str()) {
        Some("assistant") => assistant_blocks(&v)
            .filter_map(|block| match block.get("type")?.as_str()? {
                "tool_use" => format_tool_use(block),
                "text" => {
                    let text = block.get("text")?.as_str()?;
                    if text.trim().is_empty() {
                        return None;
                    }
                    Some(format!("💬 {}", text.chars().take(200).collect::<String>()))
                }
                _ => None,
            })
            .collect(),
        Some("content_block_start") => v
            .get("content_block")
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
            .and_then(format_tool_use)
            .into_iter()
            .collect(),
        Some("result") => vec!["✅ Agent finished".to_string()],
        _ => Vec::new(),
    }
}

fn format_tool_use(block: &serde_json::Value) -> Option<String> {
    let (icon, text) = describe_tool_use(block)?;
    Some(match text.as_str() {
        "Spawning sub-agent" => format!("{icon} {text}..."),
        _ => format!("{icon} {text}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_usage_ignores_negative_and_bogus_values() {
        let u = extract_token_usage(
            r#"{"type":"result","total_cost_usd":-5.0,"usage":{"input_tokens":-3,"output_tokens":7}}"#,
        )
        .unwrap();
        assert_eq!((u.input_tokens, u.output_tokens, u.cost_usd), (0, 7, 0.0));
        assert!(extract_token_usage(
            r#"{"type":"result","total_cost_usd":-1.0,"usage":{"input_tokens":-1,"output_tokens":-1}}"#
        )
        .is_none());
    }

    /// What the streaming loop gathers from a run's stdout.
    fn replay(lines: &[String]) -> (String, Vec<RawAction>, TokenUsage, Vec<String>) {
        let (mut text, mut actions, mut usage, mut logs) =
            (String::new(), Vec::new(), TokenUsage::default(), Vec::new());
        for line in lines {
            if let Some(t) = extract_claude_text(line) {
                text.push_str(&t);
                text.push('\n');
            }
            actions.extend(extract_actions(line));
            if let Some(u) = extract_token_usage(line) {
                usage.input_tokens += u.input_tokens;
                usage.output_tokens += u.output_tokens;
            }
            logs.extend(format_claude_events(line));
        }
        (text, actions, usage, logs)
    }

    fn tool_uses(actions: &[RawAction]) -> Vec<&str> {
        actions
            .iter()
            .filter(|a| a.action_type == "tool_use")
            .filter_map(|a| a.summary.as_deref())
            .collect()
    }

    #[test]
    fn maki_stream_json_from_a_real_run() {
        let lines: Vec<String> = include_str!("testdata/agent-streams/maki.jsonl")
            .lines()
            .map(String::from)
            .collect();
        let (text, actions, usage, logs) = replay(&lines);
        let tools = tool_uses(&actions);
        // Every block of a multi-block message counts, not only the first
        assert_eq!(tools.len(), 8, "{tools:?}");
        assert!(tools.contains(&"Reading calc.py"), "{tools:?}");
        assert!(
            tools.iter().any(|t| t.starts_with("Running: ")),
            "{tools:?}"
        );
        assert!(tools.contains(&"Writing test_calc.py"), "{tools:?}");
        assert!(!text.trim().is_empty());
        assert_eq!((usage.input_tokens, usage.output_tokens), (30744, 505));
        assert_eq!(logs.last().map(String::as_str), Some("✅ Agent finished"));
    }

    #[test]
    fn omp_json_from_a_real_run() {
        let mut adapter = crate::runtime::PiAdapter::default();
        let mut lines: Vec<String> = include_str!("testdata/agent-streams/omp.jsonl")
            .lines()
            .flat_map(|l| adapter.feed(l))
            .collect();
        lines.extend(adapter.result());
        let (text, actions, usage, logs) = replay(&lines);
        let tools = tool_uses(&actions);
        assert_eq!(tools.len(), 9, "{tools:?}");
        assert!(tools.iter().any(|t| t.starts_with("Editing ")), "{tools:?}");
        assert!(tools.iter().any(|t| t.starts_with("Writing ")), "{tools:?}");
        assert!(!text.trim().is_empty());
        assert!(
            usage.input_tokens > 50_000 && usage.output_tokens > 1_000,
            "{usage:?}"
        );
        assert_eq!(
            actions.iter().filter(|a| a.action_type == "result").count(),
            1,
            "one result, from agent_end"
        );
        assert_eq!(logs.last().map(String::as_str), Some("✅ Agent finished"));
    }

    #[test]
    fn pi_json_from_a_real_run() {
        let mut adapter = crate::runtime::PiAdapter::default();
        let lines: Vec<String> = include_str!("testdata/agent-streams/pi.jsonl")
            .lines()
            .flat_map(|l| adapter.feed(l))
            .collect();
        assert_eq!(adapter.failure(), None);
        let (text, actions, usage, logs) = replay(&lines);
        assert_eq!(
            tool_uses(&actions),
            ["Writing calc.py", "Running: ls"],
            "{actions:?}"
        );
        assert_eq!(text, "Writing it.\nDone.\n");
        assert_eq!((usage.input_tokens, usage.output_tokens), (250, 25));
        assert_eq!(logs.last().map(String::as_str), Some("✅ Agent finished"));
    }

    #[test]
    fn a_pi_run_the_endpoint_refuses_is_a_failure() {
        let mut adapter = crate::runtime::PiAdapter::default();
        for line in include_str!("testdata/agent-streams/pi-failed.jsonl").lines() {
            adapter.feed(line);
        }
        assert_eq!(adapter.failure(), Some("401: {\"message\":\"bad key\"}"));
    }

    fn process_exists(pid: libc::pid_t) -> bool {
        // SAFETY: kill(2) with signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn test_run_cmd_streaming_kills_process_group_on_drop() {
        // The grandchild stands in for journalctl under `preview logs --follow`.
        let (tx, mut rx) = broadcast::channel::<String>(16);
        let handle = tokio::spawn(async move {
            run_cmd_streaming("sh", &["-c", "sh -c 'echo $$; exec sleep 300'; true"], tx).await
        });
        let pid: libc::pid_t = rx.recv().await.unwrap().trim().parse().unwrap();
        assert!(process_exists(pid));

        handle.abort();
        let _ = handle.await;

        // A killed grandchild is reparented and reaped by init, so poll until it's gone. Stay
        // well under STREAM_KILL_GRACE so this checks the SIGTERM path, not the SIGKILL fallback.
        for _ in 0..40 {
            if !process_exists(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("grandchild {pid} outlived the aborted stream");
    }

    #[tokio::test]
    async fn test_run_cmd_streaming_streams_stdout_and_stderr() {
        let (tx, mut rx) = broadcast::channel::<String>(16);
        run_cmd_streaming("sh", &["-c", "echo out; echo err >&2"], tx)
            .await
            .unwrap();
        let mut lines = vec![rx.recv().await.unwrap(), rx.recv().await.unwrap()];
        lines.sort();
        assert_eq!(lines, ["err", "out"]);
    }

    #[test]
    fn test_strip_ansi() {
        let input = "\x1b[1mSLUG\x1b[0m  \x1b[0;32mrunning\x1b[0m";
        assert_eq!(strip_ansi(input), "SLUG  running");
    }

    #[test]
    fn test_parse_preview_list() {
        let output = "\
SLUG                STATUS          BRANCH                          URL
123                 running         feat/foo                        https://123.example.com
456                 stopped         main                            https://456.example.com
";
        let result = parse_preview_list(output, "example.com").unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].slug, "123");
        assert_eq!(result[0].branch, "feat/foo");
        assert_eq!(result[0].url, "https://123.example.com");
        assert_eq!(result[1].slug, "456");
    }

    #[test]
    fn test_parse_empty_preview_list() {
        let output = "No active previews.\n";
        let result = parse_preview_list(output, "example.com").unwrap();
        assert_eq!(result.len(), 0);
    }
}
