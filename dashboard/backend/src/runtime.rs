//! The agent CLIs a task can run on. Claude Code is the default; maki, omp and pi run on an
//! OpenAI-compatible endpoint (a self-hosted model, for example), through an
//! agent source (agent_sources.rs).
//!
//! The rest of the pipeline reads Claude Code's `stream-json` events. maki writes the same
//! events; those of pi and its fork omp are translated by [`PiAdapter`].

use crate::error::AppError;
use crate::settings::{UserAiConfig, OPENAI_COMPATIBLE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRuntime {
    Claude,
    Maki,
    Omp,
    Pi,
}

impl AgentRuntime {
    pub const ALL: [AgentRuntime; 4] = [
        AgentRuntime::Claude,
        AgentRuntime::Maki,
        AgentRuntime::Omp,
        AgentRuntime::Pi,
    ];

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// The value stored in `tasks.agent_runtime`.
    pub fn as_str(self) -> &'static str {
        match self {
            AgentRuntime::Claude => "claude",
            AgentRuntime::Maki => "maki",
            AgentRuntime::Omp => "omp",
            AgentRuntime::Pi => "pi",
        }
    }

    /// How log lines and chat messages name the agent.
    pub fn label(self) -> &'static str {
        match self {
            AgentRuntime::Claude => "Claude",
            AgentRuntime::Maki => "maki",
            AgentRuntime::Omp => "omp",
            AgentRuntime::Pi => "pi",
        }
    }
}

/// The env var the maki, omp and pi config files read the key from, so the key itself is never
/// written to a file in the container.
pub const KEY_VAR: &str = "TEKTON_LLM_API_KEY";
/// Reads the key [`stdin_secret`] sends into [`KEY_VAR`].
const READ_KEY: &str = "IFS= read -r TEKTON_LLM_API_KEY && export TEKTON_LLM_API_KEY";
/// Keeps omp from sending tool-issue reports or OpenTelemetry data anywhere.
const OMP_ENV: &str = "PI_AUTO_QA=0 OTEL_SDK_DISABLED=true";
/// Keeps pi from calling pi.dev or installing packages, and its sessions out of the repo: pi
/// takes a session directory from the repo's own settings even when it doesn't trust them.
const PI_ENV: &str = "PI_OFFLINE=1 PI_CODING_AGENT_SESSION_DIR=/home/agent/.pi/agent/sessions";
/// The provider slug in the maki, omp and pi config files: models are `tekton/<model>`.
const PROVIDER: &str = "tekton";
/// Context window assumed when the provider config doesn't give one.
const DEFAULT_CONTEXT_WINDOW: i32 = 128_000;

/// Refuses a runtime/provider pair that can't work, before a container is spent on it.
pub fn check_config(runtime: AgentRuntime, ai: &UserAiConfig) -> Result<(), AppError> {
    let openai = ai.provider == OPENAI_COMPATIBLE;
    match runtime {
        AgentRuntime::Claude if openai => Err(AppError::BadRequest(
            "Claude Code can't run on an OpenAI-compatible provider: use maki, omp or pi as \
             the harness, or Anthropic or OpenRouter as the provider."
                .into(),
        )),
        AgentRuntime::Maki | AgentRuntime::Omp | AgentRuntime::Pi if !openai => {
            Err(AppError::BadRequest(format!(
                "{} runs only on an OpenAI-compatible provider.",
                runtime.label()
            )))
        }
        AgentRuntime::Maki | AgentRuntime::Omp | AgentRuntime::Pi
            if ai.base_url.is_none() || ai.model.is_none() =>
        {
            Err(AppError::BadRequest(
                "The OpenAI-compatible provider needs a base URL and a model id.".into(),
            ))
        }
        _ => Ok(()),
    }
}

/// `(path, contents)` of the config file that points the runtime at the provider. Holds no
/// secret: it names [`KEY_VAR`], which the run command exports.
pub fn config_file(runtime: AgentRuntime, ai: &UserAiConfig) -> Option<(&'static str, String)> {
    let base_url = ai.base_url.as_deref()?;
    let model = ai.model.as_deref()?;
    let context_window = ai.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW);
    let max_output = max_output_tokens(context_window);
    // A JSON string is a valid TOML basic string and a valid YAML double-quoted scalar.
    let q = |s: &str| serde_json::to_string(s).expect("a string serializes");
    match runtime {
        AgentRuntime::Claude => None,
        AgentRuntime::Maki => Some((
            "/home/agent/.config/maki/providers.toml",
            format!(
                "[{PROVIDER}]\n\
                 display_name = \"Tekton\"\n\
                 protocol = \"openai\"\n\
                 base_url = {url}\n\
                 api_key_env = \"{KEY_VAR}\"\n\
                 default_model = {spec}\n\
                 discover_models = false\n\
                 \n\
                 [[{PROVIDER}.models]]\n\
                 id = {id}\n\
                 tier = \"strong\"\n\
                 context_window = {context_window}\n\
                 max_output_tokens = {max_output}\n\
                 supports_thinking = true\n",
                url = q(base_url),
                spec = q(&model_spec(model)),
                id = q(model),
            ),
        )),
        AgentRuntime::Omp => Some((
            "/home/agent/.omp/agent/models.yml",
            format!(
                "providers:\n  \
                   {PROVIDER}:\n    \
                     baseUrl: {url}\n    \
                     api: openai-completions\n    \
                     apiKey: {KEY_VAR}\n    \
                     models:\n      \
                       - id: {id}\n        \
                         name: {id}\n        \
                         reasoning: true\n        \
                         input: [text]\n        \
                         contextWindow: {context_window}\n        \
                         maxTokens: {max_output}\n        \
                         cost: {{input: 0, output: 0, cacheRead: 0, cacheWrite: 0}}\n",
                url = q(base_url),
                id = q(model),
            ),
        )),
        AgentRuntime::Pi => Some((
            "/home/agent/.pi/agent/models.json",
            serde_json::json!({ "providers": { PROVIDER: {
                "baseUrl": base_url,
                "api": "openai-completions",
                // pi sends a name without the `$` as the key itself
                "apiKey": format!("${KEY_VAR}"),
                "models": [{
                    "id": model,
                    "reasoning": true,
                    "contextWindow": context_window,
                    "maxTokens": max_output,
                }],
            }}})
            .to_string(),
        )),
    }
}

fn max_output_tokens(context_window: i32) -> i32 {
    (context_window / 6).clamp(1024, 16_384)
}

fn model_spec(model: &str) -> String {
    format!("{PROVIDER}/{model}")
}

/// The shell command that runs the agent once in /home/agent/repo. `auth_env` is the
/// `export ...` fragment for Claude Code; maki, omp and pi get the key in [`KEY_VAR`].
/// `resume` continues the previous session in the repo.
pub fn agent_command(
    runtime: AgentRuntime,
    ai: &UserAiConfig,
    claude_auth_env: &str,
    disallowed_tools_flag: &str,
    system_prompt: &str,
    prompt: &str,
    resume: bool,
) -> String {
    let prelude = "source /home/agent/.env.sh 2>/dev/null ;";
    let sys = shq(system_prompt);
    let prompt = shq(prompt);
    match runtime {
        AgentRuntime::Claude => {
            let cont = if resume { "--continue " } else { "" };
            format!(
                "{prelude} {claude_auth_env} && cd /home/agent/repo && claude \
                 --dangerously-skip-permissions --output-format stream-json --verbose \
                 {disallowed_tools_flag} --append-system-prompt {sys} {cont}-p {prompt}"
            )
        }
        AgentRuntime::Maki => {
            let cont = if resume { "--continue " } else { "" };
            format!(
                "{prelude} {READ_KEY} && cd /home/agent/repo && maki --print --yolo \
                 --output-format stream-json --verbose --model {model} \
                 --append-system-prompt {sys} {cont}{prompt} < /dev/null",
                model = shq(&model_spec(ai.model.as_deref().unwrap_or_default())),
            )
        }
        AgentRuntime::Omp => {
            let cont = if resume { "--continue " } else { "" };
            format!(
                "{prelude} {READ_KEY} && export {OMP_ENV} && cd /home/agent/repo && omp -p \
                 --mode json --yolo --model {model} --thinking medium \
                 --append-system-prompt {sys} {cont}{prompt} < /dev/null",
                model = shq(&model_spec(ai.model.as_deref().unwrap_or_default())),
            )
        }
        AgentRuntime::Pi => {
            let cont = if resume { " --continue" } else { "" };
            // The prompt goes on stdin: as an argument, one starting with `@` names a file.
            // Some endpoints refuse `medium` (Qwen4 does). omp then retries with the nearest
            // level they accept, `high` for Qwen4; pi gives up.
            format!(
                "{prelude} {READ_KEY} && export {PI_ENV} && cd /home/agent/repo && \
                 printf '%s' {prompt} | pi -p --mode json --no-approve --model {model} \
                 --thinking high --append-system-prompt {sys}{cont}",
                model = shq(&model_spec(ai.model.as_deref().unwrap_or_default())),
            )
        }
    }
}

/// What [`agent_command`]'s command reads on its stdin: the key of maki, omp and pi, sent that
/// way so it never shows on a command line (`ps` on the host or in the container).
pub fn stdin_secret(runtime: AgentRuntime, ai: &UserAiConfig) -> Option<String> {
    match runtime {
        AgentRuntime::Claude => None,
        AgentRuntime::Maki | AgentRuntime::Omp | AgentRuntime::Pi => Some(ai.api_key.clone()),
    }
}

/// The command that writes `runtime`'s config file into the container, if it has one.
pub fn write_config_command(runtime: AgentRuntime, ai: &UserAiConfig) -> Option<String> {
    let (path, contents) = config_file(runtime, ai)?;
    let dir = path
        .rsplit_once('/')
        .map(|(d, _)| d)
        .unwrap_or("/home/agent");
    Some(format!(
        "mkdir -p {dir} && printf '%s' {contents} > {path}",
        dir = shq(dir),
        contents = shq(&contents),
        path = shq(path),
    ))
}

fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Translates pi's and omp's `--mode json` events into the Claude Code `stream-json` lines the
/// pipeline parses: one `assistant` line per finished assistant message, and one `result`
/// line with the summed usage when the run ends. Other events produce nothing.
#[derive(Default)]
pub struct PiAdapter {
    input_tokens: i64,
    output_tokens: i64,
    cost_usd: f64,
    finished: bool,
    failure: Option<String>,
}

impl PiAdapter {
    pub fn feed(&mut self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            return Vec::new();
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("message_end") => self.message_end(&v).into_iter().collect(),
            // omp's last event. pi's agent_end has no isTerminal, and a retry can follow it.
            Some("agent_end") if v.get("isTerminal").and_then(|t| t.as_bool()) == Some(true) => {
                self.result().into_iter().collect()
            }
            // pi's last event
            Some("agent_settled") => self.result().into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The `result` line, if the run's last event hasn't produced it already. Called once
    /// more when the stream closes, so a run that ends without that event still reports its
    /// usage.
    pub fn result(&mut self) -> Option<String> {
        if self.finished {
            return None;
        }
        self.finished = true;
        Some(
            serde_json::json!({
                "type": "result",
                "subtype": "success",
                "usage": {
                    "input_tokens": self.input_tokens,
                    "output_tokens": self.output_tokens,
                },
                "total_cost_usd": self.cost_usd,
            })
            .to_string(),
        )
    }

    /// Why the last model request failed, if it did. pi exits 0 in JSON mode even then.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    fn message_end(&mut self, v: &serde_json::Value) -> Option<String> {
        let message = v.get("message")?;
        if message.get("role").and_then(|r| r.as_str()) != Some("assistant") {
            return None;
        }
        let stop_reason = message.get("stopReason").and_then(|r| r.as_str());
        self.failure = matches!(stop_reason, Some("error" | "aborted")).then(|| {
            message
                .get("errorMessage")
                .and_then(|e| e.as_str())
                .unwrap_or("the model request failed")
                .to_string()
        });
        if let Some(usage) = message.get("usage") {
            let int = |key: &str| usage.get(key).and_then(|n| n.as_i64()).unwrap_or(0);
            self.input_tokens += int("input");
            self.output_tokens += int("output");
            self.cost_usd += usage
                .pointer("/cost/total")
                .and_then(|n| n.as_f64())
                .unwrap_or(0.0);
        }
        let blocks: Vec<serde_json::Value> = message
            .get("content")?
            .as_array()?
            .iter()
            .filter_map(|block| match block.get("type")?.as_str()? {
                "text" => Some(serde_json::json!({ "type": "text", "text": block.get("text")? })),
                "toolCall" => Some(serde_json::json!({
                    "type": "tool_use",
                    "id": block.get("id").cloned().unwrap_or_default(),
                    "name": block.get("name")?,
                    "input": block.get("arguments").cloned().unwrap_or_default(),
                })),
                _ => None,
            })
            .collect();
        if blocks.is_empty() {
            return None;
        }
        Some(
            serde_json::json!({ "type": "assistant", "message": { "content": blocks } })
                .to_string(),
        )
    }
}

/// One prompt, no tools, straight to the OpenAI-compatible endpoint: for task names and PR
/// descriptions, which run on the host and must not give a model tools over untrusted text.
pub async fn complete_once(ai: &UserAiConfig, prompt: &str) -> Result<String, AppError> {
    let base_url = ai
        .base_url
        .as_deref()
        .ok_or_else(|| AppError::Internal("OpenAI-compatible provider has no base URL".into()))?;
    let model = ai
        .model
        .as_deref()
        .ok_or_else(|| AppError::Internal("OpenAI-compatible provider has no model".into()))?;
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let resp = reqwest::Client::new()
        .post(&url)
        .bearer_auth(&ai.api_key)
        .timeout(std::time::Duration::from_secs(120))
        .json(&serde_json::json!({
            "model": model,
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": 4096,
        }))
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("Request to {url} failed: {e}")))?;
    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("Bad response from {url} ({status}): {e}")))?;
    if !status.is_success() {
        return Err(AppError::Internal(format!(
            "{url} answered {status}: {}",
            body.pointer("/error/message")
                .and_then(|m| m.as_str())
                .unwrap_or("no error message")
        )));
    }
    let content = body
        .pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    Ok(strip_think(content).trim().to_string())
}

/// Drops a `<think>…</think>` block that reasoning models put before the answer.
fn strip_think(s: &str) -> &str {
    match s.find("</think>") {
        Some(end) if s.trim_start().starts_with("<think>") => &s[end + "</think>".len()..],
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openai(model: &str) -> UserAiConfig {
        UserAiConfig {
            provider: OPENAI_COMPATIBLE.into(),
            api_key: "k'ey".into(),
            model: Some(model.into()),
            base_url: Some("https://llm.example.com/v1".into()),
            context_window: Some(98_304),
        }
    }

    #[test]
    fn runtime_names_round_trip() {
        for r in AgentRuntime::ALL {
            assert_eq!(AgentRuntime::parse(r.as_str()), Some(r));
        }
        assert_eq!(AgentRuntime::parse("codex"), None);
    }

    #[test]
    fn runtime_needs_a_matching_provider() {
        let anthropic = UserAiConfig {
            provider: "anthropic".into(),
            api_key: "k".into(),
            model: None,
            base_url: None,
            context_window: None,
        };
        assert!(check_config(AgentRuntime::Claude, &anthropic).is_ok());
        assert!(check_config(AgentRuntime::Maki, &anthropic).is_err());
        assert!(check_config(AgentRuntime::Omp, &openai("m")).is_ok());
        assert!(check_config(AgentRuntime::Claude, &openai("m")).is_err());
        let mut no_url = openai("m");
        no_url.base_url = None;
        assert!(check_config(AgentRuntime::Maki, &no_url).is_err());
    }

    #[test]
    fn config_files_quote_user_values_and_hold_no_key() {
        let cfg = openai("qwen\"4");
        let (path, maki) = config_file(AgentRuntime::Maki, &cfg).unwrap();
        assert_eq!(path, "/home/agent/.config/maki/providers.toml");
        assert!(maki.contains("id = \"qwen\\\"4\"\n"));
        assert!(maki.contains("default_model = \"tekton/qwen\\\"4\"\n"));
        assert!(maki.contains("context_window = 98304\n"));
        assert!(maki.contains("max_output_tokens = 16384\n"));
        assert!(!maki.contains("k'ey"));
        let (path, omp) = config_file(AgentRuntime::Omp, &cfg).unwrap();
        assert_eq!(path, "/home/agent/.omp/agent/models.yml");
        assert!(omp.contains("    baseUrl: \"https://llm.example.com/v1\"\n"));
        assert!(omp.contains("    apiKey: TEKTON_LLM_API_KEY\n"));
        assert!(omp.contains("      - id: \"qwen\\\"4\"\n"));
        assert!(!omp.contains("k'ey"));
        let (path, pi) = config_file(AgentRuntime::Pi, &cfg).unwrap();
        assert_eq!(path, "/home/agent/.pi/agent/models.json");
        assert!(!pi.contains("k'ey"));
        let pi: serde_json::Value = serde_json::from_str(&pi).unwrap();
        let provider = &pi["providers"]["tekton"];
        assert_eq!(provider["baseUrl"], "https://llm.example.com/v1");
        assert_eq!(provider["apiKey"], "$TEKTON_LLM_API_KEY");
        assert_eq!(provider["models"][0]["id"], "qwen\"4");
        assert_eq!(provider["models"][0]["contextWindow"], 98_304);
        assert!(config_file(AgentRuntime::Claude, &cfg).is_none());
    }

    #[test]
    fn commands_read_the_key_from_stdin_and_quote_the_prompt() {
        let cfg = openai("qwen4-35b-a3b");
        for runtime in [AgentRuntime::Maki, AgentRuntime::Omp] {
            let cmd = agent_command(runtime, &cfg, "", "", "sys", "it's", false);
            assert!(!cmd.contains("k'ey") && !cmd.contains("k'\\''ey"), "{cmd}");
            assert!(cmd.contains(READ_KEY), "{cmd}");
            assert!(cmd.contains("--model 'tekton/qwen4-35b-a3b'"), "{cmd}");
            // The CLI doesn't inherit the stdin the key came on
            assert!(cmd.ends_with("'it'\\''s' < /dev/null"), "{cmd}");
            assert_eq!(stdin_secret(runtime, &cfg).as_deref(), Some("k'ey"));
        }
        let omp = agent_command(AgentRuntime::Omp, &cfg, "", "", "sys", "p", true);
        assert!(omp.contains("omp -p --mode json --yolo --model 'tekton/qwen4-35b-a3b'"));
        assert!(omp.ends_with("--continue 'p' < /dev/null"));
        assert_eq!(stdin_secret(AgentRuntime::Claude, &cfg), None);
    }

    #[test]
    fn pi_reads_the_key_and_then_the_prompt_from_stdin() {
        let cfg = openai("qwen4-35b-a3b");
        let cmd = agent_command(AgentRuntime::Pi, &cfg, "", "", "sys", "@it's", false);
        assert!(!cmd.contains("k'ey") && !cmd.contains("k'\\''ey"), "{cmd}");
        assert!(cmd.contains(READ_KEY), "{cmd}");
        assert!(
            cmd.contains("printf '%s' '@it'\\''s' | pi -p --mode json --no-approve"),
            "{cmd}"
        );
        assert!(cmd.contains("--model 'tekton/qwen4-35b-a3b'"), "{cmd}");
        assert!(
            cmd.ends_with("--thinking high --append-system-prompt 'sys'"),
            "{cmd}"
        );
        assert_eq!(
            stdin_secret(AgentRuntime::Pi, &cfg).as_deref(),
            Some("k'ey")
        );
        let cmd = agent_command(AgentRuntime::Pi, &cfg, "", "", "sys", "p", true);
        assert!(cmd.ends_with(" --continue"), "{cmd}");
    }

    #[test]
    fn omp_events_become_claude_stream_json() {
        let mut a = PiAdapter::default();
        assert!(a.feed(r#"{"type":"session","id":"x"}"#).is_empty());
        assert!(a.feed("not json").is_empty());
        let out = a.feed(
            r#"{"type":"message_end","message":{"role":"assistant","content":[
                {"type":"thinking","thinking":"hmm"},
                {"type":"text","text":"Reading it"},
                {"type":"toolCall","id":"c1","name":"read","arguments":{"path":"a.rs"}}],
              "usage":{"input":100,"output":20,"cost":{"total":0.5}}}}"#,
        );
        assert_eq!(out.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(v["type"], "assistant");
        assert_eq!(v["message"]["content"][0]["text"], "Reading it");
        assert_eq!(v["message"]["content"][1]["type"], "tool_use");
        assert_eq!(v["message"]["content"][1]["input"]["path"], "a.rs");
        // Tool results and user messages aren't assistant output
        assert!(a
            .feed(r#"{"type":"message_end","message":{"role":"toolResult","content":[]}}"#)
            .is_empty());
        a.feed(r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"usage":{"input":5,"output":1}}}"#);
        assert!(a
            .feed(r#"{"type":"agent_end","isTerminal":false}"#)
            .is_empty());
        let end = a.feed(r#"{"type":"agent_end","isTerminal":true}"#);
        let v: serde_json::Value = serde_json::from_str(&end[0]).unwrap();
        assert_eq!(v["type"], "result");
        assert_eq!(v["usage"]["input_tokens"], 105);
        assert_eq!(v["usage"]["output_tokens"], 21);
        assert_eq!(v["total_cost_usd"], 0.5);
        assert_eq!(a.result(), None);
    }

    #[test]
    fn a_pi_run_ends_when_it_settles_not_at_a_retried_agent_end() {
        let mut a = PiAdapter::default();
        a.feed(r#"{"type":"message_end","message":{"role":"assistant","content":[],"usage":{"input":5,"output":0},"stopReason":"error","errorMessage":"529 overloaded"}}"#);
        assert_eq!(a.failure(), Some("529 overloaded"));
        assert!(a
            .feed(r#"{"type":"agent_end","messages":[],"willRetry":true}"#)
            .is_empty());
        a.feed(r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"usage":{"input":7,"output":2},"stopReason":"stop"}}"#);
        assert!(a
            .feed(r#"{"type":"agent_end","messages":[],"willRetry":false}"#)
            .is_empty());
        let end = a.feed(r#"{"type":"agent_settled","aborted":false}"#);
        let v: serde_json::Value = serde_json::from_str(&end[0]).unwrap();
        assert_eq!(v["usage"]["input_tokens"], 12);
        assert_eq!(v["usage"]["output_tokens"], 2);
        assert_eq!(a.failure(), None);
        assert_eq!(a.result(), None);
    }

    #[test]
    fn think_blocks_are_dropped() {
        assert_eq!(strip_think("<think>x</think>\nName"), "\nName");
        assert_eq!(strip_think("Name"), "Name");
    }
}
