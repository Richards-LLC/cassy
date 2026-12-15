//! `qa_batch` through the `cas` application: batch receipts and ledgers,
//! the production walk, release close and message-template evidence. The
//! application's side (ledger checks, the merge hook, visual evidence, report
//! proofs, release previews) is `BatchTestEvidence`.

use crate::mcp::tools::core::task::lifecycle::{merge_close::CassyMergeClose, qa_evidence_gate, report_proof};
use crate::mcp::tools::core::workflow::premerge_verification as premerge;
use crate::qa_batch::integration::{Application, MemberClose};
use crate::qa_batch::*;
use cas_types::Task;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod production_tests;
mod release_close_tests;
mod templates_tests;

/// The application's side of the QA batch tests.
trait BatchTestEvidence {
    type Candidate: serde::Serialize;
    type CycleStamp: serde::Serialize;
    type Preview: serde::Serialize;

    fn ledger_check(&self, path: &Path, task: Option<&Task>) -> crate::qa_ledger::Report;
    fn ledger_check_task(&self, root: &Path, path: &Path, task: &Task) -> crate::qa_ledger::Report;
    fn raw_merge_denial(&self, root: &Path, repo: &Path, role: &str, command: &str) -> Option<String>;
    fn candidate_prefix(&self) -> &'static str;
    fn visual_evidence(
        &self, root: &Path, task: &Task, dir: &Path, repo: &Path, head: &str, base: Option<&str>,
    ) -> Result<Vec<PathBuf>, String>;
    fn cli_has_agent(&self, root: &Path) -> bool;
    fn report_proof(&self, root: &Path, task: &Task) -> Result<Option<String>, String>;
    fn current_cycle(
        &self, conn: &rusqlite::Connection, task: &Task, anchor: &str,
    ) -> Result<Option<String>, String>;
    fn preview(&self, scope: ReleaseScope, members: BTreeMap<String, MemberClose>) -> Self::Preview;
    /// Run `hook` just before a release member's close write reopens the task store.
    fn before_terminal_write(&self, task: &str, hook: impl FnOnce() + Send + 'static);
    /// Run `hook` just before a release member's guarded close compare-and-swap.
    fn before_terminal_cas(&self, task: &str, hook: impl FnOnce() + Send + 'static);
}

impl BatchTestEvidence for Application {
    type Candidate = premerge::Candidate;
    type CycleStamp = premerge::cycle::Stamp;
    type Preview = crate::cli::release_automation::ReleasePreview;

    fn ledger_check(&self, path: &Path, task: Option<&Task>) -> crate::qa_ledger::Report {
        crate::cli::qa_ledger::check(path, task)
    }

    fn ledger_check_task(&self, root: &Path, path: &Path, task: &Task) -> crate::qa_ledger::Report {
        crate::cli::qa_ledger::check_task(root, path, task)
    }

    fn raw_merge_denial(&self, root: &Path, repo: &Path, role: &str, command: &str) -> Option<String> {
        let input = crate::hooks::HookInput {
            session_id: "raw-production-merge".into(), cwd: repo.display().to_string(),
            hook_event_name: "PreToolUse".into(), tool_name: Some("Bash".into()),
            agent_role: Some(role.into()),
            tool_input: Some(serde_json::json!({"command": command})),
            ..Default::default()
        };
        let output = crate::hooks::handlers::handle_pre_tool_use(&input, Some(root)).unwrap();
        crate::gates::facts::hook_denial(&output).map(str::to_owned)
    }

    fn candidate_prefix(&self) -> &'static str {
        premerge::CANDIDATE_COMMIT_PREFIX
    }

    fn visual_evidence(
        &self, root: &Path, task: &Task, dir: &Path, repo: &Path, head: &str, base: Option<&str>,
    ) -> Result<Vec<PathBuf>, String> {
        qa_evidence_gate::check_batch_visual_evidence(root, task, dir, repo, head, base)
    }

    fn cli_has_agent(&self, root: &Path) -> bool {
        crate::mcp::CasCore::for_cli(root.to_path_buf()).get_agent_id().is_ok()
    }

    fn report_proof(&self, root: &Path, task: &Task) -> Result<Option<String>, String> {
        Ok(report_proof::require_report_verdict(root, true, task, task)?.proof_to_record())
    }

    fn current_cycle(
        &self, conn: &rusqlite::Connection, task: &Task, anchor: &str,
    ) -> Result<Option<String>, String> {
        premerge::cycle::current(conn, task, anchor)
    }

    fn preview(&self, scope: ReleaseScope, members: BTreeMap<String, MemberClose>) -> Self::Preview {
        let members: BTreeMap<String, CassyMergeClose> =
            members.into_iter().map(|(id, outcome)| (id, CassyMergeClose::from(outcome))).collect();
        crate::cli::release_automation::ReleasePreview::from_members(scope, members)
    }

    fn before_terminal_write(&self, task: &str, hook: impl FnOnce() + Send + 'static) {
        crate::qa_batch::release_close::member_race_hook::before_member_write(task, hook);
    }

    fn before_terminal_cas(&self, task: &str, hook: impl FnOnce() + Send + 'static) {
        crate::qa_batch::release_close::member_race_hook::before_member_cas(task, hook);
    }
}

/// The receipt step and the close gate must read a ledger with one validator.
#[test]
fn receipt_refuses_a_ledger_the_check_command_rejects_and_accepts_one_it_passes() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let cas = crate::store::init_cas_dir(project).unwrap();
    env.set("CAS_ROOT", cas.to_str().unwrap());
    env.set("CAS_CLONE_PATH", project.to_str().unwrap());
    std::fs::write(cas.join("config.toml"), "[project]\ncanonical_id='receipt-ledger-fixture'\n[qa]\nmode='batch'\n").unwrap();
    let mut owner = Task::new("cas-train".into(), "train".into());
    owner.execution_note = Some("no-code".into());
    crate::store::open_task_store(&cas).unwrap().add(&owner).unwrap();
    let recorder = cas_types::Agent::new_with_role("sup".into(), "sup".into(), cas_types::AgentRole::Supervisor);
    let staging = "0".repeat(40);
    let ledger = project.join("LEDGER.md");
    let receipt = |body: &str| {
        std::fs::write(&ledger, body).unwrap();
        let store = cas_store::SqliteArtifactStore::open(&cas).unwrap();
        let context = crate::artifacts::PublishContext {
            store: &store,
            roots: crate::artifacts::paths::PublishRoots::new(&cas, &project.join("artifacts"), "cas-train"),
            task_id: "cas-train".into(), cloud: None,
        };
        let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact.id;
        prepare_receipt(&cas, &recorder, "external-qa", &["cas-train".into()], &staging, &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA)
    };
    let valid = crate::qa_ledger::scaffold(&owner, &[], "rev");
    std::fs::write(&ledger, &valid).unwrap();
    assert!(Application.ledger_check(&ledger, Some(&owner)).ok);
    // Same shape as the rejected r2 ledger: its headline repeats a count.
    let broken = valid.replacen("cells=1;", "cells=1; cells=1;", 1);
    std::fs::write(&ledger, &broken).unwrap();
    let expected = Application.ledger_check(&ledger, Some(&owner));
    assert!(!expected.ok);
    let refused = receipt(&broken).unwrap_err();
    assert!(refused.contains(&expected.refusal()), "{refused}");
    // A ledger the command accepts is not refused by the ledger gate (later gates may still apply).
    let later = receipt(&valid).err().unwrap_or_default();
    assert!(!later.contains(&expected.refusal()), "{later}");
    // GH #1713: a structurally valid ledger with a FAIL cell never backs a PASS receipt.
    let failing = format!("schema: 2\ncells=1; PASS=0; FAIL=1; NOT EXERCISED=0\nlabels: fixture=1\n{}\n| M07 | walk | shown | missing | FAIL | fixture | capture.txt | cas-defect |\n", crate::qa_ledger::HEADER);
    std::fs::write(&ledger, &failing).unwrap();
    assert!(Application.ledger_check(&ledger, Some(&owner)).ok);
    let refused = receipt(&failing).unwrap_err();
    assert!(refused.contains("M07") && refused != later, "{refused}");
}
