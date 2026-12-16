//! The report a second Claude writes when an intake task's agent finishes (#208): a PR title
//! and body, or a reason to leave or close the source issue.
//!
//! Its text is untrusted, since issue content can steer it. Tekton only takes text from it,
//! caps and escapes that text here, and decides every target (repo, branch, issue) itself.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::shell::{self, TokenUsage};

pub const TITLE_MAX: usize = 72;
pub const BODY_MAX: usize = 10_000;
pub const REASON_MAX: usize = 1_000;

/// Passed to `claude --json-schema`. The CLI enforces it, and `parse_cli_output` checks again.
pub fn schema() -> String {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["outcome", "title", "body", "reason"],
        "properties": {
            "outcome": { "type": "string", "enum": ["changes", "no_changes", "close_issue"] },
            "title": { "type": "string", "maxLength": TITLE_MAX },
            "body": { "type": "string", "maxLength": BODY_MAX },
            "reason": { "type": "string", "maxLength": REASON_MAX },
            "close_as": { "type": "string", "enum": ["completed", "not_planned"] }
        }
    })
    .to_string()
}

/// The question put to the fork of the agent's session. `diff_stat` is `git diff --stat`
/// of the working tree against the base branch, empty when nothing changed. `updated_prs` are
/// the shared PRs (#234) the turn already pushed to.
pub fn prompt(diff_stat: &str, updated_prs: &[i32]) -> String {
    let updated = if updated_prs.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = updated_prs.iter().map(|n| format!("#{n}")).collect();
        format!(
            "Your commits on these existing pull requests are already pushed: {}. Report \
             \"changes\" only for what is on this task's own branch, listed below. If that is \
             nothing, report \"no_changes\" and say in the reason what you did on them.\n\n",
            list.join(", ")
        )
    };
    let diff_stat = match diff_stat.trim() {
        "" => "(no changes)",
        _ => diff_stat.trim_end(),
    };
    format!(
        "Your work on this task is finished. Report the result. Tekton reads the report to \
         open or update the pull request, or to close the issue the task came from.\n\
         \n\
         - outcome: \"changes\" if the branch has changes that belong in a pull request. \
         \"no_changes\" if you changed nothing and a person should look: you were blocked, \
         unsure, or need more information. \"close_issue\" if no change is needed: it is \
         already fixed, can't be reproduced, is a duplicate, or shouldn't be done.\n\
         - title: a short pull request title in the imperative mood.\n\
         - body: the pull request description in Markdown, with no title line. Say what was \
         asked, what changed and why, and how you checked it: the tests or commands you ran, \
         and what you could not check. Don't mention people and don't say which issues it \
         closes; Tekton adds that.\n\
         - reason: one or two sentences explaining the outcome. With close_issue it is posted \
         on the issue.\n\
         - close_as: only with close_issue. \"completed\" if the issue is already fixed, \
         \"not_planned\" otherwise.\n\
         \n\
         Report only what you actually did in this session.\n\
         \n\
         {updated}Changes on this branch against the base branch (git diff --stat):\n\
         {diff_stat}\n"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseAs {
    Completed,
    NotPlanned,
}

impl CloseAs {
    /// GitHub's `state_reason` when closing the issue.
    pub fn state_reason(self) -> &'static str {
        match self {
            CloseAs::Completed => "completed",
            CloseAs::NotPlanned => "not_planned",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The branch has changes that belong in a PR.
    Changes,
    /// Nothing changed and a person should look.
    NoChanges,
    /// Nothing needs changing: close the source issue.
    CloseIssue(CloseAs),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentReport {
    pub outcome: Outcome,
    pub title: String,
    pub body: String,
    pub reason: String,
}

#[derive(Debug, PartialEq)]
pub enum ReportError {
    /// The command could not be run or timed out.
    Exec(String),
    NotJson(String),
    /// The CLI ran but reported an error (`subtype` other than success).
    Cli(String),
    /// No `structured_output` in the result.
    Missing,
    Invalid(String),
}

impl ReportError {
    /// What went wrong, without anything from the report or the CLI's output: safe for the
    /// task log, where a failed parse would otherwise quote raw values.
    pub fn summary(&self) -> String {
        match self {
            ReportError::Exec(_) => "the report could not run".into(),
            ReportError::NotJson(_) => "the report was not valid JSON".into(),
            ReportError::Cli(subtype) => {
                let known = subtype.len() <= 40
                    && subtype.chars().all(|c| c.is_ascii_lowercase() || c == '_');
                format!(
                    "the report run ended with {}",
                    if known { subtype.as_str() } else { "an error" }
                )
            }
            ReportError::Missing => "the report had no structured output".into(),
            ReportError::Invalid(_) => "the report did not match the schema".into(),
        }
    }
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::Exec(e) => write!(f, "could not run the report: {e}"),
            ReportError::NotJson(e) => write!(f, "report output is not JSON: {e}"),
            ReportError::Cli(subtype) => write!(f, "report run failed ({subtype})"),
            ReportError::Missing => write!(f, "report has no structured output"),
            ReportError::Invalid(e) => write!(f, "invalid report: {e}"),
        }
    }
}

/// One run of the report command: what it cost, whether or not it produced a usable report.
#[derive(Debug)]
pub struct ReportRun {
    pub usage: Option<TokenUsage>,
    pub report: Result<AgentReport, ReportError>,
}

impl ReportRun {
    pub fn failed(e: ReportError) -> Self {
        ReportRun {
            usage: None,
            report: Err(e),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReport {
    outcome: RawOutcome,
    title: String,
    body: String,
    reason: String,
    #[serde(default)]
    close_as: Option<CloseAs>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawOutcome {
    Changes,
    NoChanges,
    CloseIssue,
}

/// Parse the stdout of `claude -p --output-format json --json-schema <schema()>`. Each of
/// `secrets` (such as the task's AI key) is redacted from the report's text.
pub fn parse_cli_output(stdout: &str, secrets: &[&str]) -> ReportRun {
    let stdout = stdout.trim();
    let usage = shell::extract_token_usage(stdout);
    ReportRun {
        usage,
        report: parse_report(stdout, secrets),
    }
}

fn parse_report(stdout: &str, secrets: &[&str]) -> Result<AgentReport, ReportError> {
    let v: serde_json::Value =
        serde_json::from_str(stdout).map_err(|e| ReportError::NotJson(e.to_string()))?;
    let subtype = v["subtype"].as_str().unwrap_or("unknown");
    if v["is_error"].as_bool() != Some(false) || subtype != "success" {
        return Err(ReportError::Cli(subtype.to_string()));
    }
    let raw = match v.get("structured_output") {
        Some(raw) if !raw.is_null() => raw.clone(),
        _ => return Err(ReportError::Missing),
    };
    let raw: RawReport =
        serde_json::from_value(raw).map_err(|e| ReportError::Invalid(e.to_string()))?;
    validate(raw, secrets)
}

fn validate(raw: RawReport, secrets: &[&str]) -> Result<AgentReport, ReportError> {
    let outcome = match (raw.outcome, raw.close_as) {
        (RawOutcome::Changes, _) => Outcome::Changes,
        (RawOutcome::NoChanges, _) => Outcome::NoChanges,
        (RawOutcome::CloseIssue, Some(close_as)) => Outcome::CloseIssue(close_as),
        (RawOutcome::CloseIssue, None) => {
            return Err(ReportError::Invalid("close_issue without close_as".into()))
        }
    };

    // Redact before cutting, so no part of a secret survives at the cut.
    let clean = |text: String, max: usize| neutralize(&truncate(&redact(&text, secrets), max));
    let title = clean(one_line(&raw.title), TITLE_MAX);
    let body = clean(multiline(&raw.body), BODY_MAX);
    let reason = clean(multiline(&raw.reason), REASON_MAX);

    if outcome == Outcome::Changes && title.is_empty() {
        return Err(ReportError::Invalid("empty title".into()));
    }
    // The reason is what Tekton posts on the issue or in the task chat.
    if outcome != Outcome::Changes && reason.is_empty() {
        return Err(ReportError::Invalid("empty reason".into()));
    }

    Ok(AgentReport {
        outcome,
        title,
        body,
        reason,
    })
}

/// Collapse all whitespace, newlines included, and drop control characters.
pub(crate) fn one_line(s: &str) -> String {
    s.split_whitespace()
        .map(|w| w.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Keep newlines and tabs, drop other control characters, trim the ends.
pub(crate) fn multiline(s: &str) -> String {
    s.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Cut to at most `max` characters, ending in "…" when anything was cut.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// Credentials the report could have picked up from the agent's session. Not Sentry's
/// scrubber: that one also blanks every long word, commit SHAs included.
static SECRET_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
            "[redacted]",
        ),
        // Anthropic (sk-ant-), OpenRouter (sk-or-), OpenAI
        (r"\bsk-[A-Za-z0-9_-]{20,}", "[redacted]"),
        (
            r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
            "[redacted]",
        ),
        (r"\bxox[abprs]-[A-Za-z0-9-]{10,}", "[redacted]"),
        (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", "[redacted]"),
        (r"\beyJ[\w-]+\.[\w-]+\.[\w-]+", "[redacted]"),
        (
            r#"(?i)\b([\w-]*(?:api[_-]?key|token|passw(?:or)?d|secret|credential)s?)(\s*[:=]\s*)(["']?)[^\s"'`]{8,}"#,
            "${1}${2}${3}[redacted]",
        ),
    ]
    .into_iter()
    .map(|(pattern, replacement)| (Regex::new(pattern).unwrap(), replacement))
    .collect()
});

/// Replace each of `secrets` and anything shaped like a credential with `[redacted]`.
fn redact(s: &str, secrets: &[&str]) -> String {
    let mut s = s.to_string();
    for secret in secrets.iter().map(|x| x.trim()).filter(|x| x.len() >= 8) {
        s = s.replace(secret, "[redacted]");
    }
    for (pattern, replacement) in SECRET_PATTERNS.iter() {
        s = pattern.replace_all(&s, *replacement).into_owned();
    }
    s
}

/// For other untrusted text an App PR carries (the fallback title and body when there is no
/// report): redact credential-shaped text and make references and mentions inert.
pub fn clean_untrusted(s: &str, secrets: &[&str]) -> String {
    neutralize(&redact(s, secrets))
}

/// HTML entities, which could spell out `#` or `@` (`&#35;`, `&commat;`).
static ENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&(#|[A-Za-z][A-Za-z0-9]*;)").unwrap());
/// `#12`, `owner/repo#12`, `GH-12`.
static SHORT_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(#|\bGH-)(\d)").unwrap());
/// Issue and PR URLs, with any scheme or `www.`.
static URL_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(github\.com/[\w.-]+/[\w.-]+/(?:issues|pull)/)(\d)").unwrap()
});
static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|[^\w])@([A-Za-z0-9])").unwrap());

/// Keep the agent's text from acting on GitHub by itself: a reference after a closing keyword
/// ("Fixes #12") would close that issue when the PR merges, and an @mention notifies that
/// person or team. Markdown has too many ways to hide what renders next to a keyword (HTML
/// comments, escapes, entities, code that isn't code), so every reference and mention is made
/// inert, code included: a zero-width space after the `#`, `GH-` or `@`, or before the number
/// of an issue URL, and entities and HTML comments are escaped. Tekton writes its own
/// `Closes #N`.
fn neutralize(s: &str) -> String {
    let s = ENTITY.replace_all(s, "&amp;$1");
    // HTML comments would hide text from reviewers, or fake the preview webhook's marker.
    let s = s.replace("<!--", "&lt;!--");
    let s = SHORT_REF.replace_all(&s, "$1\u{200B}$2");
    let s = URL_REF.replace_all(&s, "$1\u{200B}$2");
    MENTION.replace_all(&s, "$1@\u{200B}$2").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli_output(structured: serde_json::Value) -> String {
        serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "total_cost_usd": 0.0173736,
            "usage": { "input_tokens": 12, "output_tokens": 345 },
            "structured_output": structured,
        })
        .to_string()
    }

    fn report(structured: serde_json::Value) -> Result<AgentReport, ReportError> {
        parse_cli_output(&cli_output(structured), &[]).report
    }

    #[test]
    fn parses_the_staging_run() {
        // The output of the manual run on staging (Claude Code 2.1.80), trimmed.
        let run = parse_cli_output(
            &cli_output(serde_json::json!({
                "outcome": "changes",
                "title": "Change index message to French",
                "body": "## Summary\n\nResolves #30: Change index message to be in French instead.",
                "reason": "The index route's message was changed as requested in the issue."
            })),
            &[],
        );
        let usage = run.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (12, 345));
        assert_eq!(usage.cost_usd, 0.0173736);
        let report = run.report.unwrap();
        assert_eq!(report.outcome, Outcome::Changes);
        assert_eq!(report.title, "Change index message to French");
        assert_eq!(
            report.body,
            "## Summary\n\nResolves #\u{200B}30: Change index message to be in French instead."
        );
    }

    #[test]
    fn close_issue_needs_close_as() {
        let base = serde_json::json!({
            "outcome": "close_issue", "title": "", "body": "", "reason": "Already fixed in #12."
        });
        assert!(matches!(report(base.clone()), Err(ReportError::Invalid(_))));

        let mut with = base;
        with["close_as"] = "completed".into();
        let r = report(with).unwrap();
        assert_eq!(r.outcome, Outcome::CloseIssue(CloseAs::Completed));
        assert_eq!(CloseAs::NotPlanned.state_reason(), "not_planned");
    }

    #[test]
    fn rejects_bad_reports() {
        let cases = [
            serde_json::json!({ "outcome": "merge", "title": "t", "body": "", "reason": "r" }),
            serde_json::json!({ "outcome": "changes", "title": "t", "body": "", "reason": "r", "base": "main" }),
            serde_json::json!({ "outcome": "changes", "body": "", "reason": "r" }),
            serde_json::json!({ "outcome": "changes", "title": " \n ", "body": "", "reason": "r" }),
            serde_json::json!({ "outcome": "no_changes", "title": "t", "body": "", "reason": "  " }),
        ];
        for case in cases {
            assert!(
                matches!(report(case.clone()), Err(ReportError::Invalid(_))),
                "{case}"
            );
        }
    }

    #[test]
    fn cli_failures() {
        assert!(matches!(
            parse_cli_output("not json", &[]).report,
            Err(ReportError::NotJson(_))
        ));
        let failed = serde_json::json!({
            "type": "result", "subtype": "error_max_turns", "is_error": true, "total_cost_usd": 0.01
        });
        let run = parse_cli_output(&failed.to_string(), &[]);
        assert_eq!(run.report, Err(ReportError::Cli("error_max_turns".into())));
        // A failed run still cost something.
        assert_eq!(run.usage.unwrap().cost_usd, 0.01);

        let mut missing = failed;
        missing["subtype"] = "success".into();
        missing["is_error"] = false.into();
        assert_eq!(
            parse_cli_output(&missing.to_string(), &[]).report,
            Err(ReportError::Missing)
        );
    }

    #[test]
    fn title_is_one_capped_line() {
        let r = report(serde_json::json!({
            "outcome": "changes",
            "title": format!("Fix\nthe\tthing\u{7} {}", "x".repeat(100)),
            "body": "", "reason": ""
        }))
        .unwrap();
        assert!(r.title.starts_with("Fix the thing x"));
        assert_eq!(r.title.chars().count(), TITLE_MAX);
        assert!(r.title.ends_with('…'));
    }

    #[test]
    fn body_and_reason_are_capped() {
        let r = report(serde_json::json!({
            "outcome": "changes", "title": "t",
            "body": "é".repeat(BODY_MAX + 50),
            "reason": "r".repeat(REASON_MAX * 2),
        }))
        .unwrap();
        assert_eq!(r.body.chars().count(), BODY_MAX);
        assert_eq!(r.reason.chars().count(), REASON_MAX);
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abc def", 5), "abc…");
    }

    #[test]
    fn makes_references_inert() {
        let zw = '\u{200B}';
        let cases = [
            ("Fixes #12".to_string(), format!("Fixes #{zw}12")),
            (
                "closes: other/repo#3".into(),
                format!("closes: other/repo#{zw}3"),
            ),
            ("Fix GH-7".into(), format!("Fix GH-{zw}7")),
            // The bypasses from the review: comments, escapes, entities, other URL forms.
            (
                "Fixes <!-- -->#12".into(),
                format!("Fixes &lt;!-- -->#{zw}12"),
            ),
            ("Fixes \\#12".into(), format!("Fixes \\#{zw}12")),
            (
                "Fixes&nbsp;&#35;12".into(),
                format!("Fixes&amp;nbsp;&amp;#{zw}35;12"),
            ),
            (
                "fixes http://www.github.com/o/r/issues/9".into(),
                format!("fixes http://www.github.com/o/r/issues/{zw}9"),
            ),
            (
                "see github.com/o/r/pull/4".into(),
                format!("see github.com/o/r/pull/{zw}4"),
            ),
            (
                "```\nfixes #4\n```".into(),
                format!("```\nfixes #{zw}4\n```"),
            ),
            // Not references: left alone.
            (
                "## Summary, C#, #abc, &copy".into(),
                "## Summary, C#, #abc, &copy".into(),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(neutralize(&input), want, "{input}");
        }
    }

    #[test]
    fn makes_mentions_inert() {
        let zw = '\u{200B}';
        let cases = [
            ("ping @alice", format!("ping @{zw}alice")),
            ("@lambdaclass/team", format!("@{zw}lambdaclass/team")),
            ("(@bob)", format!("(@{zw}bob)")),
            // The bypasses from the review: things that look like code but render as prose.
            (
                "see ``` @org/everyone",
                format!("see ``` @{zw}org/everyone"),
            ),
            ("\\`@alice\\`", format!("\\`@{zw}alice\\`")),
            ("&commat;carol", "&amp;commat;carol".to_string()),
            // Code too: a zero-width space in a decorator is the price.
            ("`@pytest.fixture`", format!("`@{zw}pytest.fixture`")),
            ("mail me at a@b.com", "mail me at a@b.com".to_string()),
            ("@ alone", "@ alone".to_string()),
        ];
        for (input, want) in cases {
            assert_eq!(neutralize(input), want, "{input}");
        }
    }

    #[test]
    fn redacts_secrets() {
        let key = "sk-ant-oat01-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        let cases = [
            (
                format!("the key is {key}"),
                "the key is [redacted]".to_string(),
            ),
            (
                "custom-secret-value-123 leaked".into(),
                "[redacted] leaked".into(),
            ),
            (
                "ghp_abcdefghijklmnopqrstuvwxyz0123".into(),
                "[redacted]".into(),
            ),
            ("AWS AKIAABCDEFGHIJKLMNOP".into(), "AWS [redacted]".into()),
            (
                "jwt eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl".into(),
                "jwt [redacted]".into(),
            ),
            (
                "CLAUDE_CODE_OAUTH_TOKEN=abcdefgh12345".into(),
                "CLAUDE_CODE_OAUTH_TOKEN=[redacted]".into(),
            ),
            (
                "password: \"hunter2hunter2\"".into(),
                "password: \"[redacted]\"".into(),
            ),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----".into(),
                "[redacted]".into(),
            ),
            // Not secrets: commit SHAs and ordinary prose stay.
            (
                "commit 0123456789abcdef0123456789abcdef01234567".into(),
                "commit 0123456789abcdef0123456789abcdef01234567".into(),
            ),
            ("add a token check".into(), "add a token check".into()),
        ];
        for (input, want) in cases {
            assert_eq!(
                redact(&input, &["custom-secret-value-123", "short"]),
                want,
                "{input}"
            );
        }

        // Every field is redacted, before it is cut.
        let r = parse_cli_output(
            &cli_output(serde_json::json!({
                "outcome": "no_changes",
                "title": format!("Leak {key}"),
                "body": "",
                "reason": format!("{} {key}", "x".repeat(REASON_MAX - 10)),
            })),
            &[],
        )
        .report
        .unwrap();
        assert_eq!(r.title, "Leak [redacted]");
        assert!(!r.reason.contains("sk-ant"));
    }

    #[test]
    fn cleans_untrusted_fallback_text() {
        let zw = '\u{200B}';
        assert_eq!(
            clean_untrusted(
                "## Task\n\nFixes #12, cc @team, key sk-ant-abcdefghijklmnopqrstuvwxyz, db hunter2-staging",
                &["hunter2-staging"],
            ),
            format!("## Task\n\nFixes #{zw}12, cc @{zw}team, key [redacted], db [redacted]")
        );
    }

    #[test]
    fn prompt_includes_the_diff_stat() {
        let p = prompt(" app.py | 2 +-\n 1 file changed\n", &[]);
        assert!(p.ends_with("(git diff --stat):\n app.py | 2 +-\n 1 file changed\n"));
        assert!(prompt("  \n", &[]).ends_with("(git diff --stat):\n(no changes)\n"));
        assert!(!p.contains("already pushed"));
        assert!(prompt("", &[7, 12]).contains("already pushed: #7, #12."));
    }

    #[test]
    fn error_summaries_quote_nothing_from_the_report() {
        let leak = "sk-secret-value";
        let errors = [
            ReportError::Exec(format!("exit 1: {leak}")),
            ReportError::NotJson(format!("expected value at {leak}")),
            ReportError::Cli(format!("error_{leak}")),
            ReportError::Missing,
            ReportError::Invalid(format!("unknown variant `{leak}`")),
        ];
        for e in errors {
            assert!(!e.summary().contains(leak), "{e:?}");
        }
        assert_eq!(
            ReportError::Cli("error_max_turns".into()).summary(),
            "the report run ended with error_max_turns"
        );
        // A bad field value from the report is what reached the task log before.
        let bad = report(serde_json::json!({
            "outcome": leak, "title": "t", "body": "", "reason": "r"
        }))
        .unwrap_err();
        assert!(bad.to_string().contains(leak));
        assert!(!bad.summary().contains(leak));
    }

    #[test]
    fn schema_matches_the_caps() {
        let s: serde_json::Value = serde_json::from_str(&schema()).unwrap();
        assert_eq!(s["properties"]["title"]["maxLength"], TITLE_MAX);
        assert_eq!(s["properties"]["body"]["maxLength"], BODY_MAX);
        assert_eq!(s["additionalProperties"], false);
    }
}
