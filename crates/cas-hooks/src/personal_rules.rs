//! Delivers Critical and High personal rules whole without overflowing a hook.
//!
//! A harness replaces a hook string over about 10,000 characters with a file
//! path and a short preview. SessionStart shows long rules cut unless they fit
//! its budget. The next prompts with room then carry the whole rules, once.

use std::path::{Path, PathBuf};

use cas_core::hooks::{HookInput, HookOutput};
use sha2::{Digest, Sha256};

use crate::handlers::handlers_middle::factory_inbox::HOOK_CONTEXT_CAP_CHARS;
use crate::handlers::session_budget::SessionContextAssembler;

const LINE_LIMIT: usize = 200;
const HEADING: &str = "## Personal rules in full\n\nThe session-start list cut these rules short.\n\n";

/// One rule as SessionStart shows it, and whole when that differs.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Rule {
    pub(crate) line: String,
    whole: Option<String>,
}

impl Rule {
    pub(crate) fn new(pattern: &serde_json::Value) -> Self {
        let text = |key: &str, default| pattern.get(key).and_then(|v| v.as_str()).unwrap_or(default);
        let priority = pattern.get("priority").and_then(|v| v.as_u64()).unwrap_or(2);
        let label = match priority {
            0 => "Critical",
            1 => "High",
            2 => "Medium",
            _ => "Low",
        };
        let prefix = format!("- [{}] [P{priority} {label}] ", text("category", "general"));
        // Indented, so a heading inside a rule never starts a section.
        let content = text("content", "").replace('\n', "\n  ");
        let whole = format!("{prefix}{content}");
        if content.len() <= LINE_LIMIT {
            return Self { line: whole, whole: None };
        }
        let call = format!(
            " (rest: `{}pattern action=show id={}`)",
            crate::harness_policy::own_tool_prefix(),
            text("id", ""),
        );
        let preview = cas_core::hooks::context::truncate(&content, LINE_LIMIT.saturating_sub(call.len()));
        Self { line: format!("{prefix}{preview}{call}"), whole: (priority <= 1).then_some(whole) }
    }
}

fn path(cas_root: &Path, session_id: &str) -> PathBuf {
    let key = format!("{:x}", Sha256::digest(session_id));
    cas_root.join("session-pending-rules").join(format!("{key}.json"))
}

fn load(path: &Path) -> Vec<Rule> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Keeps what is still owed. Best effort: a cut rule always names its `pattern` call.
fn store(path: &Path, rules: &[Rule]) {
    if rules.is_empty() {
        let _ = std::fs::remove_file(path);
    } else if let (Some(directory), Ok(json)) = (path.parent(), serde_json::to_vec(rules)) {
        let _ = std::fs::create_dir_all(directory).and_then(|()| std::fs::write(path, json));
    }
}

/// At SessionStart, remembers the cut Critical and High rules for this session.
pub(crate) fn remember(cas_root: &Path, input: &HookInput, mut rules: Vec<Rule>) {
    if input.hook_event_name == "SessionStart" && !input.session_id.trim().is_empty() {
        rules.retain(|rule| rule.whole.is_some());
        store(&path(cas_root, &input.session_id), &rules);
    }
}

/// Shows the rules whole at SessionStart when the full payload stays in budget.
pub(crate) fn expand(assembler: &mut SessionContextAssembler, cas_root: &Path, session_id: &str) {
    let path = path(cas_root, session_id);
    let rules = load(&path);
    let swaps: Vec<_> = rules.iter().filter_map(|rule| Some((rule.line.as_str(), rule.whole.as_deref()?))).collect();
    if !swaps.is_empty() && assembler.replace_if_fits(&swaps) {
        store(&path, &[]);
    }
}

/// Adds each owed rule that fits beside this prompt's own context. The rest wait.
pub(crate) fn attach(output: HookOutput, cas_root: Option<&Path>, session_id: &str) -> HookOutput {
    let Some(path) = cas_root.map(|root| path(root, session_id)) else {
        return output;
    };
    let rules = load(&path);
    if rules.is_empty() {
        return output;
    }
    let mut context = output.user_prompt_context().unwrap_or_default().to_string();
    let mut used = context.chars().count() + HEADING.chars().count() + 2;
    let (mut block, mut waiting) = (String::new(), Vec::new());
    for rule in rules {
        let Some(whole) = &rule.whole else { continue };
        let size = whole.chars().count() + 1;
        if used + size > HOOK_CONTEXT_CAP_CHARS {
            waiting.push(rule);
            continue;
        }
        used += size;
        block.push_str(whole);
        block.push('\n');
    }
    if block.is_empty() {
        return output;
    }
    store(&path, &waiting);
    if !context.is_empty() {
        context.push_str("\n\n");
    }
    HookOutput::with_user_prompt_context(format!("{context}{HEADING}{block}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(root: &Path, budget: usize) -> String {
        let rules: Vec<_> = [("crit", 0), ("high", 1), ("medium", 2)]
            .map(|(id, priority)| {
                let content = format!("{id}\n## {} {id}-end", "x".repeat(4_000));
                Rule::new(&serde_json::json!({"id": id, "priority": priority, "content": content}))
            })
            .into();
        let lines: Vec<_> = rules.iter().map(|rule| rule.line.clone()).collect();
        let input = HookInput {
            session_id: "s".into(),
            hook_event_name: "SessionStart".into(),
            ..HookInput::default()
        };
        remember(root, &input, rules);
        let base = format!("## Personal Patterns\n\n{}\n", lines.join("\n"));
        let mut assembler = SessionContextAssembler::new(base).with_budget(budget);
        expand(&mut assembler, root, "s");
        assembler.render()
    }

    fn prompt(root: &Path, mail: usize) -> String {
        let output = HookOutput::with_user_prompt_context("m".repeat(mail));
        attach(output, Some(root), "s").user_prompt_context().unwrap().to_string()
    }

    #[test]
    fn long_critical_and_high_rules_arrive_whole_once_and_never_overflow() {
        let root = tempfile::tempdir().unwrap();

        let roomy = start(root.path(), 9_216);
        assert!(roomy.contains("crit-end") && roomy.contains("high-end"), "{roomy}");
        assert!(roomy.contains("pattern action=show id=medium`") && !roomy.contains("medium-end"));
        assert_eq!(prompt(root.path(), 1), "m");

        let tight = start(root.path(), 5_000);
        assert!(tight.len() < 1_000 && !tight.contains("-end"), "{tight}");
        for id in ["crit", "high", "medium"] {
            assert!(tight.contains(&format!("pattern action=show id={id}`")), "{tight}");
        }

        assert_eq!(prompt(root.path(), 9_000).len(), 9_000, "mail leaves no room");
        let first = prompt(root.path(), 3_000);
        assert!(first.contains("crit-end") && !first.contains("high-end"));
        assert!(first.chars().count() <= HOOK_CONTEXT_CAP_CHARS);
        assert!(prompt(root.path(), 1).contains("high-end"));
        assert_eq!(prompt(root.path(), 1), "m", "each rule arrives once");
    }
}
