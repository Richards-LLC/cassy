//! Task create: parent-blocker, demo-statement and duplicate-overlap admission
//! helpers, and the create entry points that delegate to the create body.
use super::*;

pub(super) fn validate_parent_blockers(epic: Option<&str>, blocked_by: &[String]) -> Result<(), McpError> {
    if let Some(epic) = epic.filter(|epic| blocked_by.iter().any(|id| id == epic)) {
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "Task cannot be both a child of and blocked by the same task ({epic}). \
                Use `blocked_by` for peer tasks only."
            )),
            data: None,
        });
    }
    Ok(())
}

/// Resolve `epic_verification_owner` for a factory-mode epic create (cas-9fff).
///
/// Preference: agent id → display name → session id. Returns `Err` when none
/// resolve so factory epic creation cannot silently leave the owner unset
/// (which would disable both director routing and the close ownership gate).
pub(crate) fn resolve_factory_epic_owner(
    agent_id: Option<String>,
    agent_name: Option<String>,
    session_id: Option<String>,
) -> Result<String, String> {
    // cas-cc74: normalize/trim at the create write boundary so close gating
    // and owner-routed compares never see padded owner strings.
    let trim_nonempty = |s: Option<String>| {
        s.and_then(|v| {
            let t = v.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        })
    };
    trim_nonempty(agent_id)
        .or_else(|| trim_nonempty(agent_name))
        .or_else(|| trim_nonempty(session_id))
        .ok_or_else(|| {
            "Factory epic create requires a resolvable agent identity for \
             epic_verification_owner (Cassy agent id / CAS_AGENT_NAME / CAS_SESSION_ID). \
             Refusing ownerless factory epic (cas-9fff)."
                .to_string()
        })
}

const EPIC_PLANNING_RACE_WINDOW: chrono::Duration = chrono::Duration::minutes(10);
pub(super) const DUPLICATE_TITLE_SIMILARITY_THRESHOLD: f64 = 0.7;
const GENERIC_TITLE_SIMILARITY_THRESHOLD: f64 = 0.95;
const DUPLICATE_DESCRIPTION_SIMILARITY_THRESHOLD: f64 = 0.2;
const MIN_SHARED_DISTINCTIVE_IDENTIFIERS: usize = 2;

// gate[G-130 create]: User-facing task demo statement required
// gate-audit[supervisor_override]: bypass G-130 The create/proposal producer tags an accepted missing-demo waiver.
// gate-audit[is_supervisor]: input Authenticated role; supervisor waiver is tagged G-130 by the accepting create producer.
// gate-audit[accepted_by]: cas_task_create_with_delivery_mode,cas_task_proposal_create_with_delivery_mode
pub(crate) fn validate_demo_statement_requirement(
    task_type: TaskType,
    labels: &[String],
    demo_statement: Option<&str>,
    supervisor_override: bool,
    is_supervisor: bool,
    user_facing_labels: &[String],
) -> Result<(), String> {
    if supervisor_override && !is_supervisor {
        return Err(
            "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true is only available to a registered supervisor."
                .to_string(),
        );
    }

    if supervisor_override
        || task_type == TaskType::Epic
        || !labels.iter().any(|label| {
            user_facing_labels
                .iter()
                .any(|configured| label.trim().eq_ignore_ascii_case(configured.trim()))
        })
    {
        return Ok(());
    }

    if demo_statement
        .map(str::trim)
        .is_some_and(|statement| !statement.is_empty())
    {
        return Ok(());
    }

    let matched_labels = labels
        .iter()
        .filter(|label| {
            user_facing_labels
                .iter()
                .any(|configured| label.trim().eq_ignore_ascii_case(configured.trim()))
        })
        .map(|label| label.trim())
        .collect::<Vec<_>>()
        .join(", ");
    Err(crate::gates::tag("G-130", format!(
        "TASK CREATE REJECTED: label(s) [{matched_labels}] mark this as user-facing, so a non-empty demo_statement is required. Expected shape: \"As a <user>, I <do X> and see <Y>\". Add demo_statement=... or ask a supervisor to use supervisor_override=true."
    )))
}

fn title_terms(title: &str) -> std::collections::HashSet<String> {
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        // Task titles are often short enumerated families (`Task A`, `Task B`,
        // `List task 0`). Unlike memory text, their short tokens can carry the
        // only distinction between legitimate sibling tasks.
        .filter(|term| !term.is_empty())
        .collect()
}

/// A deliberately small, transparent adaptation of memory overlap scoring for
/// task titles. Planning titles are short, so a Jaccard score over normalized
/// terms is less surprising than a search-index score and is stable before the
/// new task has been indexed. A candidate may add wording to an existing title,
/// but cannot replace a title term: `Task A` and `Task B` are siblings, not
/// duplicates, even when their remaining wording is identical.
pub(super) fn title_similarity(left: &str, right: &str) -> f64 {
    let left = title_terms(left);
    let right = title_terms(right);
    if !left.is_subset(&right) && !right.is_subset(&left) {
        return 0.0;
    }
    let union = left.union(&right).count();
    if union == 0 {
        return 0.0;
    }
    left.intersection(&right).count() as f64 / union as f64
}

fn description_terms(description: &str) -> std::collections::HashSet<String> {
    description
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|term| term.len() > 2)
        .collect()
}

fn description_similarity(left: &str, right: &str) -> f64 {
    let left = description_terms(left);
    let right = description_terms(right);
    let union = left.union(&right).count();
    if union == 0 {
        return 0.0;
    }
    left.intersection(&right).count() as f64 / union as f64
}

// Generic planning language is not a code identifier merely because it is
// uppercase, quoted, or joined with a prose slash (GH #1108). Underscores,
// extensions and line numbers remain technical markers; quoted domain names
// such as Inbox/ideas are retained for the GH #679 duplicate contract.
pub(super) fn is_generic_task_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.split(['/', '-']).all(|part| matches!(part,
        "a" | "an" | "the" | "and" | "or" | "not" | "no" | "do" | "does" | "is"
        | "are" | "be" | "been" | "to" | "of" | "for" | "in" | "on" | "with" | "without"
        | "before" | "after" | "all" | "only" | "when" | "then" | "this" | "that"
        | "must" | "should" | "can" | "will" | "use" | "using" | "add" | "remove"
        | "update" | "create" | "publish" | "prepare" | "review" | "report" | "reports"
        | "task" | "tasks" | "release" | "releases" | "note" | "notes" | "test" | "tests"
        | "change" | "changes" | "output" | "input" | "result" | "results" | "status"
        | "file" | "files" | "command" | "commands" | "code" | "service" | "build"
        | "batch" | "done" | "true" | "false" | "none" | "warning" | "warnings"
    ))
}

fn distinctive_identifier_terms(text: &str) -> std::collections::HashSet<String> {
    let mut identifiers = std::collections::HashSet::new();

    let add_quoted = |value: &str, identifiers: &mut std::collections::HashSet<String>| {
        let value = value.trim();
        if value.len() >= 3
            && value
                .chars()
                .all(|character| character.is_alphanumeric() || ".-_/".contains(character))
        {
            identifiers.insert(value.to_string());
        }
    };
    let mut quote = None;
    let mut quoted = String::new();
    for character in text.chars() {
        match quote {
            Some(delimiter) if character == delimiter => {
                add_quoted(&quoted, &mut identifiers);
                quoted.clear();
                quote = None;
            }
            Some(_) => quoted.push(character),
            None if character == '\'' || character == '"' => {
                quote = Some(character);
            }
            None => {}
        }
    }

    for raw in text.split_whitespace() {
        let token = raw
            .trim_matches(|character: char| {
                !character.is_alphanumeric() && !"._/\\:-".contains(character)
            })
            .trim_end_matches(['.', ',', ';', ':']);
        if token.len() < 3 {
            continue;
        }
        let has_path_marker = token.contains('.') || token.contains('/') || token.contains('\\');
        let mut added_file_line_references = false;
        if let Some((file, lines)) = token.split_once(':') {
            let line_numbers = lines.split('/').collect::<Vec<_>>();
            if !file.is_empty()
                && line_numbers
                    .iter()
                    .all(|line| !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()))
            {
                for line in line_numbers {
                    identifiers.insert(format!("{file}:{line}"));
                }
                added_file_line_references = true;
            }
        }
        let has_camel_case = token
            .chars()
            .skip(1)
            .any(|character| character.is_ascii_uppercase());
        let has_snake_case = token.contains('_');
        if !added_file_line_references && (has_path_marker || has_camel_case || has_snake_case) {
            identifiers.insert(token.to_string());
        }
    }

    identifiers.retain(|identifier| !is_generic_task_token(identifier));
    identifiers
}

fn task_similarity(
    title: &str,
    description: &str,
    existing_title: &str,
    existing_description: &str,
) -> Option<(f64, Vec<String>)> {
    let title_score = title_similarity(title, existing_title);
    let candidate_identifiers = distinctive_identifier_terms(description);
    let existing_identifiers = distinctive_identifier_terms(existing_description);
    let mut shared_identifiers = candidate_identifiers
        .into_iter()
        .filter(|candidate| {
            existing_identifiers
                .iter()
                .any(|existing| candidate.eq_ignore_ascii_case(existing))
        })
        .collect::<Vec<_>>();
    shared_identifiers.sort_unstable();
    let candidate_title = title_terms(title);
    let existing_title = title_terms(existing_title);
    let generic_title_overlap = candidate_title.intersection(&existing_title)
        .all(|term| is_generic_task_token(term));
    let title_threshold = if generic_title_overlap && shared_identifiers.is_empty() {
        GENERIC_TITLE_SIMILARITY_THRESHOLD
    } else {
        DUPLICATE_TITLE_SIMILARITY_THRESHOLD
    };
    if title_score >= title_threshold {
        return Some((title_score, shared_identifiers));
    }

    let description_score = description_similarity(description, existing_description);
    if shared_identifiers.len() >= MIN_SHARED_DISTINCTIVE_IDENTIFIERS
        && description_score >= DUPLICATE_DESCRIPTION_SIMILARITY_THRESHOLD
    {
        // Distinctive identifiers are intentionally weighted above generic
        // prose: two shared identifiers plus a modest description overlap are
        // enough to surface a likely twin, while common wording alone is not.
        let identifier_score = (shared_identifiers.len().min(4) as f64) / 4.0;
        let score = (description_score * 0.4 + identifier_score * 0.6).min(1.0);
        return Some((score, shared_identifiers));
    }

    None
}

/// One open task that overlaps a task being created.
pub(super) type SimilarTask = (String, String, f64, Vec<String>);

fn normalize_task_scope(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// The overlap checks for a new task, split by whether they may block it.
#[derive(Debug, Default)]
pub(super) struct OpenTaskOverlap {
    /// The best-scoring overlap that requires confirmation, including exact
    /// duplicates among siblings.
    pub(super) blocking: Option<SimilarTask>,
    /// The best-scoring overlap with a sibling under the same epic. Children
    /// of one epic naturally share its identifiers, so this only warns.
    pub(super) sibling: Option<SimilarTask>,
}

/// Compare a new task with every open task (cas-60e3, GH #1006 item 2).
///
/// A child created with `epic=X` naturally repeats X's identifiers, so X is
/// never a duplicate candidate for its own child. X's other children are still
/// compared, but a match among them only warns.
/// Epic creates exclude epic candidates here: the project-wide epic matcher
/// already owns those, while feature/task/bug candidates still need this gate.
pub(super) fn open_task_similarity(
    task_store: &dyn cas_store::TaskStore,
    title: &str,
    description: &str,
    epic_id: Option<&str>,
    exclude_epics: bool,
) -> Result<OpenTaskOverlap, String> {
    let siblings: std::collections::HashSet<String> = match epic_id {
        Some(epic) => task_store
            .get_dependents(epic)
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|dependency| dependency.dep_type == crate::types::DependencyType::ParentChild)
            .map(|dependency| dependency.from_id)
            .collect(),
        None => std::collections::HashSet::new(),
    };
    let tasks = task_store.list(None).map_err(|error| error.to_string())?;
    let sibling_descriptions: Vec<_> = tasks.iter()
        .filter(|task| siblings.contains(&task.id)
            && !matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled))
        .map(|task| task.description.as_str())
        .collect();
    let epic_description = tasks.iter().find(|task| epic_id == Some(task.id.as_str()))
        .map(|task| task.description.as_str()).unwrap_or_default();
    let common_blocks: std::collections::HashSet<String> = description.split("\n\n")
        .map(str::trim)
        .filter(|block| block.lines().filter(|line| !line.trim().is_empty()).count() >= 2
            && (epic_description.split("\n\n").any(|paragraph| paragraph.trim() == *block)
                || sibling_descriptions.iter().all(|description| {
                    description.split("\n\n").any(|paragraph| paragraph.trim() == *block)
                })))
        .map(str::to_string)
        .collect();
    let mut overlap = OpenTaskOverlap::default();
    for task in tasks {
        if matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled)
            || epic_id == Some(task.id.as_str())
            || (exclude_epics && task.task_type == TaskType::Epic)
        {
            continue;
        }
        // Siblings often repeat one mandatory safety/build block. Discount
        // multiline paragraphs shared by every open sibling or declared by the
        // epic, only when both briefs retain scope outside them. A block shared
        // by just a pair remains scope, as do identical full briefs and titles.
        let (candidate_scope, existing_scope) = if siblings.contains(&task.id) {
            let candidate_blocks: Vec<_> = description.split("\n\n").map(str::trim).collect();
            let existing_blocks: Vec<_> = task.description.split("\n\n").map(str::trim).collect();
            let candidate = candidate_blocks.into_iter()
                .filter(|block| !common_blocks.contains(*block)).collect::<Vec<_>>().join("\n\n");
            let existing = existing_blocks.into_iter()
                .filter(|block| !common_blocks.contains(*block)).collect::<Vec<_>>().join("\n\n");
            if !candidate.trim().is_empty() && !existing.trim().is_empty() {
                (candidate, existing)
            } else {
                (description.to_string(), task.description.clone())
            }
        } else {
            (description.to_string(), task.description.clone())
        };
        let Some((score, identifiers)) =
            task_similarity(title, &candidate_scope, &task.title, &existing_scope)
        else {
            continue;
        };
        let identical_scope = normalize_task_scope(&task.title) == normalize_task_scope(title)
            && normalize_task_scope(&task.description) == normalize_task_scope(description);
        let slot = if siblings.contains(&task.id) && !identical_scope {
            &mut overlap.sibling
        } else {
            &mut overlap.blocking
        };
        if slot.as_ref().is_none_or(|best| score > best.2) {
            *slot = Some((task.id, task.title, score, identifiers));
        }
    }
    Ok(overlap)
}

/// Describe an overlap in the shared warning format.
pub(super) fn overlap_description(existing: &SimilarTask) -> (String, &'static str) {
    let (_, _, _, identifiers) = existing;
    let identifier_note = if identifiers.is_empty() {
        String::new()
    } else {
        format!("; overlapping identifiers: {}", identifiers.join(", "))
    };
    let overlap_subject = if identifiers.is_empty() {
        "title"
    } else {
        "task"
    };
    (identifier_note, overlap_subject)
}

pub(super) fn recent_other_epic_planner(
    task_store: &dyn cas_store::TaskStore,
    epic_id: &str,
    creator: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(String, chrono::DateTime<chrono::Utc>)>, String> {
    let recent = task_store
        .get_dependents(epic_id)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|dependency| dependency.dep_type == crate::types::DependencyType::ParentChild)
        .filter_map(|dependency| {
            let planner = dependency.created_by?;
            // Legacy transport tags contain no actor identity and cannot prove
            // that a different supervisor planned these children.
            (planner != "mcp"
                && planner != creator
                && dependency.created_at >= now - EPIC_PLANNING_RACE_WINDOW)
                .then_some((planner, dependency.created_at))
        })
        .max_by_key(|(_, created_at)| *created_at);
    Ok(recent)
}

impl CasCore {
    /// One binding is inherited as a unit. A held/expired task is not active
    /// filing context, and multiple live tasks must agree before we default.
    pub(super) fn active_task_create_binding(
        &self,
        task_store: &dyn cas_store::TaskStore,
        agent_id: &str,
    ) -> Result<Option<(String, Option<String>, Option<cas_types::WorkTarget>)>, McpError> {
        let agents = self.open_agent_store()?;
        let inspect_error = |error: cas_store::StoreError| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to inspect active task binding: {error}")),
            data: None,
        };
        let mut leases = agents.list_agent_leases(agent_id).map_err(inspect_error)?;
        leases.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let mut binding: Option<(String, Option<String>, Option<cas_types::WorkTarget>)> = None;
        for lease in leases.into_iter().filter(|lease| lease.is_valid()) {
            let task = match task_store.get(&lease.task_id) {
                Ok(task) => task,
                Err(cas_store::StoreError::TaskNotFound(_)) => continue,
                Err(error) => return Err(inspect_error(error)),
            };
            if task.status != TaskStatus::InProgress {
                continue;
            }
            let (epic, target) = if task.task_type == TaskType::Epic {
                // A Standard caller also leases the epic when starting a child.
                // Compare that lease using the same live lane a child inherits,
                // rather than the epic's own PR/base target.
                let target = super::super::repo_context::inherited_work_target_from_epic(&task);
                (Some(task.id.clone()), target)
            } else {
                let epic = task_store
                    .get_parent_epic(&task.id)
                    .map_err(inspect_error)?
                    .map(|t| t.id);
                (epic, task.deliverables.work_target)
            };
            if let Some((_, previous_epic, previous_target)) = &binding {
                if previous_epic != &epic || previous_target != &target {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "Active tasks have different epic or target bindings. Retry {tool_prefix}task action=create with an explicit epic, target_repo or target_branch; epic=\"\" creates a standalone task.",
                            tool_prefix = crate::tools::core::guidance::caller_prefix(),
                        )),
                        data: None,
                    });
                }
            } else {
                binding = Some((task.id, epic, target));
            }
        }
        Ok(binding)
    }

    pub async fn cas_task_create(
        &self,
        Parameters(req): Parameters<TaskCreateRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_create_with_delivery_mode(req, None, None, false, None)
            .await
    }

    /// cas-fd0a: only tests create with an explicit target since the
    /// integration-sweep task fan-out (`factory sweep_tasks`) was retired.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn cas_task_create_with_target(
        &self,
        req: TaskCreateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        confirm_warning: bool,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_create_with_delivery_mode(
            req,
            target_repo,
            target_branch,
            confirm_warning,
            None,
        )
        .await
    }
}
