/// The shared reviewer texts, one pair per prompt mode. The wording file names
/// them in kebab case.
#[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewerText {
    CriteriaVerifier,
    CriteriaEvidenceGate,
    FullVerifier,
    FullEvidenceGate,
}

impl std::fmt::Display for ReviewerText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        serde::Serialize::serialize(self, f)
    }
}

#[derive(serde::Deserialize)]
struct Replacement {
    /// The shared texts this key must match.
    texts: Vec<ReviewerText>,
    codex: String,
}

#[derive(serde::Deserialize)]
struct Wording {
    /// A line starting with the key is replaced whole.
    lines: std::collections::BTreeMap<String, Replacement>,
    text: std::collections::BTreeMap<String, Replacement>,
}

fn wording() -> Wording {
    serde_json::from_str(include_str!(
        "../../../../cas-cli/src/builtins/agents/task-verifier.codex-wording.json"
    ))
    .expect("shipped Codex reviewer wording")
}

/// Shared reviewer instructions in the wording Codex reviewers keep. The
/// first-review wording that helps Claude found fewer listed defects on Codex,
/// so only the passages that differ are stored for it (cas-416f). A key that no
/// longer matches a text it names is an error, never Claude's wording (cas-e5d3).
/// `scripts/gen-builtin-reference-history.sh` mirrors these rules and the message.
pub fn codex_reviewer_text(text: ReviewerText, shared: &str) -> Result<String, String> {
    let check = |key: &str, rule: &Replacement, matched: bool| {
        if matched || !rule.texts.contains(&text) {
            return Ok(());
        }
        Err(format!("Codex wording key \"{key}\" no longer matches the {text} text; update task-verifier.codex-wording.json"))
    };
    let wording = wording();
    let mut body = shared.to_owned();
    for (key, rule) in &wording.lines {
        check(key, rule, body.lines().any(|line| line.starts_with(key.as_str())))?;
        body = body
            .split_inclusive('\n')
            .map(|line| if line.starts_with(key.as_str()) { rule.codex.as_str() } else { line })
            .collect();
    }
    for (key, rule) in &wording.text {
        check(key, rule, body.contains(key.as_str()))?;
        body = body.replace(key, &rule.codex);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = include_str!("../../../../cas-cli/src/builtins/agents/task-verifier.body.md");

    /// cas-e5d3: rewording a shared line left Codex with Claude's new wording
    /// and no error. Every key must match each text it names, and the reader and
    /// the generator refuse a missed one with the same message.
    #[test]
    fn a_codex_wording_key_that_stops_matching_is_refused_by_name_cas_e5d3() {
        for (text, shared) in [
            (ReviewerText::CriteriaVerifier, BODY),
            (ReviewerText::CriteriaEvidenceGate, include_str!("../../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verifier-evidence-gate.md")),
            (ReviewerText::FullVerifier, include_str!("../../../cas-mcp-server/src/tools/core/workflow/premerge_verification/full_prompt/task-verifier.body.md")),
            (ReviewerText::FullEvidenceGate, include_str!("../../../cas-mcp-server/src/tools/core/workflow/premerge_verification/full_prompt/verifier-evidence-gate.md")),
        ] {
            codex_reviewer_text(text, shared).unwrap();
            let Wording { lines, text: passages } = wording();
            for (key, _) in lines.iter().chain(&passages).filter(|(_, rule)| rule.texts.contains(&text)) {
                let refusal = codex_reviewer_text(text, &shared.replace(key, "Reworded")).unwrap_err();
                assert!(refusal.contains(key) && refusal.contains(&text.to_string()), "{refusal}");
            }
        }

        let reworded = BODY.replace("- Test coverage is advice", "- Coverage of tests is advice");
        let repo = tempfile::tempdir().unwrap();
        let agents = repo.path().join("cas-cli/src/builtins/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("task-verifier.body.md"), &reworded).unwrap();
        std::fs::write(
            agents.join("task-verifier.codex-wording.json"),
            include_str!("../../../../cas-cli/src/builtins/agents/task-verifier.codex-wording.json"),
        )
        .unwrap();
        std::fs::write(repo.path().join("generate.sh"), include_str!("../../../../scripts/gen-builtin-reference-history.sh")).unwrap();
        let run = crate::bounded_process::Command::new("bash")
            .args(["-c", "git init -q . && exec bash generate.sh"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(!run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stderr).trim(),
            codex_reviewer_text(ReviewerText::CriteriaVerifier, &reworded).unwrap_err()
        );
        assert!(!repo.path().join("cas-cli/src/builtins/codex/agents/task-verifier.toml").exists());
    }
}
