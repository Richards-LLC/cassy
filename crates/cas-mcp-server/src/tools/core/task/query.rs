use crate::tools::core::imports::*;

/// Read the persisted delivery source, never infer it from the current checkout.
pub(super) fn recorded_source_readback(task: &Task) -> String {
    let mut output = String::new();
    if let Some(start) = task.deliverables.factory_branch_start.as_ref() {
        output.push_str(&format!(
            "Recorded source branch: {}\nStart base: {}\n",
            start.branch, start.base_sha,
        ));
    }
    if let Some(branch) = task.deliverables.parked_branch.as_ref() {
        output.push_str(&format!("Parked branch: {branch}\n"));
    }
    output
}

fn retain_list_tasks(
    tasks: &mut Vec<Task>,
    filter: &str,
    predicate: impl FnMut(&Task) -> bool,
    exclusions: &mut Vec<String>,
) {
    let before = tasks.len();
    tasks.retain(predicate);
    let removed = before - tasks.len();
    if removed > 0 {
        exclusions.push(format!("{filter}: {removed}"));
    }
}

fn append_list_filter_report(
    output: &mut String,
    exclusions: &[String],
    quarantined: usize,
    foreign: usize,
) {
    if !exclusions.is_empty() {
        output.push_str(&format!(
            "\nFilters excluded (applied in order): {}",
            exclusions.join("; ")
        ));
    }
    if quarantined > 0 {
        output.push_str(&format!("\n{quarantined} quarantined tasks hidden (local quarantine ledger; task show by id remains available)"));
    }
    if let Some(footer) = super::foreign_tasks_hidden_footer(foreign) {
        output.push('\n');
        output.push_str(&footer);
    }
}

/// Records actual excerpt operations, including nested summary fields.
#[derive(Default)]
pub(super) struct ReadClipping {
    pub(super) clipped: bool,
}

impl ReadClipping {
    pub(super) fn excerpt(&mut self, text: &str, budget: usize) -> String {
        self.clipped |= text.len() > budget;
        excerpt(text, budget)
    }
}

fn note_timestamp(note: &str) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(note.get(..18)?, "[%Y-%m-%d %H:%M]").ok()
}

fn task_note_spans(notes: &str) -> impl Iterator<Item = (usize, &str)> {
    // Anchor on the timestamp opener so a trailing blank line in the previous
    // note cannot consume the next note's separator.
    let mut starts = std::iter::once(0)
        .chain(
            notes.match_indices("\n\n[")
                .map(|(offset, _)| offset + 2)
                .filter(|&offset| note_timestamp(&notes[offset..]).is_some()),
        )
        .peekable();
    std::iter::from_fn(move || {
        let start = starts.next()?;
        let end = starts.peek().map_or(notes.len(), |next| next - 2);
        Some((start, &notes[start..end]))
    })
}

/// Keep short history intact; for a large timeline retain the latest proof and
/// checkpoint, each with a byte cursor into the original notes.
/// Saved gate snapshots are left out: the QA summary line carries
/// the current prediction (cas-3a2b). Full reads remain the source of truth,
/// including attached artifact receipts and every snapshot.
pub(super) fn task_show_notes(notes: &str, task_id: &str, clipping: &mut ReadClipping) -> String {
    let mut skipped_snapshot = false;
    let entries: Vec<_> = task_note_spans(notes)
        .map(|(offset, text)| (offset, text.trim_end()))
        .filter(|(_, text)| {
            let snapshot = cas_store::task_note_markers::is_gate_snapshot(text);
            skipped_snapshot |= snapshot;
            !snapshot
        })
        .collect();
    if notes.len() <= 700 && !skipped_snapshot {
        return notes.to_string();
    }
    let kept = entries
        .iter()
        .map(|(_, text)| text.len() + 2)
        .sum::<usize>()
        .saturating_sub(2);
    if kept <= 700 {
        return entries
            .iter()
            .map(|(_, text)| *text)
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    let proof = entries
        .iter()
        .rfind(|(_, text)| text.lines().next().unwrap_or("").contains("PROOF"));
    let last = entries.last();
    let mut result = String::new();
    let header_bytes = format!(
        "Notes for task {}\n{}\n\n",
        task_id,
        "=".repeat(task_id.len() + 15)
    )
    .len();
    for (offset, text) in [proof.filter(|entry| Some(*entry) != last), last]
        .into_iter()
        .flatten()
    {
        result.push_str(&format!(
            "[notes offset={}] {}\n",
            header_bytes + offset,
            clipping.excerpt(text, 100)
        ));
    }
    // The newest published receipt by its own time, not by where the note
    // landed after a sync; a receipt with no time only counts when none has one.
    if let Some(id) = notes
        .lines()
        .filter_map(|line| line.strip_prefix("ARTIFACT_PROOF: "))
        .filter_map(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        .filter_map(|value| {
            let id = value.get("id")?.as_str()?.to_string();
            let at = value
                .get("created_at")
                .and_then(|at| at.as_str())
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
            Some((at, id))
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, id)| id)
    {
        result.push_str(&format!("Latest artifact: {}\n", clipping.excerpt(&id, 80)));
    }
    result.push_str(&format!(
        "History: {} bytes; task notes id={task_id} full=true",
        notes.len()
    ));
    result
}

/// The default read's QA line: counts and live journey/invariant IDs
/// within 160 bytes (cas-3a2b).
fn qa_summary(current: &anyhow::Result<serde_json::Value>) -> String {
    let Ok(impact) = current else {
        return "Current QA impact unavailable; full=true includes the diagnostic.\n".into();
    };
    let count = |field: &str| impact[field].as_array().map_or(0, Vec::len);
    let live: Vec<String> = impact["journeys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|journey| journey["status"] == "live")
        .filter_map(|journey| {
            let id = journey["id"].as_str()?;
            let ids = journey["invariants"].as_array().into_iter().flatten()
                .filter_map(|invariant| invariant["id"].as_str())
                .collect::<Vec<_>>().join(",");
            Some(if ids.is_empty() { id.to_owned() } else { format!("{id}[{ids}]") })
        })
        .collect();
    let line = format!(
        "Current QA impact (full=true for detail): registry present={}, {} unowned, {} journeys, {} live{}{}",
        impact["registry"]["present"],
        count("unowned"),
        count("journeys"),
        live.len(),
        if live.is_empty() { "" } else { ": " },
        live.join(", ")
    );
    format!("{}\n", excerpt(&line, 160))
}

pub(super) fn excerpt(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_string();
    }
    if budget < '…'.len_utf8() {
        return String::new();
    }
    let mut end = budget.saturating_sub(3).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

const DEFAULT_DETAIL_BUDGET: usize = 2_000;
const FULL_SHOW_BUDGET: usize = 16_000;
pub(crate) const TASK_PAGE_MIN_LIMIT: usize = 4;
pub(crate) const TASK_PAGE_LIMIT: usize = 1_600;
const CLIPPED_WARNING: &str = "\nRead clipped instructions before acting.";

fn read_hint(id: &str, action: &str) -> String {
    format!(
        "\nFull: task {action} id={id} full=true\nPage: task {action} id={id} offset=0 limit={TASK_PAGE_LIMIT}"
    )
}

/// Each explicit page is a slice of the full text, including UTF-8 boundaries.
pub(super) fn render_task_page(
    full: &str,
    action: &str,
    read: &TaskReadOptions,
) -> Result<Option<String>, McpError> {
    if read.full {
        return Ok(Some(full.to_string()));
    }
    if read.offset.is_some() || read.limit.is_some() || read.tail {
        let budget = read
            .limit
            .unwrap_or(TASK_PAGE_LIMIT)
            .clamp(TASK_PAGE_MIN_LIMIT, TASK_PAGE_LIMIT);
        let start = if read.tail {
            // The newest bytes; advancing to a boundary keeps the page within budget.
            let mut start = full.len().saturating_sub(budget);
            while !full.is_char_boundary(start) {
                start += 1;
            }
            start
        } else {
            read.offset.unwrap_or(0)
        };
        if start > full.len() || !full.is_char_boundary(start) {
            return Err(CasCore::error(
                ErrorCode::INVALID_PARAMS,
                "offset must be a UTF-8 boundary within the full text; follow next= from the previous page, or pass tail=true for the newest page",
            ));
        }
        let mut end = start.saturating_add(budget).min(full.len());
        while !full.is_char_boundary(end) {
            end -= 1;
        }
        let next = if end == full.len() {
            "end".into()
        } else {
            end.to_string()
        };
        return Ok(Some(format!(
            "Task {action} bytes {start}..{end}/{} next={next}\n\n{}",
            full.len(),
            &full[start..end]
        )));
    }
    Ok(None)
}

/// Full show repeats the text in structuredContent. Count both copies and JSON
/// escapes, but never serialize an obviously oversized history just to measure it.
fn full_task_show(
    mut output: String,
    history: std::ops::Range<usize>,
    task: &Task,
    mut metadata: serde_json::Value,
    raw: bool,
) -> CallToolResult {
    let mut envelope = CasCore::success("");
    metadata["text"] = "".into();
    envelope.structured_content = Some(metadata);
    let overhead = serde_json::to_vec(&envelope).unwrap().len();
    let fits = |text: &str| {
        text.len() <= FULL_SHOW_BUDGET / 2
            && overhead + 2 * (serde_json::to_string(text).unwrap().len() - 2) <= FULL_SHOW_BUDGET
    };
    // Keep instructions and deliverables after the notes visible whenever possible.
    let bytes = output.len();
    if !history.is_empty() && !fits(&output) {
        output.replace_range(history, &format!(
            "\nNotes ({} bytes) are paged. Read task notes id={} offset=0 limit={TASK_PAGE_LIMIT} and follow next=.\n",
            task.notes.len(), task.id,
        ));
    }

    // The remaining fields or the QA metadata alone can exceed the budget.
    if !fits(&output) {
        let qa = if raw { " include_qa_impact=true" } else { "" };
        output = format!(
            "Task show ({bytes} bytes) is paged. Read task show id={} offset=0 limit={TASK_PAGE_LIMIT}{qa} and follow next=.\n{}",
            task.id, excerpt(&output, 1000),
        );
        if !fits(&output) {
            return CasCore::success(format!(
                "{}\nFor raw QA data, page task show with include_qa_impact=true.",
                excerpt(&output, 2000),
            ));
        }
    }
    let mut result = CasCore::success(&output);
    envelope.structured_content.as_mut().unwrap()["text"] = output.into();
    result.structured_content = envelope.structured_content;
    result
}

pub(super) struct TaskReadDetails(Vec<(&'static str, String)>);

impl TaskReadDetails {
    /// Budget the default text, including navigation. Contract fields fit whole
    /// or are named explicitly with a route to their complete values.
    pub(super) fn render(
        &self,
        id: &str,
        action: &str,
        prefix: &str,
        navigation: &str,
        clipped: bool,
        body: impl FnOnce(usize) -> String,
    ) -> String {
        let hint = read_hint(id, action);
        let budget = DEFAULT_DETAIL_BUDGET
            .saturating_sub(hint.len() + navigation.len() + CLIPPED_WARNING.len());
        let mut output = prefix.to_string();
        let mut deferred = Vec::new();
        let field_bytes = |label: &str, value: &str| label.len() + value.len() + 3;
        let fields_size = self
            .0
            .iter()
            .map(|(label, value)| field_bytes(label, value))
            .sum::<usize>();
        let overflow = format!("\nFull values: task show id={id} full=true for ");
        let overflow_page = if action == "notes" {
            format!("Page: task show id={id} offset=0 limit={TASK_PAGE_LIMIT}\n")
        } else {
            String::new()
        };
        let reserve = if output.len() + fields_size > budget {
            overflow.len()
                + overflow_page.len()
                + self
                    .0
                    .iter()
                    .map(|(label, _)| label.len() + 2)
                    .sum::<usize>()
        } else {
            0
        };
        for (label, value) in &self.0 {
            if output.len() + field_bytes(label, value) + reserve <= budget {
                output.push_str(&format!("{label}: {value}\n"));
            } else {
                deferred.push(*label);
            }
        }
        if !deferred.is_empty() {
            output.push_str(&format!(
                "{overflow}{}.\n{overflow_page}",
                deferred.join(", ")
            ));
        }
        let remaining = budget.saturating_sub(output.len());
        let body = body(remaining);
        output.push_str(&excerpt(&body, remaining));
        output.push_str(navigation);
        if clipped || body.len() > remaining || !deferred.is_empty() {
            output.push_str(CLIPPED_WARNING);
        }
        output.push_str(&hint);
        output
    }

    fn value(&self, label: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, value)| value.as_str())
    }
}

pub(super) fn task_execution_state(
    store: &dyn cas_store::TaskStore,
    id: &str,
) -> Result<Option<serde_json::Value>, McpError> {
    store.get_execution_state(id).map_err(|error| {
        CasCore::error(
            ErrorCode::INTERNAL_ERROR,
            format!("Task {id} has unreadable structured execution state: {error}"),
        )
    })
}

fn task_branch(task: &Task) -> &str {
    task.deliverables
        .parked_branch
        .as_deref()
        .or_else(|| {
            task.deliverables
                .factory_branch_start
                .as_ref()
                .map(|start| start.branch.as_str())
        })
        .or(task.branch.as_deref())
        .unwrap_or("(unrecorded)")
}

pub(super) fn task_read_target(
    store: &dyn cas_store::TaskStore,
    task: &Task,
) -> Result<String, McpError> {
    let parent = store.get_parent_epic(&task.id).map_err(|error| {
        CasCore::error(
            ErrorCode::INTERNAL_ERROR,
            format!("Failed to resolve effective task target: {error}"),
        )
    })?;
    Ok(
        super::repo_context::effective_task_work_target(task, parent.as_ref())
            .map(|target| format!("{} @ {}", target.repo_selector, target.target_branch))
            .unwrap_or_else(|| "(none — trunk fallback)".into()),
    )
}

pub(super) fn task_read_state(task: &Task, next: Option<&str>) -> String {
    let next = next.unwrap_or(match task.status {
        TaskStatus::Open if task.assignee.is_none() => "assign an owner, then start",
        TaskStatus::Open => "assigned owner starts the task",
        TaskStatus::InProgress => "continue assigned work; read latest notes",
        TaskStatus::Blocked => "resolve the blocker in latest notes",
        TaskStatus::AwaitingMerge => "supervisor reviews the parked delivery",
        TaskStatus::Closed | TaskStatus::Cancelled => "none (terminal)",
    });
    format!(
        "Status: {}\nAssignee: {}\nNext action: {}\n",
        task.status,
        excerpt(task.assignee.as_deref().unwrap_or("(unassigned)"), 80),
        excerpt(next, 200)
    )
}

pub(super) fn task_scope(task: &Task, clipping: &mut ReadClipping) -> String {
    let risk = task
        .risk
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Execution Note: {}\nDescription: {}\nProof Targets: {}\nRisk: {}\nDoor: {} (recorded only)\n",
        clipping.excerpt(task.execution_note.as_deref().unwrap_or("(none)"), 40),
        clipping.excerpt(&task.description, 100),
        clipping.excerpt(&task.proof_targets.join(", "), 40),
        clipping.excerpt(&risk, 40),
        task.door
            .map(|door| door.to_string())
            .unwrap_or_else(|| "undeclared".into())
    )
}

impl CasCore {
    pub(super) fn task_read_details(
        &self,
        task: &Task,
        target: String,
        state: Option<&serde_json::Value>,
        include_criteria: bool,
    ) -> Result<TaskReadDetails, McpError> {
        let mut fields = Vec::new();
        if let Ok(clashes) = crate::cloud::SyncQueue::open_read_only(&self.cas_root)
            .and_then(|queue| queue.pull_id_collisions(Some(&task.id)))
        {
            fields.extend(clashes.into_iter().map(|(id, other)| {
                ("ID CLASH", format!("links and messages naming {id} may mean another machine's task, {other:?}"))
            }));
        }
        fields.extend([("Branch", task_branch(task).into()), ("Target", target)]);
        if let Some(lease) = self
            .open_agent_store()?
            .get_lease(&task.id)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to read task lease: {error}"),
                )
            })?
            .filter(|lease| lease.is_valid())
        {
            fields.push((
                "Active lease",
                format!(
                    "{} until {} (epoch {})",
                    lease.agent_id,
                    lease.expires_at.to_rfc3339(),
                    lease.epoch
                ),
            ));
        }
        if let Some(refusal) = super::close_refusal::from_state(task, state).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to read close refusal: {error}"),
            )
        })? {
            fields.push((
                "Latest close refusal",
                format!(
                    "{} (next action: {}; operator action required: {})",
                    refusal.code, refusal.next_action, refusal.operator_action_required
                ),
            ));
        }
        if include_criteria {
            fields.push(("Acceptance Criteria", task.acceptance_criteria.clone()));
        }
        if let Some((_, decision)) = task_note_spans(&task.notes)
            .filter_map(|(_, note)| {
                let time = note_timestamp(note)?;
                let body = note.get(18..)?.trim_start();
                (body.starts_with("✅ DECISION ")
                    || body.starts_with("DECISION ")
                    || body.starts_with("DECISION:"))
                .then_some((time, note))
            })
            .max_by_key(|(time, _)| *time)
        {
            fields.push(("Latest decision", decision.into()));
        }
        Ok(TaskReadDetails(fields))
    }

    pub async fn cas_task_show(
        &self,
        Parameters(req): Parameters<TaskShowRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_store = self.open_task_store()?;

        let task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;
        let observed_branch = (task.status == TaskStatus::Open)
            .then(|| crate::pending_delivery::pending_branch(&self.cas_root, task_store.as_ref(), &task))
            .flatten();
        let mut view = std::borrow::Cow::Borrowed(&task);
        if observed_branch.is_some() {
            view.to_mut().status = TaskStatus::AwaitingMerge;
        }

        // Creation notes are historical snapshots. Present fresh task-bound
        // metadata independently, including after a queued checkout changes.
        let current_qa = super::lifecycle::qa_impact::predicted_value(self, &task);
        let qa_summary = qa_summary(&current_qa);
        let mut clipping = ReadClipping::default();
        let mut read_status = String::new();
        let mut batch_summary = String::new();
        let mut delivery_next_action = None;

        let target = task_read_target(task_store.as_ref(), &task)?;
        let state = task_execution_state(task_store.as_ref(), &task.id)?;
        let details = self.task_read_details(&task, target.clone(), state.as_ref(), true)?;
        let project_id = super::current_project_id(&self.cas_root);
        let origin = task
            .origin_project
            .as_deref()
            .unwrap_or("unassigned legacy row");
        let foreign_origin = project_id.is_some()
            && task.origin_project.is_some()
            && !super::task_owned_by_project(&task, &self.cas_root, project_id.as_deref());
        let origin = if foreign_origin {
            format!("{origin} — this task is owned elsewhere")
        } else {
            origin.to_string()
        };

        let mut output = format!(
            "Task: {}\n{}\n\nTitle: {}\nStatus: {:?}\nAssignee: {}\nPriority: P{}\nType: {}\nDepth: {}\nDelivery mode: {}\nOrigin project: {}\nTarget: {}\nBranch: {}\n",
            task.id,
            "=".repeat(task.id.len() + 6),
            task.title,
            view.status,
            task.assignee.as_deref().unwrap_or("(unassigned)"),
            task.priority.0,
            task.task_type,
            task.depth,
            task.delivery_mode,
            origin,
            target,
            task_branch(&task),
        );
        for label in ["ID CLASH", "Active lease", "Latest close refusal"] {
            if let Some(value) = details.value(label) {
                output.push_str(&format!("{label}: {value}\n"));
            }
        }
        let source_readback = recorded_source_readback(&task);
        output.push_str(&source_readback);
        let qa_walk_cadence = task.epic_qa_walk_cadence();
        let qa_walk_summary = qa_walk_cadence
            .map(|cadence| format!("QA walk cadence: {cadence}\n"))
            .unwrap_or_default();
        output.push_str(&qa_walk_summary);
        // cas-ea9c (GH #1005): cited issues attached at assignment.
        if let Some(section) =
            crate::github_issue_attach::cited_issue_section(&self.cas_root, &task)
        {
            output.push_str(&format!("\n{section}\n"));
        }

        // Structured execution state is the compact machine resume surface.
        // Prose notes remain below for human/audit history, but are not needed
        // to reconstruct the current worker position.
        if let Some(mut state) = state {
            if !req.read.include_qa_impact
                && let Some(fields) = state.as_object_mut()
                && fields.remove("qa_impact").is_some()
            {
                output.push_str("\nStored QA impact omitted (include_qa_impact=true to inspect).\n");
            }
            let encoded = serde_json::to_string(&state).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!(
                    "Task {} structured execution state could not be encoded: {error}",
                    task.id
                )),
                data: None,
            })?;
            read_status.push_str(&format!(
                "Structured execution state: {}\n",
                clipping.excerpt(&encoded, 180)
            ));
            output.push_str("\nStructured execution state:\n");
            output.push_str(&encoded);
            output.push('\n');
        }

        match cas_store::get_latest_worker_delivery(&self.cas_root, &task.id) {
            Ok(Some((receipt, transaction))) => {
                let next_action = match transaction.state {
                    cas_types::WorkerDeliveryState::AwaitingVerification => {
                        "capability-bound verifier or registered supervisor verdict"
                    }
                    cas_types::WorkerDeliveryState::AwaitingMerge => {
                        "registered supervisor worktree_merge with this task_id"
                    }
                    cas_types::WorkerDeliveryState::MergeAuthorized => {
                        "registered supervisor retry; Cassy reconciles exact target ancestry"
                    }
                    cas_types::WorkerDeliveryState::Merged
                    | cas_types::WorkerDeliveryState::CloseReady => {
                        "registered supervisor retry to resume the existing close"
                    }
                    cas_types::WorkerDeliveryState::Delivered => "none (delivery complete)",
                    cas_types::WorkerDeliveryState::VerificationFailed => {
                        "worker fixes findings, obtains fresh proof, and submits a new receipt"
                    }
                    cas_types::WorkerDeliveryState::ChangesRequested => {
                        "assigned worker starts a fresh cycle and adds the requested corrective or revert commits"
                    }
                    cas_types::WorkerDeliveryState::Conflict => {
                        "worker resolves conflict explicitly, then submits a new receipt"
                    }
                    cas_types::WorkerDeliveryState::Stale
                    | cas_types::WorkerDeliveryState::RepoMismatch
                    | cas_types::WorkerDeliveryState::TipChanged => {
                        "worker revalidates repository/tips and submits a new receipt"
                    }
                };
                delivery_next_action = Some(next_action);
                read_status.insert_str(
                    0,
                    &format!(
                        "Transactional delivery: {}\nReceipt: {}\nCommit: {}\n",
                        transaction.state, receipt.id, receipt.commit_sha
                    ),
                );
                output.push_str(&format!(
                    "\nTransactional delivery: {}\n  Receipt: {}\n  Commit: {}\n  Next action: {}",
                    transaction.state, receipt.id, receipt.commit_sha, next_action
                ));
                if let Some(artifact_path) = receipt.artifact_path {
                    output.push_str(&format!("\n  Durable artifact: {artifact_path}"));
                }
                if let Some(detail) = transaction.last_error_detail {
                    output.push_str(&format!("\n  Recovery detail: {detail}"));
                }
                output.push('\n');
            }
            Ok(None) => {}
            Err(error) => {
                return Ok(Self::tool_error(format!(
                    "DELIVERY STATE INVALID: task {} has unreadable durable worker-delivery state: {error}. Cassy refuses to infer a plausible state or next action.",
                    task.id
                )));
            }
        }
        if let Ok(rows) = cas_store::delivery_reasons_for_task(&self.cas_root, &task.id)
            && !rows.is_empty()
        {
            let line = format!("Timeline: {}\n", cas_store::format_delivery_timeline(&rows));
            read_status.insert_str(0, &line);
            output.push('\n');
            output.push_str(&line);
        }

        // cas-f146: a supervisor-spawned task-verifier records its verdict on
        // the supervisor's identity, which must name the exact dispatch. Its
        // instructions read the id from this line.
        if let Ok(Some(dispatch)) =
            cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
            && matches!(
                dispatch.state,
                cas_types::VerificationDispatchState::Pending
                    | cas_types::VerificationDispatchState::Claimed
            )
        {
            read_status.insert_str(0, &format!("Verification dispatch: {}\n", dispatch.id));
            output.push_str(&format!(
                "\nVerification dispatch: {} (deadline {})\n",
                dispatch.id,
                dispatch.deadline_at.to_rfc3339()
            ));
        }

        // cas-a844: `awaiting_merge` alone reads as "done, just a formality" —
        // whether that's true depends entirely on whether the parked branch
        // can actually merge cleanly. Surface the distinction explicitly so
        // a conflicted parked task never looks indistinguishable from a
        // clean one queued for the supervisor.
        if let Some(branch) = observed_branch {
            let evidence = format!("Delivery observed on `{branch}`; recorded task status is open.\n");
            read_status.push_str(&evidence);
            output.push_str(&evidence);
            delivery_next_action = Some("review the existing delivery before staffing");
        } else if task.status == TaskStatus::AwaitingMerge {
            if task.deliverables.merge_conflicted {
                read_status.insert_str(0, "MERGE CONFLICT / REWORK REQUIRED\n");
                output.push_str(&format!(
                    "⚠️  MERGE CONFLICT / REWORK REQUIRED — this task is NOT complete. \
                     The parked branch is conflicted or its conflict preflight could \
                     not be evaluated; the assigned worker can `task start` it to \
                     inspect from inside the worker worktree. {}\n",
                    super::audit::merge_recovery_guidance(task.delivery_mode),
                ));
            } else {
                output.push_str(
                    "(mergeable — queued for the supervisor to merge the factory branch)\n",
                );
            }
        }

        if let Some(batch) = task.deliverables.integration_batch.as_ref() {
            batch_summary = format!(
                "{}: {}@{}\n",
                if task.status == TaskStatus::AwaitingMerge {
                    "Staged in integration batch"
                } else {
                    "Integration batch receipt"
                },
                clipping.excerpt(&batch.branch, 60),
                batch.tip
            );

            output.push_str(&format!(
                "{}: {}@{} (base {}, delivery {}, supervisor {})\n",
                if task.status == TaskStatus::AwaitingMerge {
                    "Staged in integration batch"
                } else {
                    "Integration batch receipt"
                },
                batch.branch,
                batch.tip,
                batch.base,
                batch.delivered_head,
                batch.supervisor_id
            ));
        }

        if !task.description.is_empty() {
            output.push_str(&format!("\nDescription:\n{}\n", task.description));
        }

        match &current_qa {
            Ok(impact) => output.push_str(&format!("\nCurrent predicted QA impact:\n{}", super::lifecycle::qa_impact::render(impact))),
            Err(error) => output.push_str(&format!("\nCurrent predicted QA impact unavailable: {error:#}\n")),
        }
        let history_start = output.len();
        if !task.notes.is_empty() {
            let history = cas_store::task_note_markers::gate_notes_for_show(&task.notes, req.read.include_qa_impact);
            output.push_str(&format!("\nNotes (saved history):\n{history}\n"));
        }

        let history_range = history_start..output.len();

        // cas-7d54: surface web-authored comments (read-only mirror, contract
        // §2). Best-effort fetch off the async runtime via spawn_blocking;
        // degrades to nothing when not logged in / no team / offline so it
        // never blocks or fails `task show`.
        if req.read.full || req.read.offset.is_some() || req.read.limit.is_some() || req.read.tail {
            let cas_root = self.cas_root.clone();
            let comment_task_id = req.id.clone();
            let comments = tokio::task::spawn_blocking(move || {
                crate::cloud::comments::fetch_task_comments(&cas_root, &comment_task_id)
            })
            .await
            .unwrap_or_default();
            output.push_str(&crate::cloud::comments::render_comments_section(&comments));
        }

        if !task.design.is_empty() {
            output.push_str(&format!("\nDesign:\n{}\n", task.design));
        }

        if !task.acceptance_criteria.is_empty() {
            output.push_str(&format!(
                "\nAcceptance Criteria:\n{}\n",
                task.acceptance_criteria
            ));
        }

        if !task.demo_statement.is_empty() {
            output.push_str(&format!("\nDemo: {}\n", task.demo_statement));
        }

        if let Some(ref execution_note) = task.execution_note {
            output.push_str(&format!("\nExecution Note: {execution_note}\n"));
        }
        if let Some(dispatch) = task.review_dispatch_id.as_deref() {
            output.push_str(&format!("Review dispatch: {dispatch}\n"));
        }

        if !task.risk.is_empty() {
            let risks = task
                .risk
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            output.push_str(&format!("\nRisk: {}\n", risks.join(", ")));
        } else {
            output.push_str("\nRisk: undeclared\n");
        }
        output.push_str(&format!(
            "Door: {} (recorded only)\n",
            task.door
                .map(|door| door.to_string())
                .unwrap_or_else(|| "undeclared".into())
        ));
        if !task.proof_targets.is_empty() {
            output.push_str(&format!(
                "Proof Targets: {}\n",
                task.proof_targets.join(", ")
            ));
        }

        if !task.labels.is_empty() {
            output.push_str(&format!("\nLabels: {}\n", task.labels.join(", ")));
        }

        output.push_str(&format!(
            "\nCreated: {}\nUpdated: {}",
            task.created_at.format("%Y-%m-%d %H:%M"),
            task.updated_at.format("%Y-%m-%d %H:%M")
        ));

        if let Some(closed) = task.closed_at {
            let label = if task.status == TaskStatus::Cancelled {
                "Cancelled"
            } else {
                "Closed"
            };
            output.push_str(&format!("\n{label}: {}", closed.format("%Y-%m-%d %H:%M")));
        }

        if let Some(outcome) = task.effective_terminal_outcome() {
            match outcome {
                cas_types::TaskTerminalOutcome::Delivered => {
                    output.push_str("\nOutcome: delivered");
                }
                cas_types::TaskTerminalOutcome::EvidenceOnly => {
                    output.push_str(
                        "\nOutcome: successful evidence-only delivery (not for integration)",
                    );
                }
                cas_types::TaskTerminalOutcome::NegativeResult => {
                    output.push_str("\nOutcome: measured negative result (no delivery)");
                }
                cas_types::TaskTerminalOutcome::Decision => {
                    output.push_str("\nOutcome: recorded decision (no delivery)");
                }
                cas_types::TaskTerminalOutcome::Cancelled { superseded_by } => {
                    output.push_str("\nOutcome: cancelled without delivery");
                    if let Some(pointer) = superseded_by {
                        output.push_str(&format!("\nSuperseded by: {pointer}"));
                    }
                }
            }
            if let Some(reason) = task.close_reason.as_deref() {
                output.push_str(&format!("\nTerminal reason: {reason}"));
            }
        }

        // Show deliverables for closed tasks
        if !task.deliverables.is_empty() {
            output.push_str("\n\nDeliverables:");
            if !task.deliverables.files_changed.is_empty() {
                output.push_str(&format!(
                    "\n  Files changed ({}):",
                    task.deliverables.files_changed.len()
                ));
                for file in &task.deliverables.files_changed {
                    output.push_str(&format!("\n    - {file}"));
                }
            }
            if let Some(ref commit) = task.deliverables.commit_hash {
                output.push_str(&format!("\n  Commit: {commit}"));
            }
            if let Some(merge) = task
                .deliverables
                .merge_commit
                .as_ref()
                .or(task.deliverables.green_merge_commit.as_ref())
            {
                output.push_str(&format!("\n  Merge commit: {merge}"));
            }
            if task.deliverables.green_merge_commit.is_some()
                || task.deliverables.merge_ci_admission.is_some()
            {
                read_status.insert_str(
                    0,
                    &format!(
                        "CI admission: {}\n",
                        task.deliverables.effective_merge_ci_admission().label()
                    ),
                );
                output.push_str(&format!(
                    "\n  CI admission: {}",
                    task.deliverables.effective_merge_ci_admission().label()
                ));
            }
        }

        if req.with_deps {
            if let Ok(deps) = task_store.get_dependencies(&req.id) {
                let blocked_by: Vec<String> = deps
                    .iter()
                    .filter(|dep| dep.dep_type == DependencyType::Blocks)
                    .map(|dep| dep.to_id.clone())
                    .collect();
                let requires_start: Vec<String> = deps
                    .iter()
                    .filter(|dep| dep.dep_type == DependencyType::RequiresStart)
                    .map(|dep| dep.to_id.clone())
                    .collect();
                let parent_epics: Vec<String> = deps
                    .iter()
                    .filter(|dep| dep.dep_type == DependencyType::ParentChild)
                    .map(|dep| dep.to_id.clone())
                    .collect();
                let other_outgoing: Vec<String> = deps
                    .iter()
                    .filter(|dep| {
                        dep.dep_type != DependencyType::Blocks
                            && dep.dep_type != DependencyType::ParentChild
                            && dep.dep_type != DependencyType::RequiresStart
                    })
                    .map(|dep| format!("{:?}: {}", dep.dep_type, dep.to_id))
                    .collect();

                let blocking: Vec<String> = task_store
                    .get_dependents(&req.id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|dep| dep.dep_type == DependencyType::Blocks)
                    .map(|dep| dep.from_id)
                    .collect();

                if !blocked_by.is_empty()
                    || !blocking.is_empty()
                    || !parent_epics.is_empty()
                    || !requires_start.is_empty()
                    || !other_outgoing.is_empty()
                {
                    output.push_str("\n\nDependencies:\n");
                }
                if !blocked_by.is_empty() {
                    output.push_str(&format!(
                        "  - Blocked by: {}\n    {}\n",
                        blocked_by.join(", "),
                        super::super::task_extensions::BLOCKED_BY_LIFECYCLE,
                    ));
                }
                if !blocking.is_empty() {
                    output.push_str(&format!(
                        "  - Blocks: {}\n    {}\n",
                        blocking.join(", "),
                        super::super::task_extensions::BLOCKS_LIFECYCLE,
                    ));
                }
                if !requires_start.is_empty() {
                    output.push_str(&format!(
                        "  - Requires start before this task: {}\n",
                        requires_start.join(", ")
                    ));
                }
                if !other_outgoing.is_empty() {
                    for dep in &other_outgoing {
                        output.push_str(&format!("  - {dep}\n"));
                    }
                }

                // Show parent epic (for non-epic tasks)
                if task.task_type != TaskType::Epic {
                    for epic_id in &parent_epics {
                        if let Ok(epic) = task_store.get(epic_id) {
                            output.push_str(&format!("\nEpic: {} - {}\n", epic.id, epic.title));
                        }
                    }
                }
            }

            // Show subtasks (for epics)
            if task.task_type == TaskType::Epic {
                if let Ok(subtasks) = task_store.get_subtasks(&req.id) {
                    if !subtasks.is_empty() {
                        let terminal_count = subtasks.iter().filter(|t| t.is_terminal()).count();
                        let delivered_count =
                            subtasks.iter().filter(|t| t.counts_as_delivered()).count();
                        let cancelled_count = subtasks
                            .iter()
                            .filter(|t| t.status == TaskStatus::Cancelled)
                            .count();
                        output.push_str(&format!(
                            "\n\nSubtasks ({}/{} terminal; {} delivered; {} cancelled):\n",
                            terminal_count,
                            subtasks.len(),
                            delivered_count,
                            cancelled_count
                        ));
                        for subtask in &subtasks {
                            let status_icon = match subtask.status {
                                TaskStatus::Open => "○",
                                TaskStatus::InProgress => "●",
                                TaskStatus::Blocked => "◉",
                                TaskStatus::Closed => "✓",
                                TaskStatus::Cancelled => "⊘",
                                TaskStatus::AwaitingMerge => "⇄",
                            };
                            output.push_str(&format!(
                                "  {} {} [P{}] {}\n",
                                status_icon,
                                subtask.id,
                                subtask.priority.0,
                                if subtask.title.len() > 40 {
                                    truncate_str(&subtask.title, 37)
                                } else {
                                    subtask.title.clone()
                                }
                            ));
                        }
                    }
                }
            }
        }

        // Show worktree info if this task has one or belongs to an epic with one
        if let Some(ref worktree_id) = task.worktree_id {
            // This task (epic) has its own worktree
            if let Ok(wt_store) = self.open_worktree_store() {
                if let Ok(worktree) = wt_store.get(worktree_id) {
                    let status = if worktree.path.exists() {
                        ""
                    } else {
                        " (missing)"
                    };
                    output.push_str(&format!(
                        "\n\n🌳 Worktree:\n   Path: {}{}\n   Branch: {}",
                        worktree.path.display(),
                        status,
                        worktree.branch
                    ));
                }
            }
        } else {
            // Check if this task belongs to a parent epic with a worktree
            if let Ok(deps) = task_store.get_dependencies(&req.id) {
                for dep in deps {
                    if dep.dep_type == crate::types::DependencyType::ParentChild {
                        if let Ok(parent) = task_store.get(&dep.to_id) {
                            if parent.task_type == crate::types::TaskType::Epic {
                                if let Some(ref worktree_id) = parent.worktree_id {
                                    if let Ok(wt_store) = self.open_worktree_store() {
                                        if let Ok(worktree) = wt_store.get(worktree_id) {
                                            let status = if worktree.path.exists() {
                                                ""
                                            } else {
                                                " (missing)"
                                            };
                                            output.push_str(&format!(
                                                "\n\n🌳 Parent Epic Worktree:\n   Epic: [{}] {}\n   Path: {}{}\n   Branch: {}",
                                                parent.id,
                                                parent.title,
                                                worktree.path.display(),
                                                status,
                                                worktree.branch
                                            ));
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if req.read.full {
            let mut structured = match current_qa {
                Ok(mut impact) => {
                    if !req.read.include_qa_impact
                        && let Some(journeys) = impact["journeys"].as_array_mut()
                    {
                        for journey in journeys {
                            if let Some(items) = journey["invariants"].as_array_mut() {
                                for invariant in items {
                                    *invariant = serde_json::json!({"id": invariant["id"]});
                                }
                            }
                            if let Some(fields) = journey.as_object_mut() {
                                fields.retain(|key, _| matches!(key.as_str(), "id" | "status" | "share_pct" | "invariants"));
                            }
                        }
                    }
                    serde_json::json!({"qa_impact": impact})
                },
                Err(error) => serde_json::json!({
                    "qa_impact": null,
                    "qa_impact_error": format!("{error:#}"),
                }),
            };
            if let Some(cadence) = qa_walk_cadence {
                structured["qa_walk_cadence"] = serde_json::json!(cadence);
            }
            return Ok(full_task_show(output, history_range, &task, structured, req.read.include_qa_impact));
        }
        if req.read.include_qa_impact
            && (req.read.offset.is_some() || req.read.limit.is_some() || req.read.tail)
            && let Ok(impact) = current_qa
        {
            output.push_str(&format!("\nCurrent QA impact (JSON):\n{impact}\n"));
        }
        let origin_summary = if foreign_origin {
            format!(
                "{} — this task is owned elsewhere",
                clipping.excerpt(task.origin_project.as_deref().unwrap_or(""), 40)
            )
        } else {
            clipping.excerpt(&origin, 40)
        };
        let header = format!(
            "Task: {} - {}\nOrigin project: {}\nPriority: P{}; Depth: {}; Delivery mode: {}\n",
            task.id,
            clipping.excerpt(&task.title, 60),
            origin_summary,
            task.priority.0,
            task.depth,
            task.delivery_mode,
        );
        // Builtin verifier/epic flows consume Type and Demo from bare show.
        // Name full-only sections so callers cannot silently infer absence.
        let summary = format!(
            "Type: {}\nDemo: {}\n{qa_walk_summary}{qa_summary}Omitted from summary (full=true): Design, Deliverables (files/commit/merge), Dependencies/Epic/Subtasks, Outcome/Terminal reason/Superseded by, worktree.\n{}\n{}{}{}{}\nNotes:\n{}",
            task.task_type,
            clipping.excerpt(&task.demo_statement, 160),
            clipping.excerpt(&header, 400),
            source_readback,
            task_scope(&task, &mut clipping),
            clipping.excerpt(&read_status, 200),
            batch_summary,
            task_show_notes(&task.notes, &task.id, &mut clipping)
        );
        Ok(Self::success(match render_task_page(&output, "show", &req.read)? {
            Some(page) => page,
            None => details.render(
                &task.id,
                "show",
                &task_read_state(&view, delivery_next_action),
                "",
                clipping.clipped,
                |_| summary,
            ),
        }))
    }

    /// List blocked tasks
    pub async fn cas_task_blocked(
        &self,
        Parameters(req): Parameters<TaskReadyBlockedRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_store = self.open_task_store()?;

        // If epic filter specified, get subtasks and filter to blocked ones
        let mut blocked: Vec<(cas_types::Task, Vec<cas_types::Task>)> = if let Some(ref epic_id) =
            req.epic
        {
            let subtask_ids = task_store
                .get_subtasks(epic_id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to get subtasks for epic {epic_id}: {e}")),
                    data: None,
                })?
                .into_iter()
                .map(|task| task.id)
                .collect::<std::collections::HashSet<_>>();
            // list_blocked is the canonical externally-aware view.
            task_store
                .list_blocked()
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to list blocked: {e}")),
                    data: None,
                })?
                .into_iter()
                .filter(|(task, _)| subtask_ids.contains(&task.id))
                .collect()
        } else {
            task_store.list_blocked().map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to list blocked: {e}")),
                data: None,
            })?
        };

        let project_scope = super::ProjectScope::current(&self.cas_root);
        let hidden_foreign = if req.include_foreign {
            0
        } else {
            blocked
                .iter()
                .filter(|(task, _)| !project_scope.shows(task))
                .count()
        };
        if !req.include_foreign {
            blocked.retain(|(task, _)| project_scope.shows(task));
        }

        // Apply sorting to the task field of each tuple. cas-06f9 (GH #104):
        // same defaulting as `ready` — this is the same triage surface, and it
        // carried the identical silent cap.
        let sort_opts = crate::tools::ready_blocked_sort_options(
            req.sort.as_deref(),
            req.sort_order.as_deref(),
        );
        sort_blocked_tasks(&mut blocked, &sort_opts);

        if blocked.is_empty() {
            let msg = if req.epic.is_some() {
                "No blocked tasks in this epic"
            } else {
                "No blocked tasks"
            };
            let mut output = msg.to_string();
            if let Some(footer) = super::foreign_tasks_hidden_footer(hidden_foreign) {
                output.push_str("\n");
                output.push_str(&footer);
            }
            return Ok(Self::success(output));
        }

        let limit = req.limit.unwrap_or(10);
        let total = blocked.len();
        let shown = total.min(limit);
        let mut output =
            crate::tools::truncated_list_header("Blocked tasks", total, shown, &sort_opts);
        for (task, blockers) in blocked.iter().take(limit) {
            let blocker_ids: Vec<_> = blockers.iter().map(|t| t.id.as_str()).collect();
            let external = cas_store::ExternalTaskDependencyStore::open(&self.cas_root)
                .and_then(|store| store.list_blocking_for_task(&task.id))
                .unwrap_or_default();
            let mut rendered_blockers = blocker_ids
                .into_iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            rendered_blockers.extend(external.iter().map(|dependency| {
                format!(
                    "{} [external: {}]",
                    dependency.target_task_id, dependency.resolution_state
                )
            }));
            output.push_str(&format!(
                "- [{}] P{} {} - {}\n  Blocked by: {}\n",
                task.id,
                task.priority.0,
                task.task_type,
                task.title,
                rendered_blockers.join(", ")
            ));
        }
        output.push_str(&crate::tools::truncated_list_footer(total, shown));
        if let Some(footer) = super::foreign_tasks_hidden_footer(hidden_foreign) {
            output.push_str("\n");
            output.push_str(&footer);
        }

        Ok(Self::success(output))
    }

    /// Update a task
    pub async fn cas_task_list(
        &self,
        Parameters(req): Parameters<TaskListRequest>,
    ) -> Result<CallToolResult, McpError> {
        use cas_types::TaskSortOptions;

        let project_hold = cas_store::project_hold::notice(&self.cas_root);
        if req.status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("awaiting_merge"))
            && let Some(ref hold) = project_hold
        {
            return Ok(Self::success(hold.clone()));
        }
        let scope = req.scope.trim().to_ascii_lowercase();
        if scope == "global" {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "Global task scope is unsupported. Tasks belong to the current Cassy project database.",
            ));
        }
        if !matches!(scope.as_str(), "project" | "all") {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "Task scope must be `project` or `all`; global tasks are unsupported.",
            ));
        }
        let project_scope = super::ProjectScope::current(&self.cas_root);
        let project_id = project_scope.project_id();

        let task_store = self.open_task_store()?;

        // Preserve suppression metadata through store wrappers. User filters
        // run before quarantine/origin so each count describes this query.
        let (mut filtered, suppressed) =
            task_store
                .list_with_suppressed(None)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to list: {e}")),
                    data: None,
                })?;
        let suppressed_ids: std::collections::BTreeSet<_> =
            suppressed.iter().map(|task| task.id.clone()).collect();
        filtered.extend(suppressed);
        let mut exclusions = Vec::new();
        if let Some(ref epic_id) = req.epic {
            let subtasks = task_store.get_subtasks(epic_id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get subtasks for epic {epic_id}: {e}")),
                data: None,
            })?;
            let ids: std::collections::BTreeSet<_> = subtasks.iter().map(|task| &task.id).collect();
            retain_list_tasks(
                &mut filtered,
                &format!("epic={epic_id}"),
                |task| ids.contains(&task.id),
                &mut exclusions,
            );
        }
        let mut observed = std::collections::HashSet::new();
        for task in &mut filtered {
            if task.status == TaskStatus::Open
                && !suppressed_ids.contains(&task.id)
                && (req.include_foreign || project_scope.shows(task))
                && crate::pending_delivery::pending_branch(&self.cas_root, task_store.as_ref(), task).is_some()
            {
                task.status = TaskStatus::AwaitingMerge;
                observed.insert(task.id.clone());
            }
        }
        if project_hold.is_some() {
            filtered.retain(|task| task.status != TaskStatus::AwaitingMerge);
        }
        if let Some(ref status) = req.status {
            retain_list_tasks(
                &mut filtered,
                &format!("status={status}"),
                |task| task.status.to_string().contains(&status.to_lowercase()),
                &mut exclusions,
            );
        }
        if let Some(ref label) = req.label {
            retain_list_tasks(
                &mut filtered,
                &format!("label={label}"),
                |task| {
                    task.labels
                        .iter()
                        .any(|value| value.to_lowercase().contains(&label.to_lowercase()))
                },
                &mut exclusions,
            );
        }
        if let Some(ref assignee) = req.assignee {
            retain_list_tasks(
                &mut filtered,
                &format!("assignee={assignee}"),
                |task| {
                    task.assignee.as_ref().is_some_and(|value| {
                        value.to_lowercase().contains(&assignee.to_lowercase())
                    })
                },
                &mut exclusions,
            );
        }
        if let Some(ref task_type) = req.task_type {
            retain_list_tasks(
                &mut filtered,
                &format!("type={task_type}"),
                |task| task.task_type.to_string().eq_ignore_ascii_case(task_type),
                &mut exclusions,
            );
        }
        let before_quarantine = filtered.len();
        filtered.retain(|task| !suppressed_ids.contains(&task.id));
        let hidden_quarantined = before_quarantine - filtered.len();
        let hidden_foreign = if req.include_foreign {
            0
        } else {
            filtered
                .iter()
                .filter(|task| !project_scope.shows(task))
                .count()
        };
        if !req.include_foreign {
            filtered.retain(|task| project_scope.shows(task));
        }

        // Apply sorting
        let sort_opts =
            TaskSortOptions::from_params(req.sort.as_deref(), req.sort_order.as_deref());
        sort_tasks(&mut filtered, &sort_opts);

        let scope_note = if scope == "all" {
            format!(
                "Scope: all (currently equivalent to the current project database `{}`; no multi-project aggregator exists)",
                project_id
                    .as_deref()
                    .unwrap_or("unresolved current project")
            )
        } else {
            format!(
                "Scope: project `{}` (current Cassy database)",
                project_id
                    .as_deref()
                    .unwrap_or("unresolved current project")
            )
        };
        if filtered.is_empty() {
            let mut output = format!("No tasks found matching filters.\n{scope_note}.");
            append_list_filter_report(&mut output, &exclusions, hidden_quarantined, hidden_foreign);
            if let Some(hold) = project_hold {
                output = format!("{hold}\n\n{output}");
            }
            return Ok(Self::success(output));
        }

        let limit = req.limit.unwrap_or(20);
        let mut output = format!(
            "Tasks ({} total, showing {})\n{}:\n\n",
            filtered.len(),
            filtered.len().min(limit),
            scope_note,
        );
        for task in filtered.iter().take(limit) {
            // cas-a844: flag a conflicted awaiting_merge distinctly from a
            // clean one right in the list view, not just on `show`.
            let conflict_marker =
                if task.status == TaskStatus::AwaitingMerge && task.deliverables.merge_conflicted {
                    " [MERGE CONFLICT/REWORK]"
                } else {
                    ""
                };
            let outcome_marker = if observed.contains(&task.id) {
                " [DELIVERY OBSERVED; RECORDED OPEN]"
            } else if task.status == TaskStatus::Cancelled {
                " [NO DELIVERY]"
            } else {
                ""
            };
            output.push_str(&format!(
                "- [{}] {:?}{}{} P{} {} - {}\n",
                task.id,
                task.status,
                conflict_marker,
                outcome_marker,
                task.priority.0,
                task.task_type,
                task.title
            ));
        }

        if filtered.len() > limit {
            output.push_str(&format!("\n... and {} more", filtered.len() - limit));
        }
        append_list_filter_report(&mut output, &exclusions, hidden_quarantined, hidden_foreign);

        if let Some(hold) = project_hold {
            output = format!("{hold}\n\n{output}");
        }
        Ok(Self::success(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list_request() -> TaskListRequest {
        TaskListRequest {
            limit: Some(500),
            scope: "project".into(),
            status: Some("open".into()),
            task_type: None,
            label: None,
            assignee: None,
            epic: None,
            sort: None,
            sort_order: None,
            include_foreign: false,
        }
    }

    fn list_text(result: CallToolResult) -> String {
        let rmcp::model::ContentBlock::Text(text) = &result.content[0] else {
            panic!("task list must return text")
        };
        text.text.clone()
    }

    fn listed_ids(text: &str) -> std::collections::BTreeSet<String> {
        text.lines()
            .filter_map(|line| line.strip_prefix("- ["))
            .map(|line| line.split(']').next().unwrap().to_string())
            .collect()
    }

    /// cas-b885: showing an id that two tasks use names the other task.
    #[tokio::test]
    async fn show_names_the_other_task_parked_under_the_same_id() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let task = cas_types::Task::new("cas-83ff".into(), "Local task".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        let row = r#"{"row":{"title":"Peer task"}}"#;
        queue
            .record_conflict("task", &task.id, row, "local", crate::cloud::PULL_ID_COLLISION, None, None)
            .unwrap();

        let request = serde_json::from_value(serde_json::json!({ "id": task.id })).unwrap();
        let text = list_text(core.cas_task_show(Parameters(request)).await.unwrap());
        assert!(text.contains("Local task") && text.contains("Peer task"), "{text}");
    }

    #[tokio::test]
    async fn cas_4bd8_open_list_accounts_for_quarantined_mixed_rows_and_release() {
        use cas_types::TaskType;
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let store = core.open_task_store().unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        for index in 0..225 {
            let mut task =
                cas_types::Task::new(format!("cas-row{index:03}"), "Mixed fixture".into());
            task.task_type = [
                TaskType::Epic,
                TaskType::Chore,
                TaskType::Task,
                TaskType::Bug,
                TaskType::Feature,
            ][index % 5];
            store
                .create_atomic(&task, &[], (index > 0).then_some("cas-row000"), None)
                .unwrap();
            if index < 30 {
                queue
                    .quarantine_row(
                        crate::cloud::QUARANTINE_TASK,
                        &task.id,
                        "fixture suppression",
                    )
                    .unwrap();
            }
        }
        let conn = rusqlite::Connection::open(&root.join("cas.db")).unwrap();
        let expected = conn
            .prepare("SELECT id FROM tasks WHERE status='open'")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<std::collections::BTreeSet<_>, _>>()
            .unwrap();
        assert_eq!(expected.len(), 225);
        let hidden = queue
            .quarantined_ids(crate::cloud::QUARANTINE_TASK)
            .unwrap();
        let text = list_text(
            core.cas_task_list(Parameters(list_request()))
                .await
                .unwrap(),
        );
        assert_eq!(
            listed_ids(&text),
            expected.difference(&hidden).cloned().collect()
        );

        let mut limited = list_request();
        limited.limit = Some(5);
        let limited_text = list_text(core.cas_task_list(Parameters(limited)).await.unwrap());
        assert_eq!(listed_ids(&limited_text).len(), 5);

        let mut epic_request = list_request();
        epic_request.epic = Some("cas-row000".into());
        let epic_text = list_text(core.cas_task_list(Parameters(epic_request)).await.unwrap());
        assert_eq!(listed_ids(&epic_text), listed_ids(&text));

        assert_eq!(store.get("cas-row007").unwrap().status, TaskStatus::Open);
        assert!(
            queue
                .release_quarantined_row(crate::cloud::QUARANTINE_TASK, "cas-row007")
                .unwrap()
        );
        let text = list_text(
            core.cas_task_list(Parameters(list_request()))
                .await
                .unwrap(),
        );
        assert_eq!(listed_ids(&text).len(), 196);
        assert!(listed_ids(&text).contains("cas-row007"));

        for id in hidden {
            queue
                .release_quarantined_row(crate::cloud::QUARANTINE_TASK, &id)
                .unwrap();
        }
        let text = list_text(
            core.cas_task_list(Parameters(list_request()))
                .await
                .unwrap(),
        );
        assert_eq!(listed_ids(&text), expected);
    }

    #[tokio::test]
    async fn cas_4bd8_filters_count_only_matching_quarantine_and_empty_results() {
        use cas_types::TaskType;
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let store = core.open_task_store().unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        for id in [
            "keep",
            "hidden",
            "hidden-closed",
            "foreign",
            "closed",
            "label",
            "assignee",
            "type",
        ] {
            let mut task = Task::new(format!("cas-{id}"), "Filter fixture".into());
            task.task_type = if id == "type" {
                TaskType::Chore
            } else {
                TaskType::Bug
            };
            task.status = if id.ends_with("closed") {
                TaskStatus::Closed
            } else {
                TaskStatus::Open
            };
            task.labels = vec![
                if id == "label" || id == "closed" {
                    "other"
                } else {
                    "keep"
                }
                .into(),
            ];
            task.assignee = Some(if id == "assignee" { "other" } else { "owner" }.into());
            if id == "foreign" {
                task.origin_project = Some("another-project".into());
            }
            store.add(&task).unwrap();
            if id.starts_with("hidden") {
                queue
                    .quarantine_row(crate::cloud::QUARANTINE_TASK, &task.id, "fixture")
                    .unwrap();
            }
        }
        let mut req = list_request();
        req.label = Some("keep".into());
        req.assignee = Some("owner".into());
        req.task_type = Some("bug".into());
        let text = list_text(core.cas_task_list(Parameters(req)).await.unwrap());
        assert_eq!(
            listed_ids(&text),
            ["cas-keep".to_string()].into_iter().collect()
        );

        let mut req = list_request();
        req.include_foreign = true;
        req.scope = "all".into();
        let text = list_text(core.cas_task_list(Parameters(req)).await.unwrap());
        assert!(listed_ids(&text).contains("cas-foreign"));

        let mut req = list_request();
        req.status = Some("closed".into());
        req.label = Some("keep".into());
        let text = list_text(core.cas_task_list(Parameters(req)).await.unwrap());
        assert!(listed_ids(&text).is_empty());
    }

    #[test]
    fn task_show_notes_leaves_short_history_without_paging_line() {
        let rendered = task_show_notes("first\n\nsecond", "cas-9568", &mut ReadClipping::default());
        assert_eq!(rendered, "first\n\nsecond");
    }

    #[test]
    fn default_read_omits_prediction_snapshots_and_keeps_qa_line_within_160_bytes_cas_3a2b() {
        use cas_store::task_note_markers::{GateKind, gate_snapshot_body};
        let progress = "[2026-12-11 16:14] 📝 PROGRESS cache wired";
        let table = "| J | live | unknown | walk /save on staging |\n".repeat(20);
        let snapshot = gate_snapshot_body(
            GateKind::PredictedImpact,
            &format!("Predicted QA impact (paths named in title, description, design and proof targets; not a delivery diff):\n\n{table}"),
        );
        let notes = format!("{progress}\n\n[2026-12-11 16:15] {snapshot}");
        assert!(notes.len() > 700);
        assert_eq!(task_show_notes(&notes, "cas-3a2b", &mut ReadClipping::default()), progress);

        let journeys: Vec<_> = (0..40)
            .map(|i| serde_json::json!({"id": format!("HUB-J{i}"), "status": "live"}))
            .collect();
        let line = qa_summary(&Ok(serde_json::json!({
            "registry": {"present": true}, "journeys": journeys, "unowned": ["a.rs"]
        })));
        assert!(line.trim_end().len() <= 160, "{line}");
        assert!(line.starts_with("Current QA impact (full=true for detail): registry present=true, 1 unowned, 40 journeys, 40 live: HUB-J0, HUB-J1, "), "{line}");
    }

    #[test]
    fn task_show_notes_preserves_blank_lines_inside_a_note() {
        let notes = "[2026-09-10 12:00] 📝 PROGRESS first paragraph\n\nsecond paragraph\n\n\
[2026-09-10 12:01] 📝 PROGRESS latest";
        let rendered = task_show_notes(notes, "cas-9568", &mut ReadClipping::default());
        assert!(rendered.contains("first paragraph\n\nsecond paragraph"));
        assert!(rendered.contains("latest"));

        // cas-50e0: the artifact named is the newest published, whichever
        // order synced notes arrive in. A receipt with no time never wins.
        let proof = |id: &str, at: Option<&str>| {
            let mut value = serde_json::json!({"id": id});
            if let Some(at) = at {
                value["created_at"] = at.into();
            }
            format!("ARTIFACT_PROOF: {value}")
        };
        let notes = format!(
            "[2026-11-17 13:44] published\n{}\n\n[2026-11-17 13:30] published\n{}\n\n{}\n\n[2026-11-13 08:00] resynced\n{}\n\n[2026-11-17 14:00] {}",
            proof("art-newest", Some("2026-11-17T13:44:00+00:00")),
            proof("art-middle", Some("2026-11-17T13:30:00+00:00")),
            proof("art-untimed", None),
            proof("art-oldest", Some("2026-11-13T08:00:00+00:00")),
            "x".repeat(800),
        );
        let rendered = task_show_notes(&notes, "cas-50e0", &mut ReadClipping::default());
        assert!(rendered.contains("Latest artifact: art-newest\n"), "{rendered}");
        let rendered = task_show_notes(&notes.replace("art-newest", "art-oldest2"), "cas-50e0", &mut ReadClipping::default());
        assert!(rendered.contains("Latest artifact: art-oldest2\n"), "{rendered}");
    }
}
