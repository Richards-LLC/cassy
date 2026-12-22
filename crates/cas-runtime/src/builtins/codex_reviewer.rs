/// Shared reviewer instructions in the wording Codex reviewers keep. The
/// first-review wording that helps Claude found fewer listed defects on Codex,
/// so only the passages that differ are stored for it (cas-416f).
pub fn codex_reviewer_text(shared: &str) -> String {
    #[derive(serde::Deserialize)]
    struct Wording {
        /// A line starting with the key is replaced whole.
        lines: std::collections::BTreeMap<String, String>,
        text: std::collections::BTreeMap<String, String>,
    }
    let wording: Wording = serde_json::from_str(include_str!(
        "../../../../cas-cli/src/builtins/agents/task-verifier.codex-wording.json"
    ))
    .expect("shipped Codex reviewer wording");
    let lines: String = shared
        .split_inclusive('\n')
        .map(|line| {
            wording.lines.iter().find(|(anchor, _)| line.starts_with(anchor.as_str()))
                .map_or(line, |(_, codex)| codex.as_str())
        })
        .collect();
    wording.text.iter().fold(lines, |text, (shared, codex)| text.replace(shared, codex))
}
