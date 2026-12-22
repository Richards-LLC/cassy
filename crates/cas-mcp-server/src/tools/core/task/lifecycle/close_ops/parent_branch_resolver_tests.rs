//! cas-7efe: unit tests for the single close-time parent-branch
//! resolution policy, and cas-e093 tests for the success-message
//! ordering that makes the "Closed task" confirmation survive
//! truncation/spilling.
use super::*;

// ── cas-e093: success message ordering ──────────────────────────────────

#[test]
fn success_message_puts_closed_task_line_first() {
    // Even with every optional suffix populated (the worst case that
    // used to spill ~110KB via the diff stat), the confirmation must
    // be the literal first text of the result.
    let msg = format_close_success_message(
        "cas-e093",
        "Bound the close-time diff stat",
        " (verified)",
        " (lease released)",
        "\n🌳 Worktree merged (branch: factory/worker)",
        "\n\n📊 Committed diff stat (vs epic/foo):\n a.txt | 1 +",
        "\n\n🎉 All subtasks complete!",
        "\n\n💡 Consider committing your changes.",
        "\n\n🔓 Auto-unblocked task(s): cas-xyz",
    );
    assert!(
        msg.starts_with("Closed task: cas-e093 - Bound the close-time diff stat"),
        "success confirmation must be first, unconditionally; got: {msg}"
    );
    // Sanity: every suffix is still present, just not first.
    for fragment in [
        "(verified)",
        "lease released",
        "Worktree merged",
        "Committed diff stat",
        "subtasks complete",
        "Consider committing",
        "Auto-unblocked",
    ] {
        assert!(msg.contains(fragment), "must retain {fragment}: {msg}");
    }
}

#[test]
fn success_message_with_all_suffixes_empty_is_just_the_confirmation() {
    let msg = format_close_success_message("cas-1234", "Some task", "", "", "", "", "", "", "");
    assert_eq!(msg, "Closed task: cas-1234 - Some task");
}
