//! Which delivered paths are generated output, regenerated instead of merged.

/// cas-baf7: committed build output that is regenerated from source, never
/// merged line by line. `hub-web/dist/**` is the Commander bundle; a project
/// may mark any other output `linguist-generated` in `.gitattributes`.
pub fn regenerable_build_artifact(repo_path: &std::path::Path, path: &str) -> bool {
    if path != REFERENCE_HISTORY_LEDGER && crate::qa_pass::is_generated_artifact(path) {
        return true;
    }
    crate::bounded_process::Command::new("git")
        .args(["check-attr", "linguist-generated", "--", path])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| {
            let line = String::from_utf8_lossy(&output.stdout);
            matches!(line.trim().rsplit(": ").next(), Some("set" | "true"))
        })
}

/// cas-2ea6: the builtin reference-history ledger and its generator.
pub const REFERENCE_HISTORY_LEDGER: &str = "cas-cli/src/builtins/reference-history.json";

/// Release-generated outputs cannot establish that a delivery's source was
/// reverted (cas-895d3). Folded fragments retain their existing blob proof.
pub fn release_generated_output(repo: &std::path::Path, path: &str) -> bool {
    matches!(path, ".claude/CODEMAP.md" | "docs/PRODUCT_OVERVIEW.md" | "docs/qa/journeys.yaml"
        | "CHANGELOG.md" | REFERENCE_HISTORY_LEDGER)
        || regenerable_build_artifact(repo, path)
}
