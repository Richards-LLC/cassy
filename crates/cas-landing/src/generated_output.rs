//! Which delivered paths are generated output, regenerated instead of merged.

/// cas-baf7: committed build output that is regenerated from source, never
/// merged line by line. `hub-web/dist/**` is the Commander bundle; a project
/// may mark any other output `linguist-generated` in `.gitattributes`.
pub fn regenerable_build_artifact(repo_path: &std::path::Path, path: &str) -> bool {
    if path != REFERENCE_HISTORY_LEDGER && crate::qa_pass::is_generated_artifact(path) {
        return true;
    }
    // The attribute files are read once per delivery check, so every commit of
    // one delivery is judged by the same rules.
    let question = ["check-attr", "linguist-generated", "--", path];
    crate::git_evidence::asked_once(repo_path, &question, || {
        crate::git_evidence::git_text(repo_path, &question).ok_or(())
    })
    .is_ok_and(|line| matches!(line.rsplit(": ").next(), Some("set" | "true")))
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
