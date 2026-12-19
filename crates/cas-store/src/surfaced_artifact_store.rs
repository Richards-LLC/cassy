//! Durable context-injection records, append-only skill invocation telemetry,
//! and project-scoped artifact/skill impact aggregates.

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::error::StoreError;
use crate::shared_db::ImmediateTx;
use crate::{Result, shared_db};

/// Mandatory observational caveat emitted by `skill_impact` v2.
pub const SKILL_IMPACT_OBSERVATIONAL_CAVEAT: &str =
    "observational_only_use_frozen_pr_replay_for_causality";

/// SQLite DDL for the append-only session-to-artifact injection ledger.
///
/// The table intentionally does not foreign-key artifact IDs: retired or
/// deleted rules and skills still need their historical impact rows.
pub const SURFACED_ARTIFACT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS surfaced_artifacts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    artifact_id TEXT NOT NULL,
    artifact_type TEXT NOT NULL CHECK (artifact_type IN ('rule', 'skill')),
    artifact_preview TEXT,
    surfaced_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_surfaced_artifacts_session
    ON surfaced_artifacts(session_id, surfaced_at);
CREATE INDEX IF NOT EXISTS idx_surfaced_artifacts_artifact
    ON surfaced_artifacts(artifact_type, artifact_id, surfaced_at);
"#;

/// Statement-level form used by migration m243.
pub const SURFACED_ARTIFACT_SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS surfaced_artifacts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL,
        artifact_id TEXT NOT NULL,
        artifact_type TEXT NOT NULL CHECK (artifact_type IN ('rule', 'skill')),
        artifact_preview TEXT,
        surfaced_at TEXT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_surfaced_artifacts_session
        ON surfaced_artifacts(session_id, surfaced_at)",
    "CREATE INDEX IF NOT EXISTS idx_surfaced_artifacts_artifact
        ON surfaced_artifacts(artifact_type, artifact_id, surfaced_at)",
];

/// Statement-level DDL for append-only `skill_invocations` and session skill
/// catalog presence tables (shared by store init and migration m317).
pub const SKILL_INVOCATIONS_SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS skill_invocations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        event_key TEXT NOT NULL UNIQUE,
        project_id TEXT NOT NULL DEFAULT '',
        session_id TEXT NOT NULL,
        task_id TEXT,
        skill_name TEXT NOT NULL,
        skill_source TEXT NOT NULL CHECK (skill_source IN ('builtin', 'db', 'project_file')),
        trigger_channel TEXT NOT NULL CHECK (trigger_channel IN
            ('mcp_show', 'native_skill_tool', 'file_read', 'shell_read', 'transcript_shell', 'manual_use')),
        resource_path TEXT NOT NULL DEFAULT 'SKILL.md',
        tokens_loaded INTEGER NOT NULL DEFAULT 0,
        harness TEXT NOT NULL DEFAULT 'unknown',
        model TEXT,
        invoked_at TEXT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_skill_invocations_session
        ON skill_invocations(session_id, skill_name)",
    "CREATE INDEX IF NOT EXISTS idx_skill_invocations_task
        ON skill_invocations(project_id, task_id, skill_name)",
    "CREATE INDEX IF NOT EXISTS idx_skill_invocations_skill
        ON skill_invocations(skill_name, invoked_at)",
    "CREATE TRIGGER IF NOT EXISTS skill_invocations_no_update BEFORE UPDATE ON skill_invocations
     BEGIN SELECT RAISE(ABORT, 'skill_invocations is append-only'); END",
    "CREATE TRIGGER IF NOT EXISTS skill_invocations_no_delete BEFORE DELETE ON skill_invocations
     BEGIN SELECT RAISE(ABORT, 'skill_invocations is append-only'); END",
    "CREATE TABLE IF NOT EXISTS session_skill_catalogs (
        session_id TEXT PRIMARY KEY,
        catalog_sha256 TEXT NOT NULL,
        harness TEXT NOT NULL DEFAULT 'unknown',
        installed_count INTEGER NOT NULL DEFAULT 0,
        model_visible_count INTEGER NOT NULL DEFAULT 0,
        recorded_at TEXT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_session_skill_catalogs_hash
        ON session_skill_catalogs(catalog_sha256, harness)",
    "CREATE TABLE IF NOT EXISTS skill_catalog_members (
        catalog_sha256 TEXT NOT NULL,
        skill_name TEXT NOT NULL,
        model_visible INTEGER NOT NULL CHECK (model_visible IN (0, 1)),
        PRIMARY KEY (catalog_sha256, skill_name)
    )",
    "CREATE INDEX IF NOT EXISTS idx_skill_catalog_members_skill
        ON skill_catalog_members(skill_name, model_visible, catalog_sha256)",
];

/// Origin of an invoked skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSourceKind {
    Builtin,
    Db,
    ProjectFile,
}

impl SkillSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Db => "db",
            Self::ProjectFile => "project_file",
        }
    }
}

/// Capture seam that observed a skill invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTriggerChannel {
    McpShow,
    NativeSkillTool,
    FileRead,
    ShellRead,
    TranscriptShell,
    ManualUse,
}

impl SkillTriggerChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::McpShow => "mcp_show",
            Self::NativeSkillTool => "native_skill_tool",
            Self::FileRead => "file_read",
            Self::ShellRead => "shell_read",
            Self::TranscriptShell => "transcript_shell",
            Self::ManualUse => "manual_use",
        }
    }
}

/// One append-only skill invocation event to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSkillInvocation {
    pub event_key: String,
    pub project_id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub skill_name: String,
    pub skill_source: SkillSourceKind,
    pub trigger_channel: SkillTriggerChannel,
    pub resource_path: String,
    pub tokens_loaded: u64,
    pub harness: String,
    pub model: Option<String>,
    pub invoked_at: Option<String>,
}

/// One skill present in a session's installed catalog snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCatalogMember {
    pub skill_name: String,
    pub model_visible: bool,
}

/// Verified skill file read extracted from a path or shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSkillRead {
    pub skill_name: String,
    pub resource_path: String,
    pub resolved_path: Option<PathBuf>,
}

/// One artifact selected for context injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfacedArtifact {
    pub artifact_id: String,
    pub artifact_type: String,
    pub preview: Option<String>,
}

/// Impact summary for one injected rule or skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfacedArtifactImpact {
    pub artifact_id: String,
    pub artifact_type: String,
    pub surfaced_count: u64,
    pub session_count: u64,
    /// Counts distinct sessions by their eventual `sessions.outcome`.
    pub outcome_counts: BTreeMap<String, u64>,
    /// Rule feedback counters. Skills expose invocation counts instead.
    pub helpful_count: u64,
    pub harmful_count: u64,
    pub usage_count: u64,
}

/// Top-level attribution coverage reported on every `skill_impact` v2 call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillImpactCoverage {
    pub total_turns: u64,
    pub superseded_turns_excluded: u64,
    pub foreign_project_turns_excluded: u64,
    pub turns_with_session_and_task: u64,
    pub missing_harness_turns: u64,
    pub mixed_harness_tasks: u64,
    pub agy_turns_without_task_id: u64,
    pub tasks_with_spend_and_verdict: u64,
}

/// Aggregated outcomes for one `(skill, stratum, cohort)` slice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillCohortMetrics {
    pub task_count: u64,
    pub merge_ready_count: u64,
    pub merge_ready_rate: Option<f64>,
    pub median_uncached_plus_output_tokens: Option<f64>,
    pub median_tokens_loaded: Option<f64>,
}

/// Stratified invoked vs. surfaced-not-invoked comparison for one `(task_harness, task_type)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillImpactStratum {
    pub task_harness: String,
    pub task_type: String,
    pub invoked: SkillCohortMetrics,
    pub surfaced_not_invoked: SkillCohortMetrics,
}

/// Per-skill telemetry and observational lift summary in `skill_impact` v2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillImpactV2Entry {
    pub skill_name: String,
    pub installed_sessions: u64,
    pub surfaced_sessions: u64,
    pub invoked_sessions: u64,
    pub invocation_count: u64,
    pub median_tokens_loaded: Option<f64>,
    pub channels: BTreeMap<String, u64>,
    pub invoked_tasks: u64,
    pub surfaced_not_invoked_tasks: u64,
    pub merge_ready_rate: Option<f64>,
    pub baseline_merge_ready_rate: Option<f64>,
    pub median_uncached_plus_output_tokens: Option<f64>,
    pub baseline_median_uncached_plus_output_tokens: Option<f64>,
    pub strata: Vec<SkillImpactStratum>,
}

/// Full `skill_impact` v2 report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillImpactV2Report {
    pub version: u32,
    pub observational_caveat: String,
    pub coverage: SkillImpactCoverage,
    pub skills: Vec<SkillImpactV2Entry>,
    pub artifacts: Vec<SurfacedArtifactImpact>,
}

/// Estimate tokens loaded from exact returned/read bytes (`bytes / 4`).
pub fn estimate_bytes_tokens(bytes: usize) -> u64 {
    (bytes as u64) / 4
}

/// Normalize a skill resource path (`SKILL.md` or `references/...`).
pub fn normalize_skill_resource_path(resource_path: &str) -> String {
    let normalized = resource_path.trim().replace('\\', "/");
    let trimmed = normalized
        .trim_start_matches("./")
        .trim_start_matches('/');
    if trimmed.is_empty() {
        "SKILL.md".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Build the channel-agnostic idempotency key for a skill invocation:
/// `<session_id>|<canonical_call_id>|<skill_name>|<resource_path>`.
///
/// Deliberately omits `trigger_channel` so Seam B (`shell_read`) and Seam C
/// (`transcript_shell`) collapse to one row for the same call, while distinct
/// calls in the same session keep distinct call IDs and preserve repeat counts.
pub fn skill_invocation_event_key(
    session_id: &str,
    canonical_call_id: &str,
    skill_name: &str,
    resource_path: &str,
) -> String {
    format!(
        "{}|{}|{}|{}",
        session_id.trim(),
        canonical_call_id.trim(),
        skill_name.trim(),
        normalize_skill_resource_path(resource_path),
    )
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Normalize whitespace in a shell command for deterministic call-ID hashing.
fn normalize_shell_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// SHA-256 hex digest of a whitespace-normalized shell command.
pub fn shell_command_sha256(command: &str) -> String {
    sha256_hex(&normalize_shell_command(command))
}

/// Canonical call ID for an Antigravity `run_command` captured by Seam B
/// (`PostToolUse`), embedding both the normalized command hash and the native
/// `toolCall.id` so repeat identical commands keep distinct keys while Seam C
/// can match id-less transcript rows against Seam B by normalized command hash.
pub fn agy_shell_hook_call_id(native_call_id: Option<&str>, command: &str) -> String {
    let digest = shell_command_sha256(command);
    let native = native_call_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("0");
    format!("agy-cmd:{digest}:{native}")
}

/// Canonical call ID for an id-less Antigravity `run_command` recovered by
/// Seam C (`transcript_shell`), scoped to the conversation, step, and command hash.
pub fn agy_shell_transcript_call_id(
    conversation_id: &str,
    step_id: &str,
    command_sha256: &str,
) -> String {
    format!(
        "agy-step:{}:{}:{}",
        conversation_id.trim(),
        step_id.trim(),
        command_sha256.trim()
    )
}

/// Deterministic fallback call ID when a harness lacks shared `tool_use_id` /
/// `call_id` between hooks and transcripts:
/// `turn:<turn_seq>:<sha256(normalized_command)>`.
fn deterministic_shell_call_id(turn_seq: &str, command: &str) -> String {
    let seq = turn_seq.trim();
    let seq = if seq.is_empty() { "0" } else { seq };
    let digest = shell_command_sha256(command);
    format!("turn:{seq}:{digest}")
}

/// Choose the shared native call ID when present, otherwise fall back to the
/// deterministic turn+command hash.
pub fn canonical_shell_call_id(
    native_call_id: Option<&str>,
    turn_seq: &str,
    command: &str,
) -> String {
    if let Some(id) = native_call_id.map(str::trim).filter(|id| !id.is_empty()) {
        id.to_string()
    } else {
        deterministic_shell_call_id(turn_seq, command)
    }
}

fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Parse a verified `*/skills/<name>/(SKILL.md|references/*)` path into
/// `(skill_name, resource_path)`.
pub fn parse_verified_skill_path(path: &str) -> Option<(String, String)> {
    let normalized = path.trim().replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let skills_idx = parts.iter().rposition(|segment| *segment == "skills")?;
    let skill_name = *parts.get(skills_idx + 1)?;
    if !is_valid_skill_name(skill_name) {
        return None;
    }
    let rest = parts.get(skills_idx + 2..)?;
    if rest == ["SKILL.md"] {
        return Some((skill_name.to_string(), "SKILL.md".to_string()));
    }
    if rest.len() >= 2
        && rest[0] == "references"
        && rest[1..]
            .iter()
            .all(|part| !part.is_empty() && *part != "." && *part != "..")
    {
        return Some((skill_name.to_string(), rest.join("/")));
    }
    None
}

fn expand_and_resolve_path(raw: &str, cwd: Option<&Path>) -> PathBuf {
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(raw)
        }
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        expanded
    } else if let Some(dir) = cwd {
        dir.join(expanded)
    } else {
        expanded
    }
}

#[derive(Debug, Clone)]
enum ShellToken {
    Word(String),
    InputRedirect,
    OutputRedirect,
}

fn split_shell_segments(command: &str) -> Vec<Vec<ShellToken>> {
    let mut segments: Vec<Vec<ShellToken>> = Vec::new();
    let mut current_tokens: Vec<ShellToken> = Vec::new();
    let mut current_word = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut pending_heredocs: Vec<(String, bool)> = Vec::new();
    let mut chars = command.chars().peekable();

    let parse_heredoc_delimiter =
        |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| -> Option<String> {
            while let Some(&c) = chars.peek() {
                if c == ' ' || c == '\t' {
                    chars.next();
                } else {
                    break;
                }
            }
            let mut delim = String::new();
            let mut quote: Option<char> = None;
            while let Some(&c) = chars.peek() {
                if let Some(q) = quote {
                    chars.next();
                    if c == q {
                        quote = None;
                    } else if q == '"' && c == '\\' {
                        if let Some(next) = chars.next() {
                            delim.push(next);
                        }
                    } else {
                        delim.push(c);
                    }
                    continue;
                }
                match c {
                    '\'' | '"' => {
                        chars.next();
                        quote = Some(c);
                    }
                    '\\' => {
                        chars.next();
                        if let Some(next) = chars.next() {
                            delim.push(next);
                        }
                    }
                    ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '<' | '>' | '#' => break,
                    _ => {
                        chars.next();
                        delim.push(c);
                    }
                }
            }
            (!delim.is_empty()).then_some(delim)
        };
    let consume_heredocs =
        |chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
         heredocs: &mut Vec<(String, bool)>| {
            for (delim, strip_tabs) in heredocs.drain(..) {
                let mut line = String::new();
                for c in chars.by_ref() {
                    if c == '\n' {
                        let candidate = line.trim_end_matches('\r');
                        let candidate = if strip_tabs {
                            candidate.trim_start_matches('\t')
                        } else {
                            candidate
                        };
                        if candidate == delim {
                            break;
                        }
                        line.clear();
                    } else {
                        line.push(c);
                    }
                }
            }
        };

    let flush_word = |word: &mut String, active: &mut bool, tokens: &mut Vec<ShellToken>| {
        if *active {
            tokens.push(ShellToken::Word(std::mem::take(word)));
            *active = false;
        }
    };
    let flush_segment = |tokens: &mut Vec<ShellToken>, segs: &mut Vec<Vec<ShellToken>>| {
        if !tokens.is_empty() {
            segs.push(std::mem::take(tokens));
        }
    };

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current_word.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(next) = chars.next() {
                    current_word.push(next);
                }
            } else {
                current_word.push(ch);
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '\\' => {
                in_word = true;
                if let Some(next) = chars.next() {
                    current_word.push(next);
                }
            }
            '#' if !in_word => {
                // Shell comment until end of line.
                for next in chars.by_ref() {
                    if next == '\n' {
                        flush_segment(&mut current_tokens, &mut segments);
                        if !pending_heredocs.is_empty() {
                            consume_heredocs(&mut chars, &mut pending_heredocs);
                        }
                        break;
                    }
                }
            }
            ' ' | '\t' | '\r' => {
                flush_word(&mut current_word, &mut in_word, &mut current_tokens);
            }
            '\n' => {
                flush_word(&mut current_word, &mut in_word, &mut current_tokens);
                flush_segment(&mut current_tokens, &mut segments);
                if !pending_heredocs.is_empty() {
                    consume_heredocs(&mut chars, &mut pending_heredocs);
                }
            }
            ';' => {
                flush_word(&mut current_word, &mut in_word, &mut current_tokens);
                flush_segment(&mut current_tokens, &mut segments);
            }
            '&' => {
                flush_word(&mut current_word, &mut in_word, &mut current_tokens);
                if chars.peek() == Some(&'&') {
                    chars.next();
                }
                flush_segment(&mut current_tokens, &mut segments);
            }
            '|' => {
                flush_word(&mut current_word, &mut in_word, &mut current_tokens);
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                flush_segment(&mut current_tokens, &mut segments);
            }
            '<' => {
                flush_word(&mut current_word, &mut in_word, &mut current_tokens);
                if chars.peek() == Some(&'<') {
                    chars.next();
                    if chars.peek() == Some(&'<') {
                        // Here-string `<<<`: consume literal operand word, not a file read.
                        chars.next();
                        let _ = parse_heredoc_delimiter(&mut chars);
                    } else {
                        // Heredoc `<<` / `<<-`: record delimiter so body lines are skipped after `\n`.
                        let strip_tabs = if chars.peek() == Some(&'-') {
                            chars.next();
                            true
                        } else {
                            false
                        };
                        if let Some(delim) = parse_heredoc_delimiter(&mut chars) {
                            pending_heredocs.push((delim, strip_tabs));
                        }
                    }
                } else {
                    current_tokens.push(ShellToken::InputRedirect);
                }
            }
            '>' => {
                // Strip leading fd digit like `2>` if it was the entire word.
                if in_word && current_word.bytes().all(|b| b.is_ascii_digit()) {
                    current_word.clear();
                    in_word = false;
                } else {
                    flush_word(&mut current_word, &mut in_word, &mut current_tokens);
                }
                if chars.peek() == Some(&'>') || chars.peek() == Some(&'&') {
                    chars.next();
                }
                current_tokens.push(ShellToken::OutputRedirect);
            }
            _ => {
                in_word = true;
                current_word.push(ch);
            }
        }
    }

    flush_word(&mut current_word, &mut in_word, &mut current_tokens);
    flush_segment(&mut current_tokens, &mut segments);
    segments
}

fn is_env_assignment(word: &str) -> bool {
    let Some((key, _)) = word.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn extract_python_open_paths(snippet: &str) -> Vec<String> {
    if !snippet.contains("open(")
        && !snippet.contains(".read_text(")
        && !snippet.contains(".read_bytes(")
    {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for needle in ["open(", "Path("] {
        let mut rest = snippet;
        while let Some(pos) = rest.find(needle) {
            let after = rest[pos + needle.len()..].trim_start();
            let after = after
                .strip_prefix('r')
                .or_else(|| after.strip_prefix('R'))
                .filter(|s| s.starts_with('"') || s.starts_with('\''))
                .unwrap_or(after);
            if let Some(quote) = after.chars().next().filter(|c| matches!(c, '"' | '\'')) {
                let mut value = String::new();
                let mut chars = after[quote.len_utf8()..].chars();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        if let Some(escaped) = chars.next() {
                            value.push(escaped);
                        }
                    } else if c == quote {
                        closed = true;
                        break;
                    } else {
                        value.push(c);
                    }
                }
                if closed && !value.is_empty() {
                    paths.push(value);
                }
            }
            rest = &rest[pos + needle.len()..];
        }
    }
    paths
}

/// Extract verified skill file reads from a shell command.
///
/// Only genuine file-reading commands (`cat`, `sed` without `-i`, `head`,
/// `tail`, `nl`, `bat`/`batcat`, and `python`/`python3` using `open()` or
/// `Path().read_text/read_bytes`) targeting a verified
/// `*/skills/<name>/(SKILL.md|references/*)` path match. Commands like `rg`,
/// `grep`, `git`, `echo`, `ls`, `find`, etc. never match.
pub fn extract_shell_skill_reads(
    command: &str,
    cwd: Option<&Path>,
    verify_exists: bool,
) -> Vec<VerifiedSkillRead> {
    let mut effective_cwd = cwd.map(Path::to_path_buf);
    let mut results = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();

    for tokens in split_shell_segments(command) {
        // Separate regular words from redirected files.
        let mut words: Vec<String> = Vec::new();
        let mut input_redirects: Vec<String> = Vec::new();
        let mut idx = 0;
        while idx < tokens.len() {
            match &tokens[idx] {
                ShellToken::Word(w) => words.push(w.clone()),
                ShellToken::InputRedirect => {
                    if let Some(ShellToken::Word(path)) = tokens.get(idx + 1) {
                        input_redirects.push(path.clone());
                        idx += 1;
                    }
                }
                ShellToken::OutputRedirect => {
                    if matches!(tokens.get(idx + 1), Some(ShellToken::Word(_))) {
                        idx += 1;
                    }
                }
            }
            idx += 1;
        }

        // Skip leading env assignments and benign command wrappers.
        let mut pos = 0;
        while pos < words.len() && is_env_assignment(&words[pos]) {
            pos += 1;
        }
        while pos < words.len() {
            let base = words[pos].rsplit('/').next().unwrap_or(words[pos].as_str());
            match base {
                "command" => {
                    pos += 1;
                    while pos < words.len() && words[pos].starts_with('-') {
                        pos += 1;
                    }
                }
                "env" => {
                    pos += 1;
                    while pos < words.len()
                        && (words[pos].starts_with('-') || is_env_assignment(&words[pos]))
                    {
                        pos += 1;
                    }
                }
                "timeout" => {
                    pos += 1;
                    while pos < words.len() && words[pos].starts_with('-') {
                        let takes_arg = matches!(words[pos].as_str(), "-k" | "-s" | "--kill-after" | "--signal");
                        pos += if takes_arg { 2 } else { 1 };
                    }
                    // Skip timeout duration argument.
                    if pos < words.len() {
                        pos += 1;
                    }
                }
                _ => break,
            }
        }

        let Some(cmd_word) = words.get(pos) else {
            continue;
        };
        let cmd = cmd_word.rsplit('/').next().unwrap_or(cmd_word.as_str());
        let args = &words[pos + 1..];

        if cmd == "cd" {
            if let Some(target) = args.iter().find(|arg| !arg.starts_with('-')) {
                effective_cwd = Some(expand_and_resolve_path(target, effective_cwd.as_deref()));
            }
            continue;
        }

        let mut candidate_paths: Vec<String> = Vec::new();
        match cmd {
            "cat" => {
                let mut end_of_opts = false;
                for arg in args {
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        continue;
                    }
                    if !end_of_opts && arg.starts_with('-') {
                        continue;
                    }
                    candidate_paths.push(arg.clone());
                }
                candidate_paths.extend(input_redirects);
            }
            "head" | "tail" => {
                let mut i = 0;
                let mut end_of_opts = false;
                while i < args.len() {
                    let arg = &args[i];
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    if !end_of_opts && arg.starts_with('-') {
                        if matches!(arg.as_str(), "-n" | "-c" | "--lines" | "--bytes") {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                    candidate_paths.push(arg.clone());
                    i += 1;
                }
                candidate_paths.extend(input_redirects);
            }
            "sed" => {
                let mut has_explicit_script = false;
                let mut is_in_place = false;
                let mut positionals: Vec<String> = Vec::new();
                let mut i = 0;
                let mut end_of_opts = false;
                while i < args.len() {
                    let arg = &args[i];
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    if !end_of_opts && arg.starts_with('-') {
                        if arg == "--in-place"
                            || arg.starts_with("--in-place=")
                            || arg == "-i"
                            || (arg.starts_with("-i") && !arg.starts_with("--"))
                        {
                            is_in_place = true;
                            break;
                        }
                        if matches!(arg.as_str(), "-e" | "-f" | "--expression" | "--file") {
                            has_explicit_script = true;
                            i += 2;
                            continue;
                        }
                        if arg.starts_with("-e")
                            || arg.starts_with("-f")
                            || arg.starts_with("--expression=")
                            || arg.starts_with("--file=")
                        {
                            has_explicit_script = true;
                        }
                        i += 1;
                        continue;
                    }
                    positionals.push(arg.clone());
                    i += 1;
                }
                if !is_in_place {
                    let file_args = if has_explicit_script {
                        &positionals[..]
                    } else if positionals.len() > 1 {
                        &positionals[1..]
                    } else {
                        &[]
                    };
                    candidate_paths.extend(file_args.iter().cloned());
                    candidate_paths.extend(input_redirects);
                }
            }
            "nl" => {
                let mut i = 0;
                let mut end_of_opts = false;
                while i < args.len() {
                    let arg = &args[i];
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    if !end_of_opts && arg.starts_with('-') {
                        if matches!(
                            arg.as_str(),
                            "-b" | "-d" | "-f" | "-h" | "-i" | "-l" | "-n" | "-s" | "-v" | "-w"
                        ) {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                    candidate_paths.push(arg.clone());
                    i += 1;
                }
                candidate_paths.extend(input_redirects);
            }
            "bat" | "batcat" => {
                let mut i = 0;
                let mut end_of_opts = false;
                while i < args.len() {
                    let arg = &args[i];
                    if !end_of_opts && arg == "--" {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    if !end_of_opts && arg.starts_with('-') {
                        if matches!(
                            arg.as_str(),
                            "-r" | "--line-range"
                                | "-l"
                                | "--language"
                                | "--theme"
                                | "--style"
                                | "-H"
                                | "--highlight-line"
                                | "--tabs"
                                | "--wrap"
                                | "--terminal-width"
                                | "--color"
                                | "--decorations"
                                | "--paging"
                                | "--pager"
                                | "--map-syntax"
                                | "--file-name"
                        ) {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                    candidate_paths.push(arg.clone());
                    i += 1;
                }
                candidate_paths.extend(input_redirects);
            }
            "python" | "python3" => {
                for arg in args {
                    candidate_paths.extend(extract_python_open_paths(arg));
                }
            }
            _ => {}
        }

        for raw in candidate_paths {
            let resolved = expand_and_resolve_path(&raw, effective_cwd.as_deref());
            let path_for_parse = resolved.to_string_lossy();
            let parsed = parse_verified_skill_path(&path_for_parse)
                .or_else(|| parse_verified_skill_path(&raw));
            let Some((skill_name, resource_path)) = parsed else {
                continue;
            };
            if verify_exists && !resolved.is_file() {
                continue;
            }
            if seen.insert((skill_name.clone(), resource_path.clone())) {
                results.push(VerifiedSkillRead {
                    skill_name,
                    resource_path,
                    resolved_path: Some(resolved),
                });
            }
        }
    }

    results
}

fn table_exists(conn: &Connection, table_name: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table_name],
        |row| row.get::<_, bool>(0),
    )
    .map_err(StoreError::Database)
}

fn median_u64(values: &mut [u64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid] as f64)
    } else {
        Some((values[mid - 1] as f64 + values[mid] as f64) / 2.0)
    }
}

#[derive(Default)]
struct CohortAccumulator {
    task_count: u64,
    merge_ready_count: u64,
    spend_tokens: Vec<u64>,
    tokens_loaded: Vec<u64>,
}

impl CohortAccumulator {
    fn into_metrics(mut self) -> SkillCohortMetrics {
        let merge_ready_rate = (self.task_count > 0)
            .then(|| self.merge_ready_count as f64 / self.task_count as f64);
        SkillCohortMetrics {
            task_count: self.task_count,
            merge_ready_count: self.merge_ready_count,
            merge_ready_rate,
            median_uncached_plus_output_tokens: median_u64(&mut self.spend_tokens),
            median_tokens_loaded: median_u64(&mut self.tokens_loaded),
        }
    }
}

/// SQLite store for batched SessionStart surface writes, append-only skill
/// invocations, catalog presence snapshots, and impact reports.
pub struct SqliteSurfacedArtifactStore {
    conn: Arc<Mutex<rusqlite::Connection>>,
}

impl SqliteSurfacedArtifactStore {
    pub fn open(cas_dir: &Path) -> Result<Self> {
        let conn = shared_db::shared_connection(&cas_dir.join("cas.db"))?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    pub fn init(&self) -> Result<()> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        conn.execute_batch(SURFACED_ARTIFACT_SCHEMA)?;
        for statement in SKILL_INVOCATIONS_SCHEMA_STATEMENTS {
            conn.execute(statement, [])?;
        }
        Ok(())
    }

    /// Persist all artifacts from one context build in one write transaction.
    /// Rule counters are updated in the same transaction as their audit rows,
    /// avoiding one SQLite write/fsync per injected rule.
    pub fn record_batch(&self, session_id: &str, artifacts: &[SurfacedArtifact]) -> Result<usize> {
        if session_id.trim().is_empty() {
            return Err(StoreError::Parse(
                "surface records require a non-empty session ID".to_string(),
            ));
        }
        for artifact in artifacts {
            if !matches!(artifact.artifact_type.as_str(), "rule" | "skill") {
                return Err(StoreError::Parse(format!(
                    "unsupported surfaced artifact type: {}",
                    artifact.artifact_type
                )));
            }
            if artifact.artifact_id.trim().is_empty() {
                return Err(StoreError::Parse(
                    "surface records require a non-empty artifact ID".to_string(),
                ));
            }
        }
        if artifacts.is_empty() {
            return Ok(0);
        }

        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let tx = ImmediateTx::new(&conn)?;
        let surfaced_at = Utc::now().to_rfc3339();
        for artifact in artifacts {
            tx.execute(
                "INSERT INTO surfaced_artifacts
                 (session_id, artifact_id, artifact_type, artifact_preview, surfaced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session_id,
                    artifact.artifact_id,
                    artifact.artifact_type,
                    artifact.preview,
                    surfaced_at,
                ],
            )?;
            if artifact.artifact_type == "rule" {
                tx.execute(
                    "UPDATE rules
                     SET surface_count = MIN(surface_count + 1, 2147483647)
                     WHERE id = ?1",
                    params![artifact.artifact_id],
                )?;
            }
        }
        tx.commit()?;
        Ok(artifacts.len())
    }

    /// Append one skill invocation row using `INSERT OR IGNORE` on `event_key`.
    /// Returns `true` when inserted and `false` when deduplicated.
    pub fn record_skill_invocation(&self, invocation: &NewSkillInvocation) -> Result<bool> {
        if invocation.event_key.trim().is_empty() {
            return Err(StoreError::Parse(
                "skill invocation requires a non-empty event_key".to_string(),
            ));
        }
        if invocation.session_id.trim().is_empty() {
            return Err(StoreError::Parse(
                "skill invocation requires a non-empty session_id".to_string(),
            ));
        }
        if invocation.skill_name.trim().is_empty() {
            return Err(StoreError::Parse(
                "skill invocation requires a non-empty skill_name".to_string(),
            ));
        }

        let resource_path = normalize_skill_resource_path(&invocation.resource_path);
        let harness = if invocation.harness.trim().is_empty() {
            "unknown"
        } else {
            invocation.harness.trim()
        };
        let invoked_at = invocation
            .invoked_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        let task_id = invocation
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let model = invocation
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());

        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let changed = conn.execute(
            "INSERT OR IGNORE INTO skill_invocations
             (event_key, project_id, session_id, task_id, skill_name, skill_source,
              trigger_channel, resource_path, tokens_loaded, harness, model, invoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                invocation.event_key.trim(),
                invocation.project_id.trim(),
                invocation.session_id.trim(),
                task_id,
                invocation.skill_name.trim(),
                invocation.skill_source.as_str(),
                invocation.trigger_channel.as_str(),
                resource_path,
                invocation.tokens_loaded.min(i64::MAX as u64) as i64,
                harness,
                model,
                invoked_at,
            ],
        )?;
        Ok(changed > 0)
    }

    /// Record a content-addressed skill catalog snapshot for a session.
    ///
    /// Identical catalogs across sessions share one set of `skill_catalog_members`
    /// rows keyed by `catalog_sha256`.
    pub fn record_session_skill_catalog(
        &self,
        session_id: &str,
        harness: &str,
        members: &[SkillCatalogMember],
    ) -> Result<String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err(StoreError::Parse(
                "session skill catalog requires a non-empty session_id".to_string(),
            ));
        }
        let harness = if harness.trim().is_empty() {
            "unknown"
        } else {
            harness.trim()
        };

        let mut canonical: BTreeMap<String, bool> = BTreeMap::new();
        for member in members {
            let name = member.skill_name.trim();
            if !name.is_empty() {
                canonical.insert(name.to_string(), member.model_visible);
            }
        }

        let mut fingerprint = String::new();
        for (name, visible) in &canonical {
            let _ = writeln!(fingerprint, "{name}|{}", u8::from(*visible));
        }
        let catalog_sha256 = sha256_hex(&fingerprint);
        let installed_count = canonical.len() as i64;
        let model_visible_count = canonical.values().filter(|&&v| v).count() as i64;
        let recorded_at = Utc::now().to_rfc3339();

        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let tx = ImmediateTx::new(&conn)?;
        let already_recorded: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM skill_catalog_members WHERE catalog_sha256 = ?1)",
                params![&catalog_sha256],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !already_recorded {
            for (skill_name, model_visible) in &canonical {
                tx.execute(
                    "INSERT OR IGNORE INTO skill_catalog_members
                     (catalog_sha256, skill_name, model_visible)
                     VALUES (?1, ?2, ?3)",
                    params![&catalog_sha256, skill_name, i64::from(*model_visible)],
                )?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO session_skill_catalogs
             (session_id, catalog_sha256, harness, installed_count, model_visible_count, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                &catalog_sha256,
                harness,
                installed_count,
                model_visible_count,
                recorded_at,
            ],
        )?;
        tx.commit()?;
        Ok(catalog_sha256)
    }

    /// Count Seam B (`shell_read`) invocations already recorded for an
    /// Antigravity normalized command in one session so Seam C (`transcript_shell`)
    /// skips calls already captured by `PostToolUse` when Agy transcripts omit
    /// `toolCall.id`.
    pub fn count_agy_hook_shell_reads(
        &self,
        session_id: &str,
        skill_name: &str,
        resource_path: &str,
        command_sha256: &str,
    ) -> Result<u64> {
        let session = session_id.trim();
        let skill = skill_name.trim();
        let resource = normalize_skill_resource_path(resource_path);
        let digest = command_sha256.trim();
        if session.is_empty() || skill.is_empty() || digest.is_empty() {
            return Ok(0);
        }
        let prefix = format!("{session}|agy-cmd:{digest}:");
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        conn.query_row(
            "SELECT COUNT(*)
             FROM skill_invocations
             WHERE session_id = ?1
               AND skill_name = ?2
               AND resource_path = ?3
               AND trigger_channel = 'shell_read'
               AND substr(event_key, 1, length(?4)) = ?4",
            params![session, skill, resource, prefix],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count.max(0) as u64)
        .map_err(StoreError::Database)
    }

    /// Return the number of persisted rows for one session.
    pub fn count_for_session(&self, session_id: &str) -> Result<u64> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        conn.query_row(
            "SELECT COUNT(*) FROM surfaced_artifacts WHERE session_id = ?1",
            params![session_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count.max(0) as u64)
        .map_err(StoreError::Database)
    }

    /// Aggregate injected artifacts and join each row to its session outcome.
    pub fn aggregate(&self, limit: usize) -> Result<Vec<SurfacedArtifactImpact>> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        Self::aggregate_on_conn(&conn, limit)
    }

    fn aggregate_on_conn(conn: &Connection, limit: usize) -> Result<Vec<SurfacedArtifactImpact>> {
        let has_rules = table_exists(conn, "rules")?;
        let has_skills = table_exists(conn, "skills")?;
        let has_sessions = table_exists(conn, "sessions")?;

        let rules_cte = if has_rules {
            "SELECT id, helpful_count, harmful_count FROM rules"
        } else {
            "SELECT '' AS id, 0 AS helpful_count, 0 AS harmful_count WHERE 0"
        };
        let skills_cte = if has_skills {
            "SELECT id, usage_count FROM skills"
        } else {
            "SELECT '' AS id, 0 AS usage_count WHERE 0"
        };

        let sql = format!(
            "WITH
             rules_src AS ({rules_cte}),
             skills_src AS ({skills_cte}),
             invocations_by_skill AS (
                 SELECT skill_name, COUNT(*) AS inv_count
                 FROM skill_invocations
                 GROUP BY skill_name
             )
             SELECT sa.artifact_id, sa.artifact_type,
                    COUNT(*) AS surfaced_count,
                    COUNT(DISTINCT sa.session_id) AS session_count,
                    CASE WHEN sa.artifact_type = 'rule'
                         THEN COALESCE(MAX(r.helpful_count), 0) ELSE 0 END,
                    CASE WHEN sa.artifact_type = 'rule'
                         THEN COALESCE(MAX(r.harmful_count), 0) ELSE 0 END,
                    CASE WHEN sa.artifact_type = 'skill'
                         THEN MAX(COALESCE(MAX(sk.usage_count), 0), COALESCE(MAX(inv.inv_count), 0))
                         ELSE 0 END
             FROM surfaced_artifacts sa
             LEFT JOIN rules_src r
               ON sa.artifact_type = 'rule' AND r.id = sa.artifact_id
             LEFT JOIN skills_src sk
               ON sa.artifact_type = 'skill' AND sk.id = sa.artifact_id
             LEFT JOIN invocations_by_skill inv
               ON sa.artifact_type = 'skill' AND inv.skill_name = sa.artifact_id
             GROUP BY sa.artifact_id, sa.artifact_type
             ORDER BY surfaced_count DESC, sa.artifact_type, sa.artifact_id
             LIMIT ?1"
        );

        let mut stmt = conn.prepare(&sql)?;
        let mut impacts = stmt
            .query_map(params![limit as i64], |row| {
                Ok(SurfacedArtifactImpact {
                    artifact_id: row.get(0)?,
                    artifact_type: row.get(1)?,
                    surfaced_count: row.get::<_, i64>(2)?.max(0) as u64,
                    session_count: row.get::<_, i64>(3)?.max(0) as u64,
                    outcome_counts: BTreeMap::new(),
                    helpful_count: row.get::<_, i64>(4)?.max(0) as u64,
                    harmful_count: row.get::<_, i64>(5)?.max(0) as u64,
                    usage_count: row.get::<_, i64>(6)?.max(0) as u64,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        if has_sessions && !impacts.is_empty() {
            let impact_indexes: HashMap<(String, String), usize> = impacts
                .iter()
                .enumerate()
                .map(|(index, impact)| {
                    (
                        (impact.artifact_id.clone(), impact.artifact_type.clone()),
                        index,
                    )
                })
                .collect();

            let mut outcome_stmt = conn.prepare(
                "SELECT sa.artifact_id, sa.artifact_type, s.outcome,
                        COUNT(DISTINCT sa.session_id)
                 FROM surfaced_artifacts sa
                 JOIN sessions s ON s.session_id = sa.session_id
                 WHERE s.outcome IS NOT NULL
                 GROUP BY sa.artifact_id, sa.artifact_type, s.outcome",
            )?;
            let outcome_rows = outcome_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?.max(0) as u64,
                ))
            })?;
            for row in outcome_rows {
                let (artifact_id, artifact_type, outcome, count) = row?;
                if let Some(index) = impact_indexes.get(&(artifact_id, artifact_type)) {
                    impacts[*index].outcome_counts.insert(outcome, count);
                }
            }
        }
        Ok(impacts)
    }

    /// Compute the project-scoped, supersession-resolved, independently
    /// pre-aggregated `skill_impact` v2 report with mandatory coverage metrics.
    pub fn skill_impact_v2(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<SkillImpactV2Report> {
        let conn = crate::shared_db::lock_connection_recovering(&self.conn)?;
        let project_scope = project_id.map(str::trim).unwrap_or("");
        let limit = limit.clamp(1, 1_000);

        let has_quality_events = table_exists(&conn, "quality_events")?;
        let has_tasks = table_exists(&conn, "tasks")?;
        let has_verifications = table_exists(&conn, "verifications")?;
        let has_task_leases = table_exists(&conn, "task_leases")?;
        let has_task_lease_history = table_exists(&conn, "task_lease_history")?;
        let has_agents = table_exists(&conn, "agents")?;

        let quality_events_src = if has_quality_events {
            "SELECT id, kind, project_id, origin, actor, task_id, payload FROM quality_events"
        } else {
            "SELECT '' AS id, '' AS kind, '' AS project_id, 'local' AS origin,
                    NULL AS actor, NULL AS task_id, '{}' AS payload WHERE 0"
        };
        let tasks_src = if has_tasks {
            "SELECT id, status, task_type, terminal_outcome, origin_project FROM tasks"
        } else {
            "SELECT '' AS id, '' AS status, '' AS task_type, NULL AS terminal_outcome,
                    NULL AS origin_project WHERE 0"
        };
        let verifications_src = if has_verifications {
            "SELECT task_id, status FROM verifications"
        } else {
            "SELECT '' AS task_id, '' AS status WHERE 0"
        };
        let agents_src = if has_agents {
            "SELECT id, cc_session_id, metadata FROM agents"
        } else {
            "SELECT '' AS id, NULL AS cc_session_id, '{}' AS metadata WHERE 0"
        };
        let leases_src = match (has_task_leases, has_task_lease_history) {
            (true, true) => {
                "SELECT task_id, agent_id FROM task_leases
                 UNION
                 SELECT task_id, agent_id FROM task_lease_history"
            }
            (true, false) => "SELECT task_id, agent_id FROM task_leases",
            (false, true) => "SELECT task_id, agent_id FROM task_lease_history",
            (false, false) => "SELECT '' AS task_id, '' AS agent_id WHERE 0",
        };

        let shared_ctes = format!(
            "WITH
            qe_src AS ({quality_events_src}),
            tasks_src AS ({tasks_src}),
            local_tasks AS (
                SELECT id, status, task_type, terminal_outcome, COALESCE(origin_project, '') AS project_id
                FROM tasks_src
                WHERE origin_project IS NULL OR origin_project = '' OR ?1 = '' OR origin_project = ?1
            ),
            verifications_src AS ({verifications_src}),
            agents_src AS ({agents_src}),
            leases_src AS ({leases_src}),
            all_turns AS (
                SELECT id, project_id, origin, actor, task_id, payload
                FROM qe_src
                WHERE kind = 'turn'
            ),
            local_turns AS (
                SELECT id, project_id, origin, actor, task_id, payload
                FROM all_turns
                WHERE origin = 'local' OR project_id = '' OR (?1 != '' AND project_id = ?1)
            ),
            superseded_ids AS (
                SELECT DISTINCT project_id, json_extract(payload, '$.supersedes') AS superseded_id
                FROM local_turns
                WHERE json_extract(payload, '$.supersedes') IS NOT NULL
                  AND json_extract(payload, '$.supersedes') != ''
            ),
            effective_turns AS (
                SELECT lt.id,
                       lt.project_id,
                       lt.actor AS session_id,
                       lt.task_id,
                       COALESCE(NULLIF(json_extract(lt.payload, '$.spend.harness'), ''), 'unknown') AS harness,
                       COALESCE(CAST(json_extract(lt.payload, '$.input_tokens') AS INTEGER), 0) AS input_tokens,
                       COALESCE(CAST(json_extract(lt.payload, '$.spend.cached_input_tokens') AS INTEGER), 0) AS cached_input_tokens,
                       CASE
                           WHEN COALESCE(CAST(json_extract(lt.payload, '$.input_tokens') AS INTEGER), 0)
                                > COALESCE(CAST(json_extract(lt.payload, '$.spend.cached_input_tokens') AS INTEGER), 0)
                           THEN COALESCE(CAST(json_extract(lt.payload, '$.input_tokens') AS INTEGER), 0)
                                - COALESCE(CAST(json_extract(lt.payload, '$.spend.cached_input_tokens') AS INTEGER), 0)
                           ELSE 0
                       END AS uncached_input_tokens,
                       COALESCE(CAST(json_extract(lt.payload, '$.output_tokens') AS INTEGER), 0) AS output_tokens,
                       COALESCE(CAST(json_extract(lt.payload, '$.minutes') AS REAL), 0.0) AS minutes
                FROM local_turns lt
                WHERE NOT EXISTS (
                    SELECT 1 FROM superseded_ids s
                    WHERE s.project_id = lt.project_id AND s.superseded_id = lt.id
                )
            ),
            local_skill_invocations AS (
                SELECT *
                FROM skill_invocations
                WHERE ?1 = '' OR project_id = '' OR project_id = ?1
            ),
            session_task_map AS (
                SELECT DISTINCT project_id, session_id, task_id, harness
                FROM (
                    SELECT et.project_id, et.session_id, et.task_id, et.harness
                    FROM effective_turns et
                    WHERE et.session_id IS NOT NULL AND et.session_id != ''
                      AND et.task_id IS NOT NULL AND et.task_id != ''
                    UNION
                    SELECT si.project_id, si.session_id, si.task_id,
                           COALESCE(NULLIF(si.harness, ''), 'unknown') AS harness
                    FROM local_skill_invocations si
                    WHERE si.task_id IS NOT NULL AND si.task_id != ''
                    UNION
                    SELECT lt.project_id, l.agent_id AS session_id, l.task_id,
                           COALESCE(
                               NULLIF(json_extract(a.metadata, '$.worker_cli'), ''),
                               NULLIF(json_extract(a.metadata, '$.supervisor_cli'), ''),
                               'unknown'
                           ) AS harness
                    FROM leases_src l
                    JOIN local_tasks lt ON lt.id = l.task_id
                    LEFT JOIN agents_src a ON a.id = l.agent_id
                    WHERE l.agent_id IS NOT NULL AND l.agent_id != ''
                    UNION
                    SELECT lt.project_id, a.cc_session_id AS session_id, l.task_id,
                           COALESCE(
                               NULLIF(json_extract(a.metadata, '$.worker_cli'), ''),
                               NULLIF(json_extract(a.metadata, '$.supervisor_cli'), ''),
                               'unknown'
                           ) AS harness
                    FROM leases_src l
                    JOIN local_tasks lt ON lt.id = l.task_id
                    JOIN agents_src a ON a.id = l.agent_id
                    WHERE a.cc_session_id IS NOT NULL AND a.cc_session_id != ''
                      AND a.cc_session_id != l.agent_id
                )
            ),
            turns_by_task_harness AS (
                SELECT task_id,
                       harness,
                       SUM(input_tokens) AS total_input,
                       SUM(cached_input_tokens) AS total_cached,
                       SUM(uncached_input_tokens) AS total_uncached_input,
                       SUM(output_tokens) AS total_output,
                       SUM(minutes) AS total_minutes
                FROM effective_turns
                WHERE task_id IS NOT NULL AND task_id != ''
                GROUP BY task_id, harness
            ),
            task_spend AS (
                SELECT task_id,
                       CASE WHEN COUNT(DISTINCT harness) = 1 THEN MIN(harness) ELSE 'mixed_harness' END AS task_harness,
                       SUM(total_input) AS total_input,
                       SUM(total_cached) AS total_cached,
                       SUM(total_uncached_input) AS total_uncached_input,
                       SUM(total_output) AS total_output,
                       SUM(total_uncached_input) + SUM(total_output) AS uncached_plus_output_tokens,
                       SUM(total_minutes) AS total_minutes
                FROM turns_by_task_harness
                GROUP BY task_id
            ),
            task_harness_from_map AS (
                SELECT task_id,
                       CASE WHEN COUNT(DISTINCT harness) = 1 THEN MIN(harness) ELSE 'mixed_harness' END AS map_harness
                FROM session_task_map
                GROUP BY task_id
            ),
            verifications_by_task AS (
                SELECT task_id,
                       SUM(CASE WHEN status = 'approved' THEN 1 ELSE 0 END) AS approved_count,
                       SUM(CASE WHEN status = 'rejected' THEN 1 ELSE 0 END) AS rejected_count,
                       SUM(CASE WHEN status = 'error' THEN 1 ELSE 0 END) AS error_count
                FROM verifications_src
                GROUP BY task_id
            ),
            escapes_by_task AS (
                SELECT task_id, COUNT(*) AS escape_count
                FROM qe_src
                WHERE kind = 'escape'
                  AND task_id IS NOT NULL AND task_id != ''
                  AND (origin = 'local' OR project_id = '' OR (?1 != '' AND project_id = ?1))
                GROUP BY task_id
            ),
            single_task_sessions AS (
                SELECT session_id, MIN(task_id) AS only_task_id
                FROM session_task_map
                GROUP BY session_id
                HAVING COUNT(DISTINCT task_id) = 1
            ),
            invocations_resolved AS (
                SELECT si.skill_name,
                       COALESCE(NULLIF(si.task_id, ''), sts.only_task_id) AS task_id,
                       si.session_id,
                       si.tokens_loaded,
                       si.trigger_channel
                FROM local_skill_invocations si
                LEFT JOIN single_task_sessions sts
                  ON (si.task_id IS NULL OR si.task_id = '') AND sts.session_id = si.session_id
            ),
            invocations_by_task AS (
                SELECT skill_name,
                       task_id,
                       COUNT(*) AS invocation_count,
                       COUNT(DISTINCT session_id) AS distinct_sessions,
                       SUM(tokens_loaded) AS total_tokens_loaded
                FROM invocations_resolved
                WHERE task_id IS NOT NULL AND task_id != ''
                GROUP BY skill_name, task_id
            ),
            surfaced_skill_tasks AS (
                SELECT DISTINCT scm.skill_name, stm.task_id
                FROM session_skill_catalogs ssc
                JOIN skill_catalog_members scm ON scm.catalog_sha256 = ssc.catalog_sha256
                JOIN session_task_map stm ON stm.session_id = ssc.session_id
                WHERE scm.model_visible = 1
                UNION
                SELECT DISTINCT sa.artifact_id AS skill_name, stm.task_id
                FROM surfaced_artifacts sa
                JOIN session_task_map stm ON stm.session_id = sa.session_id
                WHERE sa.artifact_type = 'skill'
            ),
            skill_task_universe AS (
                SELECT skill_name, task_id FROM surfaced_skill_tasks
                UNION
                SELECT skill_name, task_id FROM invocations_by_task
            ),
            skill_task_cohorts AS (
                SELECT u.skill_name,
                       u.task_id,
                       CASE WHEN COALESCE(ibt.invocation_count, 0) > 0
                            THEN 'invoked' ELSE 'surfaced_not_invoked' END AS cohort,
                       COALESCE(ts.task_harness, thm.map_harness, 'unknown') AS task_harness,
                       COALESCE(NULLIF(lt.task_type, ''), 'unknown') AS task_type,
                       CASE WHEN lt.status = 'closed'
                                 AND (
                                     lt.terminal_outcome = 'delivered'
                                     OR (json_valid(lt.terminal_outcome)
                                         AND json_extract(lt.terminal_outcome, '$.kind') = 'delivered')
                                 )
                                 AND COALESCE(v.approved_count, 0) >= 1
                                 AND COALESCE(v.rejected_count, 0) = 0
                                 AND COALESCE(e.escape_count, 0) = 0
                            THEN 1 ELSE 0 END AS first_pass_merge_ready,
                       CASE WHEN ts.task_id IS NOT NULL THEN 1 ELSE 0 END AS has_spend,
                       COALESCE(ts.uncached_plus_output_tokens, 0) AS uncached_plus_output_tokens,
                       COALESCE(ibt.total_tokens_loaded, 0) AS total_tokens_loaded
                FROM skill_task_universe u
                LEFT JOIN invocations_by_task ibt
                  ON ibt.skill_name = u.skill_name AND ibt.task_id = u.task_id
                LEFT JOIN task_spend ts ON ts.task_id = u.task_id
                LEFT JOIN task_harness_from_map thm ON thm.task_id = u.task_id
                LEFT JOIN verifications_by_task v ON v.task_id = u.task_id
                LEFT JOIN escapes_by_task e ON e.task_id = u.task_id
                LEFT JOIN local_tasks lt ON lt.id = u.task_id
            )"
        );

        // 1. Coverage block.
        let coverage_sql = format!(
            "{shared_ctes}
            SELECT
                (SELECT COUNT(*) FROM all_turns) AS total_turns,
                (SELECT COUNT(*) FROM local_turns lt
                 WHERE EXISTS (
                     SELECT 1 FROM superseded_ids s
                     WHERE s.project_id = lt.project_id AND s.superseded_id = lt.id
                 )) AS superseded_turns_excluded,
                (SELECT COUNT(*) FROM all_turns
                 WHERE NOT (origin = 'local' OR project_id = '' OR (?1 != '' AND project_id = ?1))) AS foreign_project_turns_excluded,
                (SELECT COUNT(*) FROM effective_turns
                 WHERE session_id IS NOT NULL AND session_id != ''
                   AND task_id IS NOT NULL AND task_id != '') AS turns_with_session_and_task,
                (SELECT COUNT(*) FROM effective_turns WHERE harness = 'unknown') AS missing_harness_turns,
                (SELECT COUNT(*) FROM task_spend WHERE task_harness = 'mixed_harness') AS mixed_harness_tasks,
                (SELECT COUNT(*) FROM effective_turns
                 WHERE harness = 'agy' AND (task_id IS NULL OR task_id = '')) AS agy_turns_without_task_id,
                (SELECT COUNT(*) FROM task_spend ts
                 JOIN verifications_by_task v ON v.task_id = ts.task_id) AS tasks_with_spend_and_verdict"
        );
        let coverage = conn.query_row(&coverage_sql, params![project_scope], |row| {
            Ok(SkillImpactCoverage {
                total_turns: row.get::<_, i64>(0)?.max(0) as u64,
                superseded_turns_excluded: row.get::<_, i64>(1)?.max(0) as u64,
                foreign_project_turns_excluded: row.get::<_, i64>(2)?.max(0) as u64,
                turns_with_session_and_task: row.get::<_, i64>(3)?.max(0) as u64,
                missing_harness_turns: row.get::<_, i64>(4)?.max(0) as u64,
                mixed_harness_tasks: row.get::<_, i64>(5)?.max(0) as u64,
                agy_turns_without_task_id: row.get::<_, i64>(6)?.max(0) as u64,
                tasks_with_spend_and_verdict: row.get::<_, i64>(7)?.max(0) as u64,
            })
        })?;

        // 2. Per-skill session funnel counts (installed, surfaced, invoked).
        #[derive(Default)]
        struct SkillBuilder {
            installed_sessions: u64,
            surfaced_sessions: u64,
            invoked_sessions: u64,
            invocation_count: u64,
            tokens_loaded_samples: Vec<u64>,
            channels: BTreeMap<String, u64>,
            invoked_all: CohortAccumulator,
            baseline_all: CohortAccumulator,
            strata: BTreeMap<(String, String), (CohortAccumulator, CohortAccumulator)>,
        }

        let mut builders: BTreeMap<String, SkillBuilder> = BTreeMap::new();

        {
            let mut stmt = conn.prepare(
                "SELECT scm.skill_name, COUNT(DISTINCT ssc.session_id)
                 FROM session_skill_catalogs ssc
                 JOIN skill_catalog_members scm ON scm.catalog_sha256 = ssc.catalog_sha256
                 GROUP BY scm.skill_name",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u64))
            })?;
            for row in rows {
                let (skill_name, count) = row?;
                builders.entry(skill_name).or_default().installed_sessions = count;
            }
        }

        {
            let mut stmt = conn.prepare(
                "SELECT skill_name, COUNT(DISTINCT session_id)
                 FROM (
                     SELECT scm.skill_name AS skill_name, ssc.session_id AS session_id
                     FROM session_skill_catalogs ssc
                     JOIN skill_catalog_members scm ON scm.catalog_sha256 = ssc.catalog_sha256
                     WHERE scm.model_visible = 1
                     UNION
                     SELECT sa.artifact_id AS skill_name, sa.session_id AS session_id
                     FROM surfaced_artifacts sa
                     WHERE sa.artifact_type = 'skill'
                 )
                 GROUP BY skill_name",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u64))
            })?;
            for row in rows {
                let (skill_name, count) = row?;
                builders.entry(skill_name).or_default().surfaced_sessions = count;
            }
        }

        {
            let mut stmt = conn.prepare(
                "SELECT skill_name, COUNT(DISTINCT session_id), COUNT(*)
                 FROM skill_invocations
                 WHERE ?1 = '' OR project_id = '' OR project_id = ?1
                 GROUP BY skill_name",
            )?;
            let rows = stmt.query_map(params![project_scope], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as u64,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?;
            for row in rows {
                let (skill_name, sessions, invocations) = row?;
                let entry = builders.entry(skill_name).or_default();
                entry.invoked_sessions = sessions;
                entry.invocation_count = invocations;
            }
        }

        {
            let mut stmt = conn.prepare(
                "SELECT skill_name, trigger_channel, tokens_loaded
                 FROM skill_invocations
                 WHERE ?1 = '' OR project_id = '' OR project_id = ?1",
            )?;
            let rows = stmt.query_map(params![project_scope], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?;
            for row in rows {
                let (skill_name, channel, tokens_loaded) = row?;
                let entry = builders.entry(skill_name).or_default();
                *entry.channels.entry(channel).or_insert(0) += 1;
                entry.tokens_loaded_samples.push(tokens_loaded);
            }
        }

        // 3. Stratified task-level cohorts (1 row per (skill_name, task_id)).
        let cohort_sql = format!(
            "{shared_ctes}
            SELECT skill_name,
                   cohort,
                   task_harness,
                   task_type,
                   first_pass_merge_ready,
                   has_spend,
                   uncached_plus_output_tokens,
                   total_tokens_loaded
            FROM skill_task_cohorts"
        );
        {
            let mut stmt = conn.prepare(&cohort_sql)?;
            let rows = stmt.query_map(params![project_scope], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)? != 0,
                    row.get::<_, i64>(5)? != 0,
                    row.get::<_, i64>(6)?.max(0) as u64,
                    row.get::<_, i64>(7)?.max(0) as u64,
                ))
            })?;
            for row in rows {
                let (
                    skill_name,
                    cohort,
                    task_harness,
                    task_type,
                    merge_ready,
                    has_spend,
                    spend_tokens,
                    tokens_loaded,
                ) = row?;
                let builder = builders.entry(skill_name).or_default();
                let is_invoked = cohort == "invoked";
                let (overall, stratum_slot) = {
                    let pair = builder
                        .strata
                        .entry((task_harness, task_type))
                        .or_default();
                    if is_invoked {
                        (&mut builder.invoked_all, &mut pair.0)
                    } else {
                        (&mut builder.baseline_all, &mut pair.1)
                    }
                };
                for acc in [overall, stratum_slot] {
                    acc.task_count += 1;
                    if merge_ready {
                        acc.merge_ready_count += 1;
                    }
                    if has_spend {
                        acc.spend_tokens.push(spend_tokens);
                    }
                    if is_invoked {
                        acc.tokens_loaded.push(tokens_loaded);
                    }
                }
            }
        }

        let mut skills: Vec<SkillImpactV2Entry> = builders
            .into_iter()
            .map(|(skill_name, mut b)| {
                let median_tokens_loaded = median_u64(&mut b.tokens_loaded_samples);
                let invoked_metrics = b.invoked_all.into_metrics();
                let baseline_metrics = b.baseline_all.into_metrics();
                let strata = b
                    .strata
                    .into_iter()
                    .map(|((task_harness, task_type), (inv, base))| SkillImpactStratum {
                        task_harness,
                        task_type,
                        invoked: inv.into_metrics(),
                        surfaced_not_invoked: base.into_metrics(),
                    })
                    .collect();
                SkillImpactV2Entry {
                    skill_name,
                    installed_sessions: b.installed_sessions,
                    surfaced_sessions: b.surfaced_sessions,
                    invoked_sessions: b.invoked_sessions,
                    invocation_count: b.invocation_count,
                    median_tokens_loaded,
                    channels: b.channels,
                    invoked_tasks: invoked_metrics.task_count,
                    surfaced_not_invoked_tasks: baseline_metrics.task_count,
                    merge_ready_rate: invoked_metrics.merge_ready_rate,
                    baseline_merge_ready_rate: baseline_metrics.merge_ready_rate,
                    median_uncached_plus_output_tokens: invoked_metrics
                        .median_uncached_plus_output_tokens,
                    baseline_median_uncached_plus_output_tokens: baseline_metrics
                        .median_uncached_plus_output_tokens,
                    strata,
                }
            })
            .collect();

        skills.sort_by(|a, b| {
            b.invocation_count
                .cmp(&a.invocation_count)
                .then_with(|| b.surfaced_sessions.cmp(&a.surfaced_sessions))
                .then_with(|| b.installed_sessions.cmp(&a.installed_sessions))
                .then_with(|| a.skill_name.cmp(&b.skill_name))
        });
        skills.truncate(limit);

        let artifacts = Self::aggregate_on_conn(&conn, limit)?;

        Ok(SkillImpactV2Report {
            version: 2,
            observational_caveat: SKILL_IMPACT_OBSERVATIONAL_CAVEAT.to_string(),
            coverage,
            skills,
            artifacts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_event_store::{NewQualityEvent, QualityPayload, TurnSpend, WakeChannel, ensure_quality_event_schema, record_quality_event};
    use crate::{
        RuleStore, SkillStore, SqliteRuleStore, SqliteStore, SqliteTaskStore,
        SqliteVerificationStore, Store, TaskStore, VerificationStore,
    };
    use cas_types::{
        Rule, RuleStatus, Session, SessionOutcome, Skill, SkillStatus, Task, TaskStatus,
        TaskTerminalOutcome, TaskType, Verification, VerificationStatus,
    };
    use tempfile::TempDir;

    fn surfaced(artifact_id: &str, artifact_type: &str) -> SurfacedArtifact {
        SurfacedArtifact {
            artifact_id: artifact_id.to_string(),
            artifact_type: artifact_type.to_string(),
            preview: Some(format!("preview for {artifact_id}")),
        }
    }

    #[test]
    fn records_surfaces_and_batches_rule_counter_updates() {
        let temp = TempDir::new().unwrap();
        let rule_store = SqliteRuleStore::open(temp.path()).unwrap();
        rule_store.init().unwrap();
        let mut rule = Rule::new("rule-1".to_string(), "Always test".to_string());
        rule.status = RuleStatus::Proven;
        rule_store.add(&rule).unwrap();

        let store = SqliteSurfacedArtifactStore::open(temp.path()).unwrap();
        let written = store
            .record_batch(
                "session-1",
                &[surfaced("rule-1", "rule"), surfaced("skill-1", "skill")],
            )
            .unwrap();

        assert_eq!(written, 2);
        assert_eq!(rule_store.get("rule-1").unwrap().surface_count, 1);
        assert_eq!(store.count_for_session("session-1").unwrap(), 2);
    }

    #[test]
    fn impact_aggregate_joins_surface_rows_to_session_outcomes_and_feedback() {
        let temp = TempDir::new().unwrap();
        let entry_store = SqliteStore::open(temp.path()).unwrap();
        entry_store.init().unwrap();
        let rule_store = SqliteRuleStore::open(temp.path()).unwrap();
        rule_store.init().unwrap();

        let mut rule = Rule::new("rule-1".to_string(), "Always test".to_string());
        rule.status = RuleStatus::Proven;
        rule.helpful_count = 3;
        rule.harmful_count = 1;
        rule_store.add(&rule).unwrap();

        let mut skill = Skill::new("skill-1".to_string(), "Test skill".to_string());
        skill.description = "Run tests".to_string();
        skill.status = SkillStatus::Enabled;
        skill.usage_count = 2;
        let skill_store = crate::SqliteSkillStore::open(temp.path()).unwrap();
        skill_store.init().unwrap();
        skill_store.add(&skill).unwrap();

        let completed = Session::new("session-completed".to_string(), "/repo".to_string(), None);
        entry_store.start_session(&completed).unwrap();
        entry_store
            .update_session_outcome("session-completed", SessionOutcome::TasksCompleted)
            .unwrap();
        let abandoned = Session::new("session-abandoned".to_string(), "/repo".to_string(), None);
        entry_store.start_session(&abandoned).unwrap();
        entry_store
            .update_session_outcome("session-abandoned", SessionOutcome::Abandoned)
            .unwrap();

        let store = SqliteSurfacedArtifactStore::open(temp.path()).unwrap();
        store
            .record_batch(
                "session-completed",
                &[surfaced("rule-1", "rule"), surfaced("skill-1", "skill")],
            )
            .unwrap();
        store
            .record_batch("session-abandoned", &[surfaced("rule-1", "rule")])
            .unwrap();

        let impacts = store.aggregate(10).unwrap();
        let rule_impact = impacts
            .iter()
            .find(|impact| impact.artifact_id == "rule-1")
            .unwrap();
        assert_eq!(rule_impact.surfaced_count, 2);
        assert_eq!(rule_impact.session_count, 2);
        assert_eq!(rule_impact.outcome_counts["tasks_completed"], 1);
        assert_eq!(rule_impact.outcome_counts["abandoned"], 1);
        assert_eq!(rule_impact.helpful_count, 3);
        assert_eq!(rule_impact.harmful_count, 1);

        let skill_impact = impacts
            .iter()
            .find(|impact| impact.artifact_id == "skill-1")
            .unwrap();
        assert_eq!(skill_impact.surfaced_count, 1);
        assert_eq!(skill_impact.session_count, 1);
        assert_eq!(skill_impact.outcome_counts["tasks_completed"], 1);
        assert_eq!(skill_impact.usage_count, 2);
    }

    #[test]
    fn skill_invocations_enforces_append_only_dedup_and_repeat_preservation() {
        let temp = TempDir::new().unwrap();
        let store = SqliteSurfacedArtifactStore::open(temp.path()).unwrap();

        let call_1_key = skill_invocation_event_key(
            "sess-1",
            "call_1",
            "cas-writing-tests",
            "SKILL.md",
        );
        let first = NewSkillInvocation {
            event_key: call_1_key.clone(),
            project_id: "proj-local".into(),
            session_id: "sess-1".into(),
            task_id: Some("cas-t1".into()),
            skill_name: "cas-writing-tests".into(),
            skill_source: SkillSourceKind::Builtin,
            trigger_channel: SkillTriggerChannel::ShellRead,
            resource_path: "SKILL.md".into(),
            tokens_loaded: 500,
            harness: "codex".into(),
            model: Some("gpt-6".into()),
            invoked_at: None,
        };
        assert!(store.record_skill_invocation(&first).unwrap());

        // Seam C fallback for the same shell call emits the same channel-agnostic
        // event_key and must be ignored rather than double-counted.
        let duplicate_other_channel = NewSkillInvocation {
            trigger_channel: SkillTriggerChannel::TranscriptShell,
            ..first.clone()
        };
        assert!(!store.record_skill_invocation(&duplicate_other_channel).unwrap());

        // A second distinct call in the same session keeps its own call_id and
        // preserves repeat invocations (invocation_count=2, invoked_sessions=1).
        let repeat_call = NewSkillInvocation {
            event_key: skill_invocation_event_key(
                "sess-1",
                "call_2",
                "cas-writing-tests",
                "SKILL.md",
            ),
            tokens_loaded: 700,
            ..first
        };
        assert!(store.record_skill_invocation(&repeat_call).unwrap());
        let report = store.skill_impact_v2(Some("proj-local"), 20).unwrap();
        let wt = report
            .skills
            .iter()
            .find(|s| s.skill_name == "cas-writing-tests")
            .unwrap();
        assert_eq!(wt.invocation_count, 2);
        assert_eq!(wt.invoked_sessions, 1);

        // Append-only triggers refuse UPDATE and DELETE.
        let conn = shared_db::shared_connection(&temp.path().join("cas.db")).unwrap();
        let db = conn.lock().unwrap();
        let update_err = db
            .execute(
                "UPDATE skill_invocations SET tokens_loaded = 999 WHERE event_key = ?1",
                params![call_1_key],
            )
            .unwrap_err();
        assert!(
            update_err.to_string().contains("append-only"),
            "unexpected update error: {update_err}"
        );
        let delete_err = db
            .execute("DELETE FROM skill_invocations", [])
            .unwrap_err();
        assert!(
            delete_err.to_string().contains("append-only"),
            "unexpected delete error: {delete_err}"
        );
    }

    #[test]
    fn shell_skill_read_parser_captures_real_reads_and_rejects_non_read_mentions() {
        let temp = TempDir::new().unwrap();
        let skill_dir = temp.path().join(".claude/skills/cas-writing-tests");
        let refs_dir = skill_dir.join("references");
        std::fs::create_dir_all(&refs_dir).unwrap();
        let skill_md = skill_dir.join("SKILL.md");
        let ref_md = refs_dir.join("tests.md");
        std::fs::write(&skill_md, "# Writing tests\n").unwrap();
        std::fs::write(&ref_md, "# Ref\n").unwrap();

        // Real reads across supported read commands.
        for cmd in [
            "cat .claude/skills/cas-writing-tests/SKILL.md",
            "sed -n '1,40p' .claude/skills/cas-writing-tests/SKILL.md",
            "head -n 20 .claude/skills/cas-writing-tests/SKILL.md | tail -n 10",
            "nl -ba .claude/skills/cas-writing-tests/SKILL.md",
            "bat --style=plain .claude/skills/cas-writing-tests/SKILL.md",
            "python3 -c \"print(open('.claude/skills/cas-writing-tests/SKILL.md').read())\"",
            "cd .claude && cat skills/cas-writing-tests/SKILL.md",
        ] {
            let reads = extract_shell_skill_reads(cmd, Some(temp.path()), true);
            assert_eq!(reads.len(), 1, "expected 1 read for `{cmd}`, got {reads:?}");
            assert_eq!(reads[0].skill_name, "cas-writing-tests");
            assert_eq!(reads[0].resource_path, "SKILL.md");
        }

        // Reference file read.
        let ref_reads = extract_shell_skill_reads(
            "cat .claude/skills/cas-writing-tests/references/tests.md",
            Some(temp.path()),
            true,
        );
        assert_eq!(ref_reads.len(), 1);
        assert_eq!(ref_reads[0].resource_path, "references/tests.md");

        // Negative controls: non-read commands, comments, in-place sed, and non-existent paths.
        for cmd in [
            "rg cas-writing-tests crates/",
            "rg foo .claude/skills/cas-writing-tests/SKILL.md",
            "grep -n test .claude/skills/cas-writing-tests/SKILL.md",
            "git log -p .claude/skills/cas-writing-tests/SKILL.md",
            "echo .claude/skills/cas-writing-tests/SKILL.md",
            "printf '%s' .claude/skills/cas-writing-tests/SKILL.md",
            "ls -la .claude/skills/cas-writing-tests/SKILL.md",
            "sed -i 's/a/b/' .claude/skills/cas-writing-tests/SKILL.md",
            "python3 -c \"print('.claude/skills/cas-writing-tests/SKILL.md')\"",
            "cat /dev/null # .claude/skills/cas-writing-tests/SKILL.md",
            "cat .claude/skills/missing-skill/SKILL.md",
            "cat <<< .claude/skills/cas-writing-tests/SKILL.md",
            "cat <<'EOF' > /tmp/example.sh\ncat .claude/skills/cas-writing-tests/SKILL.md\nEOF",
            "cat <<-EOF\n\tcat .claude/skills/cas-writing-tests/SKILL.md\n\tEOF",
        ] {
            let reads = extract_shell_skill_reads(cmd, Some(temp.path()), true);
            assert!(
                reads.is_empty(),
                "negative control `{cmd}` must not match, got {reads:?}"
            );
        }

        // A real read AFTER a heredoc closing delimiter must still be captured.
        let after_heredoc = extract_shell_skill_reads(
            "cat <<'EOF' > /tmp/example.sh\ncat .claude/skills/cas-writing-tests/SKILL.md\nEOF\ncat .claude/skills/cas-writing-tests/references/tests.md",
            Some(temp.path()),
            true,
        );
        assert_eq!(after_heredoc.len(), 1);
        assert_eq!(after_heredoc[0].resource_path, "references/tests.md");
    }

    #[test]
    fn skill_impact_v2_preaggregates_scopes_project_resolves_supersedes_and_reports_coverage() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();

        let store = SqliteSurfacedArtifactStore::open(root).unwrap();
        let entry_store = SqliteStore::open(root).unwrap();
        entry_store.init().unwrap();
        let task_store = SqliteTaskStore::open(root).unwrap();
        task_store.init().unwrap();
        let verification_store = SqliteVerificationStore::open(root).unwrap();
        verification_store.init().unwrap();
        {
            let conn = shared_db::shared_connection(&root.join("cas.db")).unwrap();
            let db = conn.lock().unwrap();
            ensure_quality_event_schema(&db).unwrap();
        }

        // Two local tasks: t1 (invoked, closed+delivered, 2 approved verifications, 2 invocations -> no spend multiplication!)
        // and t2 (surfaced_not_invoked baseline, mixed harness, 1 rejected verification).
        let mut t1 = Task::new("cas-t1".into(), "Task 1".into());
        t1.status = TaskStatus::Closed;
        t1.task_type = TaskType::Bug;
        t1.terminal_outcome = Some(TaskTerminalOutcome::Delivered);
        t1.origin_project = Some("proj-local".into());
        task_store.add(&t1).unwrap();

        let mut t2 = Task::new("cas-t2".into(), "Task 2".into());
        t2.status = TaskStatus::Closed;
        t2.task_type = TaskType::Bug;
        t2.terminal_outcome = Some(TaskTerminalOutcome::Delivered);
        t2.origin_project = Some("proj-local".into());
        task_store.add(&t2).unwrap();

        // Multiple verifications on t1 (must NOT multiply spend!).
        for vid in ["ver-1a", "ver-1b"] {
            let mut v = Verification::new(vid.into(), "cas-t1".into());
            v.status = VerificationStatus::Approved;
            verification_store.add(&v).unwrap();
        }
        let mut v2 = Verification::new("ver-2".into(), "cas-t2".into());
        v2.status = VerificationStatus::Rejected;
        verification_store.add(&v2).unwrap();

        // Catalog snapshot for sess-1 (t1) and sess-2 (t2): cas-writing-tests is model_visible,
        // cas-hidden is installed but NOT model_visible.
        let members = vec![
            SkillCatalogMember {
                skill_name: "cas-writing-tests".into(),
                model_visible: true,
            },
            SkillCatalogMember {
                skill_name: "cas-hidden".into(),
                model_visible: false,
            },
        ];
        let hash1 = store
            .record_session_skill_catalog("sess-1", "claude", &members)
            .unwrap();
        let hash2 = store
            .record_session_skill_catalog("sess-2", "codex", &members)
            .unwrap();
        assert_eq!(hash1, hash2);

        // Record 2 repeat invocations on t1 (must NOT multiply task spend!).
        for (call_id, tokens_loaded) in [("call-1", 400), ("call-2", 600)] {
            store
                .record_skill_invocation(&NewSkillInvocation {
                    event_key: skill_invocation_event_key(
                        "sess-1",
                        call_id,
                        "cas-writing-tests",
                        "SKILL.md",
                    ),
                    project_id: "proj-local".into(),
                    session_id: "sess-1".into(),
                    task_id: Some("cas-t1".into()),
                    skill_name: "cas-writing-tests".into(),
                    skill_source: SkillSourceKind::Builtin,
                    trigger_channel: SkillTriggerChannel::FileRead,
                    resource_path: "SKILL.md".into(),
                    tokens_loaded,
                    harness: "claude".into(),
                    model: None,
                    invoked_at: None,
                })
                .unwrap();
        }

        // Local turn on t1 (superseded) + replacement superseding turn.
        // Superseded: input=9999, cached=0, out=9999 (MUST BE EXCLUDED).
        let mut old_t1 = NewQualityEvent::new(
            "turn|claude|s1|1",
            QualityPayload::Turn {
                woken_by: WakeChannel::Supervisor,
                notice_kind: None,
                supersedes: None,
                actions: vec![],
                no_op: true,
                failure: None,
                input_tokens: Some(9999),
                output_tokens: Some(9999),
                minutes: Some(5.0),
                spend: Some(TurnSpend {
                    harness: Some("claude".into()),
                    cached_input_tokens: Some(0),
                    ..Default::default()
                }),
            },
        );
        old_t1.actor = Some("sess-1".into());
        old_t1.task_id = Some("cas-t1".into());
        let old_t1_id = old_t1.id();
        record_quality_event(root, &old_t1).unwrap();

        // Effective replacement turn on t1: inclusive input=1000, cached=700 -> uncached=300, out=200 => 500!
        let mut new_t1 = NewQualityEvent::new(
            "turn_detail|turn|claude|s1|1|assignment",
            QualityPayload::Turn {
                woken_by: WakeChannel::Supervisor,
                notice_kind: Some("assignment".into()),
                supersedes: Some(old_t1_id),
                actions: vec![],
                no_op: true,
                failure: None,
                input_tokens: Some(1000),
                output_tokens: Some(200),
                minutes: Some(1.0),
                spend: Some(TurnSpend {
                    harness: Some("claude".into()),
                    cached_input_tokens: Some(700),
                    ..Default::default()
                }),
            },
        );
        new_t1.actor = Some("sess-1".into());
        new_t1.task_id = Some("cas-t1".into());
        record_quality_event(root, &new_t1).unwrap();

        // Mixed-harness turns on t2 (codex + agy -> task_harness = "mixed_harness").
        let mut t2_codex = NewQualityEvent::new(
            "turn|codex|s2|1",
            QualityPayload::Turn {
                woken_by: WakeChannel::Supervisor,
                notice_kind: Some("assignment".into()),
                supersedes: None,
                actions: vec![],
                no_op: true,
                failure: None,
                input_tokens: Some(500),
                output_tokens: Some(100),
                minutes: Some(1.0),
                spend: Some(TurnSpend {
                    harness: Some("codex".into()),
                    cached_input_tokens: Some(200),
                    ..Default::default()
                }),
            },
        );
        t2_codex.actor = Some("sess-2".into());
        t2_codex.task_id = Some("cas-t2".into());
        record_quality_event(root, &t2_codex).unwrap();

        let mut t2_agy = NewQualityEvent::new(
            "turn|agy|s2|2",
            QualityPayload::Turn {
                woken_by: WakeChannel::Supervisor,
                notice_kind: Some("assignment".into()),
                supersedes: None,
                actions: vec![],
                no_op: true,
                failure: None,
                input_tokens: Some(400),
                output_tokens: Some(50),
                minutes: Some(1.0),
                spend: Some(TurnSpend {
                    harness: Some("agy".into()),
                    cached_input_tokens: Some(100),
                    ..Default::default()
                }),
            },
        );
        t2_agy.actor = Some("sess-2".into());
        t2_agy.task_id = Some("cas-t2".into());
        record_quality_event(root, &t2_agy).unwrap();

        // Missing-harness historical turn + Agy turn without task_id.
        let mut no_harness = NewQualityEvent::new(
            "turn|legacy|s3|1",
            QualityPayload::Turn {
                woken_by: WakeChannel::Unknown,
                notice_kind: None,
                supersedes: None,
                actions: vec![],
                no_op: true,
                failure: None,
                input_tokens: Some(100),
                output_tokens: Some(10),
                minutes: Some(0.5),
                spend: None,
            },
        );
        no_harness.actor = Some("sess-3".into());
        record_quality_event(root, &no_harness).unwrap();

        let mut agy_no_task = NewQualityEvent::new(
            "turn|agy|s4|1",
            QualityPayload::Turn {
                woken_by: WakeChannel::Operator,
                notice_kind: None,
                supersedes: None,
                actions: vec![],
                no_op: true,
                failure: None,
                input_tokens: Some(200),
                output_tokens: Some(20),
                minutes: Some(0.5),
                spend: Some(TurnSpend {
                    harness: Some("agy".into()),
                    ..Default::default()
                }),
            },
        );
        agy_no_task.actor = Some("sess-4".into());
        record_quality_event(root, &agy_no_task).unwrap();

        // Foreign-project cloud turn + foreign escape colliding on local `cas-t1`!
        let conn = shared_db::shared_connection(&root.join("cas.db")).unwrap();
        {
            let db = conn.lock().unwrap();
            db.execute(
                "INSERT INTO quality_events
                 (id, kind, occurred_at, task_id, actor, payload, origin, project_id)
                 VALUES (?1, 'turn', '2026-12-18T00:00:00Z', 'cas-t1', 'foreign-sess', ?2, 'cloud', 'proj-foreign')",
                params![
                    "qe-foreign-turn",
                    r#"{"kind":"turn","woken_by":"supervisor","actions":[],"no_op":false,"input_tokens":888888,"output_tokens":888888,"minutes":99.0,"spend":{"harness":"claude","cached_input_tokens":0}}"#,
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO quality_events
                 (id, kind, occurred_at, task_id, actor, payload, origin, project_id)
                 VALUES (?1, 'escape', '2026-12-18T00:00:00Z', 'cas-t1', 'foreign-sess', ?2, 'cloud', 'proj-foreign')",
                params![
                    "qe-foreign-escape",
                    r#"{"kind":"escape","found_in":"v5.0.0"}"#,
                ],
            )
            .unwrap();
        }

        let report = store.skill_impact_v2(Some("proj-local"), 50).unwrap();
        assert_eq!(report.version, 2);
        assert_eq!(report.observational_caveat, SKILL_IMPACT_OBSERVATIONAL_CAVEAT);

        // Coverage assertions.
        assert_eq!(report.coverage.total_turns, 7);
        assert_eq!(report.coverage.foreign_project_turns_excluded, 1);
        assert_eq!(report.coverage.superseded_turns_excluded, 1);
        assert_eq!(report.coverage.turns_with_session_and_task, 3);
        assert_eq!(report.coverage.missing_harness_turns, 1);
        assert_eq!(report.coverage.mixed_harness_tasks, 1);
        assert_eq!(report.coverage.agy_turns_without_task_id, 1);
        assert_eq!(report.coverage.tasks_with_spend_and_verdict, 2);

        // Skill assertions.
        let wt = report
            .skills
            .iter()
            .find(|s| s.skill_name == "cas-writing-tests")
            .unwrap();
        assert_eq!(wt.installed_sessions, 2);
        assert_eq!(wt.surfaced_sessions, 2);
        assert_eq!(wt.invoked_sessions, 1);
        assert_eq!(wt.invocation_count, 2);
        assert_eq!(wt.median_tokens_loaded, Some(500.0));
        assert_eq!(wt.invoked_tasks, 1);
        assert_eq!(wt.surfaced_not_invoked_tasks, 1);
        // Foreign escape must NOT disqualify local t1 from first_pass_merge_ready!
        assert_eq!(wt.merge_ready_rate, Some(1.0));
        assert_eq!(wt.baseline_merge_ready_rate, Some(0.0));
        // Zero spend multiplication & superseded/foreign turns excluded:
        // t1 uncached (1000 - 700 = 300) + output (200) = 500.0 (NOT 1000, NOT 2000, NOT 9999, NOT 888888).
        assert_eq!(wt.median_uncached_plus_output_tokens, Some(500.0));
        // t2 mixed harness: (500-200+100) + (400-100+50) = 400 + 350 = 750.0.
        assert_eq!(wt.baseline_median_uncached_plus_output_tokens, Some(750.0));
        assert!(wt.strata.iter().any(|s| s.task_harness == "claude" && s.task_type == "bug" && s.invoked.task_count == 1));
        assert!(wt.strata.iter().any(|s| s.task_harness == "mixed_harness" && s.task_type == "bug" && s.surfaced_not_invoked.task_count == 1));

        // Installed-only skill is NOT counted as surfaced or baseline.
        let hidden = report
            .skills
            .iter()
            .find(|s| s.skill_name == "cas-hidden")
            .unwrap();
        assert_eq!(hidden.installed_sessions, 2);
        assert_eq!(hidden.surfaced_sessions, 0);
        assert_eq!(hidden.invoked_sessions, 0);
        assert_eq!(hidden.surfaced_not_invoked_tasks, 0);
    }
}
