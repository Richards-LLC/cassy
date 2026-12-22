//! Delivery tips a task returned that a branch must still carry.

/// cas-c730 / GH #1912: reviewed delivery tips a request_changes or merge-conflict
/// return declined, among those `tip` carries. H-40 keeps each reachable from a
/// rewritten branch; the returned task's start names them before proof work.
pub fn returned_delivery_tips(
    git: &crate::worktree::GitOperations,
    task: &cas_types::Task,
    tip: &str,
) -> Vec<String> {
    task.deliverables.declined_factory_anchors().iter()
        .filter(|anchor| git.is_ancestor(anchor, tip))
        .cloned()
        .collect()
}
