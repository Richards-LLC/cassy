use crate::tools::core::imports::*;
use cas_types::{FindingReach, FindingSeverity, IssueSeverity, VerificationDispatch, review_issue_blocks_today as blocks_today,
    review_issue_is_known_limit};

/// Structured task label marking an Open task that was reopened by a rejected
/// supervisor review and therefore needs a supervisor recovery decision.
pub const VERIFICATION_REJECTED_REOPEN_LABEL: &str = "verification-rejected-reopen";

const MAX_VERIFICATION_ISSUES_BYTES: usize = 512 * 1024;
const VERIFICATION_ISSUE_FIELDS: &str = "each issue requires string fields `category` and `problem` (`description` or `message` may replace `problem`); optional fields are `file` (omit it for a finding about the whole delivery), `line`, `severity`, `impact` (correctness, safety, signal, user_experience, improvement), `triage` (severity: money, data_loss, broken, awkward or cosmetic; reach: main, secondary or theoretical; likelihood: common_path, needs_concurrency or needs_outage; journey, repro, regression), `code`, and `suggestion` (`fix` may replace `suggestion`)";

/// Opens every refusal of malformed issues, so a caller can tell it from other errors.
pub const INVALID_VERIFICATION_ISSUES: &str = "Invalid verification issues";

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
        let refuse = |field: &str, value: &serde_json::Value, want: &str| {
            let shown: String = crate::tools::service::agent_search_system::system::redact_known_credentials(&value.to_string())
                .chars().take(80).collect();
            Err(invalid_verification_issues(format!("item {index} field `{field}` must be {want}, got {shown}")))
        };
        let Some(object) = item.as_object_mut() else {
            return Err(invalid_verification_issues(format!(
                "item {index} must be an object"
            )));
        };

        if !object.contains_key("problem") {
            for alias in ["description", "message"] {
                if let Some(value) = object.get(alias).cloned() {
                    if !value.is_string() {
                        return refuse(alias, &value, "a string");
                    }
                    object.insert("problem".to_string(), value);
                    break;
                }
            }
        }
        if !object.contains_key("suggestion") {
            if let Some(value) = object.get("fix").cloned() {
                if !value.is_string() && !value.is_null() {
                    return refuse("fix", &value, "a string or null");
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

        for field in ["file", "triage"] {
            if object.get(field).is_some_and(serde_json::Value::is_null) {
                object.remove(field);
            }
        }
        if let Some(file) = object.get("file")
            && !file.is_string()
        {
            return refuse("file", file, "a string");
        }

        let mut missing = Vec::new();
        for field in ["category", "problem"] {
            match object.get(field) {
                Some(serde_json::Value::String(_)) => {}
                Some(value) => return refuse(field, value, "a string"),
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
                return refuse("impact", impact, "a known impact");
            }
        }
        for (field, want) in [("code", "a string"), ("suggestion", "a string or null")] {
            if let Some(value) = object.get(field) {
                if !value.is_string() && !(field == "suggestion" && value.is_null()) {
                    return refuse(field, value, want);
                }
            }
        }
        if let Some(value) = object.get("line") {
            if !value.is_null()
                && !value
                    .as_u64()
                    .is_some_and(|line| line <= u64::from(u32::MAX))
            {
                return refuse("line", value, "a non-negative 32-bit integer or null");
            }
        }
        if let Some(value) = object.get("severity") {
            if !matches!(value.as_str(), Some("blocking" | "warning")) {
                return refuse("severity", value, "`blocking`, `warning`, or `high`");
            }
        }
        let blocking = object.get("severity").and_then(serde_json::Value::as_str) != Some("warning");
        if let Some(triage) = object.get_mut("triage") {
            for replaced in cas_types::FindingTriage::replace_unknown_words(triage, blocking) {
                tracing::warn!(item = index, %replaced, "Unknown triage word in a review finding");
            }
            if serde_json::from_value::<cas_types::FindingTriage>(triage.clone()).is_err() {
                return refuse("triage", triage, "an object with string `journey`, `repro` and `regression`");
            }
        }
    }

    serde_json::from_value(value)
        .map_err(|error| invalid_verification_issues(format!("could not decode issue objects: {error}")))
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

/// `declared_main[i]` says whether issue `i` names a declared main journey;
/// `may_block[i]` whether a repair review may block on it (cas-aa157).
fn apply_review_policy(status: VerificationStatus, content: &mut Verification, declared_main: &[bool], may_block: &[bool]) -> VerificationStatus {
    if !matches!(status, VerificationStatus::Approved | VerificationStatus::Rejected) {
        return status;
    }
    let theoretical = |issue: &VerificationIssue| issue.triage.reach == FindingReach::Theoretical;
    for (issue, &may_block) in content.issues.iter_mut().zip(may_block) {
        if issue.impact.is_some() {
            issue.severity = IssueSeverity::Blocking;
            if !may_block || !blocks_today(issue) {
                issue.severity = IssueSeverity::Warning;
            }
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
    // cas-a791: beside a real blocker an unrated theoretical finding is a warning too.
    // An approved verdict keeps the severity its reviewer gave it.
    if normalized == VerificationStatus::Rejected {
        for issue in content.issues.iter_mut().filter(|issue| theoretical(issue)) {
            issue.severity = IssueSeverity::Warning;
        }
    }
    normalized
}

const OWED_EPIC_EVIDENCE: &str = "Review incomplete: epic QA evidence is owed";
const DECLARED_STOP: &str = "QA evidence required";

/// An epic's QA prerequisite at one head: the batch receipts that cover every
/// child demo and attest the epic's own published LEDGER.md, intact here.
pub(crate) struct EpicPrerequisite {
    demos: Vec<String>,
    covering: Vec<String>,
    peer_copy_missing: bool,
}

impl EpicPrerequisite {
    pub(crate) fn at_start(&self) -> cas_store::ReviewPrerequisite {
        match self.covering.first() {
            Some(receipt_id) => cas_store::ReviewPrerequisite::Covered { receipt_id: receipt_id.clone() },
            None => cas_store::ReviewPrerequisite::Owed,
        }
    }
}

/// `None` when the task is not an epic with child demos.
pub(crate) fn epic_prerequisite(
    root: &std::path::Path, tasks: &dyn cas_store::TaskStore, task: &Task, head: &str,
) -> Result<Option<EpicPrerequisite>, String> {
    if task.task_type != cas_types::TaskType::Epic {
        return Ok(None);
    }
    let demos: Vec<String> = tasks.get_subtasks(&task.id).map_err(|e| e.to_string())?
        .into_iter()
        .filter(|child| child.status != TaskStatus::Cancelled && !child.demo_statement.trim().is_empty())
        .map(|child| child.id)
        .collect();
    if demos.is_empty() {
        return Ok(None);
    }
    let receipts = match crate::cloud::resolve_canonical_id(root) {
        Some(project) => cas_store::list_qa_batch_receipts(root, &project).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    // The writer stores the path it validated: the publisher's LEDGER.md or
    // this receiver's fetched `<artifact-id>-LEDGER.md` copy.
    let own_ledger = |receipt: &cas_store::QaBatchReceipt| {
        let path = std::path::Path::new(&receipt.ledger_path);
        path.parent().and_then(|dir| dir.file_name()).is_some_and(|dir| dir == task.id.as_str())
            && path.file_name().is_some_and(|name| name == "LEDGER.md"
                || name.to_str() == Some(format!("{}-LEDGER.md", receipt.ledger_artifact_id).as_str()))
    };
    let mut peer_copy_missing = false;
    let covering = receipts.into_iter()
        .filter(|receipt| receipt.schema_version == cas_store::QA_BATCH_RECEIPT_SCHEMA
            && receipt.staging_sha.eq_ignore_ascii_case(head)
            && demos.iter().all(|id| receipt.task_heads.contains_key(id))
            && own_ledger(receipt))
        .filter(|receipt| match crate::qa_batch::receipt_ledger(root, receipt) {
            crate::qa_batch::ReceiptLedger::Intact { artifact, .. } => artifact.task_id == task.id && artifact.name == "LEDGER.md",
            crate::qa_batch::ReceiptLedger::Unavailable => {
                peer_copy_missing = true;
                false
            }
            crate::qa_batch::ReceiptLedger::Invalid => false,
        })
        .map(|receipt| receipt.id)
        .collect();
    Ok(Some(EpicPrerequisite { demos, covering, peer_copy_missing }))
}

/// A policy-approved epic rejection is a completed review only when the
/// receipt that covered the prerequisite as its dispatch was minted still
/// covers it, and the verifier did not report stopping there. The outcome
/// recorded at mint stands for this attempt even if child demos change since.
fn held_epic_review(
    root: &std::path::Path, tasks: &dyn cas_store::TaskStore, task: &Task,
    dispatch: &cas_types::VerificationDispatch, declared_stop: bool,
) -> Result<Option<String>, String> {
    let Some(head) = dispatch.repository.as_ref().map(|proof| proof.head_commit.as_str())
        .filter(|_| task.task_type == cas_types::TaskType::Epic)
    else {
        return Ok(None);
    };
    let started = cas_store::review_prerequisite(root, &dispatch.id).map_err(|e| e.to_string())?;
    let now = epic_prerequisite(root, tasks, task, head)?;
    let started_covered = match (&started, &now) {
        (None, None) => return Ok(None),
        (Some(cas_store::ReviewPrerequisite::Covered { receipt_id }), Some(now)) => now.covering.contains(receipt_id),
        (Some(cas_store::ReviewPrerequisite::Covered { .. }), None) => true,
        _ => false,
    };
    let reason = if !started_covered {
        "this review did not start from it"
    } else if declared_stop {
        "the verifier reported stopping at it"
    } else {
        return Ok(None);
    };
    let fresh = match &now {
        Some(now) => format!(
            "A fresh review must start from one batch receipt at {head} covering {} that attests this epic's own unchanged {}/LEDGER.md.{}",
            now.demos.join(", "),
            task.id,
            if now.peer_copy_missing { " A covering peer receipt's ledger is not on this machine yet; sync it before the fresh review." } else { "" },
        ),
        None => "No child demo requires it now; a fresh review evaluates the current children.".to_string(),
    };
    Ok(Some(format!("{OWED_EPIC_EVIDENCE}: {reason}. {fresh}")))
}

/// Per issue, whether this review may block on it. Every finding may when no
/// dispatch is resolved yet; a scope that cannot be read keeps them all
/// (cas-aa157).
fn repair_may_block(core: &CasCore, req: &VerificationAddRequest, dispatch: Option<&VerificationDispatch>,
    issues: &[VerificationIssue]) -> Vec<bool>
{
    let scope = || -> Result<Vec<bool>, String> {
        let Some(dispatch) = dispatch else { return Ok(vec![true; issues.len()]) };
        let task = core.open_task_store().map_err(|e| e.message.to_string())?.get(&req.task_id).map_err(|e| e.to_string())?;
        crate::tools::core::workflow::premerge_verification::review_scope::repair_may_block(core, &task, dispatch, issues)
    };
    scope().unwrap_or_else(|error| {
        tracing::warn!(task_id = %req.task_id, %error, "repair review scope unreadable; every finding may block");
        vec![true; issues.len()]
    })
}

/// Opens every refusal of a rejection that does not say what it checked.
pub const VERDICT_COVERAGE_REQUIRED: &str = "VERDICT_COVERAGE_REQUIRED";

/// The checked areas of a rejection, one `area: result` each. Without them two
/// findings read as a complete review (GH #2969).
fn review_coverage(task: &Task, coverage: Option<&str>) -> Result<String, String> {
    use crate::tools::core::workflow::premerge_verification::review_scope::review_areas;
    let checked: std::collections::BTreeMap<String, String> = serde_json::from_str(coverage.unwrap_or("{}"))
        .map_err(|_| format!("{VERDICT_COVERAGE_REQUIRED}: coverage must be a JSON object of area names to `clean` or `findings`"))?;
    let missing: Vec<_> = review_areas(task).into_iter()
        .filter(|(area, _)| !checked.contains_key(area)).map(|(area, _)| area).collect();
    let unclear: Vec<_> = checked.iter().filter(|(_, result)| !matches!(result.as_str(), "clean" | "findings"))
        .map(|(area, _)| area.as_str()).collect();
    if !missing.is_empty() || !unclear.is_empty() {
        return Err(format!("{VERDICT_COVERAGE_REQUIRED}: a rejection says what was checked. Add coverage, a JSON object giving each area `clean` or `findings`. Missing: [{}]. Neither value: [{}]. Check any area you skipped and report its findings too.",
            missing.join(", "), unclear.join(", ")));
    }
    Ok(checked.iter().map(|(area, result)| format!("{area}: {result}")).collect::<Vec<_>>().join("; "))
}

/// Opens every refusal of a repeat rejection that does not judge the approach.
pub const VERDICT_APPROACH_REQUIRED: &str = "VERDICT_APPROACH_REQUIRED";

/// Both answers a review owes from the second rejection on (cas-1182).
fn review_approach(approach: Option<&str>) -> Result<String, String> {
    let given: serde_json::Value = serde_json::from_str(approach.unwrap_or("{}")).unwrap_or_default();
    let text = |key: &str| given[key].as_str().map(str::trim).filter(|text| !text.is_empty());
    let (stands, why, simplest) = (given["stands"].as_bool(), text("why"), text("simplest"));
    if let (Some(stands), Some(why), Some(simplest)) = (stands, why, simplest) {
        return Ok(crate::tools::core::task::repeat_review::approach_answers(stands, why, simplest));
    }
    let missing: Vec<_> = [("stands (true or false: does the approach stand?)", stands.is_none()), ("why", why.is_none()),
        ("simplest (the simplest version that meets the goal without the rejected risk)", simplest.is_none())]
        .into_iter().filter_map(|(part, missing)| missing.then_some(part)).collect();
    Err(format!("{VERDICT_APPROACH_REQUIRED}: this delivery was rejected before, so a rejection also judges the approach. \
        Add approach, a JSON object with `stands`, `why` and `simplest`. Missing: [{}].", missing.join(", ")))
}

/// Validate and judge a submission. `dispatch` is the exact dispatch the
/// verdict resolves; the repair scope is judged against it (cas-aa157).
pub fn review_content(core: &CasCore, req: &VerificationAddRequest, dispatch: Option<&VerificationDispatch>)
    -> Result<Verification, String>
{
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
    let may_block = repair_may_block(core, req, dispatch, &authored_content.issues);
    let review_status = apply_review_policy(submitted, &mut authored_content, &declared_main, &may_block);
    let known_limits = authored_content.issues.iter().filter(|issue| review_issue_is_known_limit(issue)).count();
    authored_content.sanitize_verifier_authored_content();
    // The dispatch-less call only validates shape; the rejection is judged here.
    if review_status == VerificationStatus::Rejected && let Some(dispatch) = dispatch {
        let task = core.open_task_store().map_err(|e| e.message.to_string())?
            .get(&req.task_id).map_err(|e| e.to_string())?;
        let checked = if core.coverage_unasked { Ok("not asked".into()) } else { review_coverage(&task, req.coverage.as_deref()) };
        let rejected_before = crate::tools::core::task::repeat_review::rejected_before(&core.cas_root, &task.id, &dispatch.id)
            .map_err(|error| error.to_string())?;
        let approach = if rejected_before { review_approach(req.approach.as_deref()) } else { Ok(String::new()) };
        // A verifier gets one correction round, so one refusal names everything missing.
        let (checked, approach) = match (checked, approach) {
            (Ok(checked), Ok(approach)) => (checked, approach),
            (checked, approach) => return Err([checked.err(), approach.err()].into_iter().flatten().collect::<Vec<_>>().join("\n")),
        };
        authored_content.summary = format!("Checked: {checked}\n{approach}{}", authored_content.summary);
    }
    if review_status != submitted {
        authored_content.summary = format!("{review_status} (finding impact policy).\n{}", authored_content.summary);
    }
    if known_limits > 0 {
        authored_content.summary = format!("Known limits: {known_limits} finding(s) recorded without blocking \
            (a narrow tail, or outside the lines a repair changed).\n{}", authored_content.summary);
    }
    if review_status != submitted || known_limits > 0 || review_status == VerificationStatus::Rejected {
        authored_content.sanitize_verifier_authored_content();
    }

    authored_content.status = review_status;
    Ok(authored_content)
}

impl CasCore {
    /// The whole prompt an independent reviewer needs, saved for the caller to run.
    pub fn verification_review_prompt(&self, task_id: Option<&str>) -> Result<CallToolResult, McpError> {
        let refuse = |error: String| Self::error(ErrorCode::INVALID_PARAMS, error);
        let id = task_id.ok_or_else(|| refuse("task_id required for review_prompt".into()))?;
        let task = self.open_task_store()?.get(id).map_err(|error| refuse(error.to_string()))?;
        crate::tools::core::task::repeat_review::refuse_past_limit(&self.cas_root, id)?;
        let prompt = super::premerge_verification::automatic::independent_prompt(self, &task).map_err(refuse)?;
        let path = self.cas_root.join("verification-runs").join(format!("independent-{id}")).join("prompt.txt");
        std::fs::create_dir_all(path.parent().expect("prompt directory"))
            .and_then(|()| std::fs::write(&path, &prompt))
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        let record = super::premerge_verification::automatic::independent_review_id(&self.cas_root, &task).map_err(refuse)?
            .map(|review| format!(" Name this exact delivery with dispatch_id={review}; that prepares and publishes no merge."))
            .unwrap_or_default();
        Ok(Self::success(format!(
            "Independent review prompt for {id}: {}\nIt is the wording for a Claude reviewer; give it unchanged, e.g. `claude -p --allowedTools Read,Grep,Glob,Bash < {}`. It returns the verdict as JSON. Record a rejection with verification action=add, coverage and approach included, before request_changes.{record}",
            path.display(), path.display()
        )))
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
        // The stop declaration is read from the verifier's own words, because
        // sanitizing can replace or redact the line that declares it.
        let declared_stop = req.summary.lines().any(|line| line.trim_start().starts_with(DECLARED_STOP));
        let submitted_summary = {
            let mut content = Verification::new(String::new(), req.task_id.clone());
            content.summary = req.summary.clone();
            content.sanitize_verifier_authored_content();
            content.summary
        };
        // The repair scope is judged once the exact dispatch is resolved below.
        let authored_content = review_content(self, &req, None).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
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
            crate::tools::core::task::repo_context::resolve_repo_context(
                &self.cas_root,
                target,
            )
            .map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message),
                data: None,
            })?;
        }

        // An approval ends the count of failed rounds and a skip lands without one, so a stopped task takes neither.
        if matches!(review_status, VerificationStatus::Approved | VerificationStatus::Skipped) && !task.is_terminal() {
            crate::tools::core::task::repeat_review::refuse_past_limit(&self.cas_root, &task.id)?;
        }
        // cas-b269: refuse verification against an already-closed task so
        // stale post-close guidance cannot restart the verify/re-close loop.
        if crate::tools::core::task::lifecycle::stale_close_guard::is_terminal_closed(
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
                let mut candidate = review_content(self, &req, Some(&dispatch))
                    .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                candidate.set_agent(caller_id.clone());
                candidate.provenance = cas_types::VerificationProvenance::SupervisorDirect;
                candidate.dispatch_id = Some(dispatch_id.to_string());
                candidate.issuer_agent_id = Some(caller_id);
                if let Some(confidence) = req.confidence { candidate.set_confidence(confidence); }
                if req.verification_type.as_deref().is_some_and(|kind| kind.trim().eq_ignore_ascii_case("epic")) {
                    candidate.verification_type = VerificationType::Epic;
                }
                if supervisor_verification_retry_matches(&existing, &candidate, req.duration_ms) {
                    return Ok(Self::success(format!(
                        "Verification {} for task {} (idempotent retry; already closed).\nFull evidence: verification action=show id={}",
                        existing.id, req.task_id, existing.id
                    )));
                }
            }
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    crate::tools::core::task::lifecycle::stale_close_guard::verification_on_closed_message(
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
        let mut unrecorded = None;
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
            if dispatch_id.starts_with(super::premerge_verification::automatic::INDEPENDENT_REVIEW) {
                let dispatch = self.independent_review_dispatch(&task, &caller, &dispatch_id)?;
                let id = dispatch.id.clone();
                // A retry resolves to the dispatch its rejection was recorded on.
                if id == dispatch_id { unrecorded = Some(dispatch); }
                id
            } else {
                dispatch_id
            }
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
        match crate::tools::core::task::lifecycle::stale_close_guard::clear_missing_task_halt(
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
            crate::tools::core::task::lifecycle::stale_close_guard::halt_exempt_for_owned_task(
                task.status,
                crate::tools::core::task::task_assignee_matches_agent(
                    agent_store.as_ref(),
                    task.assignee.as_deref(),
                    &caller,
                ),
            );
        if crate::tools::core::task::lifecycle::stale_close_guard::agent_task_work_halted(
            &caller.metadata,
        ) && !halt_exempt
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    crate::tools::core::task::lifecycle::stale_close_guard::halt_blocks_task_work_message(
                        "verification action=add",
                        crate::tools::core::task::lifecycle::stale_close_guard::halt_prompt_id(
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
            if cas_store::get_verification_for_dispatch(&self.cas_root, &requested_dispatch_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                .is_some_and(|prior| prior.status == VerificationStatus::Error && prior.summary.starts_with(OWED_EPIC_EVIDENCE))
            {
                let ended = cas_store::get_verification_dispatch(&self.cas_root, &requested_dispatch_id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                // gate[G-183 verification]: Replay of an epic review held at owed QA evidence
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-183", format!(
                    "Supervisor-direct verification refused: dispatch {requested_dispatch_id} stopped at owed epic QA evidence and ended; its review cannot be replayed. Start a fresh review: {}",
                    super::premerge_verification::automatic::retry_call(&self.cas_root, &ended),
                ))));
            }
            if unrecorded.is_none() {
                requested_dispatch_id = cas_store::resolve_verification_dispatch_for_add(
                    &self.cas_root, &requested_dispatch_id,
                ).map_err(|_| Self::error(ErrorCode::INVALID_PARAMS,
                    "Supervisor-direct verification rejected: named dispatch is unavailable."))?.id;
            }
        }

        // Legacy task-only verification is authorized against the exact Git
        // worktree snapshot captured when close created this dispatch. A
        // mutation while the verifier is reviewing invalidates only this task's
        // proof cycle; unrelated MCP and other-task work remains available.
        let mut proof_dispatch = match unrecorded.clone() {
            Some(dispatch) => dispatch,
            None => cas_store::get_verification_dispatch(&self.cas_root, &requested_dispatch_id).map_err(
                |_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from("Verification rejected: exact dispatch is unavailable."),
                    data: None,
                },
            )?,
        };
        // cas-aa157: judge the repair scope against the dispatch this verdict resolves.
        let authored_content = review_content(self, &req, Some(&proof_dispatch))
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let status = authored_content.status;
        let receipt_source = proof_dispatch.clone();
        let proof_receipt = receipt_source.receipt()
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        // cas-5c33: the boundary that matters is the delivered commit
        // identity. A branch that moved on to the next task keeps the verdict
        // valid while every delivered commit is still reachable; the moved
        // tree is recorded on the verdict instead of refusing it.
        let mut repository_drift_note: Option<String> = None;
        if let Some(repository) = proof_dispatch.repository.as_ref() {
            match crate::tools::core::task::lifecycle::repository_proof::evaluate_repository_proof(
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

        let evidence_hold = if status == VerificationStatus::Approved
            && VerificationStatus::from_storage(&req.status, None) == VerificationStatus::Rejected
        {
            held_epic_review(&self.cas_root, task_store.as_ref(), &task, &proof_dispatch, declared_stop)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?
        } else {
            None
        };
        let (status, authored_content) = match evidence_hold.as_deref() {
            Some(owed) => {
                let mut held = authored_content;
                held.summary = format!("{owed}\n{submitted_summary}");
                held.sanitize_verifier_authored_content();
                (VerificationStatus::Error, held)
            }
            None => (status, authored_content),
        };
        if unrecorded.is_some() && status != VerificationStatus::Rejected {
            // gate[G-186 verification]: Independent review bound to one parked tip, rejection only
            return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-186", format!(
                "INDEPENDENT_REVIEW_REJECTS_ONLY: an independent review records only a rejection, and this verdict is {status} under the finding impact policy. Nothing was recorded; approval needs the merge candidate's own review.",
            ))));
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
            && agent_store.get(verifier).is_ok_and(|agent| crate::tools::service::agent_liveness::verifier_is_running(&agent))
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
                    // The verdict may have committed while the best-effort
                    // post-commit wake failed. An identical supervisor retry
                    // repairs that wake without recording a second verdict.
                    let hold = if existing.status == VerificationStatus::Rejected {
                        crate::tools::core::task::repeat_review::settle(&self.cas_root, &task.id)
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
                            match crate::tools::core::task::lifecycle::supervisor_push::queue_approved_verification_close_recovery(
                                &self.cas_root,
                                &task,
                                &proof_dispatch,
                            ) {
                                Ok(crate::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::Queued) => "; Supervisor close recovery queued for the exact dispatch".to_string(),
                                Ok(crate::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::NotQueued(reason)) => format!("; no supervisor recovery queued: {reason}"),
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
                            prefix = crate::tools::core::guidance::caller_prefix(),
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
            let conn = cas_store::shared_db::open_writable(&db_path).map_err(|e| McpError {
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
            // The independent rejection's dispatch commits with its verdict, so
            // no pending source-only review is ever left for an approval.
            if let Some(review) = unrecorded.as_ref() {
                let refuse = |error: String| Self::error(ErrorCode::INVALID_PARAMS, format!("Independent rejection refused: {error}"));
                let current = cas_store::SqliteTaskStore::stored_task(&tx, &req.task_id).map_err(|error| refuse(error.to_string()))?;
                let latest = cas_store::get_latest_verification_dispatch_with_conn(&tx, &req.task_id).map_err(|error| refuse(error.to_string()))?;
                if current.updated_at != task.updated_at
                    || latest.is_some_and(|dispatch| dispatch.state != cas_types::VerificationDispatchState::Invalidated)
                {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-186",
                        "INDEPENDENT_REVIEW_STALE: the delivery or its review changed while this verdict was recorded; retry")));
                }
                proof_dispatch = cas_store::create_verification_dispatch_bound_with_conn(
                    &tx, &req.task_id, &caller_id, &caller_id,
                    &cas_types::VerificationProofBoundary {
                        receipt_id: review.receipt_id.clone(), delivery_transaction_id: None, repository: review.repository.clone(),
                    },
                    review.deadline_at, true,
                ).map_err(|error| refuse(error.to_string()))?;
                requested_dispatch_id = proof_dispatch.id.clone();
                verification.dispatch_id = Some(requested_dispatch_id.clone());
            }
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
            if verification.status == VerificationStatus::Error && evidence_hold.is_some() && is_current_dispatch {
                cas_store::end_held_verification_dispatch_with_conn(
                    &tx, &dispatch.id, &caller_id, verification.capability_id.as_deref(), supervisor_direct,
                ).map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?;
                task_row_changed = true;
            } else if verification.status == VerificationStatus::Error {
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
            if let Some(review) = unrecorded.as_ref()
                && let Err(error) = super::premerge_verification::review_scope::record_independent(self, &task, &review.id, &proof_dispatch)
            {
                tracing::warn!(task_id = %task.id, %error, "independent review scope not recorded; an identical retry records it");
            }
            crate::tools::service::mutation_receipt::verification_add_committed(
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
            let _phase = crate::tools::service::mutation_receipt::phase(
                "verification_reclaim_targets",
            );
            crate::factory_review_scratch::reclaim_task_targets(&self.cas_root, &req.task_id).await;
        }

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
            crate::tools::core::task::repeat_review::settle(&self.cas_root, &task.id)
        } else { Ok(None) };
        let repeat_review_held = !matches!(&repeat_hold, Ok(None));
        let evidence_retry = evidence_hold.as_deref().map(|owed| format!(
            "{owed} Dispatch {requested_dispatch_id} ended at this head; start the fresh review when it is ready: retry {}.",
            super::premerge_verification::automatic::retry_call(&self.cas_root, &proof_dispatch)));
        let close_retry = if let Err(error) = &repeat_hold {
            format!("\nVerdict recorded; repeat-review action incomplete: {error}. Repair remains held; retry this exact verdict.")
        } else if let Ok(Some(hold)) = repeat_hold {
            hold.detail
        } else if resume_verifier {
            let current = cas_store::get_verification_dispatch(&self.cas_root, &requested_dispatch_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            self.emit_premerge_review_handoff(&task, &current)?;
            "\nSupervisor answer recorded; verifier continuation scheduled on the same dispatch.".to_string()
        } else if let Some(retry) = &evidence_retry {
            format!("\n{retry}")
        } else if verification.status == VerificationStatus::Error {
            format!("\nReview infrastructure failed; dispatch {} remains pending. Retry the original review request, or its supervisor can record a verdict on this exact dispatch.", requested_dispatch_id)
        } else if candidate.is_some() {
            let _phase = crate::tools::service::mutation_receipt::phase(
                "verification_continuation",
            );
            self.continue_premerge_after_verdict(&proof_dispatch, verification.status).await.unwrap_or_else(|error| format!("\nVerdict recorded; merge continuation unavailable: {}. Retry this exact verdict or worktree_merge.", error.message))
        } else if verification.status == VerificationStatus::SupervisorCall {
            peer_guidance.clone().map(|guidance| format!("\n{guidance}")).unwrap_or_else(|| format!(
                "\nSupervisor decision required. Answer on this dispatch: {}verification action=add task_id={} dispatch_id={} status=approved|rejected summary=\"<answer and final verdict>\" (a rejection also needs coverage). No re-dispatch is needed.",
                crate::tools::core::guidance::caller_prefix(),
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
                use crate::tools::core::task::lifecycle::merge_close::{CassyMergeClose, held_gate};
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
                        let queued = match (
                            held_gate(&cassy_close.receipt(&req.task_id)),
                            crate::qa_batch::task_context(&self.cas_root, &task),
                        ) {
                            (Some(gate), Ok((repo, target))) => match task_store.get(&req.task_id) {
                                Ok(current) => self.return_merged_delivery_for_source_fix(&current, &repo, &target, gate),
                                Err(error) => format!("\nSupervisor close recovery was not queued: {error}."),
                            },
                            (Some(_), Err(error)) => format!("\nSupervisor close recovery was not queued: {error}."),
                            (None, _) => String::new(),
                        };
                        format!("\nNo worker close retry was queued: the gate above is the supervisor's to resolve before this merged delivery can close.{queued}")
                    }
                    CassyMergeClose::NotEligible | CassyMergeClose::Held(_) => match task_store.get(&req.task_id) {
                        Ok(current) => match crate::tools::core::task::lifecycle::supervisor_push::queue_approved_verification_close_recovery(
                            &self.cas_root,
                            &current,
                            &proof_dispatch,
                        ) {
                            Ok(crate::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::Queued) => "\nSupervisor close recovery queued for the exact dispatch; no worker retry is permitted.".to_string(),
                            // cas-7fc3 (GH #1388): name the actual reason instead
                            // of claiming no live worker exists.
                            Ok(crate::tools::core::task::lifecycle::supervisor_push::ApprovedCloseRecovery::NotQueued(reason)) => format!("\nNo supervisor recovery was queued: {reason}. The supervisor owns ordinary task close."),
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
        } else if unrecorded.is_some() {
            format!("\nNo merge was prepared. Return the delivery: {}task action=request_changes id={} reason=\"<repair>\"",
                crate::tools::core::guidance::caller_prefix(), req.task_id)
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
        result.structured_content = if repeat_review_held {
            Some(serde_json::json!({"repeat_review_held": true}))
        } else {
            evidence_retry.map(|retry| serde_json::json!({"evidence_hold": retry}))
        };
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

    /// The boundary an independent rejection of a parked, unmerged delivery
    /// commits with, or the recorded dispatch that already holds one.
    fn independent_review_dispatch(
        &self,
        task: &Task,
        caller: &cas_types::Agent,
        review: &str,
    ) -> Result<VerificationDispatch, McpError> {
        use super::premerge_verification::{automatic, cycle, independent_rejection};
        use crate::tools::core::task::lifecycle::repository_proof::capture_parked_delivery_proof;
        let refuse = |error: String| Self::error(ErrorCode::INVALID_PARAMS,
            crate::gates::tag("G-186", format!("Independent rejection refused: {error}")));
        let parked = automatic::independent_review_id(&self.cas_root, task).map_err(&refuse)?
            .ok_or_else(|| refuse(format!("INDEPENDENT_REVIEW_STALE: task {} is {}, not a parked delivery", task.id, task.status)))?;
        if parked != review {
            return Err(refuse(format!("INDEPENDENT_REVIEW_STALE: {review} reviewed another tip, delivery cycle or context than {parked}; review the parked delivery again")));
        }
        if let Some(latest) = cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
            .map_err(|error| refuse(error.to_string()))?
            .filter(|dispatch| dispatch.state != cas_types::VerificationDispatchState::Invalidated)
        {
            return match independent_rejection(&self.cas_root, task, &latest).map_err(&refuse)? {
                Some(_) => Ok(latest),
                None => Err(refuse(format!("review {} already covers this delivery; record the rejection with that dispatch_id", latest.id))),
            };
        }
        let (repo, target) = crate::qa_batch::task_context(&self.cas_root, task).map_err(&refuse)?;
        self.require_live_unmerged_delivery(task, &repo, &target).map_err(&refuse)?;
        let proof = capture_parked_delivery_proof(&repo, task, Some(&target))
            .map_err(|error| refuse(format!("INDEPENDENT_REVIEW_TIP_MOVED: {error}")))?;
        if Some(&proof.head_commit) != task.deliverables.factory_branch_anchor.as_ref() {
            return Err(refuse(format!("the delivery is already on {target}; record the verdict without a dispatch_id")));
        }
        let boundary = cycle::boundary(&self.cas_root, task, proof).map_err(&refuse)?;
        let mut dispatch = automatic::unrecorded_dispatch(task, parked);
        dispatch.receipt_id = boundary.receipt_id;
        dispatch.repository = boundary.repository;
        dispatch.requester_agent_id = caller.id.clone();
        dispatch.owner_agent_id = caller.id.clone();
        dispatch.deadline_at += chrono::Duration::minutes(10);
        Ok(dispatch)
    }

    /// Origin, not a cached ref, says whether the parked tip is still what was
    /// pushed and whether its target already carries it.
    fn require_live_unmerged_delivery(&self, task: &Task, repo: &std::path::Path, target: &str) -> Result<(), String> {
        let delivered = &task.deliverables;
        let anchor = delivered.factory_branch_anchor.as_deref().ok_or("the delivery has no parked tip")?;
        let git = crate::worktree::GitOperations::new(repo.to_path_buf());
        let local = task.delivery_mode == cas_types::DeliveryMode::LocalMerge;
        let published = if local { None } else {
            git.fetch_merge_target(target).map_err(|error| format!("could not refresh origin/{target}: {error}; retry once origin is reachable"))?
        };
        if delivered.green_merge_commit.is_some() || delivered.delivery_pr_merge_commit.is_some()
            || published.is_some_and(|tip| git.is_ancestor(anchor, &tip))
            || git.target_tip_containing(target, &[anchor]).is_some()
        {
            return Err(format!("INDEPENDENT_REVIEW_MERGED: the delivery is already on {target}; record the verdict without a dispatch_id, or return it with request_changes"));
        }
        if !local && git.has_origin_remote() {
            let branch = delivered.parked_branch.as_deref().ok_or("the delivery has no parked branch")?;
            let live = super::worktree_ops::requested_merge_source_tip(repo, branch, true)
                .map_err(|error| error.message.to_string())?;
            if live.as_deref() != Some(anchor) {
                return Err(format!("INDEPENDENT_REVIEW_TIP_MOVED: origin/{branch} is at {}, not the reviewed {anchor}", live.as_deref().unwrap_or("no commit")));
            }
        }
        Ok(())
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
        if crate::tools::core::task::lifecycle::stale_close_guard::agent_task_work_halted(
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
                    let proof = crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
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
                .ok_or_else(|| refuse("run worktree_merge to prepare the current candidate, then record its exact dispatch_id; an independent rejection needs no merge, use the dispatch_id that verification action=review_prompt returns".into()));
        }
        let context = task
            .deliverables
            .work_target
            .as_ref()
            .map(|target| {
                crate::tools::core::task::repo_context::resolve_repo_context(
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
            None => crate::tools::core::task::lifecycle::repository_proof::capture_parked_delivery_proof(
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
pub fn verification_receipt(mut receipt: String, verification: &Verification, next: &str) -> String {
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
