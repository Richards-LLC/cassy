//! cas-25ad: deliveries that merge into a lead-only trunk (G-177) while a
//! peer holds the project crown are the holder's to merge, not this
//! supervisor's.

use std::collections::HashMap;

use super::{MergedCloseBlockedTask, SupervisorActionableState, merged_close_blocked_key};

/// `(task id, delivery branch, live tip)`.
type Row = (String, String, String);

/// `state` for a supervisor beside `holder` (`name@machine`), the peer that
/// holds the project crown. `crown_merges` maps each parked delivery whose
/// effective target is its repository's default branch to that branch. Those
/// rows leave the merge steps and become a
/// [`SupervisorActionableState::CrownMerges`] notice that keeps whatever is
/// still this supervisor's to do as `local`.
pub fn beside_crown(
    state: SupervisorActionableState,
    holder: &str,
    crown_merges: &HashMap<String, String>,
) -> SupervisorActionableState {
    let crowned = |(task, ..): &Row| crown_merges.contains_key(task);
    let (branches, merged_close_blocked) = match state {
        SupervisorActionableState::MergeBranches { branches } if branches.iter().any(crowned) => {
            (branches, Vec::new())
        }
        SupervisorActionableState::MergeQueue { branches, merged_close_blocked }
            if branches.iter().any(crowned) =>
        {
            (branches, merged_close_blocked)
        }
        other => return other,
    };
    let (branches, rest): (Vec<Row>, Vec<Row>) = branches.into_iter().partition(crowned);
    let local = match (rest.is_empty(), merged_close_blocked.is_empty()) {
        (false, false) => Some(SupervisorActionableState::MergeQueue { branches: rest, merged_close_blocked }),
        (false, true) => Some(SupervisorActionableState::MergeBranches { branches: rest }),
        (true, false) => Some(SupervisorActionableState::MergeCloseBlocked { tasks: merged_close_blocked }),
        (true, true) => None,
    };
    let mut trunks: Vec<&str> =
        branches.iter().filter_map(|(task, ..)| crown_merges.get(task).map(String::as_str)).collect();
    trunks.sort_unstable();
    trunks.dedup();
    SupervisorActionableState::CrownMerges {
        holder: holder.to_string(),
        trunk: trunks.join(", "),
        branches,
        local: local.map(Box::new),
    }
}

fn task_ids(branches: &[Row], separator: &str) -> String {
    branches.iter().map(|(task, ..)| task.as_str()).collect::<Vec<_>>().join(separator)
}

/// The step text: what is still this supervisor's first, then whose merge
/// the crowned deliveries are.
pub(super) fn text(
    holder: &str,
    trunk: &str,
    branches: &[Row],
    local: Option<&SupervisorActionableState>,
    tool_prefix: &str,
) -> String {
    let rows = branches
        .iter()
        .map(|(task, branch, tip)| format!("- {task}: {branch} @ {tip}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tasks = task_ids(branches, ", ");
    let notice = format!(
        "Delivery branch(es) wait to merge into {trunk}, which is lead-only (G-177), and {holder} holds the project crown. Do not run worktree_merge into {trunk}: it is refused. Ask the holder to merge: `{tool_prefix}coordination action=message target={holder} summary=\"merge ready\" message=\"{tasks} wait to merge into {trunk}\"`, or ask the operator to bestow the crown to you from Commander:\n{rows}"
    );
    match local {
        Some(local) => format!("{}\n{notice}", local.next_step_text_for(tool_prefix)),
        None => notice,
    }
}

/// A merge this supervisor cannot make is named once per holder and set of
/// deliveries, not every ten minutes; beside a local step that repeats, the
/// notice repeats with it.
pub(super) fn wake_once_key(
    holder: &str,
    branches: &[Row],
    local: Option<&SupervisorActionableState>,
) -> Option<String> {
    let key = format!("crown-merges:{holder}:{}", task_ids(branches, ","));
    match local {
        Some(local) => local.wake_once_key().map(|local| format!("{local}|{key}")),
        None => Some(key),
    }
}

impl SupervisorActionableState {
    /// The deliveries already merged but blocked at close, wherever this
    /// state carries them, including beside a crown notice.
    pub fn merged_close_blocked_tasks(&self) -> Option<&[MergedCloseBlockedTask]> {
        match self {
            Self::MergeCloseBlocked { tasks } | Self::MergeQueue { merged_close_blocked: tasks, .. } => {
                Some(tasks.as_slice())
            }
            Self::CrownMerges { local: Some(local), .. } => local.merged_close_blocked_tasks(),
            _ => None,
        }
    }

    /// Stable dedupe key for merged-but-close-blocked relay rows. The key
    /// intentionally changes only when the task identity/anchor or target ref
    /// changes; unrelated target commits must not
    /// manufacture another close demand for the same merged delivery.
    pub fn merged_close_blocked_relay_key(&self) -> Option<String> {
        self.merged_close_blocked_tasks()
            .filter(|tasks| !tasks.is_empty())
            .map(|tasks| format!("merged-close-blocked:{}", merged_close_blocked_key(tasks)))
    }

    /// Render only the genuinely unmerged portion of a mixed merge queue. A
    /// crown notice stays: its merges are not this supervisor's, but naming
    /// whose they are is part of the step.
    pub fn unmerged_merge_state(&self) -> Option<Self> {
        match self {
            Self::MergeQueue { branches, .. } if !branches.is_empty() => {
                Some(Self::MergeBranches { branches: branches.clone() })
            }
            Self::CrownMerges { holder, trunk, branches, local } => Some(Self::CrownMerges {
                holder: holder.clone(),
                trunk: trunk.clone(),
                branches: branches.clone(),
                local: local.as_deref().and_then(Self::unmerged_merge_state).map(Box::new),
            }),
            _ => None,
        }
    }
}
