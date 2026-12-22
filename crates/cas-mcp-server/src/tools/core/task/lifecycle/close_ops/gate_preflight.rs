//! Gate preflight: what close will check, listed at task start, and every park
//! refusal in one reply. Most close bounces were computable before close, and a
//! gate that stops at its first failure costs one attempt per failure.
use super::*;
use crate::config::{QaMode, RegistryEnforcement};

/// Per-task PRODUCT_OVERVIEW fragments that release prep compiles (cas-4b33).
const OVERVIEW_FRAGMENT_DIR: &str = "docs/product-overview.d";

/// Whether the task's title or description asks to refresh CODEMAP or
/// PRODUCT_OVERVIEW. C-42 (`scripts/doc-fragments.py`) applies the same rule
/// to a lane's commit messages, so the two agree on what a refresh lane is: the
/// first line matches a refresh, once clauses matching the second, a negation
/// such as "do not regenerate CODEMAP", are removed.
fn refreshes_generated_docs(task: &Task) -> bool {
    let mut rule = include_str!("../../../../../../../../scripts/generated-docs-refresh.re")
        .lines()
        .filter_map(|line| regex::RegexBuilder::new(line).case_insensitive(true).build().ok());
    let (Some(refresh), Some(negated)) = (rule.next(), rule.next()) else {
        return false;
    };
    [&task.title, &task.description].into_iter().any(|text| refresh.is_match(&negated.replace_all(text, "")))
}

/// One reply for every refusal of a park attempt. A lone refusal keeps its own
/// text, which workers and the classifiers that count bounces already read.
// gate-audit[forward]: G-55 Renders already-tagged policy refusals; no independent check or acceptor.
pub fn park_reply(mut refusals: Vec<String>) -> String {
    refusals.dedup();
    if let Some(receipt) = crate::tools::service::mutation_receipt::current()
        .filter(|receipt| receipt.tool() == "task" && receipt.action() == "close")
    {
        let mut summary = String::from("refused:");
        // Upkeep may group multiple headings in one collected refusal.
        for gate in refusals.iter().flat_map(|refusal| refusal.split("\n\n⚠️ ")) {
            summary.push_str("\n- ");
            summary.push_str(&compact_gate(gate));
        }
        let _ = receipt.park_refusal_summary.set(summary);
    }
    if refusals.len() == 1 {
        return refusals.remove(0);
    }
    format!(
        "PARK REFUSED: more than one close gate failed, and every failure is listed below. Fix them all, then retry close.\n\n{}",
        refusals.join("\n\n")
    )
}

fn compact_gate(mut gate: &str) -> String {
    // Trailing `[CODE]` gate tokens are not the remedy paragraph.
    while let Some((body, last)) = gate.trim_end().rsplit_once("\n\n")
        && last.starts_with('[')
        && last.ends_with(']')
        && crate::gates::find(&last[1..last.len() - 1]).is_some()
    {
        gate = body;
    }
    let heading = gate.trim_start_matches("⚠️ ").lines().next().unwrap_or_default();
    let (code, inline) = heading.split_once(": ").unwrap_or((heading, ""));
    // Prefer an explicit remedy over measured facts, which can be much longer.
    let action = gate.split_once("\n\nNext: ")
        .map(|(_, next)| next.split("\n\n").next().unwrap_or_default())
        .or_else(|| gate.rsplit_once("\n\n").map(|(_, last)| last))
        .unwrap_or(inline);
    let code = crate::tools::truncate_str(code, 96);
    if action.is_empty() {
        return code;
    }
    let action = action.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{code}: {}", crate::tools::truncate_str(&action, 320))
}

/// A prerequisite failure stops dependent checks, retaining every refusal
/// already measured. With no earlier failure the existing message is unchanged.
pub(super) fn refusal_reply(mut refusals: Vec<String>, refusal: impl Into<String>) -> String {
    refusals.push(refusal.into());
    park_reply(refusals)
}

pub fn is_merge_handoff(refusal: &str) -> bool {
    refusal.trim_start_matches("⚠️").trim_start().starts_with("MERGE REQUIRED")
}

/// Start-advisory lines the brief start response cuts when it would not fit,
/// lowest value first. Each restates the launch brief or is reported again at
/// park; START CONTEXT keeps them all.
const CUT_FIRST: [(&str, &str); 4] = [
    ("🧪 ", "test principle"),
    ("- Proof: ", "Proof"),
    ("- Dead code: ", "Dead code"),
    ("- Close reason: ", "Close reason"),
];

const CLOSE_CHECKS: &str = "📋 Close checks";

/// `text` without its last close-check line, or without the heading once no
/// line is left, and the label the cut is named by.
fn cut_last_check(text: &str) -> Option<(String, String)> {
    let heading = text.find(CLOSE_CHECKS)?;
    let start = text[heading..].rfind("\n- ").map_or(heading, |at| heading + at + 1);
    let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    let line = text[start..end].trim_start_matches("- ");
    let label = line.split([':', '(']).next().unwrap_or(line).trim();
    let cut_from = if start > heading { start - 1 } else { start };
    Some((format!("{}{}", &text[..cut_from], &text[end..]), crate::tools::truncate_str(label, 40)))
}

/// `advisory` within `limit` bytes, with every cut named. The named lines go
/// first, then every other close check from the last up. The warnings ahead of
/// them stay whole; `None` when they alone do not fit.
pub fn cut_to_fit(advisory: &str, limit: usize) -> Option<String> {
    let mut text = advisory.to_string();
    let mut cut: Vec<String> = Vec::new();
    let mut named = CUT_FIRST.iter();
    loop {
        let note = if cut.is_empty() { String::new() } else { format!("\nCut for length, saved in full: {}.", cut.join(", ")) };
        if text.len() + note.len() <= limit {
            return Some(text + &note);
        }
        let (mut kept, label) = match named.next() {
            Some((prefix, name)) => (text.split_inclusive('\n').filter(|line| !line.starts_with(prefix)).collect(), name.to_string()),
            None => cut_last_check(&text)?,
        };
        if kept != text {
            while kept.contains("\n\n\n") {
                kept = kept.replace("\n\n\n", "\n\n");
            }
            text = kept.trim_end_matches('\n').to_string();
            cut.push(label);
        }
    }
}

pub(crate) trait ReturnedDeliveryHistory {
    fn returned_delivery_tips(
        &self,
        git: &crate::worktree::GitOperations,
        task: &Task,
        tip: &str,
    ) -> Vec<String>;
}

impl CasCore {
    /// The close requirements knowable at task start, for the start context.
    /// Each line is conditional on the same inputs its gate reads, so a project
    /// or task the gate would skip does not list it.
    // gate[N-36 notice]: Task-note context blocks (start close checks, test principle, QA impact)
    pub(crate) fn close_requirements_with_history(
        &self,
        task: &Task,
        history: &impl ReturnedDeliveryHistory,
    ) -> String {
        if std::env::var_os("CAS_FACTORY_MODE").is_none()
            || matches!(task.task_type, TaskType::Epic | TaskType::Gate)
            || task.execution_note.as_deref() == Some("no-code")
        {
            return String::new();
        }
        let Some(assignee) = task.assignee.as_deref() else {
            return String::new();
        };
        let Some(repo) = self
            .resolve_worker_worktree_path(task, None)
            .ok()
            .flatten()
            .or_else(|| resolve_close_gate_repo_root(&self.cas_root).ok())
        else {
            return String::new();
        };
        let Ok(config) = crate::config::Config::load(&self.cas_root) else {
            return String::new();
        };
        let qa = config.qa();
        let parent_epic = self
            .open_task_store()
            .ok()
            .and_then(|store| store.get_parent_epic(&task.id).ok().flatten());
        let id = &task.id;
        let mut lines = Vec::new();

        // GH #2182: a reused lane reset to a target whose recent commits claim
        // other tasks resolves to no branch yet. H-40 admits pushes only to the
        // lane start recorded, so name that one, never a synthetic per-task ref.
        let branch = resolve_close_delivery_branch(&repo, task, assignee).unwrap_or_else(|_| {
            task.deliverables.factory_branch_start.as_ref()
                .filter(|start| start.assignee == assignee && is_safe_git_refname(&start.branch))
                .map(|start| start.branch.clone())
                .unwrap_or_else(|| crate::factory_isolation::worker_task_branch(assignee, &task.id))
        });
        let target = effective_close_work_target(task, parent_epic.as_ref())
            .map(|target| target.target_branch)
            .or_else(|| task.branch.clone());
        let base = task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
        lines.push(format!(
            "Branch: {branch}{}, pushed at the delivered tip.{}",
            target.as_ref().map(|target| format!(" to {target}")).unwrap_or_default(),
            base.map(|base| format!(" Scoped proof base {}.", &base[..base.len().min(12)])).unwrap_or_default(),
        ));
        // cas-c730 / GH #1912: the same tips H-40 will keep, named before proof work.
        let git = crate::worktree::GitOperations::new(repo.clone());
        let returned = [branch.clone(), format!("origin/{branch}")].iter()
            .find_map(|name| git.resolve_commit(name))
            .map(|tip| history.returned_delivery_tips(&git, task, &tip))
            .unwrap_or_default();
        if !returned.is_empty() {
            lines.push(format!(
                "History: {branch} must keep returned delivery {} reachable; merge {} into it rather than rebasing, or H-40 refuses the push.",
                returned.join(", "),
                target.as_deref().unwrap_or("the target"),
            ));
        }
        lines.push(
            "Close reason: cite a run id, artifact id or receipt path beside a third-party or future proof claim, or write \"deferred to <stage>\"."
                .to_string(),
        );
        if let Ok(recurring) =
            super::super::super::repeat_review::recurring_blocking_files(&self.cas_root, id)
            && !recurring.is_empty()
        {
            let files = recurring
                .iter()
                .take(3)
                .map(|entry| entry.file.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "Repair flow table: repeated blocking findings in {files} require `{}` (outcomes × required result × code line) in this task's artifacts directory before re-park.",
                super::super::super::repeat_review::FLOW_FILE_NAME,
            ));
        }
        if crate::rule_refs::task_context(task).contains("rule-")
            && let Ok(store) = self.open_rule_store()
            && let Ok(rules) = store.list()
        {
            let ids = crate::rule_refs::task_rule_ids(task, &rules);
            if !ids.is_empty() {
                lines.push(format!("Rule references: declare causal code and test sites for {} in the brief or close receipt. Each Rule-driven sites row needs the rule ID, path, exact anchor and verbatim scope.", ids.into_iter().collect::<Vec<_>>().join(", ")));
            }
        }
        if receipt_scope::has_changelog_fragments_at(&repo, "HEAD") {
            lines.push(format!(
                "Changelog: product or developer source needs a titled entry in its own `{}/{id}.md` fragment (not in CHANGELOG.md), or a decision note \"no changelog: <reason>\".",
                receipt_scope::CHANGELOG_FRAGMENT_DIR,
            ));
        } else if receipt_scope::has_unreleased_section_at_head(&repo, "HEAD") {
            lines.push(
                "Changelog: product or developer source needs a titled `## [Unreleased]` entry, or a decision note \"no changelog: <reason>\"."
                    .to_string(),
            );
        }
        lines.push("Dead code: park names every function, method, export, type or CSS class the delivery leaves without a caller; delete it or keep its caller.".to_string());
        if !receipt_scope::workspace_package_dirs(&repo).is_empty() {
            // Not labelled `Proof`, which CUT_FIRST drops from the brief start response.
            lines.push(match crate::tools::core::workflow::premerge_verification::lane_command(&repo, "HEAD", target.as_deref().unwrap_or("<target>")) {
                Some(lane) => format!("Tests: for a Rust change, the review is held until every command `{lane}` prints has passed on the final commit. Run each once, unchanged, before hand-in."),
                None => "Proof: named tests run once on the final commit, before hand-in; missing local receipts warn. Park runs nothing, and the landing run is the first full suite.".to_string(),
            });
        }
        if qa.evidence_gate {
            lines.push(format!(
                "Tier 2 (guard, hook, CI, release or close-gate paths): `cas qa ledger init --task {id}`, then a row starting `Adversarial probe:`, or name a passing negative-control test in the close reason."
            ));
            if !task.demo_statement.trim().is_empty() && qa.mode != QaMode::Batch {
                lines.push(format!(
                    "Ledger: the demo needs at least {} rows passing `cas qa ledger check`.",
                    crate::qa_ledger::minimum_rows(task)
                ));
            }
        }
        let registry_on = qa.registry.enforce != RegistryEnforcement::Off
            || crate::qa_impact::io::git(&repo, &["cat-file", "-e", &format!("HEAD:{}", qa.registry.path)]).is_ok();
        // cas-4b33: shared docs are generated at release prep from per-task
        // fragments, so a delivery writes only its own fragment files.
        let overview_fragments = receipt_scope::has_fragment_dir_at(&repo, "HEAD", OVERVIEW_FRAGMENT_DIR);
        if registry_on || overview_fragments {
            let mut docs = Vec::new();
            if registry_on && task.task_type == TaskType::Bug {
                docs.push(format!("a fix touching a live journey adds `docs/qa/bug-families/<slug>.yaml` naming {id} (or decision note \"no bug family: <reason>\")"));
            }
            if overview_fragments {
                docs.push(format!("product changes go in `{OVERVIEW_FRAGMENT_DIR}/{id}.md` (or decision note \"no overview: <reason>\")"));
            }
            if refreshes_generated_docs(task) {
                docs.push("this task refreshes CODEMAP/PRODUCT_OVERVIEW: edit them and name the refresh in the commit message (\"docs: refresh CODEMAP\"), which C-42 reads".into());
            } else {
                docs.push("never edit .claude/CODEMAP.md or docs/PRODUCT_OVERVIEW.md; release prep regenerates them".into());
            }
            lines.push(format!("Docs: {}.", docs.join("; ")));
        }
        if !task.proof_targets.is_empty() || task.risk.contains(&TaskRisk::BlastRadius) {
            lines.push(format!(
                "Proof targets: {}{}.",
                if task.proof_targets.is_empty() { "none".to_string() } else { task.proof_targets.join(", ") },
                if task.risk.contains(&TaskRisk::BlastRadius) {
                    "; these or test receipts must cover every delivered source module"
                } else {
                    ""
                },
            ));
        }
        for (risk, proof) in [(TaskRisk::Concurrency, "loaded_proof"), (TaskRisk::Platform, "platform_proof")] {
            if task.risk.contains(&risk) {
                lines.push(format!("Risk: supervisor assembly owns the {proof}."));
            }
        }
        match task.execution_note.as_deref() {
            Some("additive-only") => lines.push("Method: additive-only refuses modified, deleted or renamed files.".to_string()),
            Some("value-only") => lines.push("Method: value-only refuses added, deleted, copied or renamed files.".to_string()),
            _ => {}
        }
        format!("\n\n📋 Close checks (park reports every failure at once):\n- {}", lines.join("\n- "))
    }
}
