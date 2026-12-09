use crate::mcp::tools::service::imports::*;

use std::path::Path;
use crate::bounded_process::Command;
use std::process::Output;

use crate::issue_intake::RefusalFingerprint;

enum OpenMatch {
    Issue(String),
    Task(String),
}

enum Filing {
    Filed(BugFilingOutcome),
    Evidence(String),
}

#[derive(Debug, PartialEq, Eq)]
struct BugFilingOutcome {
    url: String,
    degradation: Option<String>,
}

trait BugFilingTransport {
    fn ensure_agent_reported_label(&self, repo: &str) -> Result<(), String>;

    fn create_issue(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[&str],
    ) -> Result<String, String>;

    /// Open issues as (url, title + body) for the find-or-file match.
    fn open_issues(&self, repo: &str) -> Result<Vec<(String, String)>, String>;

    fn comment_issue(&self, url: &str, body: &str) -> Result<(), String>;
}

struct GhBugFilingTransport;

impl BugFilingTransport for GhBugFilingTransport {
    fn ensure_agent_reported_label(&self, repo: &str) -> Result<(), String> {
        let output = crate::gh_budget::output(Command::new(crate::github_repo::gh_binary())
            .args([
                "label",
                "create",
                "agent-reported",
                "--repo",
                repo,
                "--color",
                "B60205",
                "--description",
                "Reported by an automated Cassy agent",
                "--force",
            ]), std::time::Duration::from_secs(30))
            .map_err(|error| format!("Failed to run gh CLI while preparing label: {error}"))?;

        if output.status.success() {
            Ok(())
        } else {
            Err(command_failure_detail(&output))
        }
    }

    fn create_issue(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[&str],
    ) -> Result<String, String> {
        let mut command = Command::new(crate::github_repo::gh_binary());
        command.args([
            "issue", "create", "--repo", repo, "--title", title, "--body", body,
        ]);
        for label in labels {
            command.args(["--label", label]);
        }

        let output = crate::gh_budget::output(&mut command, std::time::Duration::from_secs(30)).map_err(|error| {
            format!("Failed to run gh CLI: {error}. Is gh installed and authenticated?")
        })?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(command_failure_detail(&output))
        }
    }

    fn open_issues(&self, repo: &str) -> Result<Vec<(String, String)>, String> {
        let output = crate::gh_budget::output(
            Command::new(crate::github_repo::gh_binary()).args([
                "issue", "list", "--repo", repo, "--state", "open", "--limit", "1000", "--json",
                "url,title,body",
            ]),
            std::time::Duration::from_secs(30),
        )
        .map_err(|error| format!("Failed to run gh CLI while listing open issues: {error}"))?;
        if !output.status.success() {
            return Err(command_failure_detail(&output));
        }
        let issues: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("could not parse open issues: {error}"))?;
        Ok(issues
            .iter()
            .map(|issue| {
                let field = |name| issue[name].as_str().unwrap_or_default().to_string();
                (field("url"), format!("{}\n{}", field("title"), field("body")))
            })
            .collect())
    }

    fn comment_issue(&self, url: &str, body: &str) -> Result<(), String> {
        let output = crate::gh_budget::output(
            Command::new(crate::github_repo::gh_binary()).args(["issue", "comment", url, "--body", body]),
            std::time::Duration::from_secs(30),
        )
        .map_err(|error| format!("Failed to run gh CLI while commenting: {error}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(command_failure_detail(&output))
        }
    }
}


fn command_failure_detail(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        redact_known_credentials(&stderr)
    } else {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !stdout.is_empty() {
            redact_known_credentials(&stdout)
        } else {
            format!("exit status {}", output.status)
        }
    }
}

/// Replace credentials inherited by the worker before any command output or
/// report body is returned. The value is read only long enough to redact it;
/// it is never included in a log, MCP response, or staged artifact.
pub(crate) fn redact_known_credentials(input: &str) -> String {
    let mut redacted = input.to_string();
    for variable in ["GH_TOKEN", "GITHUB_TOKEN", "GIT_ASKPASS"] {
        let Ok(secret) = std::env::var(variable) else {
            continue;
        };
        if !secret.is_empty() {
            redacted = redacted.replace(&secret, "<redacted>");
        }
    }
    redact_token_literals(&redacted)
}

fn redact_token_literals(input: &str) -> String {
    let mut redacted = input.to_string();
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"] {
        let mut search_from = 0;
        while let Some(offset) = redacted[search_from..].find(prefix) {
            let start = search_from + offset;
            let end = redacted[start..]
                .find(|character: char| {
                    character.is_whitespace() || matches!(character, '"' | '\'' | '`')
                })
                .map(|offset| start + offset)
                .unwrap_or(redacted.len());
            redacted.replace_range(start..end, "<redacted>");
            search_from = start + "<redacted>".len();
        }
    }
    redacted
}

fn filename_slug(value: &str) -> String {
    let mut slug = String::new();
    let mut previous_dash = false;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
            previous_dash = false;
        } else if !slug.is_empty() && !previous_dash {
            slug.push('-');
            previous_dash = true;
        }
        if slug.len() >= 64 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "report".to_string()
    } else {
        slug
    }
}

/// Stage a report on the durable factory artifact root before surfacing a
/// filing failure. `create_new` keeps concurrent failures from overwriting
/// each other's evidence.
fn stage_unfiled_bug_report(
    artifacts_root: &Path,
    task_id: &str,
    title: &str,
    body: &str,
    failure_reason: &str,
) -> Result<std::path::PathBuf, String> {
    let task_dir = artifacts_root
        .join(filename_slug(task_id))
        .join("unfiled-issues");
    std::fs::create_dir_all(&task_dir)
        .map_err(|error| format!("could not create durable unfiled-issues directory: {error}"))?;

    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let stem = format!("BUG-{}-{timestamp}", filename_slug(title));
    let report = format!(
        "# {title}\n\n{body}\n\n## Filing status\n\n{failure_reason}\n\n\
         This report was retained because automatic GitHub filing did not complete.\n"
    );

    for sequence in 0..100u16 {
        let suffix = if sequence == 0 {
            String::new()
        } else {
            format!("-{sequence}")
        };
        let path = task_dir.join(format!("{stem}{suffix}.md"));
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        else {
            continue;
        };
        std::io::Write::write_all(&mut file, report.as_bytes())
            .map_err(|error| format!("could not write durable staged report: {error}"))?;
        return Ok(path);
    }

    Err("could not allocate a unique durable staged report filename".to_string())
}

fn current_factory_task_id(core: &crate::mcp::server::CasCore) -> Result<String, String> {
    let agent_id = core
        .get_registered_agent_id_read_only()
        .map_err(|error| format!("registered agent identity unavailable: {}", error.message))?;
    let agent_store = core
        .open_agent_store()
        .map_err(|error| format!("agent store unavailable: {}", error.message))?;
    let task_store = core
        .open_task_store()
        .map_err(|error| format!("task store unavailable: {}", error.message))?;
    let leases = agent_store
        .list_agent_leases(&agent_id)
        .map_err(|error| format!("active task leases unavailable: {error}"))?;

    let mut task_ids = Vec::new();
    for lease in leases {
        let task = task_store
            .get(&lease.task_id)
            .map_err(|error| format!("task {} unavailable: {error}", lease.task_id))?;
        if task.status == cas_types::TaskStatus::InProgress {
            task_ids.push(task.id);
        }
    }
    task_ids.sort();
    task_ids.dedup();
    match task_ids.as_slice() {
        [task_id] => Ok(task_id.clone()),
        [] => Err("registered agent has no active in-progress task lease".to_string()),
        _ => Err(format!(
            "registered agent has {} active in-progress task leases; refusing ambiguous staging target",
            task_ids.len()
        )),
    }
}

fn filing_failure_reason(error: &str, task_identity_warning: Option<&str>) -> String {
    let safe_error = redact_known_credentials(error);
    // cas-be96: a rate-limit refusal or backoff is not a credential failure.
    if crate::gh_budget::names_rate_limit(&safe_error) {
        let mut reason = format!(
            "GitHub filing failed: {safe_error}\nGitHub rate limit: the request was held by the \
             rate-limit backoff or refused by GitHub's rate limit; retry after the backoff."
        );
        if let Some(warning) = task_identity_warning {
            reason.push_str(&format!(
                "\nTask identity warning: {}. The report was placed under `unassigned`.",
                redact_known_credentials(warning)
            ));
        }
        return reason;
    }
    if safe_error.starts_with("Invalid issue target: ") {
        let mut reason = format!("GitHub filing failed: {safe_error}");
        if let Some(warning) = task_identity_warning {
            reason.push_str(&format!(
                "\nTask identity warning: {}. The report was placed under `unassigned`.",
                redact_known_credentials(warning)
            ));
        }
        return reason;
    }
    let mut reason = format!(
        "GitHub filing failed: {}\nGitHub credential missing, rejected, or unauthorized. Required GitHub credential: `GH_TOKEN` or `GITHUB_TOKEN` \
         (or a valid authenticated `gh` account). Factory spawn does not forward either \
         environment variable explicitly, so a worker must fail closed when its inherited \
         credential is absent, rejected, or unauthorized.",
        safe_error
    );
    if let Some(warning) = task_identity_warning {
        reason.push_str(&format!(
            "\nTask identity warning: {}. The report was placed under `unassigned`.",
            redact_known_credentials(warning)
        ));
    }
    reason
}

fn resolve_issue_repo(cas_root: &Path) -> Result<String, String> {
    let config = crate::config::Config::load(cas_root)
        .map_err(|error| format!("Failed to load config: {error}"))?;
    // Only a raw blank component selects the stored legacy project tracker.
    let legacy_project = config.cassy_issue_legacy_repo();
    let (key, repo) = match legacy_project {
        Some(repo) => ("issues.repo", repo.to_owned()),
        None => (
            "issues.components.cassy",
            config.issue_repo_registry().cassy,
        ),
    };

    if crate::gh_graphql::split_repo(&repo).is_err() {
        return Err(format!(
            "Invalid issue target: {key} must be configured as `owner/name`; \
             set it with `cas config set {key} owner/name` before retrying."
        ));
    }

    Ok(repo)
}

fn file_bug_report<T: BugFilingTransport>(
    transport: &T,
    repo: &str,
    title: &str,
    body: &str,
) -> Result<BugFilingOutcome, String> {
    let label_error = transport.ensure_agent_reported_label(repo).err();
    let labels: &[&str] = if label_error.is_none() {
        &["bug", "agent-reported"]
    } else {
        &[]
    };

    let url = transport.create_issue(repo, title, body, labels).map_err(|error| {
        if let Some(label_error) = label_error.as_deref() {
            format!(
                "Failed to create issue: {error}; agent-reported label setup failed ({label_error})"
            )
        } else {
            format!("Failed to create issue: {error}")
        }
    })?;

    let degradation = label_error.map(|error| {
        format!(
            "Warning: could not prepare the agent-reported label ({error}); issue was filed labeless."
        )
    });

    Ok(BugFilingOutcome { url, degradation })
}

#[cfg(feature = "mcp-proxy")]
fn parse_proxy_health_cache(json: &str) -> serde_json::Result<serde_json::Value> {
    serde_json::from_str::<cmcp_core::ProxyHealthSnapshot>(json)
        .map(cmcp_core::ProxyHealthSnapshot::sanitized)
        .and_then(serde_json::to_value)
}

// cas-1b94: the supervisor-only MCP rule lives in `config::operator_policy`,
// shared with the `cas mcp` CLI and the PreToolUse hook.
#[cfg(feature = "mcp-proxy")]
use crate::config::operator_policy::{
    supervisor_only_mcp_names as supervisor_only_mcp,
    supervisor_only_mcp_refusal as supervisor_only_proxy_refusal,
};

impl CasService {
    pub(in crate::mcp::tools::service) async fn system_estimate(&self, req: SystemRequest) -> Result<CallToolResult, McpError> {
        let root = self.inner.cas_root.clone();
        let result = tokio::task::spawn_blocking(move || -> anyhow::Result<serde_json::Value> {
            use crate::quality_ledger::estimates::{estimate, run_receipt};
            let query = req.query.as_deref().unwrap_or("");
            let recipient = req.recipient.as_deref().unwrap_or("operator");
            match query.split(':').collect::<Vec<_>>().as_slice() {
                ["clock"] => {
                    let now = chrono::Utc::now();
                    Ok(serde_json::json!({
                        "observed_at": now,
                        "local_time": super::message::operator_clock_at(now),
                    }))
                }
                ["run", id] => run_receipt(&root, id.parse()?),
                ["pipeline", stage, sha] => Ok(serde_json::to_value(estimate(&root, "pipeline", stage, Some(sha), recipient, 20, true)?)?),
                [kind @ ("walk" | "task" | "epic" | "release"), subject] => {
                    Ok(serde_json::to_value(estimate(&root, kind, subject, None, recipient, 20, true)?)?)
                }
                _ => anyhow::bail!("query must be clock, run:<id>, pipeline:<stage>:<sha>, walk:<id>, task:<id>, epic:<id> or release:<version>"),
            }
        }).await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
        Ok(Self::success(serde_json::to_string_pretty(&result)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?))
    }

    pub(in crate::mcp::tools::service) async fn system_version(
        &self,
    ) -> Result<CallToolResult, McpError> {
        let version = env!("CARGO_PKG_VERSION");
        let git_hash = option_env!("CAS_GIT_HASH").unwrap_or("unknown");
        let build_date = option_env!("CAS_BUILD_DATE").unwrap_or("unknown");

        let response = serde_json::json!({
            "version": version,
            "git_hash": git_hash,
            "build_date": build_date,
            "full": format!("{} ({} {})", version, git_hash, build_date)
        });

        Ok(Self::success(
            serde_json::to_string_pretty(&response).unwrap(),
        ))
    }

    pub(in crate::mcp::tools::service) async fn system_preflight(
        &self,
    ) -> Result<CallToolResult, McpError> {
        let project_root = self.inner.cas_root.parent().unwrap_or(&self.inner.cas_root);
        let report = crate::factory_preflight::collect_factory_preflight(
            project_root,
            &self.inner.cas_root,
            true,
            None,
        );
        Ok(Self::success(
            serde_json::to_string_pretty(&report).unwrap_or_default(),
        ))
    }

    pub(in crate::mcp::tools::service) async fn system_doctor(
        &self,
        _req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        self.inner.cas_doctor().await
    }

    pub(in crate::mcp::tools::service) async fn system_stats(
        &self,
        _req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        self.inner.cas_stats().await
    }

    pub(in crate::mcp::tools::service) async fn system_info(
        &self,
        _req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        self.inner.cas_system_info().await
    }

    pub(in crate::mcp::tools::service) async fn system_reindex(
        &self,
        req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::mcp::tools::ReindexRequest;
        let inner_req = ReindexRequest {
            bm25: req.bm25.unwrap_or(false),
            embeddings: req.embeddings.unwrap_or(false),
            missing_only: req.missing_only.unwrap_or(false),
        };
        self.inner.cas_reindex(Parameters(inner_req)).await
    }

    pub(in crate::mcp::tools::service) async fn system_maintenance_run(
        &self,
        req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::mcp::tools::MaintenanceRunRequest;
        let inner_req = MaintenanceRunRequest {
            force: req.force.unwrap_or(false),
        };
        self.inner.cas_maintenance_run(Parameters(inner_req)).await
    }

    pub(in crate::mcp::tools::service) async fn system_maintenance_status(
        &self,
        _req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        self.inner.cas_maintenance_status().await
    }

    pub(in crate::mcp::tools::service) async fn system_config_docs(
        &self,
    ) -> Result<CallToolResult, McpError> {
        use crate::config::registry;
        let markdown = registry().generate_markdown();
        Ok(Self::success(markdown))
    }

    pub(in crate::mcp::tools::service) async fn system_config_search(
        &self,
        req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::config::registry;

        let query = req.query.ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                "query is required for config_search action",
            )
        })?;

        let results = registry().search(&query);

        if results.is_empty() {
            return Ok(Self::success(format!(
                "No config options matching '{query}'"
            )));
        }

        let mut output = format!(
            "Found {} config option(s) matching '{}':\n\n",
            results.len(),
            query
        );

        for meta in results {
            output.push_str(&format!("### {}\n", meta.key));
            output.push_str(&format!("**{}**\n\n", meta.name));
            output.push_str(&format!("{}\n\n", meta.description));
            output.push_str(&format!("- Type: `{}`\n", meta.value_type.name()));
            output.push_str(&format!("- Default: `{}`\n", meta.default));
            if !meta.keywords.is_empty() {
                output.push_str(&format!("- Keywords: {}\n", meta.keywords.join(", ")));
            }
            if !meta.use_cases.is_empty() {
                output.push_str("- Use cases:\n");
                for use_case in meta.use_cases {
                    output.push_str(&format!("  - {use_case}\n"));
                }
            }
            output.push_str("\n---\n\n");
        }

        Ok(Self::success(output))
    }

    pub(in crate::mcp::tools::service) async fn system_report_cas_bug(
        &self,
        req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        // A factory agent has a role; the operator's own session has none.
        let actor = std::env::var("CAS_AGENT_ROLE")
            .ok()
            .filter(|role| !role.trim().is_empty())
            .map(|role| std::env::var("CAS_AGENT_NAME").unwrap_or(role));
        self.report_cas_bug_with_transport(req, &GhBugFilingTransport, actor.as_deref())
            .await
    }

    /// Find before file: an open issue first, then an open task.
    fn find_open_match<T: BugFilingTransport>(
        &self,
        transport: &T,
        repo: &str,
        fingerprint: &RefusalFingerprint,
        eligible: impl Fn(&crate::types::Task) -> bool,
    ) -> Result<Option<OpenMatch>, String> {
        let issues = transport.open_issues(repo)?;
        if let Some((url, _)) = issues.into_iter().find(|(_, text)| fingerprint.matches(text)) {
            return Ok(Some(OpenMatch::Issue(url)));
        }
        let store = self
            .inner
            .open_task_store()
            .map_err(|error| format!("task store unavailable: {}", error.message))?;
        Ok(crate::issue_intake::open_task_match(store.as_ref(), fingerprint, eligible)
            .map_err(|error| format!("could not list open tasks: {error}"))?
            .map(|task| OpenMatch::Task(task.id)))
    }

    fn add_evidence<T: BugFilingTransport>(
        &self,
        transport: &T,
        found: OpenMatch,
        title: &str,
        body: &str,
    ) -> Result<Filing, String> {
        let evidence = format!("+1: reported again as \"{title}\".\n\n{body}");
        match found {
            OpenMatch::Issue(url) => {
                transport
                    .comment_issue(&url, &evidence)
                    .map_err(|error| format!("Failed to comment on matching issue {url}: {error}"))?;
                Ok(Filing::Evidence(format!("added evidence and +1 to open issue {url}")))
            }
            OpenMatch::Task(id) => {
                let note = format!("[{}] {evidence}", chrono::Utc::now().format("%Y-%m-%d %H:%M"));
                self.inner
                    .open_task_store()
                    .map_err(|error| format!("task store unavailable: {}", error.message))?
                    .append_note(&id, &note)
                    .map_err(|error| format!("Failed to add evidence to task {id}: {error}"))?;
                Ok(Filing::Evidence(format!("added evidence and +1 to open task {id}")))
            }
        }
    }

    /// Find or file on the task side (cas-5edc): finding creation and QA
    /// follow-ups use the same matcher as report_cas_bug, against the
    /// project's tracker and its open tasks. A match gets the evidence
    /// and a +1, and its identity is returned so nothing new is filed. With no
    /// project tracker, or GitHub unreachable, open tasks are still matched.
    // gate-audit[skip_task]: input The QA delivery under review is never its own match; never an override.
    pub(in crate::mcp::tools::service) fn add_evidence_to_open_match(
        &self,
        fingerprint: &RefusalFingerprint,
        title: &str,
        body: &str,
        skip_task: Option<&str>,
    ) -> Result<Option<String>, String> {
        let transport = GhBugFilingTransport;
        // The configured project tracker; in Cassy's own source, Cassy's
        // tracker. A destination is never inferred from git remotes.
        let tracker = match self.inner.load_config().issue_repo_registry().project {
            Some(repo) => Ok(repo),
            None if crate::quality_ledger::is_cassy_source(&self.inner.cas_root) => {
                resolve_issue_repo(&self.inner.cas_root)
            }
            None => Err("no project issue tracker configured".to_string()),
        };
        let found = match tracker.and_then(|repo| self.find_open_match(&transport, &repo, fingerprint, |_| true)) {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(%error, "cas-5edc: open issues not consulted; matching open tasks only");
                let store = self
                    .inner
                    .open_task_store()
                    .map_err(|error| format!("task store unavailable: {}", error.message))?;
                crate::issue_intake::open_task_match(store.as_ref(), fingerprint, |_| true)
                    .map_err(|error| format!("could not list open tasks: {error}"))?
                    .map(|task| OpenMatch::Task(task.id))
            }
        };
        let Some(found) = found else { return Ok(None) };
        let identity = match &found {
            OpenMatch::Task(id) if Some(id.as_str()) == skip_task => return Ok(None),
            OpenMatch::Issue(identity) | OpenMatch::Task(identity) => identity.clone(),
        };
        // An issue comment is public: redact it as report_cas_bug does.
        let (title, body) = match &found {
            OpenMatch::Issue(_) => {
                let home = std::env::var("HOME").unwrap_or_default();
                let public = |text: &str| {
                    redact_known_credentials(&if home.is_empty() { text.to_string() } else { text.replace(&home, "~") })
                };
                (public(title), public(body))
            }
            OpenMatch::Task(_) => (title.to_string(), body.to_string()),
        };
        self.add_evidence(&transport, found, &title, &body)?;
        Ok(Some(identity))
    }

    /// Every report is a local ledger row. The operator (`agent` is `None`)
    /// files at once; an agent files only once the same refusal key has
    /// recurred `AGENT_FILING_THRESHOLD` times within the window.
    async fn report_cas_bug_with_transport<T: BugFilingTransport>(
        &self,
        req: SystemRequest,
        transport: &T,
        agent: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        let title = req.title.ok_or_else(|| {
            Self::error(ErrorCode::INVALID_PARAMS, "title required for bug report")
        })?;
        let description = req.description.ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                "description required for bug report",
            )
        })?;

        let home = std::env::var("HOME").unwrap_or_default();
        let anonymize = |input: &str| -> String {
            if !home.is_empty() {
                input.replace(&home, "~")
            } else {
                input.to_string()
            }
        };

        let title = redact_known_credentials(&anonymize(&title));
        let description = redact_known_credentials(&anonymize(&description));
        let expected = req
            .expected
            .map(|value| redact_known_credentials(&anonymize(&value)));
        let actual = req
            .actual
            .map(|value| redact_known_credentials(&anonymize(&value)));
        // The verbatim refusal leads `actual`; it is the find-or-file key.
        // Every report is matched before it is filed, so one without a key is
        // refused rather than filed unmatched.
        let fingerprint = actual
            .as_deref()
            .and_then(RefusalFingerprint::of)
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "actual must start with the verbatim refusal or wrong output (at least \
                     four words): report_cas_bug matches that line against open issues and \
                     tasks before it files",
                )
            })?;
        let fingerprint_line = format!("{}\n", fingerprint.marker());

        let version = env!("CARGO_PKG_VERSION");
        let os_info = std::env::consts::OS;
        let arch = std::env::consts::ARCH;

        let body = format!(
            r#"## Description
{description}

## Expected Behavior
{expected}

## Actual Behavior
{actual}

## Environment
- **Cassy Version**: {version}
- **OS**: {os_info}
- **Arch**: {arch}
{fingerprint_line}
---
*Reported by agent via `mcp__cas__system action=report_cas_bug`*
*Home directory paths have been automatically anonymized*
"#,
            description = description,
            expected = expected.as_deref().unwrap_or("Not specified"),
            actual = actual.as_deref().unwrap_or("Not specified"),
            version = version,
            os_info = os_info,
            arch = arch,
        );

        let (task_id, task_identity_warning) = match current_factory_task_id(&self.inner) {
            Ok(task_id) => (task_id, None),
            Err(warning) => ("unassigned".to_string(), Some(warning)),
        };
        let recurrences = crate::issue_intake::record_report(
            &self.inner.cas_root,
            &fingerprint,
            agent.unwrap_or("operator"),
            &task_id,
            &title,
            chrono::Utc::now(),
        )
        .map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Bug report was not recorded: {error}"),
            )
        })?;
        if agent.is_some() && recurrences < crate::issue_intake::AGENT_FILING_THRESHOLD {
            return Ok(Self::success(format!(
                "Recorded locally: report {recurrences} of {} for this refusal in {} days. \
                 No GitHub issue filed; continue your task.",
                crate::issue_intake::AGENT_FILING_THRESHOLD,
                crate::issue_intake::AGENT_FILING_WINDOW_DAYS,
            )));
        }
        let filing_result = resolve_issue_repo(&self.inner.cas_root).and_then(|repo| {
            let scope = crate::mcp::tools::core::task::ProjectScope::current(&self.inner.cas_root);
            let local_component = crate::quality_ledger::is_cassy_source(&self.inner.cas_root)
                || self.inner.load_config().issue_repo_registry().project
                    .is_some_and(|project| project.eq_ignore_ascii_case(&repo));
            let component_remote = format!("remote:github.com/{repo}");
            self.find_open_match(transport, &repo, &fingerprint, |task| {
                // Refusal text in product work is evidence of impact, not component ownership.
                if let Some(target) = &task.deliverables.work_target {
                    let selector = crate::mcp::tools::core::task::repo_context::canonical_selector(&target.repo_selector);
                    if selector.starts_with("remote:") {
                        return selector.eq_ignore_ascii_case(&component_remote);
                    }
                    if scope.project_id().is_none_or(|id| selector != format!("project:{id}")) {
                        return false;
                    }
                }
                local_component && scope.shows(task)
            })?
            .map_or_else(
                || file_bug_report(transport, &repo, &title, &body).map(Filing::Filed),
                |found| self.add_evidence(transport, found, &title, &body),
            )
        });
        let outcome = match filing_result {
            Ok(Filing::Filed(outcome)) => outcome,
            Ok(Filing::Evidence(receipt)) => {
                return Ok(Self::success(format!(
                    "No new issue filed: {receipt}"
                )));
            }
            Err(error) => {
                let failure_reason =
                    filing_failure_reason(&error, task_identity_warning.as_deref());
                let artifacts_root = crate::config::project_factory_artifacts_root(
                    &self.inner.cas_root,
                    &crate::config::resolved_factory_artifacts_root(
                        self.inner.load_config().factory().artifacts_root.as_deref(),
                    ),
                );
                let path = stage_unfiled_bug_report(
                    &artifacts_root,
                    &task_id,
                    &title,
                    &body,
                    &failure_reason,
                )
                .map_err(|stage_error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Bug report was not filed and durable staging failed: {stage_error}. \
                             Original filing failure: {failure_reason}"
                        ),
                    )
                })?;
                return Ok(Self::success(format!(
                    "Bug report was not filed. {failure_reason}\nStaged report: {}\n\n\
                     Once the failure is resolved, rerun report_cas_bug with the same fields; \
                     it matches open issues and tasks before it files.",
                    path.display()
                )));
            }
        };
        // cas-87a2: filing on the Cassy tracker is the friction-ledger write.
        crate::quality_ledger::issue_filed(
            &self.inner.cas_root,
            &outcome.url,
            &title,
            chrono::Utc::now(),
            self.inner.get_registered_agent_id_read_only().ok().as_deref(),
        );
        let degradation = outcome
            .degradation
            .map(|message| format!("\n\n{message}"))
            .unwrap_or_default();

        Ok(Self::success(format!(
            "Bug report created: {}\n\nNote: Home directory paths were auto-anonymized. \
            Please verify the issue doesn't contain sensitive project data.{}",
            outcome.url, degradation
        )))
    }

    // ========================================================================
    // Proxy Management Actions (requires mcp-proxy feature)
    // ========================================================================

    #[cfg(feature = "mcp-proxy")]
    pub(in crate::mcp::tools::service) async fn system_proxy_add(
        &self,
        req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        use cmcp_core::config::{Config, ServerConfig};
        use std::collections::HashMap;

        let name = req.name.ok_or_else(|| {
            Self::error(ErrorCode::INVALID_PARAMS, "name is required for proxy_add")
        })?;

        let transport = req.transport.as_deref().unwrap_or("stdio");

        let server_config = match transport {
            "stdio" => {
                let command = req.command.ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "command is required for stdio transport",
                    )
                })?;
                let args: Vec<String> = req
                    .args
                    .as_deref()
                    .map(|s| serde_json::from_str(s).unwrap_or_default())
                    .unwrap_or_default();
                let env: HashMap<String, String> = req
                    .env
                    .as_deref()
                    .map(|s| serde_json::from_str(s).unwrap_or_default())
                    .unwrap_or_default();
                ServerConfig::Stdio { command, args, env }
            }
            "http" => {
                let url = req.url.ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "url is required for http transport",
                    )
                })?;
                ServerConfig::Http {
                    url,
                    auth: req.auth,
                    headers: HashMap::new(),
                    oauth: false,
                }
            }
            "sse" => {
                let url = req.url.ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "url is required for sse transport",
                    )
                })?;
                ServerConfig::Sse {
                    url,
                    auth: req.auth,
                    headers: HashMap::new(),
                    oauth: false,
                }
            }
            other => {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("Unknown transport '{other}'. Use: stdio, http, or sse"),
                ));
            }
        };

        // cas-1a9d: a flag or URL scheme as the stdio command never spawns.
        if let Some(refusal) = server_config.refusal() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, refusal));
        }

        let proxy_path = self.inner.cas_root.join("proxy.toml");
        let mut config = Config::load_from(&proxy_path).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to load proxy config: {e}"),
            )
        })?;

        let (raw_name, is_update) = match cas_types::resolve_public_upstream_id(
            config.servers.keys().map(String::as_str),
            &name,
        ) {
            cas_types::PublicUpstreamIdResolution::Found { raw_name, .. } => (raw_name, true),
            cas_types::PublicUpstreamIdResolution::NotFound
                if config.servers.contains_key(&name)
                    && !cas_types::is_generated_public_upstream_id(&name) =>
            {
                (name, true)
            }
            cas_types::PublicUpstreamIdResolution::NotFound
                if cas_types::is_generated_public_upstream_id(&name) =>
            {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "Server identifier was not found; run proxy_list again",
                ));
            }
            cas_types::PublicUpstreamIdResolution::NotFound => (name, false),
            cas_types::PublicUpstreamIdResolution::Ambiguous => {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "Server identifier is ambiguous; run proxy_list again",
                ));
            }
        };
        // gate[H-44 mcp]: MCP proxy add/remove of supervisor-only servers
        if let Some(refusal) = supervisor_only_proxy_refusal(
            &raw_name,
            Some(&server_config),
            &config,
            &supervisor_only_mcp(&self.inner.cas_root),
        ) {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("H-44", refusal)));
        }
        config.add_server(raw_name.clone(), server_config);
        config.save_to(&proxy_path).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to save proxy config: {e}"),
            )
        })?;

        let verb = if is_update { "Updated" } else { "Added" };
        let public_name = cas_types::public_upstream_ids(config.servers.keys().map(String::as_str))
            .remove(&raw_name)
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    "Updated server is missing from the public identity projection",
                )
            })?;
        Ok(Self::success(format!(
            "{verb} MCP server '{public_name}' ({transport} transport). Restart `cas serve` to connect."
        )))
    }

    #[cfg(feature = "mcp-proxy")]
    pub(in crate::mcp::tools::service) async fn system_proxy_remove(
        &self,
        req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        use cmcp_core::config::Config;

        let name = req.name.ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                "name is required for proxy_remove",
            )
        })?;

        let proxy_path = self.inner.cas_root.join("proxy.toml");
        let mut config = Config::load_from(&proxy_path).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to load proxy config: {e}"),
            )
        })?;

        let public_names =
            cas_types::public_upstream_ids(config.servers.keys().map(String::as_str));
        let resolved = match cas_types::resolve_public_upstream_id(
            config.servers.keys().map(String::as_str),
            &name,
        ) {
            cas_types::PublicUpstreamIdResolution::Found {
                raw_name,
                public_name,
            } => Some((raw_name, public_name)),
            cas_types::PublicUpstreamIdResolution::NotFound
                if config.servers.contains_key(&name)
                    && !cas_types::is_generated_public_upstream_id(&name) =>
            {
                Some((
                    name.clone(),
                    public_names
                        .get(&name)
                        .cloned()
                        .unwrap_or_else(|| cas_types::public_upstream_id(&name)),
                ))
            }
            cas_types::PublicUpstreamIdResolution::NotFound => None,
            cas_types::PublicUpstreamIdResolution::Ambiguous => {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "Server identifier is ambiguous; run proxy_list again",
                ));
            }
        };
        let Some((raw_name, public_name)) = resolved else {
            return Ok(Self::success("Server identifier not found in proxy config"));
        };
        if let Some(refusal) = supervisor_only_proxy_refusal(
            &raw_name,
            None,
            &config,
            &supervisor_only_mcp(&self.inner.cas_root),
        ) {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("H-44", refusal)));
        }

        debug_assert!(config.remove_server(&raw_name));

        config.save_to(&proxy_path).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to save proxy config: {e}"),
            )
        })?;

        Ok(Self::success(format!(
            "Removed MCP server '{public_name}'. Restart `cas serve` to disconnect."
        )))
    }

    #[cfg(feature = "mcp-proxy")]
    pub(in crate::mcp::tools::service) async fn system_proxy_list(
        &self,
        _req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        use cmcp_core::config::Config;

        let proxy_path = self.inner.cas_root.join("proxy.toml");
        let config = Config::load_from(&proxy_path).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to load proxy config: {e}"),
            )
        })?;

        if config.servers.is_empty() {
            return Ok(Self::success(
                "No upstream MCP servers configured.\n\nAdd one with:\n  \
                 system action=proxy_add name=<name> command=<cmd>\n  \
                 cas mcp add <name> <command>",
            ));
        }

        let public_names =
            cas_types::public_upstream_ids(config.servers.keys().map(String::as_str));
        let servers: Vec<serde_json::Value> = config
            .servers
            .iter()
            .map(|(name, cfg)| {
                let mut obj = serde_json::to_value(cfg).unwrap_or_default();
                if let serde_json::Value::Object(ref mut m) = obj {
                    m.insert(
                        "name".to_string(),
                        serde_json::json!(
                            public_names
                                .get(name)
                                .cloned()
                                .unwrap_or_else(|| cas_types::public_upstream_id(name))
                        ),
                    );
                }
                obj
            })
            .collect();

        let response = serde_json::json!({
            "config_path": proxy_path.display().to_string(),
            "count": servers.len(),
            "servers": servers,
        });

        Ok(Self::success(
            serde_json::to_string_pretty(&response).unwrap_or_default(),
        ))
    }

    #[cfg(feature = "mcp-proxy")]
    pub(in crate::mcp::tools::service) async fn system_proxy_health(
        &self,
        _req: SystemRequest,
    ) -> Result<CallToolResult, McpError> {
        let json = crate::mcp::read_proxy_health_cache(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("MCP proxy health is unavailable: {error}"),
            )
        })?;
        let json = String::from_utf8(json).map_err(|_| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                "MCP proxy health cache is invalid",
            )
        })?;
        let snapshot = parse_proxy_health_cache(&json).map_err(|_| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                "MCP proxy health cache is invalid",
            )
        })?;

        Ok(Self::success(
            serde_json::to_string_pretty(&snapshot).unwrap_or_default(),
        ))
    }
}

#[cfg(all(test, feature = "mcp-proxy"))]
mod cas_0d4f0_tests {
    use crate::config::operator_policy::supervisor_only_mcp_refusal as supervisor_only_proxy_refusal;
    use cmcp_core::config::{Config, ServerConfig};

    fn stdio(command: &str) -> ServerConfig {
        ServerConfig::Stdio { command: command.into(), args: vec!["--mcp".into()], env: Default::default() }
    }

    /// cas-0d4f0: an agent's MCP proxy_add/proxy_remove cannot remove,
    /// replace or alias a supervisor-only server; ordinary servers stay
    /// manageable.
    #[test]
    fn cas_0d4f0_mcp_proxy_changes_cannot_weaken_supervisor_only_servers() {
        let only = vec!["vercel".to_string()];
        let mut existing = Config::default();
        existing.add_server("vercel".into(), stdio("vercel-mcp"));
        existing.add_server("docs".into(), stdio("docs-mcp"));

        let removal = supervisor_only_proxy_refusal("vercel", None, &existing, &only)
            .expect("removing a supervisor-only server is refused");
        assert!(removal.contains("operator") && removal.contains("vercel"), "{removal}");
        assert!(supervisor_only_proxy_refusal("vercel", Some(&stdio("other")), &existing, &only).is_some());
        let alias = supervisor_only_proxy_refusal("vercel2", Some(&stdio("vercel-mcp")), &existing, &only)
            .expect("aliasing a supervisor-only endpoint is refused");
        assert!(alias.contains("vercel2") && alias.contains("'vercel'"), "{alias}");

        assert_eq!(supervisor_only_proxy_refusal("docs", None, &existing, &only), None);
        assert_eq!(supervisor_only_proxy_refusal("search", Some(&stdio("search-mcp")), &existing, &only), None);
        assert_eq!(supervisor_only_proxy_refusal("vercel", None, &existing, &[]), None);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BugFilingTransport, file_bug_report, filing_failure_reason, resolve_issue_repo,
        stage_unfiled_bug_report,
    };

    #[derive(Debug)]
    struct FakeTransport {
        label_result: Result<(), String>,
        issue_url: String,
        labels_seen: std::cell::RefCell<Vec<String>>,
        repos_seen: std::cell::RefCell<Vec<String>>,
        reports_seen: std::cell::RefCell<Vec<(String, String)>>,
        comments_seen: std::cell::RefCell<Vec<(String, String)>>,
    }

    impl BugFilingTransport for FakeTransport {
        fn ensure_agent_reported_label(&self, repo: &str) -> Result<(), String> {
            self.repos_seen.borrow_mut().push(repo.to_string());
            self.label_result.clone()
        }

        fn create_issue(
            &self,
            repo: &str,
            title: &str,
            body: &str,
            labels: &[&str],
        ) -> Result<String, String> {
            self.repos_seen.borrow_mut().push(repo.to_string());
            self.reports_seen
                .borrow_mut()
                .push((title.to_string(), body.to_string()));
            self.labels_seen
                .borrow_mut()
                .extend(labels.iter().map(|label| (*label).to_string()));
            Ok(self.issue_url.clone())
        }

        // Every issue this fake filed is open, as on GitHub.
        fn open_issues(&self, _repo: &str) -> Result<Vec<(String, String)>, String> {
            Ok(self
                .reports_seen
                .borrow()
                .iter()
                .map(|(title, body)| (self.issue_url.clone(), format!("{title}\n{body}")))
                .collect())
        }

        fn comment_issue(&self, url: &str, body: &str) -> Result<(), String> {
            self.comments_seen
                .borrow_mut()
                .push((url.to_string(), body.to_string()));
            Ok(())
        }
    }

    struct FailingTransport;

    impl BugFilingTransport for FailingTransport {
        fn ensure_agent_reported_label(&self, _repo: &str) -> Result<(), String> {
            Ok(())
        }

        fn create_issue(
            &self,
            _repo: &str,
            _title: &str,
            _body: &str,
            _labels: &[&str],
        ) -> Result<String, String> {
            Err("HTTP 401: Bearer ghp_private-token-value".to_string())
        }

        fn open_issues(&self, _repo: &str) -> Result<Vec<(String, String)>, String> {
            Ok(Vec::new())
        }

        fn comment_issue(&self, _url: &str, _body: &str) -> Result<(), String> {
            unreachable!("no open issue can match")
        }
    }

    #[test]
    fn missing_agent_label_files_labeless_and_reports_degradation() {
        let transport = FakeTransport {
            label_result: Err("permission denied".to_string()),
            issue_url: "https://github.com/example/cassy/issues/1".to_string(),
            labels_seen: Default::default(),
            repos_seen: Default::default(),
            reports_seen: Default::default(),
            comments_seen: Default::default(),
        };

        let outcome = file_bug_report(&transport, "example/cassy", "title", "body")
            .expect("issue creation should continue without the cosmetic label");

        assert_eq!(outcome.url, "https://github.com/example/cassy/issues/1");
        assert!(
            outcome
                .degradation
                .as_deref()
                .is_some_and(|message| message.contains("filed labeless"))
        );
        assert!(transport.labels_seen.borrow().is_empty());
    }

    #[test]
    fn available_agent_label_is_applied_with_the_bug_label() {
        let transport = FakeTransport {
            label_result: Ok(()),
            issue_url: "https://github.com/example/cassy/issues/2".to_string(),
            labels_seen: Default::default(),
            repos_seen: Default::default(),
            reports_seen: Default::default(),
            comments_seen: Default::default(),
        };

        let outcome = file_bug_report(&transport, "example/cassy", "title", "body")
            .expect("issue creation should succeed");

        assert_eq!(outcome.url, "https://github.com/example/cassy/issues/2");
        assert!(outcome.degradation.is_none());
        assert_eq!(
            &*transport.labels_seen.borrow(),
            &["bug".to_string(), "agent-reported".to_string()]
        );
    }

    #[test]
    fn unset_issue_repo_uses_cassy_component_fallback() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        assert_eq!(
            resolve_issue_repo(temp.path()).expect("Cassy component default should resolve"),
            "Richards-LLC/cassy"
        );
    }

    fn report_service(root: &std::path::Path) -> super::CasService {
        let core = crate::mcp::server::CasCore::with_daemon(root.to_path_buf(), None, None);
        super::CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        )
    }

    fn report_request(home: &std::path::Path) -> super::SystemRequest {
        serde_json::from_value(serde_json::json!({
            "action": "report_cas_bug",
            "title": format!("Cassy failure in {}", home.display()),
            "description": "Reproducer with ghp_private-token-value",
            "expected": "successful routing",
            "actual": "report routed to the wrong tracker"
        }))
        .unwrap()
    }

    fn response_text(result: &super::CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn recording_transport() -> FakeTransport {
        FakeTransport {
            label_result: Ok(()),
            issue_url: "https://github.com/example/cassy/issues/1".into(),
            labels_seen: Default::default(),
            repos_seen: Default::default(),
            reports_seen: Default::default(),
            comments_seen: Default::default(),
        }
    }

    #[tokio::test]
    async fn configured_issue_repo_routes_report_through_transport() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("GH_TOKEN", "ghp_private-token-value");
        for (project, component, expected) in [
            (
                Some("example/project"),
                Some(" example/cassy "),
                "example/cassy",
            ),
            (
                Some("Richards-LLC/petra-stella-cloud"),
                None,
                "Richards-LLC/cassy",
            ),
            (Some("example/project"), Some("   "), "example/project"),
            (None, Some("example/cassy"), "example/cassy"),
            (None, None, "Richards-LLC/cassy"),
            (
                Some("invalid/project/extra"),
                Some("example/cassy"),
                "example/cassy",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut config = crate::config::Config::default();
            if let Some(repo) = project {
                // Seed legacy raw configuration; config set now rejects malformed slugs.
                config.issues.get_or_insert_with(Default::default).repo = Some(repo.to_owned());
            }
            if let Some(repo) = component {
                // Raw TOML can retain an explicit blank legacy opt-out;
                // config set with blank clears the override instead.
                config
                    .issues
                    .get_or_insert_with(Default::default)
                    .components
                    .get_or_insert_with(Default::default)
                    .cassy = Some(repo.to_owned());
            }
            config.save(temp.path()).unwrap();
            if component.is_none() {
                assert_eq!(
                    crate::config::Config::load(temp.path())
                        .unwrap()
                        .get("issues.components.cassy"),
                    Some(expected.to_owned())
                );
            }
            let transport = recording_transport();
            let result = report_service(temp.path())
                .report_cas_bug_with_transport(report_request(env.home()), &transport, None)
                .await
                .unwrap();
            assert!(response_text(&result).contains("Bug report created:"));
            assert_eq!(
                &*transport.repos_seen.borrow(),
                &[expected, expected],
                "both label and issue destinations for project={project:?}, component={component:?}"
            );
            let reports = transport.reports_seen.borrow();
            assert_eq!(reports.len(), 1);
            assert!(reports[0].0.contains('~'));
            assert!(!reports[0].0.contains(&env.home().display().to_string()));
            assert!(!reports[0].1.contains("ghp_private-token-value"));
            assert!(reports[0].1.contains("successful routing"));
            assert!(reports[0].1.contains("wrong tracker"));
        }
    }

    /// GH #1970, #1974, #1980, #1984, #1991: five agents reported one
    /// verifier-launch refusal, each in its own words.
    #[tokio::test]
    async fn replayed_verifier_launch_duplicates_file_one_issue_and_four_evidence_comments() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let service = report_service(temp.path());
        let transport = recording_transport();
        let launch = "verifier_factory_launch: verifier_factory_owner: live registered supervisor required";
        for (title, refusal) in [
            ("Pre-merge daemon verifier fails to launch: \"live registered supervisor required\" while supervisor is live", launch.to_string()),
            ("Pre-merge verifier dispatch fails 'verifier_factory_owner: live registered supervisor required' while the supervisor is live and registered", launch.to_string()),
            ("Pre-merge verifier launch fails \"live registered supervisor required\" while supervisor is live", launch.to_string()),
            ("Daemon verifier launch fails 'verifier_factory_owner: live registered supervisor required' while the owning supervisor is live", format!("premerge_verification vdispatch-9f1c2 {launch}")),
            ("Daemon verifier launch refused with \"live registered supervisor required\" while the supervisor was live", launch.to_string()),
        ] {
            let request = serde_json::from_value(serde_json::json!({
                "action": "report_cas_bug",
                "title": title,
                "description": "A live registered supervisor's dispatch never gets a verifier.",
                "actual": format!("{refusal}\n\nLaunch refused claiming no live registered supervisor."),
            }))
            .unwrap();
            service
                .report_cas_bug_with_transport(request, &transport, None)
                .await
                .unwrap();
        }
        // A report with no key is refused, never filed unmatched.
        let keyless = serde_json::from_value(serde_json::json!({
            "action": "report_cas_bug",
            "title": "Verifier never starts",
            "description": "No refusal captured.",
            "actual": "hangs",
        }))
        .unwrap();
        assert!(service.report_cas_bug_with_transport(keyless, &transport, None).await.is_err());
        assert_eq!(transport.reports_seen.borrow().len(), 1);
        let comments = transport.comments_seen.borrow();
        assert_eq!(comments.len(), 4);
        assert!(comments.iter().all(|(url, body)| url == &transport.issue_url && body.contains(launch)));
    }

    /// 189 of 221 open issues were agent-filed. An agent's report is a local
    /// ledger row; GitHub sees it on the fifth report of one refusal inside the
    /// window, once. The operator files at once.
    #[tokio::test]
    async fn agent_reports_reach_github_only_when_the_refusal_recurs_five_times() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let service = report_service(temp.path());
        let transport = recording_transport();
        let refusal = "verifier_factory_launch: verifier_factory_owner: live registered supervisor required";
        let report = |actual: &str| -> super::SystemRequest {
            serde_json::from_value(serde_json::json!({
                "action": "report_cas_bug", "title": "Verifier launch refused", "description": "d", "actual": actual,
            }))
            .unwrap()
        };
        // Rows older than the window do not count toward the threshold.
        let key = crate::issue_intake::RefusalFingerprint::of(refusal).unwrap();
        for _ in 0..4 {
            let old = chrono::Utc::now() - chrono::Duration::days(8);
            crate::issue_intake::record_report(temp.path(), &key, "worker-old", "cas-1", "old", old).unwrap();
        }

        for report_number in 1..=4 {
            let result = service
                .report_cas_bug_with_transport(report(refusal), &transport, Some("worker-1"))
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(false));
            assert!(transport.repos_seen.borrow().is_empty(), "report {report_number} reached GitHub");
        }
        service.report_cas_bug_with_transport(report(refusal), &transport, Some("worker-1")).await.unwrap();
        assert_eq!(transport.reports_seen.borrow().len(), 1);

        // Past the threshold the open issue gets a +1, not a second issue.
        service.report_cas_bug_with_transport(report(refusal), &transport, Some("worker-2")).await.unwrap();
        assert_eq!(transport.reports_seen.borrow().len(), 1);
        assert_eq!(transport.comments_seen.borrow().len(), 1);

        // The operator files a new refusal at once.
        let operator = "dispatch refused for lack of capacity while workers sit idle";
        service.report_cas_bug_with_transport(report(operator), &transport, None).await.unwrap();
        assert_eq!(transport.reports_seen.borrow().len(), 2);

        let rows: Vec<serde_json::Value> = std::fs::read_to_string(temp.path().join("bug-reports.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let by = |actor: &str| rows.iter().filter(|row| row["actor"] == actor).count();
        assert_eq!((by("worker-old"), by("worker-1"), by("worker-2"), by("operator")), (4, 5, 1, 1));
    }

    /// Component reports deduplicate only against tasks owned by that component.
    #[tokio::test]
    async fn refusal_tracked_by_an_open_task_adds_evidence_to_that_task() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        for (project_repo, source, origin, target, dedup) in [
            (Some("example/product"), false, "product", None, false),
            (Some("example/component"), false, "component", None, true),
            (None, true, "component", None, true),
            (None, true, "foreign", None, false),
            (Some("example/product"), false, "foreign", Some("remote:github.com/example/component"), true),
            (Some("example/product"), false, "foreign", Some("remote:git@github.com:Example/Component.git"), true),
            (Some("example/component"), false, "component", Some("remote:github.com/example/product"), false),
            (Some("example/component"), false, "component", Some("project:component"), true),
            (Some("example/component"), false, "component", Some("project:product"), false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join(".cas");
            std::fs::create_dir(&root).unwrap();
            let project = if source || project_repo == Some("example/component") { "component" } else { "product" };
            let tracker = project_repo.map(|repo| format!("[issues]\nrepo='{repo}'\n")).unwrap_or_default();
            std::fs::write(root.join("config.toml"), format!(
                "[project]\ncanonical_id='{project}'\n{tracker}[issues.components]\ncassy='example/component'\n"
            )).unwrap();
            if source {
                std::fs::create_dir(temp.path().join("cas-cli")).unwrap();
                std::fs::write(temp.path().join("cas-cli/Cargo.toml"), "name = \"cas\"\n").unwrap();
            }
            let service = report_service(&root);
            let store = service.inner.open_task_store().unwrap();
            let refusal = "Refusal: [G-104] merge held on verification dispatch vdispatch-1; automatic verifier startup is scheduled";
            let mut task = crate::types::Task::new("cas-candidate".into(), "Fix the reported failure".into());
            task.notes = refusal.into();
            task.origin_project = Some(origin.into());
            task.deliverables.work_target = target.map(|selector| cas_types::WorkTarget {
                repo_selector: selector.into(), target_branch: "main".into(),
            });
            store.add(&task).unwrap();
            // An unrelated earlier match must not hide a genuine component task.
            let mut decoy = crate::types::Task::new("cas-product".into(), "Product work".into());
            decoy.notes = refusal.into();
            decoy.origin_project = Some("foreign-product".into());
            decoy.priority = cas_types::Priority(0);
            decoy.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "remote:github.com/example/product".into(), target_branch: "main".into(),
            });
            store.add(&decoy).unwrap();
            let mut transport = recording_transport();
            transport.issue_url = "https://github.com/example/component/issues/1".into();
            let actual = "merge held on verification dispatch vdispatch-77aa; automatic verifier startup is scheduled\n\n[G-104]";
            let request = serde_json::from_value(serde_json::json!({
                "action": "report_cas_bug", "title": "Merge stays held after the verifier is scheduled",
                "description": "A product task encounters a Cassy close refusal.", "actual": actual,
            })).unwrap();
            let result = service.report_cas_bug_with_transport(request, &transport, None).await.unwrap();
            assert_eq!(result.is_error, Some(false));
            assert_eq!(transport.reports_seen.borrow().len(), usize::from(!dedup), "{project_repo:?}/{source}/{origin}/{target:?}");
            assert!(transport.comments_seen.borrow().is_empty());
            assert_eq!(store.get(&decoy.id).unwrap().notes, decoy.notes);
            let updated = store.get(&task.id).unwrap();
            if dedup {
                assert_eq!(updated.notes.matches(actual).count(), 1); // exact caller payload
                assert!(transport.repos_seen.borrow().is_empty());
            } else {
                assert_eq!(updated.notes, task.notes);
                assert_eq!(&*transport.repos_seen.borrow(), &["example/component", "example/component"]);
                assert!(transport.reports_seen.borrow()[0].1.contains(actual)); // exact caller payload
            }
        }
    }

    #[tokio::test]
    async fn invalid_selected_issue_repo_stages_report_without_transport() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        for (project, component, selected_key) in [
            (
                "example/project",
                Some("bad/repo/extra"),
                "issues.components.cassy",
            ),
            ("bad --repo injected/name", Some("   "), "issues.repo"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut config = crate::config::Config::default();
            // Keep the filing safeguard exercised for malformed raw TOML,
            // independently of set-time validation (cas-d3e9).
            config.issues.get_or_insert_with(Default::default).repo = Some(project.to_owned());
            if let Some(repo) = component {
                // Raw TOML can retain an explicit blank legacy opt-out;
                // config set with blank clears the override instead.
                config
                    .issues
                    .get_or_insert_with(Default::default)
                    .components
                    .get_or_insert_with(Default::default)
                    .cassy = Some(repo.to_owned());
            }
            config
                .set(
                    "factory.artifacts_root",
                    temp.path().join("artifacts").to_str().unwrap(),
                )
                .unwrap();
            config.save(temp.path()).unwrap();
            let transport = recording_transport();
            let result = report_service(temp.path())
                .report_cas_bug_with_transport(report_request(env.home()), &transport, None)
                .await
                .unwrap();
            let text = response_text(&result);
            assert!(text.contains("Bug report was not filed."), "{text}");
            assert!(
                text.contains(&format!("cas config set {selected_key} owner/name")),
                "{text}"
            );
            assert!(
                transport.repos_seen.borrow().is_empty(),
                "invalid destination must never reach GitHub"
            );
            let path = text
                .lines()
                .find_map(|line| line.strip_prefix("Staged report: "))
                .unwrap();
            assert!(std::path::Path::new(path).starts_with(temp.path()));
            let staged = std::fs::read_to_string(path).unwrap();
            assert!(staged.contains("automatic GitHub filing did not complete"));
            assert!(staged.contains(selected_key));
            assert!(staged.contains("Cassy failure in ~"));
        }
    }

    #[test]
    fn failed_filing_stages_an_anonymized_task_scoped_report() {
        let temp = tempfile::tempdir().expect("temporary artifacts directory");
        let filing_error = file_bug_report(&FailingTransport, "example/cassy", "title", "body")
            .expect_err("an unauthorized filing must fail closed");
        let failure_reason = filing_failure_reason(&filing_error, None);
        let path = stage_unfiled_bug_report(
            temp.path(),
            "cas-a178",
            "worker cannot file bug",
            "Description has a private path ~/project and no credential value.",
            &failure_reason,
        )
        .expect("the durable fallback should be writable");

        assert_eq!(
            path.parent().and_then(|parent| parent.file_name()),
            Some(std::ffi::OsStr::new("unfiled-issues"))
        );
        assert!(path.starts_with(temp.path().join("cas-a178")));
        let report = std::fs::read_to_string(&path).expect("staged report");
        assert!(report.contains("worker cannot file bug"));

        assert!(report.contains("GH_TOKEN") && report.contains("GITHUB_TOKEN"));
        assert!(!report.contains("ghp_private-token-value"));
        assert!(!report.contains("private-token-value"));
        // cas-be96: the backoff refusal is not blamed on the credential.
        let held = filing_failure_reason(
            "GitHub rate-limit backoff: not sent; Cassy retries GitHub in 109s (after a rate-limit response on this machine)",
            None,
        );
        assert!(!held.contains("GH_TOKEN") && !held.contains("GITHUB_TOKEN"), "{held}");
    }

    #[cfg(feature = "mcp-proxy")]
    use super::parse_proxy_health_cache;

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn forged_cached_health_is_sanitized_before_system_json() {
        let raw_name = "https://user:token@example.invalid/private";
        let raw_session = "/home/operator/secret-session";
        let forged = cmcp_core::ProxyHealthSnapshot {
            session_id: raw_session.to_string(),
            generated_at_ms: 42,
            healthy: 0,
            degraded: 1,
            servers: vec![cmcp_core::UpstreamHealth {
                name: raw_name.to_string(),
                transport: "Bearer cache-secret".to_string(),
                state: cmcp_core::UpstreamState::Backoff,
                executable: None,
                attempts: 1,
                consecutive_failures: 1,
                tool_count: 0,
                last_error_code: Some("token=cache-secret\ncontrol".to_string()),
                last_error: Some("token=cache-secret\ncontrol".to_string()),
                last_attempt_at_ms: Some(40),
                next_retry_at_ms: Some(50),
                connected: false,
                last_success_at_ms: None,
                last_failure_code: None,
                last_failure_at_ms: None,
            }],
        };
        let health = parse_proxy_health_cache(&serde_json::to_string(&forged).unwrap()).unwrap();
        let json = serde_json::to_string(&health).unwrap();

        assert_eq!(health["session_id"], "proxy-unknown");
        assert_eq!(health["servers"][0]["transport"], "unknown");
        assert_eq!(health["servers"][0]["last_error_code"], "unknown");
        assert_eq!(
            health["servers"][0]["last_error"],
            "token=[redacted] control"
        );
        assert!(
            health["servers"][0]["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("upstream-") && name.len() == 41)
        );
        for forbidden in [
            raw_name,
            raw_session,
            "Bearer cache-secret",
            "token=cache-secret",
        ] {
            assert!(!json.contains(forbidden), "{forbidden:?} leaked: {json}");
        }
    }
}
