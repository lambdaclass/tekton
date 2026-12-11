//! The report a second Claude writes when an intake task's agent finishes (#208): a PR title
//! and body, or a reason to leave or close the source issue.
//!
//! Its text is untrusted, since issue content can steer it. Tekton only takes text from it,
//! caps and escapes that text here, and decides every target (repo, branch, issue) itself.

use std::fmt;
use std::sync::LazyLock;

use regex::{Captures, Regex};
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
/// of the working tree against the base branch, empty when nothing changed.
pub fn prompt(diff_stat: &str) -> String {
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
         Changes on this branch against the base branch (git diff --stat):\n\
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

/// Parse the stdout of `claude -p --output-format json --json-schema <schema()>`.
pub fn parse_cli_output(stdout: &str) -> ReportRun {
    let stdout = stdout.trim();
    let usage = shell::extract_token_usage(stdout);
    ReportRun {
        usage,
        report: parse_report(stdout),
    }
}

fn parse_report(stdout: &str) -> Result<AgentReport, ReportError> {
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
    validate(raw)
}

fn validate(raw: RawReport) -> Result<AgentReport, ReportError> {
    let outcome = match (raw.outcome, raw.close_as) {
        (RawOutcome::Changes, _) => Outcome::Changes,
        (RawOutcome::NoChanges, _) => Outcome::NoChanges,
        (RawOutcome::CloseIssue, Some(close_as)) => Outcome::CloseIssue(close_as),
        (RawOutcome::CloseIssue, None) => {
            return Err(ReportError::Invalid("close_issue without close_as".into()))
        }
    };

    let title = neutralize(&truncate(&one_line(&raw.title), TITLE_MAX));
    let body = neutralize(&truncate(&multiline(&raw.body), BODY_MAX));
    let reason = neutralize(&truncate(&multiline(&raw.reason), REASON_MAX));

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
fn one_line(s: &str) -> String {
    s.split_whitespace()
        .map(|w| w.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Keep newlines and tabs, drop other control characters, trim the ends.
fn multiline(s: &str) -> String {
    s.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Cut to at most `max` characters, ending in "…" when anything was cut.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// An issue reference: `#12`, `owner/repo#12`, or an issue URL.
const ISSUE_REF: &str = r"(?:[\w.-]+/[\w.-]+)?#\d+|https://github\.com/[\w.-]+/[\w.-]+/issues/\d+";

static CLOSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)\s*:?\s*(?:{ISSUE_REF})(?:(?:\s*,\s*(?:and\s+)?|\s+and\s+)(?:{ISSUE_REF}))*"
    ))
    .unwrap()
});
static REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(ISSUE_REF).unwrap());
static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^\w`])@([A-Za-z0-9])").unwrap());
/// Fenced blocks (an unclosed one runs to the end) and inline code spans.
static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|\z)|`[^`\n]*`").unwrap());

/// Keep the agent's text from acting on GitHub by itself: a closing keyword ("Fixes #12")
/// would close that issue when the PR merges, and an @mention notifies that person or team.
/// References keep their text inside backticks, and mentions get a zero-width space after
/// the `@`. Tekton writes its own `Closes #N` for the source issue.
///
/// Closing keywords are escaped everywhere, code included: `CODE` is looser than GitHub's
/// Markdown, so text it takes for code could render as prose. Mentions skip code, where
/// decorators like `@pytest.fixture` are common and a miss only notifies someone.
fn neutralize(s: &str) -> String {
    let s = CLOSING.replace_all(s, |caps: &Captures| {
        REF.replace_all(&caps[0], |r: &Captures| format!("`{}`", &r[0]))
            .into_owned()
    });
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for code in CODE.find_iter(&s) {
        out.push_str(&escape_mentions(&s[last..code.start()]));
        out.push_str(code.as_str());
        last = code.end();
    }
    out.push_str(&escape_mentions(&s[last..]));
    out
}

fn escape_mentions(s: &str) -> String {
    MENTION
        .replace_all(s, |caps: &Captures| {
            format!("{}@\u{200B}{}", &caps[1], &caps[2])
        })
        .into_owned()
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
        parse_cli_output(&cli_output(structured)).report
    }

    #[test]
    fn parses_the_staging_run() {
        // The output of the manual run on staging (Claude Code 2.1.80), trimmed.
        let run = parse_cli_output(&cli_output(serde_json::json!({
            "outcome": "changes",
            "title": "Change index message to French",
            "body": "## Summary\n\nResolves #30: Change index message to be in French instead.",
            "reason": "The index route's message was changed as requested in the issue."
        })));
        let usage = run.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (12, 345));
        assert_eq!(usage.cost_usd, 0.0173736);
        let report = run.report.unwrap();
        assert_eq!(report.outcome, Outcome::Changes);
        assert_eq!(report.title, "Change index message to French");
        assert_eq!(
            report.body,
            "## Summary\n\nResolves `#30`: Change index message to be in French instead."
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
            parse_cli_output("not json").report,
            Err(ReportError::NotJson(_))
        ));
        let failed = serde_json::json!({
            "type": "result", "subtype": "error_max_turns", "is_error": true, "total_cost_usd": 0.01
        });
        let run = parse_cli_output(&failed.to_string());
        assert_eq!(run.report, Err(ReportError::Cli("error_max_turns".into())));
        // A failed run still cost something.
        assert_eq!(run.usage.unwrap().cost_usd, 0.01);

        let mut missing = failed;
        missing["subtype"] = "success".into();
        missing["is_error"] = false.into();
        assert_eq!(
            parse_cli_output(&missing.to_string()).report,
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
    fn neutralizes_closing_keywords() {
        let cases = [
            ("Fixes #12", "Fixes `#12`"),
            ("closes: #3 and more", "closes: `#3` and more"),
            ("RESOLVED other/repo#7", "RESOLVED `other/repo#7`"),
            ("Fix #1, #2 and #3", "Fix `#1`, `#2` and `#3`"),
            ("Fixes #1, and #2", "Fixes `#1`, and `#2`"),
            (
                "fixed https://github.com/o/r/issues/9.",
                "fixed `https://github.com/o/r/issues/9`.",
            ),
            // Not closing keywords: left alone.
            ("See #12", "See #12"),
            ("prefix #12", "prefix #12"),
            ("Fixes `#12`", "Fixes `#12`"),
        ];
        for (input, want) in cases {
            assert_eq!(neutralize(input), want, "{input}");
        }
    }

    #[test]
    fn neutralizes_mentions() {
        let zw = '\u{200B}';
        let cases = [
            ("ping @alice", format!("ping @{zw}alice")),
            ("@lambdaclass/team", format!("@{zw}lambdaclass/team")),
            ("(@bob)", format!("(@{zw}bob)")),
            ("mail me at a@b.com", "mail me at a@b.com".to_string()),
            ("`@types/node`", "`@types/node`".to_string()),
            ("@ alone", "@ alone".to_string()),
            // Mentions in code are left alone; closing keywords never are.
            (
                "run `npm i @types/node`, then ask @bob",
                format!("run `npm i @types/node`, then ask @{zw}bob"),
            ),
            (
                "```\nfixes #4 @carol\n```\nfixes #5",
                "```\nfixes `#4` @carol\n```\nfixes `#5`".to_string(),
            ),
            (
                "\\`Fixes #6\\` @dave",
                format!("\\`Fixes `#6`\\` @{zw}dave"),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(neutralize(input), want, "{input}");
        }
    }

    #[test]
    fn prompt_includes_the_diff_stat() {
        let p = prompt(" app.py | 2 +-\n 1 file changed\n");
        assert!(p.ends_with("(git diff --stat):\n app.py | 2 +-\n 1 file changed\n"));
        assert!(prompt("  \n").ends_with("(git diff --stat):\n(no changes)\n"));
    }

    #[test]
    fn schema_matches_the_caps() {
        let s: serde_json::Value = serde_json::from_str(&schema()).unwrap();
        assert_eq!(s["properties"]["title"]["maxLength"], TITLE_MAX);
        assert_eq!(s["properties"]["body"]["maxLength"], BODY_MAX);
        assert_eq!(s["additionalProperties"], false);
    }
}
