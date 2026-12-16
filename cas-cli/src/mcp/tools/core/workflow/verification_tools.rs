use crate::mcp::tools::core::imports::*;
use cas_types::{FindingReach, FindingSeverity, IssueSeverity, review_issue_blocks_today as blocks_today};

/// Structured task label marking an Open task that was reopened by a rejected
/// supervisor review and therefore needs a supervisor recovery decision.
pub const VERIFICATION_REJECTED_REOPEN_LABEL: &str = "verification-rejected-reopen";

const MAX_VERIFICATION_ISSUES_BYTES: usize = 512 * 1024;
const VERIFICATION_ISSUE_FIELDS: &str = "each issue requires string fields `category` and `problem` (`description` or `message` may replace `problem`); optional fields are `file` (omit it for a finding about the whole delivery), `line`, `severity`, `impact` (correctness, safety, signal, user_experience, improvement), `code`, and `suggestion` (`fix` may replace `suggestion`)";

/// Opens every refusal of malformed issues, so a caller can tell it from other errors.
pub(crate) const INVALID_VERIFICATION_ISSUES: &str = "Invalid verification issues";

fn invalid_verification_issues(reason: impl std::fmt::Display) -> String {
    format!("{INVALID_VERIFICATION_ISSUES}: {reason}; input omitted; {VERIFICATION_ISSUE_FIELDS}.")
}

fn parse_verification_issues(issues_json: &str) -> Result<Vec<VerificationIssue>, String> {
    if issues_json.len() > MAX_VERIFICATION_ISSUES_BYTES {
        return Err(invalid_verification_issues("JSON exceeds 512 KiB"));
    }

    let mut value: serde_json::Value = serde_json::from_str(issues_json)
        .map_err(|_| invalid_verification_issues("expected valid JSON array of issue objects"))?;
    let Some(items) = value.as_array_mut() else {
        return Err(invalid_verification_issues(
            "expected a JSON array of issue objects",
        ));
    };

    for (index, item) in items.iter_mut().enumerate() {
        let Some(object) = item.as_object_mut() else {
            return Err(invalid_verification_issues(format!(
                "item {index} must be an object"
            )));
        };

        if !object.contains_key("problem") {
            for alias in ["description", "message"] {
                if let Some(value) = object.get(alias).cloned() {
                    if !value.is_string() {
                        return Err(invalid_verification_issues(format!(
                            "item {index} field `{alias}` must be a string"
                        )));
                    }
                    object.insert("problem".to_string(), value);
                    break;
                }
            }
        }
        if !object.contains_key("suggestion") {
            if let Some(value) = object.get("fix").cloned() {
                if !value.is_string() && !value.is_null() {
                    return Err(invalid_verification_issues(format!(
                        "item {index} field `fix` must be a string or null"
                    )));
                }
                object.insert("suggestion".to_string(), value);
            }
        }
        if object.get("severity").and_then(serde_json::Value::as_str) == Some("high") {
            object.insert(
                "severity".to_string(),
                serde_json::Value::String("blocking".to_string()),
            );
        }

        if object.get("file").is_some_and(serde_json::Value::is_null) {
            object.remove("file");
        }
        if let Some(file) = object.get("file")
            && !file.is_string()
        {
            return Err(invalid_verification_issues(format!(
                "item {index} field `file` must be a string"
            )));
        }

        let mut missing = Vec::new();
        for field in ["category", "problem"] {
            match object.get(field) {
                Some(serde_json::Value::String(_)) => {}
                Some(_) => {
                    return Err(invalid_verification_issues(format!(
                        "item {index} field `{field}` must be a string"
                    )));
                }
                None => missing.push(field),
            }
        }
        if !missing.is_empty() {
            let missing = missing
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(invalid_verification_issues(format!(
                "item {index} is missing required field(s) {missing}"
            )));
        }

        if let Some(impact) = object.get("impact") {
            if !impact.is_null() && !matches!(impact.as_str(), Some("correctness" | "safety" | "signal" | "user_experience" | "improvement")) {
                return Err(invalid_verification_issues(format!("item {index} has an unknown impact")));
            }
        }
        for field in ["code", "suggestion"] {
            if let Some(value) = object.get(field) {
                if !value.is_string() && !(field == "suggestion" && value.is_null()) {
                    return Err(invalid_verification_issues(format!(
                        "item {index} field `{field}` must be a string{}",
                        if field == "suggestion" {
                            " or null"
                        } else {
                            ""
                        }
                    )));
                }
            }
        }
        if let Some(value) = object.get("line") {
            if !value.is_null()
                && !value
                    .as_u64()
                    .is_some_and(|line| line <= u64::from(u32::MAX))
            {
                return Err(invalid_verification_issues(format!(
                    "item {index} field `line` must be a non-negative 32-bit integer or null"
                )));
            }
        }
        if let Some(value) = object.get("severity") {
            if !matches!(value.as_str(), Some("blocking" | "warning")) {
                return Err(invalid_verification_issues(format!(
                    "item {index} field `severity` must be `blocking`, `warning`, or `high`"
                )));
            }
        }
    }

    serde_json::from_value(value)
        .map_err(|_| invalid_verification_issues("could not decode issue objects"))
}

/// Balanced single-line `code` and "quoted" spans are mentions, not verdicts.
/// An unmatched delimiter stays literal.
fn strip_quoted_spans(line: &str) -> String {
    let mut kept = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(|c: char| c == '`' || c == '"') {
        let quote = &rest[at..at + 1];
        kept.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        match rest.find(quote) {
            Some(end) => { kept.push(' '); rest = &rest[end + 1..]; }
            None => kept.push_str(quote),
        }
    }
    kept + rest
}

/// task-verifier writes one acceptance criterion per summary line (G-172).
/// Any standalone NOT VERIFIED fails a criterion. A concluding VERIFIED
/// verdict ends the line, so later prose mentions do not count.
fn marks_criterion_not_verified(summary: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    summary.lines().map(strip_quoted_spans).any(|line| {
        for (at, token) in line.match_indices("VERIFIED") {
            let (before, after) = (&line[..at], &line[at + token.len()..]);
            if before.ends_with(ident) || after.starts_with(ident) {
                continue;
            }
            let qualified = after.starts_with("::")
                || after.strip_prefix('.').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_alphanumeric()));
            let negated = before.trim_end_matches(|c: char| c == '*' || c.is_whitespace())
                .strip_suffix("NOT").is_some_and(|word| !word.ends_with(ident));
            if negated && !qualified {
                return true;
            }
            let before = before.trim_end_matches('*');
            let after = after.trim_start_matches('*');
            let spaced = after.trim_start();
            let concludes = (before.is_empty() || before.ends_with(char::is_whitespace))
                && (after.is_empty()
                    || after.starts_with('—')
                    || after.starts_with('–')
                    || (after.starts_with(':') && !after.starts_with("::"))
                    || after.strip_prefix('.').is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                    || (spaced.len() < after.len() && ["—", "–", "- ", "--"].iter().any(|dash| spaced.starts_with(dash))));
            if concludes {
                return false;
            }
        }
        false
    })
}

/// `declared_main[i]` says whether issue `i` names a declared main journey.
fn apply_review_policy(status: VerificationStatus, content: &mut Verification, declared_main: &[bool]) -> VerificationStatus {
    if !matches!(status, VerificationStatus::Approved | VerificationStatus::Rejected) {
        return status;
    }
    let theoretical = |issue: &VerificationIssue| issue.triage.reach == FindingReach::Theoretical;
    for issue in &mut content.issues {
        if let Some(impact) = issue.impact {
            issue.severity = if impact.blocks() && !theoretical(issue) {
                IssueSeverity::Blocking
            } else {
                IssueSeverity::Warning
            };
        }
    }
    let issues = &content.issues;
    // A NOT VERIFIED criterion, or the P2 money/data-loss exception
    // (docs/qa/triage.md), keeps the verifier's rejection.
    let rejection_stands = marks_criterion_not_verified(&content.summary)
        || issues.iter().zip(declared_main).any(|(issue, &main)| {
            main && theoretical(issue) && matches!(issue.triage.severity, FindingSeverity::Money | FindingSeverity::DataLoss)
        });
    let normalized = if issues.iter().any(blocks_today) {
        VerificationStatus::Rejected
    } else if status == VerificationStatus::Rejected && !issues.is_empty() && !rejection_stands {
        VerificationStatus::Approved
    } else {
        status
    };
    if normalized == VerificationStatus::Rejected {
        for issue in content.issues.iter_mut().filter(|issue| theoretical(issue)) {
            issue.severity = IssueSeverity::Warning;
        }
    }
    normalized
}

pub(crate) fn review_content(core: &CasCore, req: &VerificationAddRequest) -> Result<Verification, String> {
    let mut issues: Vec<VerificationIssue> = if let Some(issues_json) = &req.issues {
        parse_verification_issues(issues_json)?
    } else {
        Vec::new()
    };
    let files_reviewed: Vec<String> = req
        .files_reviewed
        .as_deref()
        .map(|files| {
            files
                .split(',')
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let declared_main: Vec<bool> = issues.iter_mut()
        .map(|issue| crate::finding_triage::normalize_finding(&core.cas_root, &mut issue.triage))
        .collect();
    let mut authored_content = Verification::new(String::new(), req.task_id.clone());
    authored_content.summary = req.summary.clone();
    authored_content.issues = issues;
    authored_content.files_reviewed = files_reviewed;
    // Judge the complete submission: sanitizing first can redact a NOT
    // VERIFIED line or truncate away the finding that holds a rejection.
    let submitted = VerificationStatus::from_storage(&req.status, None);
    let review_status = apply_review_policy(submitted, &mut authored_content, &declared_main);
    authored_content.sanitize_verifier_authored_content();
    if review_status != submitted {
        authored_content.summary = format!("{review_status} (finding impact policy).\n{}", authored_content.summary);
        authored_content.sanitize_verifier_authored_content();
    }

    authored_content.status = review_status;
    Ok(authored_content)
}

fn is_production_source(file: &str) -> bool {
    let test_word = |part: &str| part
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| matches!(word, "test" | "tests" | "spec" | "fixture" | "fixtures" | "mock" | "mocks" | "fake" | "fakes" | "double" | "doubles"));
    let path = file.trim().to_ascii_lowercase();
    let mut parts = path.rsplit('/');
    let Some((stem, ext)) = parts.next().and_then(|name| name.rsplit_once('.')) else {
        return false;
    };
    matches!(ext, "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "sh" | "go")
        && !test_word(stem)
        && !parts.any(|dir| test_word(dir) || matches!(dir, "e2e" | "docs" | "dist" | "node_modules"))
}

fn files_followup(issue: &VerificationIssue) -> bool {
    let category = issue.category.trim().to_ascii_lowercase().replace('-', "_");
    matches!(category.as_str(), "correctness" | "missing_edge_case" | "missing_validation")
        && is_production_source(&issue.file)
}

impl CasCore {
    fn record_review_improvements(&self, source: &Task) -> Result<(), McpError> {
        let fail = |error| Self::error(ErrorCode::INTERNAL_ERROR, format!("Review follow-up: {error}"));
        let mut findings = std::collections::BTreeMap::new();
        for verdict in self.open_verification_store()?.get_for_task(&source.id).map_err(|e| fail(e.to_string()))? {
            if !matches!(verdict.status, VerificationStatus::Approved | VerificationStatus::Rejected) { continue; }
            for issue in &verdict.issues {
                let non_blocking = issue.impact == Some(cas_types::ReviewImpact::Improvement)
                    || (verdict.status == VerificationStatus::Approved && !blocks_today(issue)
                        && (issue.is_blocking() || issue.impact.is_some()));
                if non_blocking && files_followup(issue) {
                    let json = serde_json::to_string(issue).map_err(|e| fail(e.to_string()))?;
                    findings.insert(json, issue.clone());
                }
            }
        }
        if findings.is_empty() { return Ok(()); }
        let main = crate::finding_triage::main_journeys_for_task(&self.cas_root, source);
        let lead = findings.values().min_by_key(|issue| {
            issue.triage.priority(issue.triage.journey.as_ref().is_some_and(|id| main.contains(id))).0
        }).expect("findings is non-empty");
        let store = self.open_task_store()?;
        let id = format!("{}-improvements", source.id);
        let description = format!("Non-blocking review improvements for {}.\n\n{}", source.id,
            findings.keys().cloned().collect::<Vec<_>>().join("\n"));
        match store.get(&id) {
            Ok(current) => {
                if current.description != description {
                    let mut updated = current.clone();
                    updated.description = description;
                    store.update_if_current(&updated, &current).map_err(|e| fail(e.to_string()))?;
                }
            }
            Err(cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_)) => {
                let mut followup = Task::new(id.clone(), format!("Review improvements: {}", source.title));
                followup.description = description;
                followup.origin_project = source.origin_project.clone();
                followup.deliverables.work_target = source.deliverables.work_target.clone();
                followup.priority = cas_types::Priority(4);
                followup.labels = vec!["from-finding".into()];
                crate::finding_triage::finding_labels(&mut followup.labels, &lead.triage);
                crate::finding_triage::apply(&self.cas_root, &mut followup);
                store.add(&followup).map_err(|e| fail(e.to_string()))?;
                store.add_dependency(&cas_types::Dependency::new(id, source.id.clone(), cas_types::DependencyType::DiscoveredFrom))
                    .map_err(|e| fail(e.to_string()))?;
            }
            Err(error) => return Err(fail(error.to_string())),
        }
        Ok(())
    }

    pub async fn cas_verification_add(
        &self,
        Parameters(req): Parameters<VerificationAddRequest>,
    ) -> Result<CallToolResult, McpError> {
        // cas-619f: an unknown verification_type used to fall through to a
        // task verdict silently. Only task and epic verdicts live here; the
        // independent QA verdict has its own action and record.
        if let Some(vtype) = req.verification_type.as_deref() {
            match vtype.trim().to_ascii_lowercase().as_str() {
                "" | "task" | "epic" => {}
                "qa" => {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "verification_type=qa is not recorded with action=add. The independent QA reviewer uses action=qa_record (task_id, status, summary, ledger_path); a supervisor waiver uses action=qa_waive.",
                        ),
                        data: None,
                    });
                }
                other => {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "Unknown verification_type {other:?}: expected 'task' or 'epic'."
                        )),
                        data: None,
                    });
                }
            }
        }

        // Validate and sanitize caller-authored content before opening stores,
        // inspecting one-time authority, or applying expiry transitions.
        // This makes malformed issues failure-atomic even when the named
        // capability or dispatch is expired.
        let submitted_summary = {
            let mut content = Verification::new(String::new(), req.task_id.clone());
            content.summary = req.summary.clone();
            content.sanitize_verifier_authored_content();
            content.summary
        };
        let authored_content = review_content(self, &req).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let review_status = authored_content.status;

        let verification_store = self.open_verification_store()?;
        let task_store = self.open_task_store()?;
        let agent_store = self.open_agent_store()?;

        // Verify task exists
        let task = task_store.get(&req.task_id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;

        if let Some(target) = task.deliverables.work_target.as_ref() {
            crate::mcp::tools::core::task::repo_context::resolve_repo_context(
                &self.cas_root,
                target,
            )
            .map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message),
                data: None,
            })?;
        }

        // cas-b269: refuse verification against an already-closed task so
        // stale post-close guidance cannot restart the verify/re-close loop.
        if crate::mcp::tools::core::task::lifecycle::stale_close_guard::is_terminal_closed(
            task.status,
        ) {
            // A supervisor may replay its identical exact verdict after Cassy
            // completed the saved close. This acknowledges history only: no
            // dispatch, repository mutation, close or second notice is run.
            let caller_id = self.get_agent_id()?;
            let authenticated = agent_store.get(&caller_id).is_ok_and(|caller|
                caller.is_alive() && caller.role == cas_types::AgentRole::Supervisor
                    && self.has_server_internal_identity(&caller_id));
            if authenticated && req.verifier_capability.is_none()
                && let Some(dispatch_id) = req.dispatch_id.as_deref()
                && let Some(dispatch) = cas_store::get_latest_verification_dispatch(&self.cas_root, &req.task_id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                && dispatch.id == dispatch_id
                && dispatch.state == cas_types::VerificationDispatchState::Resolved
                && let Some(existing) = cas_store::get_verification_for_dispatch(&self.cas_root, dispatch_id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            {
                let mut candidate = authored_content.clone();
                candidate.status = review_status;
                candidate.set_agent(caller_id.clone());
                candidate.provenance = cas_types::VerificationProvenance::SupervisorDirect;
                candidate.dispatch_id = Some(dispatch_id.to_string());
                candidate.issuer_agent_id = Some(caller_id);
                if let Some(confidence) = req.confidence { candidate.set_confidence(confidence); }
                if req.verification_type.as_deref().is_some_and(|kind| kind.trim().eq_ignore_ascii_case("epic")) {
                    candidate.verification_type = VerificationType::Epic;
                }
                if supervisor_verification_retry_matches(&existing, &candidate, req.duration_ms) {
                    self.record_review_improvements(&task)?;
                    return Ok(Self::success(format!(
                        "Verification {} for task {} (idempotent retry; already closed).\nFull evidence: verification action=show id={}",
                        existing.id, req.task_id, existing.id
                    )));
                }
            }
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    crate::mcp::tools::core::task::lifecycle::stale_close_guard::verification_on_closed_message(
                        &req.task_id,
                    ),
                ),
                data: None,
            });
        }

        // Parse all caller-selected verdict state before a missing-dispatch
        // recovery can persist a new proof boundary. An invalid status must
        // remain failure-atomic rather than leaving a fresh pending dispatch.
        if !matches!(
            req.status.to_ascii_lowercase().as_str(),
            "approved" | "rejected" | "supervisor_call" | "pending" | "error" | "skipped"
        ) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "Invalid verification status. Expected: approved, rejected, supervisor_call, error, or skipped.",
            ));
        }
        let status = review_status;

        if status == VerificationStatus::Pending {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "Invalid verification status: pending is reserved for system dispatch markers.",
            ));
        }
        if status == VerificationStatus::SupervisorCall
            && authored_content.summary.trim().is_empty()
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "A supervisor_call requires the question in summary.",
            ));
        }

        // Resolve authority only from the server's registered caller identity.
        // Caller-supplied names, models, verifier types, task ownership, harness
        // labels, and orphan state never grant verification authority.
        let caller_id = self.get_agent_id()?;
        let mut caller = agent_store.get(&caller_id).map_err(|_| McpError {
            code: ErrorCode::INVALID_REQUEST,
            message: Cow::from(
                "Verification requires an authenticated registered Cassy session. Anonymous or orphan callers cannot add verification records.",
            ),
            data: None,
        })?;
        if !caller.is_alive() {
            return Err(McpError {
                code: ErrorCode::INVALID_REQUEST,
                message: Cow::from(
                    "Verification caller is not an active registered Cassy session. Re-register before retrying.",
                ),
                data: None,
            });
        }

        if caller.role == cas_types::AgentRole::Supervisor {
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root, &task, &caller)
                .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
        }
        let uses_verifier_capability = req.verifier_capability.is_some();
        let supervisor_direct = caller.role == cas_types::AgentRole::Supervisor
            && self.has_server_internal_identity(&caller_id)
            && !uses_verifier_capability;
        let uses_server_handoff = !uses_verifier_capability
            && caller.role == cas_types::AgentRole::Standard
            && caller.agent_type == cas_types::AgentType::SubAgent
            && caller.name == "task-verifier"
            && caller
                .parent_id
                .as_deref()
                .is_some_and(|parent_id| parent_id != caller_id);
        if !supervisor_direct && !uses_verifier_capability && !uses_server_handoff {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "Verification authority rejected for task {}: workers and standard sessions cannot attest their own work.\n\n\
                     Legitimate paths:\n\
                       - Spawn a distinct registered task-verifier child; Cassy binds one sealed server-side handoff to its official child identity.\n\
                       - Ask a registered supervisor to verify directly.\n\n\
                     Task ownership, assignee/orphan state, harness/model labels, verification_type, and confidence do not grant authority.",
                    req.task_id
                )),
                data: None,
            });
        }
        let mut bound_server_handoff = None;
        let mut late_premerge_dispatch = None;
        let mut requested_dispatch_id = if let Some(capability_token) =
            req.verifier_capability.as_deref()
        {
            let capability = cas_store::inspect_verifier_capability(
                &self.cas_root,
                capability_token,
            )
            .map_err(|_| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from("Verifier capability rejected: it is malformed or unknown."),
                data: None,
            })?;
            let dispatch_id = capability.dispatch_id.clone().ok_or_else(|| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "Verifier capability rejected: legacy authority has no exact proof boundary.",
                ),
                data: None,
            })?;
            if req
                .dispatch_id
                .as_deref()
                .is_some_and(|id| id != dispatch_id)
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier capability rejected: request names a different dispatch.",
                    ),
                    data: None,
                });
            }
            let dispatch = cas_store::get_verification_dispatch(&self.cas_root, &dispatch_id)
                .map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier capability rejected: its exact dispatch is unavailable.",
                    ),
                    data: None,
                })?;
            if capability.task_id != req.task_id || dispatch.task_id != req.task_id {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier capability rejected: exact dispatch belongs to another task.",
                    ),
                    data: None,
                });
            }
            if dispatch.deadline_at <= chrono::Utc::now() {
                let timed_out = cas_store::timeout_verification_dispatch(
                    &self.cas_root,
                    &req.task_id,
                    chrono::Utc::now(),
                )
                .map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier capability rejected: exact timeout transition could not be persisted; retry with current dispatch state.",
                    ),
                    data: None,
                })?
                .ok_or_else(|| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier capability rejected: dispatch changed before exact timeout persistence; retry with current dispatch state.",
                    ),
                    data: None,
                })?;
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "Verifier capability rejected: exact dispatch {} expired and was marked timed_out; registered-supervisor recovery must name this dispatch.",
                        timed_out.id
                    )),
                    data: None,
                });
            }
            dispatch_id
        } else if uses_server_handoff {
            let capability = cas_store::inspect_bound_server_verifier_handoff(
                &self.cas_root,
                &req.task_id,
                &caller_id,
                req.dispatch_id.as_deref(),
            )
            .map_err(|_| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "Verifier handoff rejected: no unique unconsumed server-side authority is bound to this registered child and task.",
                ),
                data: None,
            })?;
            if caller.parent_id.as_deref() != Some(capability.issuer_agent_id.as_str()) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier handoff rejected: registered child parent does not match the server-bound issuer.",
                    ),
                    data: None,
                });
            }
            let dispatch_id = capability.dispatch_id.clone().ok_or_else(|| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "Verifier handoff rejected: authority has no exact proof boundary.",
                ),
                data: None,
            })?;
            let dispatch = cas_store::get_verification_dispatch(&self.cas_root, &dispatch_id)
                .map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier handoff rejected: its exact dispatch is unavailable.",
                    ),
                    data: None,
                })?;
            if capability.task_id != req.task_id || dispatch.task_id != req.task_id {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier handoff rejected: exact dispatch belongs to another task.",
                    ),
                    data: None,
                });
            }
            let now = chrono::Utc::now();
            if capability.expires_at <= now {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "Verifier handoff rejected: capability expired; registered-supervisor recovery is required.",
                ));
            }
            if dispatch.deadline_at <= now {
                let latest =
                    cas_store::get_latest_verification_dispatch(&self.cas_root, &req.task_id)
                        .map_err(|error| {
                            Self::error(ErrorCode::INTERNAL_ERROR, error.to_string())
                        })?;
                if latest
                    .as_ref()
                    .is_none_or(|current| current.id != dispatch.id)
                    || !matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Claimed
                            | cas_types::VerificationDispatchState::TimedOut
                    )
                {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "Verifier handoff rejected: late dispatch was superseded or invalidated.",
                    ));
                }
                let candidate =
                    super::premerge_verification::candidate_for_dispatch(&self.cas_root, &dispatch)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
                let Some(candidate) = candidate else {
                    if dispatch.state == cas_types::VerificationDispatchState::Claimed {
                        cas_store::timeout_verification_dispatch(
                            &self.cas_root,
                            &req.task_id,
                            chrono::Utc::now(),
                        )
                        .map_err(|error| {
                            Self::error(ErrorCode::INTERNAL_ERROR, error.to_string())
                        })?;
                    }
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "Verifier handoff rejected: expired non-premerge handoff is timed_out; registered-supervisor recovery is required.",
                    ));
                };
                candidate
                    .validate_late_verdict(&self.cas_root, &task)
                    .map_err(|error| {
                        Self::error(
                            ErrorCode::INVALID_PARAMS,
                            format!("Verifier handoff rejected: candidate changed: {error}"),
                        )
                    })?;
                late_premerge_dispatch = Some(dispatch);
            }
            bound_server_handoff = Some(capability);
            dispatch_id
        } else if let Some(dispatch_id) = req.dispatch_id.clone() {
            dispatch_id
        } else if supervisor_direct {
            // The active-task unique index guarantees one live boundary. Infer
            // only for this authenticated supervisor; child handoffs above stay
            // sealed, and expired/terminal cycles require explicit recovery.
            let live = cas_store::get_latest_verification_dispatch(&self.cas_root, &req.task_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                .filter(|dispatch| {
                    matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Pending
                            | cas_types::VerificationDispatchState::Claimed
                    ) && dispatch.deadline_at > chrono::Utc::now()
                });
            match live {
                Some(dispatch) => dispatch.id,
                // A restart can leave an immutable parked delivery without an
                // active review cycle; recover the boundary without a close attempt.
                None if task.status == TaskStatus::AwaitingMerge => {
                    self.recover_parked_verification_dispatch(&task, &caller)?
                        .id
                }
                None => {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "No active verification dispatch can be inferred. Retry task close to prepare the delivery; expired dispatch recovery requires its explicit dispatch_id.",
                    ));
                }
            }
        } else {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "Verification requires dispatch_id naming an exact active proof boundary.",
                ),
                data: None,
            });
        };

        // A supervisor may submit the dispatch id from the handoff it read
        // after a close retry has already retired that row and minted the
        // next task-only repository cycle. Preserve exact capability and
        // child-handoff authority, but let a direct supervisor verdict follow
        // an unchanged proof boundary to the current pending dispatch.
        let mut answered_question = None;

        // cas-b269: urgent stop halt blocks verification MCP.
        //
        // cas-3894: same owned-task exemption as `task action=close`
        // (`halt_exempt_for_owned_task`). Recorded incident: a worker's own
        // InProgress task is halted by an unrelated informational urgent,
        // and the documented escape (start a new task) is itself refused by
        // the verification jail until THIS task is verified — spawning the
        // task-verifier (which calls this endpoint) was as stuck as closing.
        // The exemption only skips the halt flag; it does not fabricate a
        // verification verdict.
        //
        // cas-1145: if an older assignment halt names a task that was never
        // created, clear it durably before applying the normal halt gate.
        let mut cleared_metadata = caller.metadata.clone();
        match crate::mcp::tools::core::task::lifecycle::stale_close_guard::clear_missing_task_halt(
            &mut cleared_metadata,
            task_store.as_ref(),
        ) {
            Ok(true) => {
                let previous_metadata = caller.metadata.clone();
                caller.metadata = cleared_metadata;
                if let Err(error) = agent_store.update(&caller) {
                    caller.metadata = previous_metadata;
                    tracing::warn!(
                        agent_id = %caller_id,
                        error = %error,
                        "cas-1145: failed to persist phantom urgent-halt cleanup; keeping halt"
                    );
                }
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(
                agent_id = %caller_id,
                error = %error,
                "cas-1145: could not verify urgent-halt task; keeping halt"
            ),
        }
        let halt_exempt =
            crate::mcp::tools::core::task::lifecycle::stale_close_guard::halt_exempt_for_owned_task(
                task.status,
                crate::mcp::tools::core::task::task_assignee_matches_agent(
                    agent_store.as_ref(),
                    task.assignee.as_deref(),
                    &caller,
                ),
            );
        if crate::mcp::tools::core::task::lifecycle::stale_close_guard::agent_task_work_halted(
            &caller.metadata,
        ) && !halt_exempt
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    crate::mcp::tools::core::task::lifecycle::stale_close_guard::halt_blocks_task_work_message(
                        "verification action=add",
                        crate::mcp::tools::core::task::lifecycle::stale_close_guard::halt_prompt_id(
                            &caller.metadata,
                        ),
                    ),
                ),
                data: None,
            });
        }

        if supervisor_direct {
            if let Some(receipt) = crate::cloud::peer_mailbox::verification_answers::queue_answer(
                &self.cas_root, &task, &caller, &req, &authored_content.summary,
            ).map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))? {
                return Ok(Self::success(receipt));
            }
            requested_dispatch_id = cas_store::resolve_verification_dispatch_for_add(
                &self.cas_root, &requested_dispatch_id,
            ).map_err(|_| Self::error(ErrorCode::INVALID_PARAMS,
                "Supervisor-direct verification rejected: named dispatch is unavailable."))?.id;
        }

        // Legacy task-only verification is authorized against the exact Git
        // worktree snapshot captured when close created this dispatch. A
        // mutation while the verifier is reviewing invalidates only this task's
        // proof cycle; unrelated MCP and other-task work remains available.
        let proof_dispatch =
            cas_store::get_verification_dispatch(&self.cas_root, &requested_dispatch_id).map_err(
                |_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from("Verification rejected: exact dispatch is unavailable."),
                    data: None,
                },
            )?;
        let proof_receipt = proof_dispatch.receipt()
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        // cas-5c33: the boundary that matters is the delivered commit
        // identity. A branch that moved on to the next task keeps the verdict
        // valid while every delivered commit is still reachable; the moved
        // tree is recorded on the verdict instead of refusing it.
        let mut repository_drift_note: Option<String> = None;
        if let Some(repository) = proof_dispatch.repository.as_ref() {
            match crate::mcp::tools::core::task::lifecycle::repository_proof::evaluate_repository_proof(
                repository,
            ) {
                Ok(status) => repository_drift_note = status.drift_note(),
                Err(error) => {
                    let superseded = cas_store::get_latest_verification_dispatch(
                        &self.cas_root,
                        &req.task_id,
                    )
                    .ok()
                    .flatten()
                    .filter(|current| current.id != proof_dispatch.id);
                    if proof_dispatch.state == cas_types::VerificationDispatchState::Invalidated
                        || superseded.is_some()
                    {
                        let bound_head = proof_dispatch
                            .repository
                            .as_ref()
                            .map(|proof| proof.head_commit.as_str())
                            .unwrap_or("unbound");
                        let current = superseded
                            .as_ref()
                            .map(|dispatch| {
                                let head = dispatch
                                    .repository
                                    .as_ref()
                                    .map(|proof| proof.head_commit.as_str())
                                    .unwrap_or("unbound");
                                format!(
                                    " Current dispatch {} is bound to head {}.",
                                    dispatch.id, head
                                )
                            })
                            .unwrap_or_default();
                        return Err(McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(format!(
                                "Verification rejected: dispatch {} was superseded or invalidated (bound head {}).{} Re-run task close and submit the current dispatch instead of retrying this stale id.",
                                proof_dispatch.id, bound_head, current
                            )),
                            data: None,
                        });
                    }
                    cas_store::invalidate_verification_dispatch_for_repository_drift(
                        &self.cas_root,
                        &requested_dispatch_id,
                    )
                    .map_err(|store_error| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Repository proof changed, but exact task-scoped invalidation failed: {store_error}"
                        )),
                        data: None,
                    })?;
                    let _ = crate::store::publish_direct_task_write(&self.cas_root, &req.task_id);
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "Verification rejected: {error}. Retry task close to create a fresh dispatch."
                        )),
                        data: None,
                    });
                }
            }
        }

        let id = verification_store.generate_id().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to generate ID: {e}")),
            data: None,
        })?;

        let mut verification = Verification::new(id.clone(), req.task_id.clone());
        verification.status = status;
        verification.summary = match repository_drift_note.as_deref() {
            // The verdict record carries both digests so a reviewer can see
            // that the tree moved between dispatch and verdict (cas-5c33).
            Some(note) => format!("{}\n\n{note}", authored_content.summary),
            None => authored_content.summary,
        };
        verification.issues = authored_content.issues;
        verification.files_reviewed = authored_content.files_reviewed;
        if let Some(confidence) = req.confidence {
            verification.set_confidence(confidence);
        }
        // Set verification type if specified (default is Task)
        if let Some(vtype) = &req.verification_type {
            if vtype.trim().eq_ignore_ascii_case("epic") {
                verification.verification_type = VerificationType::Epic;
            }
        }

        // Supervisor-direct calls can be retried after a lost response or a
        // process restart. The exact dispatch remains the authorization
        // boundary: an identical verdict from the same registered supervisor
        // is idempotent. Only a supervisor-call question allows a new answer;
        // a conflicting terminal retry fails closed.
        // cas-beaf: a verifier that is still running owes this dispatch its verdict.
        // A supervisor verdict (including an answer to some other call) must not
        // resolve the dispatch under it, or that verdict could never be recorded.
        // A question the verifier itself raised is its hand-off, so that stays open.
        if supervisor_direct
            && status != VerificationStatus::SupervisorCall
            && matches!(
                proof_dispatch.state,
                cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed
            )
            && let Some(verifier) = proof_dispatch.verifier_agent_id.as_deref().filter(|id| *id != caller_id)
            && agent_store.get(verifier).is_ok_and(|agent| crate::mcp::tools::service::agent_liveness::verifier_is_running(&agent))
        {
            let existing = cas_store::get_verification_for_dispatch(&self.cas_root, &requested_dispatch_id)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
            // cas-d8cd5: the verifier also owes nothing when this tip only merges the
            // target into one an earlier dispatch of the same cycle already approved.
            let verifier_asked = existing.as_ref().is_some_and(|call| {
                call.status == VerificationStatus::SupervisorCall && call.agent_id.as_deref() == Some(verifier)
            }) || (status == VerificationStatus::Approved
                && super::premerge_verification::merges_target_only(self, &task, &proof_dispatch));
            if existing.as_ref().is_none_or(|call| call.status == VerificationStatus::SupervisorCall) && !verifier_asked {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("Supervisor-direct verification refused: verifier {verifier} is still running on dispatch {requested_dispatch_id} and owes its verdict. Wait for it, or end that verifier first."),
                ));
            }
        }
        if supervisor_direct {
            verification.set_agent(caller_id.clone());
            verification.provenance = cas_types::VerificationProvenance::SupervisorDirect;
            verification.dispatch_id = Some(requested_dispatch_id.clone());
            verification.issuer_agent_id = Some(caller_id.clone());
            if let Some(existing) =
                cas_store::get_verification_for_dispatch(&self.cas_root, &requested_dispatch_id)
                    .map_err(|e| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to inspect exact verification dispatch result: {e}"
                        )),
                        data: None,
                    })?
            {
                if supervisor_verification_retry_matches(&existing, &verification, req.duration_ms)
                {
                    self.record_review_improvements(&task)?;
                    // The verdict may have committed while the best-effort
                    // post-commit wake failed. An identical supervisor retry
                    // repairs that wake without recording a second verdict.
                    let hold = if existing.status == VerificationStatus::Rejected {
                        crate::mcp::tools::core::task::repeat_review::settle(&self.cas_root, &task.id)
                    } else { Ok(None) };
                    let retry_note = if let Err(error) = &hold {
                        format!("\nVerdict recorded; repeat-review action incomplete: {error}. Repair remains held; retry this exact verdict.")
                    } else if let Ok(Some(hold)) = hold {
                        hold.detail
                    } else if existing.status == VerificationStatus::SupervisorCall
                        && proof_dispatch.state == cas_types::VerificationDispatchState::Pending
                    {
                        self.emit_premerge_review_handoff(&task, &proof_dispatch)?;
                        "; answer recorded; verifier continuation scheduled on the same dispatch".into()
                    } else if super::premerge_verification::candidate_for_dispatch(&self.cas_root, &proof_dispatch)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?.is_some()
                    {
                        self.continue_premerge_after_verdict(&proof_dispatch, existing.status).await.unwrap_or_else(|error| format!("; verdict recorded; merge continuation unavailable: {}. Retry this exact verdict or worktree_merge.", error.message))
                    } else if existing.status == VerificationStatus::Approved
                        && existing.verification_type == VerificationType::Task
                        && proof_receipt.transaction().is_none()
                        && cas_store::get_latest_verification_dispatch(&self.cas_root, &req.task_id)
                            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                            .is_some_and(|dispatch| dispatch.id == requested_dispatch_id)
                    {
                        if let Some(outcome) = self.close_no_delivery_after_verdict(&req.task_id, &requested_dispatch_id).await? {
                            outcome
                        } else {
                            match crate::mcp::tools::core::task::lifecycle::supervisor_push::queue_approved_verification_close_recovery(
                                &self.cas_root,
                                &task,
                                &proof_dispatch,
                            ) {
                                Ok(crate::mcp::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::Queued) => "; Supervisor close recovery queued for the exact dispatch".to_string(),
                                Ok(crate::mcp::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::NotQueued(reason)) => format!("; no supervisor recovery queued: {reason}"),
                                Err(error) => format!("; supervisor recovery notice failed: {error}; the supervisor must retry ordinary task close"),
                            }
                        }
                    } else {
                        String::new()
                    };
                    return Ok(Self::success(verification_receipt(
                        format!("{} Verification {} for task {} (idempotent retry)",
                            verification_status_emoji(existing.status), existing.id, req.task_id),
                        &existing,
                        &retry_note,
                    )));
                }
                // A question is retained as history, not a final verdict. The
                // supervisor answers it using this exact proof boundary.
                if !matches!(existing.status, VerificationStatus::SupervisorCall | VerificationStatus::Error) {
                    // gate[G-155 verification]: Conflicting terminal supervisor verification verdict
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(crate::gates::tag("G-155", format!(
                            "Supervisor-direct verification rejected: the exact dispatch was already resolved with a different verdict. To change the outcome, record your ruling with {prefix}task action=notes id={task} note_type=decision notes=\"<ruling>\", then {prefix}task action=request_changes id={task} reason=\"<repair>\"; the next review receives the ruling in supervisor_decisions.",
                            prefix = crate::mcp::tools::core::guidance::caller_prefix(),
                            task = req.task_id,
                        ))),
                        data: None,
                    });
                }
                if status == VerificationStatus::SupervisorCall
                    && existing.provenance == cas_types::VerificationProvenance::TaskVerifier
                    && existing.agent_id.is_some()
                    && existing.agent_id == proof_dispatch.verifier_agent_id
                {
                    answered_question = Some(existing.id);
                }
            }
        }

        // Atomically persist the review record and authority. A terminal
        // verdict also resolves the exact dispatch and pending task transition.
        // If any step fails, all authority and lifecycle writes roll back.
        let mut resume_verifier = false;
        let (task_row_changed, is_current_dispatch) = {
            let db_path = self.cas_root.join("cas.db");
            let conn = rusqlite::Connection::open(&db_path).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open database: {e}")),
                data: None,
            })?;
            // GH #1165: the pool's budget-aware busy handler.
            cas_store::shared_db::install_busy_handler(&conn).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to set busy timeout: {e}")),
                data: None,
            })?;

            // BEGIN IMMEDIATE, not the DEFERRED default. The block below reads
            // (the dispatch, the capability) before it writes, so a deferred
            // transaction would hold a read snapshot and have to UPGRADE to a
            // writer — and SQLite refuses that upgrade with SQLITE_BUSY without
            // ever calling the busy handler, because waiting there could
            // deadlock. That is why four consecutive verification writes failed
            // in milliseconds with a 5s busy_timeout configured, while
            // single-statement writes in the same seconds succeeded (cas-759f).
            // Taking the write lock up front puts the wait where the busy
            // handler applies; the retry inside covers a holder that outlives
            // one timeout window, and stops before the body runs, so nothing
            // here is executed twice.
            let tx =
                cas_store::shared_db::begin_immediate_with_retry(&conn).map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to begin transaction: {e}")),
                    data: None,
                })?;
            // Historical exact-dispatch verdicts remain recordable (including
            // epic timeout recovery). Only the current cycle owns task flags
            // and close continuation; measure that under this write transaction.
            let is_current_dispatch = cas_store::get_latest_verification_dispatch_with_conn(&tx, &req.task_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                .is_some_and(|dispatch| dispatch.id == requested_dispatch_id);
            if supervisor_direct {
                cas_store::recover_errored_verification_dispatch_with_conn(&tx, &requested_dispatch_id)
                    .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?;
            }
            let mut review_bound_at = None;
            let mut review_consumed_at = None;
            let mut task_row_changed = false;
            let dispatch = if let Some(capability_token) = req.verifier_capability.as_deref() {
                let capability = cas_store::consume_verifier_capability_with_conn(
                    &tx,
                    capability_token,
                    &req.task_id,
                    &caller_id,
                )
                .map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier capability rejected: it is invalid, expired, consumed, bound to another task/session, or was not issued to a distinct registered task-verifier child.",
                    ),
                    data: None,
                })?;
                if caller.agent_type != cas_types::AgentType::SubAgent
                    || caller.parent_id.as_deref() != Some(capability.issuer_agent_id.as_str())
                    || capability.verifier_agent_id.as_deref() != Some(caller_id.as_str())
                {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "Verifier capability rejected: caller is not the distinct registered task-verifier child bound by Cassy.",
                        ),
                        data: None,
                    });
                }
                verification.set_agent(caller_id.clone());
                verification.provenance = cas_types::VerificationProvenance::TaskVerifier;
                review_bound_at = capability.bound_at;
                review_consumed_at = capability.consumed_at;
                verification.capability_id = Some(capability.id);
                verification.dispatch_id = Some(requested_dispatch_id.clone());
                verification.issuer_agent_id = Some(capability.issuer_agent_id);
                cas_store::get_verification_dispatch_with_conn(&tx, &requested_dispatch_id)
                    .map_err(|_| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "Verifier capability rejected: exact dispatch is unavailable.",
                        ),
                        data: None,
                    })?
            } else if let Some(bound_handoff) = bound_server_handoff.as_ref() {
                let capability = if let Some(expected) = late_premerge_dispatch.as_ref() {
                    cas_store::consume_current_premerge_verifier_handoff_with_conn(
                        &tx, &bound_handoff.id, &req.task_id, &caller_id, expected,
                    )
                } else {
                    cas_store::consume_server_verifier_handoff_with_conn(
                        &tx, &bound_handoff.id, &req.task_id, &caller_id,
                    )
                }
                .map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verifier handoff rejected: it is invalid, expired, consumed, bound to another task/session, or no longer claims the exact dispatch.",
                    ),
                    data: None,
                })?;
                if caller.agent_type != cas_types::AgentType::SubAgent
                    || caller.role != cas_types::AgentRole::Standard
                    || caller.name != "task-verifier"
                    || caller.parent_id.as_deref() != Some(capability.issuer_agent_id.as_str())
                    || capability.verifier_agent_id.as_deref() != Some(caller_id.as_str())
                {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "Verifier handoff rejected: caller is not the distinct registered task-verifier child bound by Cassy.",
                        ),
                        data: None,
                    });
                }
                verification.set_agent(caller_id.clone());
                verification.provenance = cas_types::VerificationProvenance::TaskVerifier;
                review_bound_at = capability.bound_at;
                review_consumed_at = capability.consumed_at;
                verification.capability_id = Some(capability.id);
                verification.dispatch_id = Some(requested_dispatch_id.clone());
                verification.issuer_agent_id = Some(capability.issuer_agent_id);
                cas_store::get_verification_dispatch_with_conn(&tx, &requested_dispatch_id)
                    .map_err(|_| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "Verifier handoff rejected: exact dispatch is unavailable.",
                        ),
                        data: None,
                    })?
            } else {
                // Supervisor provenance is populated before the transaction
                // so an identical retry can be compared to the durable row.
                cas_store::get_verification_dispatch_with_conn(&tx, &requested_dispatch_id)
                    .map_err(|_| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "Supervisor-direct verification rejected: named dispatch is unavailable.",
                        ),
                        data: None,
                    })?
            };
            if dispatch.task_id != req.task_id {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verification rejected: named dispatch belongs to another task.",
                    ),
                    data: None,
                });
            }

            // A child has durable runtime boundaries. Direct verdicts (and
            // legacy capabilities missing a bind time) can only measure the
            // dispatch window, including queue/review wait; label that fallback.
            verification.created_at = review_consumed_at.unwrap_or_else(chrono::Utc::now);
            let (started_at, source) = match (review_bound_at, review_consumed_at) {
                (Some(bound), Some(_)) => (bound, "capability_bound_to_consumed"),
                _ => (dispatch.requested_at, "dispatch_elapsed_fallback"),
            };
            let elapsed_ms =
                u64::try_from((verification.created_at - started_at).num_milliseconds())
                    .unwrap_or(0);
            verification.set_duration(req.duration_ms.unwrap_or(elapsed_ms));
            verification.duration_source = Some(
                if req.duration_ms.is_some() {
                    "explicit"
                } else {
                    source
                }
                .into(),
            );

            cas_store::add_verification_with_conn(&tx, &verification).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to add verification: {e}")),
                data: None,
            })?;

            if let Some(question) = answered_question.as_deref() {
                // cas-d5bb: the question spent the child's authority. Release
                // only that exact claim, atomically with its supervisor answer;
                // the existing launcher supplies a fresh sealed child handoff.
                let now = chrono::Utc::now();
                let deadline = (now + chrono::Duration::minutes(10))
                    .min(dispatch.requested_at + chrono::Duration::minutes(60));
                let changed = tx.execute(
                    "UPDATE verification_dispatches
                     SET state='pending', verifier_agent_id=NULL, capability_id=NULL, deadline_at=?5
                     WHERE id=?1 AND state='claimed' AND verifier_agent_id=?2 AND deadline_at>?6 AND ?5>?6
                       AND id=(SELECT id FROM verification_dispatches WHERE task_id=?7 ORDER BY requested_at DESC, id DESC LIMIT 1)
                       AND ?3=(SELECT id FROM verifications WHERE dispatch_id=?1 AND id<>?4 ORDER BY created_at DESC, id DESC LIMIT 1)",
                    rusqlite::params![dispatch.id, dispatch.verifier_agent_id, question,
                        verification.id, deadline.to_rfc3339(), now.to_rfc3339(), task.id],
                ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                if changed != 1 {
                    // gate[G-154 verification]: Supervisor-answer exact verifier claim binding
                    return Err(Self::error(ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-154",
                            "Supervisor answer rejected: the question's exact verifier claim changed or expired; inspect the current dispatch.")));
                }
                resume_verifier = true;
            }

            // A question transfers the decision to the supervisor. The child
            // authority is spent, but the dispatch, delivery and pending task
            // remain unchanged until the supervisor records the answer/verdict.
            if verification.status == VerificationStatus::Error {
                cas_store::retry_verification_dispatch_after_error_with_conn(
                    &tx, &dispatch.id, &caller_id, verification.capability_id.as_deref(), supervisor_direct,
                ).map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?;
            } else if verification.status != VerificationStatus::SupervisorCall {
                cas_store::resolve_verification_dispatch_with_conn(
                    &tx,
                    &dispatch.id,
                    &caller_id,
                    verification.capability_id.as_deref(),
                    supervisor_direct,
                )
                .map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "Verification dispatch resolution rejected: caller is not the bound verifier or a registered supervisor-direct authority.",
                    ),
                    data: None,
                })?;

                let approved_delivery = matches!(
                    verification.status,
                    VerificationStatus::Approved | VerificationStatus::Skipped
                );
                let delivery_transitioned = if let Some((_, delivery_transaction_id)) =
                    dispatch.receipt().map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?.transaction()
                    && cas_store::transition_worker_delivery_verification_with_conn(
                        &tx,
                        delivery_transaction_id,
                        &verification.id,
                        approved_delivery,
                        &caller_id,
                    )
                    .map_err(|e| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to advance transactional worker delivery: {e}"
                        )),
                        data: None,
                    })?
                    .is_some()
                {
                    true
                } else {
                    false
                };

                if delivery_transitioned {
                    task_row_changed = tx.execute(
                        "UPDATE tasks
                         SET status = ?2, pending_verification = 0, updated_at = ?3
                         WHERE id = ?1 AND status IN ('in_progress', 'awaiting_merge')",
                        rusqlite::params![
                            req.task_id,
                            if approved_delivery {
                                "awaiting_merge"
                            } else {
                                "blocked"
                            },
                            chrono::Utc::now().to_rfc3339(),
                        ],
                    )
                    .map_err(|e| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to project delivery verification state: {e}"
                        )),
                        data: None,
                    })? > 0;
                }

                if task.pending_verification && is_current_dispatch {
                    cas_store::clear_pending_verification_with_conn(&tx, &req.task_id).map_err(
                        |e| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to clear pending_verification: {e}"
                            )),
                            data: None,
                        },
                    )?;
                    task_row_changed = true;
                }
            }

            let event = super::premerge_verification::cycle::event(&tx, &self.cas_root, &task,
                &dispatch, &verification).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e))?
                .with_session(&caller_id);
            // cas-c8ae: an approval stamped for this delivery travels with the
            // task row, so a release cut on another machine can admit it.
            if let Some(anchor) = event.metadata.as_ref()
                .and_then(|metadata| metadata.get("approved_anchor"))
                .and_then(|anchor| anchor.as_str())
            {
                let approval = cas_types::PortablePremergeApproval {
                    verdict_id: verification.id.clone(),
                    dispatch_id: dispatch.id.clone(),
                    approved_anchor: anchor.to_string(),
                    delivery_cycle: task.deliverables.delivery_cycle,
                };
                let approval = serde_json::to_string(&approval)
                    .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
                task_row_changed |= tx.execute(
                    "UPDATE tasks SET deliverables = json_set(deliverables, '$.premerge_approval', json(?2)),
                         updated_at = ?3
                     WHERE id = ?1 AND json_valid(deliverables) AND json_type(deliverables) = 'object'",
                    rusqlite::params![task.id, approval, chrono::Utc::now().to_rfc3339()],
                ).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, format!("Failed to record portable approval: {e}")))? > 0;
            }
            cas_store::record_event_with_conn(&tx, &event)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;

            tx.commit().map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to commit verification transaction: {e}")),
                data: None,
            })?;
            crate::mcp::tools::service::mutation_receipt::verification_add_committed(
                &req.task_id,
                &verification.id,
            );
            (task_row_changed, is_current_dispatch)
        };
        // The verdict transaction bypasses SyncingTaskStore. Publish before
        // any later close/notice can mask its pending flag or delivery state.
        if task_row_changed {
            let _ = crate::store::publish_direct_task_write(&self.cas_root, &req.task_id);
        }

        if !matches!(verification.status, VerificationStatus::SupervisorCall | VerificationStatus::Error) {
            let _phase = crate::mcp::tools::service::mutation_receipt::phase(
                "verification_reclaim_targets",
            );
            crate::factory_review_scratch::reclaim_task_targets(&self.cas_root, &req.task_id).await;
        }

        self.record_review_improvements(&task)?;
        let status_emoji = verification_status_emoji(verification.status);

        // Queue recovery only after the verdict transaction commits, so its
        // supervisor can always observe the exact approval. A transactional delivery still
        // needs its merge transition before close and is excluded here.
        // cas-46ea: a merged delivery is closed or returned by its verdict;
        // the merge fact plus this dispatch-bound verdict are the authority.
        let cassy_merged = task.deliverables.green_merge_commit.is_some()
            && task.deliverables.effective_merge_ci_admission()
                != cas_types::MergeCiAdmission::Override;
        let candidate = super::premerge_verification::candidate_for_dispatch(&self.cas_root, &proof_dispatch)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        let peer_guidance = crate::cloud::peer_mailbox::verification_answers::publish(
            &self.cas_root, &task, &proof_dispatch, &verification,
        ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?;
        let repeat_hold = if verification.status == VerificationStatus::Rejected {
            crate::mcp::tools::core::task::repeat_review::settle(&self.cas_root, &task.id)
        } else { Ok(None) };
        let repeat_review_held = !matches!(&repeat_hold, Ok(None));
        let close_retry = if let Err(error) = &repeat_hold {
            format!("\nVerdict recorded; repeat-review action incomplete: {error}. Repair remains held; retry this exact verdict.")
        } else if let Ok(Some(hold)) = repeat_hold {
            hold.detail
        } else if resume_verifier {
            let current = cas_store::get_verification_dispatch(&self.cas_root, &requested_dispatch_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            self.emit_premerge_review_handoff(&task, &current)?;
            "\nSupervisor answer recorded; verifier continuation scheduled on the same dispatch.".to_string()
        } else if verification.status == VerificationStatus::Error {
            format!("\nReview infrastructure failed; dispatch {} remains pending. Retry the original review request, or its supervisor can record a verdict on this exact dispatch.", requested_dispatch_id)
        } else if candidate.is_some() {
            let _phase = crate::mcp::tools::service::mutation_receipt::phase(
                "verification_continuation",
            );
            self.continue_premerge_after_verdict(&proof_dispatch, verification.status).await.unwrap_or_else(|error| format!("\nVerdict recorded; merge continuation unavailable: {}. Retry this exact verdict or worktree_merge.", error.message))
        } else if verification.status == VerificationStatus::SupervisorCall {
            peer_guidance.clone().map(|guidance| format!("\n{guidance}")).unwrap_or_else(|| format!(
                "\nSupervisor decision required. Answer on this dispatch: {}verification action=add task_id={} dispatch_id={} status=approved|rejected summary=\"<answer and final verdict>\". No re-dispatch is needed.",
                crate::mcp::tools::core::guidance::caller_prefix(),
                req.task_id,
                requested_dispatch_id,
            ))
        } else if verification.status == VerificationStatus::Approved
            && verification.verification_type == VerificationType::Task
            && (task.pending_verification || cassy_merged)
            && is_current_dispatch
            && proof_receipt.transaction().is_none()
        {
            if let Some(outcome) = self.close_no_delivery_after_verdict(&req.task_id, &requested_dispatch_id).await? {
                outcome
            } else {
                // cas-eda0: a delivery Cassy merged green is closed by Cassy now;
                // the supervisor owns recovery when a gate still holds.
                use crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose;
                let cassy_close = self
                    .close_green_merged_delivery_after_verdict(&req.task_id, Some(&verification.id))
                    .await;
                let recovery = match &cassy_close {
                    CassyMergeClose::Closed { .. } | CassyMergeClose::AlreadyClosed => String::new(),
                    // cas-e9d6: Cassy's close of a merged delivery runs the
                    // worker close's gates on the same evidence, so a worker
                    // retry cannot pass where it held. The gate is the
                    // supervisor's to resolve; never relay it to the worker.
                    CassyMergeClose::Held(_) if cassy_merged => {
                        "\nNo worker close retry was queued: the gate above is the supervisor's to resolve before this merged delivery can close.".to_string()
                    }
                    CassyMergeClose::NotEligible | CassyMergeClose::Held(_) => match task_store.get(&req.task_id) {
                        Ok(current) => match crate::mcp::tools::core::task::lifecycle::supervisor_push::queue_approved_verification_close_recovery(
                            &self.cas_root,
                            &current,
                            &proof_dispatch,
                        ) {
                            Ok(crate::mcp::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::Queued) => "\nSupervisor close recovery queued for the exact dispatch; no worker retry is permitted.".to_string(),
                            // cas-7fc3 (GH #1388): name the actual reason instead
                            // of claiming no live worker exists.
                            Ok(crate::mcp::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::NotQueued(reason)) => format!("\nNo supervisor recovery was queued: {reason}. The supervisor owns ordinary task close."),
                            Err(error) => format!("\nSupervisor recovery notice failed after the verdict was recorded: {error}. The supervisor must retry ordinary task close; do not ask the worker."),
                        },
                        Err(error) => format!("\nSupervisor recovery could not read the task after the verdict was recorded: {error}. The supervisor must inspect the task and retry ordinary close; do not ask the worker."),
                    },
                };
                format!("{}{recovery}", cassy_close.receipt(&req.task_id))
            }
        } else if verification.status == VerificationStatus::Approved
            && verification.verification_type == VerificationType::Epic
            && task.pending_verification
            && is_current_dispatch
            && proof_receipt.transaction().is_none()
            && self.open_agent_store().is_ok_and(|agents| agents.get(&proof_dispatch.requester_agent_id).is_ok())
        {
            self.close_epic_after_verdict(&req.task_id, &proof_dispatch.owner_agent_id).await
        } else if verification.status == VerificationStatus::Rejected
            && verification.verification_type == VerificationType::Task
            && cassy_merged
            && is_current_dispatch
            && proof_receipt.transaction().is_none()
        {
            self.return_rejected_merged_delivery(&req.task_id, &verification)
        } else {
            String::new()
        };

        crate::quality_ledger::verification_recorded(&self.cas_root, &verification);

        let next = match (candidate.is_some(), peer_guidance) {
            (true, Some(guidance)) => format!("{close_retry}\n{guidance}"),
            _ => close_retry,
        };
        let mut result = Self::success(verification_receipt(
            format!("{status_emoji} Verification {id} for task {}", req.task_id),
            &verification,
            &next,
        ));
        if repeat_review_held {
            result.structured_content = Some(serde_json::json!({
                "repeat_review_held": true,
            }));
        }
        Ok(result)
    }

    /// Show verification details
    pub async fn cas_verification_show(
        &self,
        Parameters(req): Parameters<VerificationShowRequest>,
    ) -> Result<CallToolResult, McpError> {
        let verification_store = self.open_verification_store()?;

        let mut verification = verification_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Verification not found: {e}")),
            data: None,
        })?;
        verification.sanitize_verifier_authored_content();

        let mut output = format!(
            "Verification: {}\n{}\n\nTask: {}\nStatus: {}\nSummary: {}\n",
            verification.id,
            "=".repeat(verification.id.len() + 14),
            verification.task_id,
            verification.status,
            verification.summary
        );

        if let Some(confidence) = verification.confidence {
            output.push_str(&format!("Confidence: {:.0}%\n", confidence * 100.0));
        }

        if let Some(agent_id) = &verification.agent_id {
            output.push_str(&format!("Verified by: {agent_id}\n"));
        }
        output.push_str(&format!("Provenance: {}\n", verification.provenance));
        if let Some(dispatch_id) = &verification.dispatch_id {
            output.push_str(&format!("Dispatch: {dispatch_id}\n"));
        }
        if let Some(capability_id) = &verification.capability_id {
            output.push_str(&format!("Verifier capability: {capability_id}\n"));
        }

        if let Some(duration) = verification.duration_ms {
            output.push_str(&format!("Duration: {duration}ms\n"));
        }
        if let Some(source) = &verification.duration_source {
            output.push_str(&format!("Duration source: {source}\n"));
        }

        if !verification.files_reviewed.is_empty() {
            output.push_str(&format!(
                "\nFiles Reviewed ({}):\n",
                verification.files_reviewed.len()
            ));
            for file in &verification.files_reviewed {
                output.push_str(&format!("  - {file}\n"));
            }
        }

        if !verification.issues.is_empty() {
            let blocking = verification.blocking_count();
            let warnings = verification.warning_count();
            output.push_str(&format!(
                "\nIssues ({blocking} blocking, {warnings} warnings):\n"
            ));
            for issue in &verification.issues {
                let severity_icon = if verification.is_blocking_issue(issue) {
                    "🚫"
                } else {
                    "⚠️"
                };
                output.push_str(&format!(
                    "\n{} [{}] {}\n",
                    severity_icon,
                    issue.category,
                    issue.location()
                ));
                output.push_str(&format!("   Reach: {:?}; impact: {:?}; journey: {}\n", issue.triage.reach, issue.triage.severity, issue.triage.journey.as_deref().unwrap_or("undeclared")));
                output.push_str(&format!("   Problem: {}\n", issue.problem));
                if !issue.code.is_empty() {
                    output.push_str(&format!("   Code: {}\n", issue.code));
                }
                if let Some(suggestion) = &issue.suggestion {
                    output.push_str(&format!("   Suggestion: {suggestion}\n"));
                }
            }
        }

        output.push_str(&format!(
            "\nCreated: {}\n",
            verification.created_at.format("%Y-%m-%d %H:%M:%S")
        ));

        Ok(Self::success(output))
    }

    /// List verifications for a task
    pub async fn cas_verification_list(
        &self,
        Parameters(req): Parameters<VerificationListRequest>,
    ) -> Result<CallToolResult, McpError> {
        let verification_store = self.open_verification_store()?;

        let mut verifications =
            verification_store
                .get_for_task(&req.task_id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to list verifications: {e}")),
                    data: None,
                })?;
        for verification in &mut verifications {
            verification.sanitize_verifier_authored_content();
        }

        if verifications.is_empty() {
            return Ok(Self::success(format!(
                "No verifications for task {}",
                req.task_id
            )));
        }

        let limit = req.limit.unwrap_or(10);
        let mut output = format!(
            "Verifications for {} ({} total):\n\n",
            req.task_id,
            verifications.len()
        );

        let expansion = format!(
            "More records: verification action=list task_id={} limit={}",
            req.task_id, verifications.len()
        );
        let mut shown = 0;
        for v in verifications.iter().take(limit) {
            let status_icon = verification_status_emoji(v.status);
            let issues_info = if v.issues.is_empty() {
                String::new()
            } else {
                format!(
                    " ({} blocking, {} warnings)",
                    v.blocking_count(),
                    v.warning_count()
                )
            };
            let row = format!(
                "{} {} - {}{}\n   {}\n\n",
                status_icon,
                v.id,
                v.status,
                issues_info,
                truncate_str(&v.summary, 80)
            );
            if req.limit.is_none() && output.len() + row.len() + expansion.len() > VERIFICATION_RECEIPT_BYTES {
                break;
            }
            output.push_str(&row);
            shown += 1;
        }
        if req.limit.is_none() && shown < verifications.len() {
            output.push_str(&expansion);
        }

        Ok(Self::success(output))
    }

    /// Get latest verification for a task
    pub async fn cas_verification_latest(
        &self,
        Parameters(req): Parameters<VerificationListRequest>,
    ) -> Result<CallToolResult, McpError> {
        let verification_store = self.open_verification_store()?;

        match verification_store
            .get_latest_for_task(&req.task_id)
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get verification: {e}")),
                data: None,
            })? {
            Some(mut v) => {
                v.sanitize_verifier_authored_content();
                let status_icon = verification_status_emoji(v.status);
                let issues_info = if v.issues.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n\nIssues: {} blocking, {} warnings",
                        v.blocking_count(),
                        v.warning_count()
                    )
                };
                Ok(Self::success(verification_receipt(
                    format!("{status_icon} Latest verification for {}:\n\nID: {}\nStatus: {}",
                        req.task_id, v.id, v.status),
                    &v,
                    &issues_info,
                )))
            }
            None => Ok(Self::success(format!(
                "No verifications found for task {}",
                req.task_id
            ))),
        }
    }

    // gate[N-13 notice]: Supervisor recovery re-dispatch
    fn recover_parked_verification_dispatch(
        &self,
        task: &Task,
        caller: &cas_types::Agent,
    ) -> Result<cas_types::VerificationDispatch, McpError> {
        let refuse = |message: String| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Parked verification recovery refused: {message}")),
            data: None,
        };
        if crate::mcp::tools::core::task::lifecycle::stale_close_guard::agent_task_work_halted(
            &caller.metadata,
        ) {
            return Err(refuse("the supervisor's task work is halted".into()));
        }
        // Factory review authority is prepared on its merge candidate. A
        // restart or an omitted id must not mint a source-only/post-merge pass.
        let latest = cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
            .map_err(|error| refuse(error.to_string()))?;
        let candidate = latest.as_ref().map(|dispatch| super::premerge_verification::candidate_for_dispatch(&self.cas_root, dispatch))
            .transpose().map_err(&refuse)?.flatten();
        let factory_delivery = task.task_type != cas_types::TaskType::Epic
            && task.execution_note.as_deref() != Some("no-code")
            && (task.deliverables.factory_branch_start.is_some()
                || task.deliverables.parked_branch.as_deref().is_some_and(|branch| branch.starts_with("factory/")));
        // A PR may have integrated a parked delivery without any Cassy review
        // cycle. An authenticated supervisor can review that published target;
        // do not send it back to a merge that has nothing left to publish.
        // Existing cycles retain their own verdict and recovery authority.
        let contained_proof = if factory_delivery && latest.is_none()
            && self.open_verification_store()?.get_latest_for_task(&task.id)
                .map_err(|error| refuse(error.to_string()))?.is_none()
        {
            let (repo, target) = crate::qa_batch::task_context(&self.cas_root, task)
                .map_err(&refuse)?;
            let git = crate::worktree::GitOperations::new(repo.clone());
            let anchor = task.deliverables.factory_branch_anchor.as_deref()
                .and_then(|anchor| git.resolve_commit(anchor));
            match anchor {
                Some(anchor) => {
                    let proof = crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                        &repo, &target, vec![anchor.clone()],
                    ).map_err(&refuse)?;
                    if git.is_ancestor(&anchor, &proof.head_commit) {
                        self.guard_direct_update_close_merge_state(
                            self.open_task_store()?.as_ref(), task, None,
                        ).map_err(|error| refuse(error.to_string()))?;
                        Some(proof)
                    } else { None }
                }
                None => None,
            }
        } else { None };
        if candidate.is_some() || (factory_delivery && contained_proof.is_none()) {
            cas_store::timeout_verification_dispatch(&self.cas_root, &task.id, chrono::Utc::now())
                .map_err(|error| refuse(error.to_string()))?;
            return cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
                .map_err(|error| refuse(error.to_string()))?
                .filter(|dispatch| dispatch.state != cas_types::VerificationDispatchState::Invalidated)
                .ok_or_else(|| refuse("run worktree_merge to prepare the current candidate, then record its exact dispatch_id".into()));
        }
        let context = task
            .deliverables
            .work_target
            .as_ref()
            .map(|target| {
                crate::mcp::tools::core::task::repo_context::resolve_repo_context(
                    &self.cas_root,
                    target,
                )
            })
            .transpose()
            .map_err(&refuse)?;
        let root = context
            .as_ref()
            .map(|context| context.repo_root.as_path())
            .or_else(|| self.cas_root.parent())
            .ok_or_else(|| refuse("repository root unavailable".into()))?;
        let proof = match contained_proof {
            Some(proof) => proof,
            None => crate::mcp::tools::core::task::lifecycle::repository_proof::capture_parked_delivery_proof(
                root, task, context.as_ref().map(|context| context.target_branch.as_str()),
            ).map_err(&refuse)?,
        };
        let boundary = match cas_store::get_latest_worker_delivery(&self.cas_root, &task.id)
            .map_err(|error| refuse(error.to_string()))?
        {
            Some((receipt, transaction)) => {
                if proof.anchor_commits != vec![receipt.commit_sha.clone()] {
                    return Err(refuse(
                        "delivery receipt no longer matches the parked anchor".into(),
                    ));
                }
                cas_types::VerificationProofBoundary::delivery(receipt.id, transaction.id)
            }
            None => cas_types::VerificationProofBoundary::task_at(proof),
        };
        let now = chrono::Utc::now();
        cas_store::timeout_verification_dispatch(&self.cas_root, &task.id, now)
            .map_err(|error| refuse(error.to_string()))?;
        cas_store::create_verification_dispatch_bound(
            &self.cas_root,
            &task.id,
            &caller.id,
            &caller.id,
            &boundary,
            now + chrono::Duration::minutes(10),
            true,
        )
        .map_err(|error| refuse(error.to_string()))
    }

    // ========================================================================
    // Worktree Operations
    // ========================================================================
}

const VERIFICATION_RECEIPT_BYTES: usize = 1_000;

/// Only verdict prose is a preview. Continuation text can be a gate
/// refusal even after an approval, and carries the required next action.
fn verification_receipt(mut receipt: String, verification: &Verification, next: &str) -> String {
    const SUMMARY_LABEL: &str = "\nSummary: ";
    receipt.push_str(&format!("\nFull evidence: verification action=show id={}", verification.id));
    if !next.trim().is_empty() {
        receipt.push('\n');
        receipt.push_str(next.trim());
    }
    if matches!(verification.status, VerificationStatus::Approved | VerificationStatus::Skipped) {
        let room = VERIFICATION_RECEIPT_BYTES.saturating_sub(receipt.len() + SUMMARY_LABEL.len());
        if room >= 4 && !verification.summary.is_empty() {
            receipt.push_str(SUMMARY_LABEL);
            receipt.push_str(&truncate_str(&verification.summary, room - 3));
        }
    } else {
        receipt.push_str(SUMMARY_LABEL);
        receipt.push_str(&verification.summary);
    }
    receipt
}

fn verification_status_emoji(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Approved => "✅",
        VerificationStatus::Rejected => "❌",
        VerificationStatus::SupervisorCall => "❓",
        VerificationStatus::Pending => "⏳",
        VerificationStatus::Error => "⚠️",
        VerificationStatus::Skipped => "⏭️",
    }
}

fn supervisor_verification_retry_matches(
    existing: &Verification,
    candidate: &Verification,
    requested_duration_ms: Option<u64>,
) -> bool {
    existing.task_id == candidate.task_id
        && existing.agent_id == candidate.agent_id
        && existing.verification_type == candidate.verification_type
        && existing.provenance == candidate.provenance
        && existing.capability_id == candidate.capability_id
        && existing.dispatch_id == candidate.dispatch_id
        && existing.issuer_agent_id == candidate.issuer_agent_id
        && existing.status == candidate.status
        && existing.confidence == candidate.confidence
        && existing.summary == candidate.summary
        && existing.files_reviewed == candidate.files_reviewed
        // Server-derived elapsed time changes on retry. Only an explicit
        // caller override is part of the request's idempotency comparison.
        && requested_duration_ms.is_none_or(|duration| existing.duration_ms == Some(duration))
        && serde_json::to_value(&existing.issues).ok()
            == serde_json::to_value(&candidate.issues).ok()
}

#[cfg(test)]
mod lifecycle_friction_tests {
    use super::*;
    use crate::mcp::CasCore;
    use crate::test_env_guard::TestEnvGuard;
    use cas_types::{Agent, AgentRole, Task, TaskStatus, VerificationProofBoundary};

    fn fixture(
        env: &mut TestEnvGuard,
    ) -> (
        tempfile::TempDir,
        CasCore,
        Task,
        cas_types::VerificationDispatch,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        let core = CasCore::with_daemon(root.clone(), None, None);
        let agents = core.open_agent_store().unwrap();
        agents
            .register(&Agent::new_with_role(
                "review-supervisor".into(),
                "supervisor".into(),
                AgentRole::Supervisor,
            ))
            .unwrap();
        core.set_agent_id_for_testing("review-supervisor".into());
        let mut task = Task::new("cas-5dc0-fixture".into(), "Review lifecycle fixture".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("implementer".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task.deliverables.parked_branch = Some("factory/implementer".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root,
            &task.id,
            "implementer",
            "review-supervisor",
            &VerificationProofBoundary {
                receipt_id: Some(cas_store::delivery_cycles(&root, &task.id).unwrap().pop().unwrap().cycle_id),
                ..VerificationProofBoundary::task()
            },
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        (dir, core, task, dispatch)
    }

    #[tokio::test]
    async fn verification_receipts_budget_approvals_and_keep_rejections_complete() {
        let mut env = TestEnvGuard::temp_home();
        for status in ["approved", "rejected"] {
            let (_dir, core, task, dispatch) = fixture(&mut env);
            let summary = format!("Review starts. {}Next action: inspect the recorded evidence.", "Evidence. ".repeat(180));
            let mut request = serde_json::json!({
                "task_id": task.id, "dispatch_id": dispatch.id, "status": status, "summary": summary,
                "issues": if status == "approved" {
                    r#"[{"category":"maintenance","problem":"Optional improvement","severity":"warning"}]"#
                } else { "[]" },
            });
            let add = core.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
            let latest = core.cas_verification_latest(Parameters(VerificationListRequest {
                task_id: task.id.clone(), limit: None,
            })).await.unwrap();
            let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
            let evidence = format!("verification action=show id={}", verdict.id);
            for response in [add, latest] {
                let text = &response.content[0].as_text().unwrap().text;
                assert!(text.find(&evidence).unwrap() < text.find("Review starts.").unwrap());
                if status == "approved" {
                    assert!(text.chars().count() <= 1_000, "{}", text.chars().count());
                } else {
                    assert!(text.contains(&summary));
                }
            }
            let expanded = core.cas_verification_show(Parameters(VerificationShowRequest { id: verdict.id.clone() })).await.unwrap();
            assert!(expanded.content[0].as_text().unwrap().text.contains(&summary));
            if status == "approved" {
                let held = format!("Merge refused. {}\n[G-155] Retry the exact merge.", "Gate detail. ".repeat(100));
                let text = verification_receipt(format!("Verification {}", verdict.id), &verdict, &held);
                assert!(text.contains(&held));

                request["summary"] = serde_json::json!("Conflicting verdict");
                let refusal = core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap_err();
                assert_eq!(refusal.code, ErrorCode::INVALID_PARAMS);
                assert_eq!(crate::gates::codes_in(&refusal.message), ["G-155"]);
                let next_action = format!("task action=request_changes id={} reason=\"<repair>\"", task.id);
                assert!(refusal.message.contains(&next_action));
            }
        }
    }

    #[tokio::test]
    async fn review_impact_controls_verdict_and_one_followup_cas_8e19() {
        let mut env = TestEnvGuard::temp_home();
        let reproduced = serde_json::json!({"reach":"secondary", "repro":"cargo test view: expected 2, got 3"});
        // cas-0afd5: Nov 29 rejections on reach:theoretical findings now merge.
        for (impact, triage, submitted, expected) in [
            ("improvement", &reproduced, "rejected", VerificationStatus::Approved),
            ("correctness", &reproduced, "approved", VerificationStatus::Rejected),
            ("safety", &reproduced, "approved", VerificationStatus::Rejected),
            ("signal", &reproduced, "rejected", VerificationStatus::Approved),
            ("user_experience", &reproduced, "rejected", VerificationStatus::Approved),
            ("correctness", &serde_json::json!({"reach":"theoretical"}), "rejected", VerificationStatus::Approved),
        ] {
            let (_dir, core, task, dispatch) = fixture(&mut env);
            let mut findings = vec![serde_json::json!({"file":"src/view.rs", "category":"missing_validation",
                "problem":"A smaller implementation suffices", "severity":"blocking", "impact":"improvement"})];
            findings.push(serde_json::json!({"file":"src/view.rs", "category":"fixture_fidelity",
                "problem":"The observed result differs", "severity":"warning", "impact":impact, "triage":triage}));
            let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id,
                "status":submitted, "summary":"Review finding", "issues":serde_json::to_string(&findings).unwrap()});
            for _ in 0..2 {
                core.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
            }
            let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
            assert_eq!(verdict.status, expected, "{impact}");
            assert!(!verdict.issues[0].is_blocking());
            // cas-3492: ver-fdc890b0f96c stored approved with "N blocking".
            assert_eq!(verdict.blocking_count() == 0, expected == VerificationStatus::Approved, "{impact}");
            let tasks = core.open_task_store().unwrap().list(None).unwrap();
            let followups: Vec<_> = tasks.iter().filter(|row| row.id == format!("{}-improvements", task.id)).collect();
            assert_eq!(followups.len(), 1);
            assert_eq!(followups[0].priority, cas_types::Priority(4));
            assert!(followups[0].assignee.is_none());
            let saved: Vec<serde_json::Value> = followups[0].description.lines()
                .filter_map(|line| serde_json::from_str(line).ok()).collect();
            assert_eq!(saved.len(), 1, "{impact}");
            assert!(saved.iter().all(|issue| issue["impact"] == "improvement"));
            assert!(tasks.iter().all(|row| !row.id.contains("-finding-")), "{impact}");
        }
    }

    #[tokio::test]
    async fn test_shape_findings_warn_and_only_correctness_rejects_cas_a368c() {
        let mut env = TestEnvGuard::temp_home();
        let reproduced = serde_json::json!({"reach":"secondary", "repro":"cargo test hub::projects"});
        let signal = |line: u32| serde_json::json!({"file":"cas-cli/src/hub/projects.rs", "line":line,
            "category":"missing_validation", "severity":"blocking", "impact":"signal", "triage":reproduced,
            "problem":"The regression test counts a post-selection callback, never Git processes"});
        let correctness = serde_json::json!({"file":"cas-cli/src/hub/projects.rs", "line":112,
            "category":"missing_validation", "severity":"blocking", "impact":"correctness", "triage":reproduced,
            "problem":"A repository Git rejects now resolves as a launch target"});
        let wording = serde_json::json!({"file":"docs/product-overview.d/cas-5805.md", "line":3,
            "category":"readability", "severity":"warning", "impact":"improvement", "problem":"Claim overstates"});
        let unrated_warning = serde_json::json!({"file":"docs/guide.md", "category":"readability",
            "severity":"warning", "problem":"Claim overstates"});
        let unrated_blocking = serde_json::json!({"file":"cas-cli/src/hub/projects.rs", "line":112,
            "category":"missing_validation", "severity":"blocking", "triage":reproduced,
            "problem":"A repository Git rejects now resolves as a launch target"});
        // cas-91713: rocketship-template ver-ff7ac598912f approved itself while
        // AC2 (Stripe replay) was NOT VERIFIED and every finding was a code read.
        let code_read = |impact: Option<&str>, severity: &str, journey: &str| serde_json::json!({
            "file":"src/billing/stripe.rs", "category":"missing_validation", "severity":"blocking",
            "impact":impact, "triage":{"severity":severity, "reach":"main", "journey":journey},
            "problem":"Webhook replay is never reconciled against the ledger"});
        let replayed = serde_json::json!({"file":"src/billing/stripe.rs", "category":"missing_validation",
            "severity":"blocking", "impact":"correctness", "problem":"Webhook replay credits twice",
            "triage":{"reach":"main", "journey":"stripe-replay", "repro":"replay evt_1 twice; the ledger credits twice"}});
        let broken = code_read(Some("correctness"), "broken", "stripe-replay");
        let verified = "Code VERIFIED; regression test shape differs";
        // The ver-befd2314d4bf summary shape; CRLF used to redact it before the guard read it.
        let not_verified = "1. VERIFIED — Credit debits are transactional.\r\n2. NOT VERIFIED — Reconciliation can falsely confirm cancellation.";
        let quoted = "AC1: VERIFIED — the report displays `NOT VERIFIED` for incomplete work";
        let money_on_main = code_read(Some("correctness"), "money", "checkout");
        use cas_types::{IssueSeverity::{Blocking, Warning}, VerificationStatus::{Approved, Rejected}};
        let mut rows = vec![
            (verified, vec![signal(564)], Approved, 0, vec![Warning]),
            (verified, vec![signal(563), wording.clone()], Approved, 0, vec![Warning, Warning]),
            (verified, vec![unrated_warning.clone()], Approved, 0, vec![Warning]),
            (verified, vec![unrated_blocking], Approved, 0, vec![Blocking]),
            (verified, vec![correctness.clone(), signal(512), wording], Rejected, 1, vec![Blocking, Warning, Warning]),
            (not_verified, vec![broken.clone()], Rejected, 0, vec![Warning]),
            (verified, vec![money_on_main.clone()], Rejected, 0, vec![Warning]),
            // Sanitizing keeps 128 issues; the 129th still holds the rejection.
            (verified, [vec![unrated_warning; 128], vec![money_on_main]].concat(), Rejected, 0, vec![Warning; 128]),
            (verified, vec![code_read(Some("correctness"), "data_loss", "refunds")], Approved, 0, vec![Warning]),
            (verified, vec![replayed, broken.clone(), code_read(None, "broken", "stripe-replay")], Rejected, 1, vec![Blocking, Warning, Warning]),
        ];
        // G-172: identifiers, labels and chained criteria cannot hide a NOT VERIFIED verdict.
        for summary in [
            "AC2 EMAIL_VERIFIED gate: NOT VERIFIED — the flag is never set",
            "AC2 EmailStatus.VERIFIED gate: NOT VERIFIED — the flag is never set",
            "AC2 `EmailStatus.VERIFIED` gate: NOT VERIFIED — the flag is never set",
            "AC2 Status::VERIFIED gate: NOT VERIFIED — the flag is never set",
            "AC2 VERIFIED badge — NOT VERIFIED",
            "AC1 VERIFIED; AC2 NOT VERIFIED",
            "AC2: `NOT VERIFIED — the closing backtick is missing",
        ] {
            rows.push((summary, vec![broken.clone()], Rejected, 0, vec![Warning]));
        }
        for summary in [quoted, "AC1: VERIFIED — the report displays NOT VERIFIED for incomplete work"] {
            rows.push((summary, vec![broken.clone(), code_read(None, "broken", "stripe-replay")], Approved, 0, vec![Warning, Blocking]));
        }
        for (summary, issues, expected, blocking, severities) in rows {
            let (dir, core, task, dispatch) = fixture(&mut env);
            std::fs::create_dir_all(dir.path().join("docs/qa")).unwrap();
            std::fs::write(dir.path().join("docs/qa/journeys.yaml"),
                "main_journeys: [checkout]\njourneys:\n- id: checkout\n  status: live\n").unwrap();
            let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id, "status":"rejected",
                "summary":summary, "issues":serde_json::to_string(&issues).unwrap()});
            core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
            let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
            assert_eq!((verdict.status, verdict.blocking_count()), (expected, blocking), "{summary} {}", issues[0]);
            assert_eq!(verdict.issues.iter().map(|issue| issue.severity).collect::<Vec<_>>(), severities, "{summary}");
        }
    }

    #[tokio::test]
    async fn nit_doc_and_production_defect_file_one_task_cas_3865() {
        let mut env = TestEnvGuard::temp_home();
        let (_dir, core, task, dispatch) = fixture(&mut env);
        let findings = serde_json::json!([
            {"file":"src/view.rs", "category":"todo_comment", "problem":"Comment narrates the code", "severity":"warning", "impact":"improvement"},
            {"file":"docs/guide.md", "category":"correctness", "problem":"Doc names a stale flag", "severity":"blocking", "impact":"correctness"},
            {"file":"src/view.rs", "category":"missing_edge_case", "problem":"Empty input panics", "severity":"blocking", "impact":"correctness"},
            {"file":"src/hooks/handlers_tests/basic.rs", "category":"correctness", "problem":"Test helper skips a case", "severity":"blocking", "impact":"correctness"},
        ]);
        let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id,
            "status":"rejected", "summary":"Review finding", "issues":serde_json::to_string(&findings).unwrap()});
        core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
        assert_eq!(verdict.status, VerificationStatus::Approved);
        assert_eq!(verdict.issues.len(), 4);
        let store = core.open_task_store().unwrap();
        let followups: Vec<_> = store.list(None).unwrap().into_iter().filter(|row| row.id != task.id).collect();
        assert_eq!(followups.len(), 1);
        assert_eq!(followups[0].id, format!("{}-improvements", task.id));
        let saved: Vec<serde_json::Value> = followups[0].description.lines()
            .filter_map(|line| serde_json::from_str(line).ok()).collect();
        assert_eq!(saved.len(), 1);
        assert_eq!((saved[0]["file"].as_str(), saved[0]["category"].as_str()), (Some("src/view.rs"), Some("missing_edge_case")));
        assert!(followups[0].labels.iter().any(|label| label == "reach:theoretical"));
        let deps = store.get_dependencies(&followups[0].id).unwrap();
        assert!(deps.iter().any(|dep| dep.to_id == task.id && dep.dep_type == cas_types::DependencyType::DiscoveredFrom));
        store.delete(&followups[0].id).unwrap();
        let mut targeted = task.clone();
        targeted.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:cas-src".into(), target_branch: "main".into(),
        });
        core.record_review_improvements(&targeted).unwrap();
        assert_eq!(store.get(&followups[0].id).unwrap().deliverables.work_target, targeted.deliverables.work_target);
    }

    #[test]
    fn only_production_correctness_findings_file_followups_cas_3865() {
        let files = |file: &str, category: &str| files_followup(&VerificationIssue::new(file.into(), category.into(), "p".into()));
        assert!(files("cas-cli/src/mcp/latest.rs", "missing_validation"));
        assert!(files("hub-web/src/view.ts", "Missing-Edge-Case"));
        for file in ["docs/guide.md", "cas-cli/tests/view.rs", "cas-cli/src/qa_batch/production_tests.rs",
            "scripts/test-policy.py", "hub-web/e2e/flow.journey.ts", "cas-cli/src/hooks/handlers/handlers_tests/basic.rs", "web/src/__tests__/view.ts", "cas-cli/src/hub/server/hub_double_schema.rs", "cas-cli/src/store/mock/task_store.rs", "[REDACTED_PATH]", ".github/workflows/ci.yml"] {
            assert!(!files(file, "correctness"), "{file}");
        }
        assert!(!files("src/view.rs", "readability"));
    }

    #[tokio::test]
    async fn train_owner_answers_peer_dispatch_without_publisher_takeover_cas_9e52() {
        use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, SyncQueue};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mut env = TestEnvGuard::temp_home();
        let (_builder_dir, builder, mut task, dispatch) = fixture(&mut env);
        let builder_agents = builder.open_agent_store().unwrap();
        let mut delegate = builder_agents.get("review-supervisor").unwrap();
        delegate.machine_id = Some("builder-machine".into());
        delegate.factory_session = Some("builder-session".into());
        builder_agents.update(&delegate).unwrap();
        let project = "peer-verification-fixture";
        std::fs::write(builder.cas_root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
        let mut train = Task::new("cas-9e52-train".into(), "Peer-owned train".into());
        train.task_type = cas_types::TaskType::Epic;
        train.origin_project = Some(project.into());
        train.epic_verification_owner = Some("train-owner".into());
        task.origin_project = Some(project.into());
        let tasks = builder.open_task_store().unwrap();
        tasks.add(&train).unwrap();
        tasks.update(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
        let mut child = Agent::new_sub_agent("peer-verifier".into(), "task-verifier".into(), "review-supervisor".into());
        child.machine_id = Some("builder-machine".into());
        cas_store::issue_and_bind_server_verifier_handoff(&builder.cas_root, &task.id, &dispatch.id, "peer-review", &child).unwrap();
        let verifier = CasCore::with_daemon(builder.cas_root.clone(), None, None);
        verifier.set_agent_id_for_testing(child.id.clone());
        let question = serde_json::json!({
            "task_id":task.id, "dispatch_id":dispatch.id, "status":"supervisor_call",
            "summary":"May release batch QA own the remaining installed journey?",
        });
        verifier.cas_verification_add(Parameters(serde_json::from_value(question).unwrap())).await.unwrap();
        let call = builder.open_verification_store().unwrap().get_for_task(&task.id).unwrap().into_iter()
            .find(|v| v.status == VerificationStatus::SupervisorCall).unwrap();
        assert_eq!(call.dispatch_id.as_deref(), Some(dispatch.id.as_str()));

        let request = serde_json::json!({
            "task_id":task.id, "dispatch_id":dispatch.id, "status":"supervisor_call",
            "summary":"Release batch QA owns the installed journey; continue the independent review.",
        });

        // Real Cloud task reconciliation between separate stores. Dispatch and
        // child bearer authority stay on the builder; no row is hand-copied.
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/api/sync/pull"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks":[tasks.get(&train.id).unwrap(), tasks.get(&task.id).unwrap()],
                "pulled_at":"2026-11-21T15:00:00Z", "status":"ok",
            }))).mount(&server).await;
        let owner_dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(owner_dir.path()).unwrap();
        std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
        let queue = std::sync::Arc::new(SyncQueue::open(&root).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new_for_project(queue, CloudConfig {
            endpoint:server.uri(), token:Some("fixture-token".into()), ..Default::default()
        }, CloudSyncerConfig::default(), project.into(), &root);
        let owner = CasCore::with_daemon(root.clone(), None, None);
        let owner_tasks = owner.open_task_store().unwrap();
        let pull = syncer.pull(&*crate::store::open_store_local(&root).unwrap(), &*owner_tasks,
            &*crate::store::open_rule_store_local(&root).unwrap(), &*crate::store::open_skill_store_local(&root).unwrap(),
            &*crate::store::open_spec_store(&root).unwrap(), &*crate::store::open_event_store(&root).unwrap(),
            &*crate::store::open_prompt_store(&root).unwrap(), &*crate::store::open_file_change_store(&root).unwrap(),
            &*crate::store::open_commit_link_store(&root).unwrap()).unwrap();
        assert!(pull.errors.is_empty(), "{:?}", pull.errors);
        assert_eq!(owner_tasks.get(&task.id).unwrap().id, task.id);
        owner_tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
        let mut owner_agent = Agent::new_with_role("train-owner".into(), "train-owner".into(), AgentRole::Supervisor);
        owner_agent.machine_id = Some("owner-machine".into());
        owner.open_agent_store().unwrap().register(&owner_agent).unwrap();
        owner.set_agent_id_for_testing(owner_agent.id.clone());
        assert!(cas_store::get_verification_dispatch(&root, &dispatch.id).is_err());
        let response = owner.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await;
        assert!(response.is_ok(), "authorized train owner could not answer the exact peer question: {response:?}");
        assert!(owner.open_verification_store().unwrap().get_for_task(&task.id).unwrap().is_empty());
        // Lost-response retry must reuse the same logical authorization.
        owner.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let payload: String = conn.query_row("SELECT payload FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
        let count: i64 = conn.query_row("SELECT count(*) FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 1);
        let sent: crate::cloud::peer_mailbox::PeerSend = serde_json::from_str(&payload).unwrap();
        let mail_json = serde_json::json!({
            "id":"owner-answer", "project_id":project, "recipient_agent_id":delegate.id,
            "sender_agent_id":owner_agent.id, "sender_name":owner_agent.name,
            "sender_machine_id":"owner-machine", "sender_session":"owner-session",
            "created_at":chrono::Utc::now().to_rfc3339(), "body":sent.body,
        });
        let mail: crate::cloud::peer_mailbox::ClaimedPeerMessage = serde_json::from_value(mail_json.clone()).unwrap();
        let (_, body) = crate::cloud::peer_mailbox::split_message_intent(&mail.body);
        let (tag, encoded) = body.lines().next().unwrap().split_once(' ').unwrap();
        let encoded: serde_json::Value = serde_json::from_str(encoded).unwrap();
        // Authenticated identity and exact question/boundary are independent
        // constraints. None of these altered claims may admit authority.
        for (field, value) in [
            ("owner", "another-owner"), ("generation", "stale-generation"),
            ("dispatch", "another-dispatch"), ("task", "another-task"),
            ("question", "another-question"), ("summary", "another-question-body"),
            ("boundary", "another-boundary"), ("responder", "another-supervisor"),
        ] {
            let mut altered = mail.clone();
            let mut content = encoded.clone();
            content["question"][field] = value.into();
            altered.body = format!("{tag} {content}");
            let outcome = crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &altered);
            assert!(!matches!(outcome, Ok(None)), "accepted altered {field}");
        }
        let mut foreign = mail.clone();
        foreign.sender_agent_id = "another-supervisor".into();
        assert!(matches!(crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &foreign).unwrap(),
            Some(crate::cloud::peer_mailbox::PeerAckOutcome::Rejected)));
        let mut changed_train = train.clone();
        changed_train.epic_verification_owner = Some("new-owner".into());
        tasks.update(&changed_train).unwrap();
        assert!(matches!(crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &mail).unwrap(),
            Some(crate::cloud::peer_mailbox::PeerAckOutcome::Rejected)));
        tasks.update(&train).unwrap();
        let builder_conn = rusqlite::Connection::open(builder.cas_root.join("cas.db")).unwrap();
        builder_conn.execute("UPDATE verification_dispatches SET state='invalidated' WHERE id=?1", [&dispatch.id]).unwrap();
        assert!(matches!(crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &mail).unwrap(),
            Some(crate::cloud::peer_mailbox::PeerAckOutcome::Rejected)));
        builder_conn.execute("UPDATE verification_dispatches SET state='claimed' WHERE id=?1", [&dispatch.id]).unwrap();
        builder.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();

        // Exercise the production polling duty and HTTP mailbox contract, not
        // a hand-copied dispatch or a direct call that skips mailbox admission.
        Mock::given(method("POST")).and(path("/api/peer-messages/claim"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"messages":[mail_json],"status":"ok"}))).mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages/ack"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results":[{"id":"owner-answer","status":200}]}))).mount(&server).await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":[],"status":"ok"}))).mount(&server).await;
        std::fs::write(builder.cas_root.join("cloud.json"), serde_json::to_vec(&CloudConfig {
            endpoint:server.uri(), token:Some("fixture-token".into()), ..Default::default()
        }).unwrap()).unwrap();
        let builder_root = builder.cas_root.clone();
        let report = tokio::task::spawn_blocking(move || crate::cloud::peer_mailbox::PeerMailboxRuntime::start(
            &builder_root, "builder-session").unwrap().tick_blocking()).await.unwrap();
        assert!(report.errors.is_empty(), "{report:?}");
        assert_eq!(report.delivered, 1);
        builder.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
        builder.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
        let answer = cas_store::get_verification_for_dispatch(&builder.cas_root, &dispatch.id).unwrap().unwrap();
        assert_eq!(answer.summary, request["summary"].as_str().unwrap());
        assert_eq!(answer.provenance, cas_types::VerificationProvenance::SupervisorDirect);
        let continued = cas_store::get_verification_dispatch(&builder.cas_root, &dispatch.id).unwrap();
        assert_eq!(continued.state, cas_types::VerificationDispatchState::Pending);
        assert!(continued.verifier_agent_id.is_none());
        assert!(continued.capability_id.is_none());
        assert!(verifier.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.is_err());
        assert!(crate::cloud::peer_mailbox::train_parks::authorize(&builder.cas_root, &tasks.get(&task.id).unwrap(), &delegate).is_ok());
        let history = builder.open_verification_store().unwrap().get_for_task(&task.id).unwrap();
        assert_eq!(history.iter().filter(|v| v.status == VerificationStatus::SupervisorCall).count(), 2);
        assert_eq!(owner_tasks.get(&train.id).unwrap().epic_verification_owner, Some(owner_agent.id));
        assert_eq!(tasks.get(&train.id).unwrap().epic_verification_owner.as_deref(), Some("train-owner"));
    }

    #[tokio::test]
    async fn cas_ce3e_dead_active_verifier_allows_supervisor_verdict() {
        let mut env = TestEnvGuard::temp_home();
        let (_dir, core, task, dispatch) = fixture(&mut env);
        let mut process = crate::bounded_process::Command::new("sh")
            .args(["-c", "exit 0"]).spawn().unwrap();
        let mut child = Agent::new_sub_agent(
            "exited-verifier".into(), "task-verifier".into(), "review-supervisor".into(),
        );
        child.pid = Some(process.id());
        crate::mcp::daemon::stamp_pid_fingerprint(&mut child, process.id());
        process.wait().unwrap();
        core.open_agent_store().unwrap().register(&child).unwrap();
        let issued = cas_store::issue_verifier_capability(
            &core.cas_root, &task.id, "review-supervisor",
        ).unwrap();
        cas_store::bind_verifier_capability(&core.cas_root, &issued.token, &child.id).unwrap();
        cas_store::claim_verification_dispatch(
            &core.cas_root, &task.id, "review-supervisor", &child.id, &issued.capability.id,
        ).unwrap();
        let input = crate::hooks::HookInput {
            hook_event_name: "PreToolUse".into(),
            session_id: "review-supervisor".into(),
            agent_role: Some("supervisor".into()),
            cwd: core.cas_root.parent().unwrap().to_string_lossy().into_owned(),
            tool_name: Some("Agent".into()),
            tool_use_id: Some("replacement-verifier".into()),
            tool_input: Some(serde_json::json!({
                "subagent_type":"task-verifier", "prompt":format!("Verify task {}", task.id),
            })),
            ..Default::default()
        };
        let hook = crate::hooks::handlers::handle_pre_tool_use(&input, Some(&core.cas_root)).unwrap();
        assert_ne!(serde_json::to_value(hook).unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
        let result = core.cas_verification_add(Parameters(
            serde_json::from_value(serde_json::json!({
                "task_id":task.id,"dispatch_id":dispatch.id,
                "status":"rejected","summary":"Recover after verifier exit",
                "issues":"[{\"file\":\"src/lib.rs\",\"category\":\"correctness\",\"impact\":\"correctness\",\"problem\":\"incomplete\",\"triage\":{\"reach\":\"secondary\",\"repro\":\"cargo test lib fails\"}}]"
            })).unwrap(),
        )).await.expect("an exited verifier cannot block a supervisor verdict");
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id)
            .unwrap().unwrap();
        assert_eq!(recorded.status, VerificationStatus::Rejected);
        assert_eq!(recorded.provenance, cas_types::VerificationProvenance::SupervisorDirect);
    }

    #[tokio::test]
    async fn cas_5dc0_first_add_binds_the_unique_active_dispatch_without_retry() {
        let mut env = TestEnvGuard::temp_home();
        let (_dir, core, task, dispatch) = fixture(&mut env);
        let summary = "Independent review completed. ".repeat(100);
        let result = core
            .cas_verification_add(Parameters(
                serde_json::from_value(serde_json::json!({
                    "task_id":task.id,"status":"approved","summary":summary
                }))
                .unwrap(),
            ))
            .await
            .expect("first add must bind the one active dispatch");
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id)
            .unwrap()
            .unwrap();
        assert_eq!(recorded.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
        let conn = rusqlite::Connection::open(core.cas_root.join("cas.db")).unwrap();
        let stamp = super::super::premerge_verification::cycle::stamp(&conn, &recorded.id).unwrap().unwrap();
        assert_eq!(stamp.registry_version, Some(crate::gates::registry_version_in_force()));
        assert_eq!(stamp.cycle_id, dispatch.receipt_id.clone().unwrap());
        assert_eq!(stamp.approved_anchor, task.deliverables.factory_branch_anchor.clone().unwrap());
        assert_eq!(stamp.dispatch_id, dispatch.id);
        assert_eq!(stamp.verdict_id, recorded.id);
        // cas-c8ae: the approval travels with the task row for other machines.
        let carried = core.open_task_store().unwrap().get(&task.id).unwrap().deliverables.premerge_approval.unwrap();
        assert_eq!((carried.verdict_id, carried.dispatch_id, carried.approved_anchor),
            (recorded.id.clone(), dispatch.id.clone(), stamp.approved_anchor.clone()));

        let text = |result: CallToolResult| {
            result
                .content
                .into_iter()
                .filter_map(|content| {
                    if let rmcp::model::ContentBlock::Text(text) = content {
                        Some(text.text)
                    } else {
                        None
                    }
                })
                .collect::<String>()
        };
        let receipt = text(result);
        let latest = text(
            core.cas_verification_latest(Parameters(VerificationListRequest {
                task_id: task.id.clone(),
                limit: None,
            }))
            .await
            .unwrap(),
        );
        let full = text(
            core.cas_verification_show(Parameters(VerificationShowRequest {
                id: recorded.id.clone(),
            }))
            .await
            .unwrap(),
        );
        eprintln!(
            "VERIFICATION_REPLAY summary_bytes={} receipt_bytes={} latest_bytes={} full_bytes={}",
            summary.len(),
            receipt.len(),
            latest.len(),
            full.len()
        );
        for compact in [&receipt, &latest] {
            assert!(
                compact.len() <= 2000,
                "successful verification repeats proof: {compact}"
            );
            assert!(compact.contains(&recorded.id));
            assert!(
                compact.contains("action=show"),
                "full proof needs a retrieval command"
            );
        }
        assert!(full.contains(&summary), "full proof must remain lossless");
        // A terminal or missing dispatch is never silently inferred as new authority.
        assert!(
            core.cas_verification_add(Parameters(
                serde_json::from_value(serde_json::json!({
                    "task_id":task.id,"status":"approved","summary":"Unbound duplicate"
                }))
                .unwrap()
            ))
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn cas_5dc0_request_changes_recovers_a_blocked_parked_verifier_failure() {
        let mut env = TestEnvGuard::temp_home();
        let (_dir, core, task, dispatch) = fixture(&mut env);
        let findings = "Correction required with detailed findings. ".repeat(75);
        let failure = core.cas_verification_add(Parameters(serde_json::from_value(serde_json::json!({
            "task_id":task.id,"dispatch_id":dispatch.id,"status":"rejected","summary":findings
        })).unwrap())).await.unwrap();
        assert!(
            format!("{failure:?}").contains(&findings),
            "failure findings must stay complete"
        );
        let tasks = core.open_task_store().unwrap();
        let mut blocked = tasks.get(&task.id).unwrap();
        blocked.status = TaskStatus::Blocked;
        tasks.update(&blocked).unwrap();
        let result = core
            .cas_task_request_changes(Parameters(crate::mcp::tools::TaskRequestChangesRequest { class_audit: None,
                id: task.id.clone(),
                reason: "Fix the rejected delivery while keeping its ownership".into(),
            }))
            .await
            .expect("blocked parked deliveries need the same audited correction exit");
        assert_ne!(result.is_error, Some(true), "{result:?}");
        // cas-cff4: the output states what was sent, never implying a handoff.
        let output = format!("{result:?}");
        assert!(output.contains("Assignee implementer NOT notified"), "{output}");
        let reopened = tasks.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert_eq!(reopened.assignee, task.assignee);
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert!(
            reopened
                .deliverables
                .historical_factory_branch_anchors
                .contains(&"a".repeat(40))
        );
        assert!(!reopened.pending_verification);
        assert_eq!(
            cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id)
                .unwrap()
                .state,
            cas_types::VerificationDispatchState::Invalidated
        );
    }
}
