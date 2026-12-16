//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/g61_family_close_tests.rs` that need the `cas` application.
use cas_types::{Task, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::CasCore;
use crate::factory_worker_check::stability::{self, Identity, Proof};
use crate::mcp::CasService;
use crate::store::{open_agent_store, open_store, open_task_store, open_worktree_store};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, WorkTarget};
use std::path::{Path, PathBuf};

const PROJECT: &str = "cas-fcb1-fixture";
const WORKER: &str = "g61-worker";
const LANE: &str = "factory/g61-worker";
const ID: &str = "cas-g61f";

fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "CAS Test")
        .env("GIT_AUTHOR_EMAIL", "cas@example.test")
        .env("GIT_COMMITTER_NAME", "CAS Test")
        .env("GIT_COMMITTER_EMAIL", "cas@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

async fn call(service: &CasService, request: serde_json::Value) -> String {
    let request = serde_json::from_value(request).unwrap();
    match service.task(Parameters(request)).await {
        Ok(result) => result
            .content
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => error.message.to_string(),
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    _origin: tempfile::TempDir,
    project: PathBuf,
    head: String,
    worker: CasService,
    supervisor: CasService,
}

/// A project whose pushed worker lane delivers `delivered` (and deletes
/// `deleted`) over `base`, with the task assigned to that worker.
fn fixture(env: &mut TestEnvGuard, base: &[(&str, String)], delivered: &[(&str, String)], deleted: &[&str]) -> Fixture {
    let mut task = Task::new(ID.into(), "G-61 gate family fixture".into());
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_path_buf();
    let write = |files: &[(&str, String)]| for (path, body) in files {
        std::fs::create_dir_all(project.join(path).parent().unwrap()).unwrap();
        std::fs::write(project.join(path), body).unwrap();
    };
    git(&project, &["init", "-q", "-b", "main"]);
    write(base);
    write(&[(".gitignore", ".cas/\nnode_modules/\ntarget/\n".into())]);
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "seed"]);
    git(&project, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(&project, &["push", "-q", "origin", "main"]);
    git(&project, &["checkout", "-q", "-b", LANE]);
    write(delivered);
    for path in deleted { git(&project, &["rm", "-q", path]); }
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", &format!("fix({ID}): deliver the fixture")]);
    git(&project, &["push", "-q", "origin", LANE]);
    let head = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["checkout", "-q", "main"]);

    let cas_dir = project.join(".cas");
    crate::store::init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_FACTORY_MODE", "1");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[project]\ncanonical_id=\"{PROJECT}\"\n[verification]\nenabled=false\n[factory]\nepic_base_branch='main'\n"),
    ).unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_worktree_store(&cas_dir).unwrap().init().unwrap();
    open_task_store(&cas_dir).unwrap().init().unwrap();
    let worker_path = cas_dir.join("worktrees").join(WORKER);
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    git(&project, &["worktree", "add", "-q", worker_path.to_str().unwrap(), LANE]);
    std::fs::create_dir_all(worker_path.join(".cas")).unwrap();
    std::fs::write(worker_path.join(".cas/config.toml"), format!("[project]\ncanonical_id=\"{PROJECT}\"\n")).unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("g61-worker-session".into(), WORKER.into(), AgentRole::Worker)).unwrap();
    agents.register(&Agent::new_with_role("g61-supervisor-session".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let worker = CasCore::with_daemon(cas_dir.clone(), None, None);
    worker.set_agent_id_for_testing("g61-worker-session".into());
    let supervisor = CasCore::with_daemon(cas_dir.clone(), None, None);
    supervisor.set_agent_id_for_testing("g61-supervisor-session".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(WORKER.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: format!("project:{PROJECT}"),
        target_branch: "main".into(),
    });
    open_task_store(&cas_dir).unwrap().add(&task).unwrap();
    agents.try_claim(ID, "g61-worker-session", 1800, Some("assigned")).unwrap();
    Fixture {
        _dir: dir,
        _origin: origin,
        project,
        head,
        worker: CasService::new(worker, None),
        supervisor: CasService::new(supervisor, None),
    }
}

/// GH #2380, #2369, #2355, #2362, #2378, a named JavaScript and a named Rust
/// selection that run zero tests and an explicit Rust harness, each through
/// `task action=close`.
#[cfg(unix)]
#[tokio::test]
async fn g61_gate_family_advisories_allow_close_cas_fcb1() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        const REGISTRY: &str = "journeys:\n- id: join\n  status: live\n  spec: tests/journeys/join.spec.ts\n- id: delete\n  status: live\n  spec: tests/journeys/O1.spec.ts\n- id: audit\n  status: live\n  spec: tests/journeys/Q1.spec.ts\n";
        let pw = "import { test } from '@playwright/test';\n";
        // (issue, base files, delivered files, deleted files)
        let rows: [(&str, Vec<(&str, String)>, Vec<(&str, String)>, Vec<&str>); 8] = [
            ("#2380", vec![
                ("package.json", "{}".into()), ("playwright.config.ts", "export default {};\n".into()),
                ("docs/qa/journeys.yaml", REGISTRY.into()),
                ("apps/web/package.json", "{}".into()), ("apps/web/vitest.config.ts", "export default {};\n".into()),
                ("apps/web/locales/en.json", "{\"hi\": \"hi\"}\n".into()),
                ("apps/web/src/chat.history.spec.ts", "import { it } from 'vitest';\nimport { chromium } from '@playwright/test';\nimport en from '../locales/en.json';\nfor (const key of Object.keys(en)) it(`renders ${key}`, () => { chromium; });\n".into()),
                ("tests/journeys/join.spec.ts", format!("{pw}import copy from '../../apps/web/locales/en.json';\ntest('joins', () => {{ copy; }});\n")),
            ], vec![("apps/web/locales/en.json", "{\"hi\": \"hello\"}\n".into())], vec![]),
            ("#2369", vec![
                ("apps/web/package.json", "{}".into()),
                ("apps/web/vitest.config.ts", "import vue from '@vitejs/plugin-vue';\nexport default { plugins: [vue()] };\n".into()),
                ("apps/web/pages/files.vue", "<template><p /></template>\n".into()),
                ("apps/web/pages/index.test.ts", "import { it } from 'vitest';\nit('renders', () => {});\n".into()),
            ], vec![("apps/web/pages/files.vue", "<template><p>files</p></template>\n".into())], vec![]),
            // A named changed-test selection that runs zero tests.
            ("named", vec![
                ("apps/web/package.json", "{}".into()), ("apps/web/vitest.config.ts", "export default {};\n".into()),
                ("apps/web/pages/index.test.ts", "import { it } from 'vitest';\nit('renders', () => {});\n".into()),
            ], vec![("apps/web/pages/index.test.ts", "import { it } from 'vitest';\nit('renders', () => { 1; });\n".into())], vec![]),
            ("#2355", vec![
                ("package.json", "{}".into()), ("playwright.config.ts", "export default {};\n".into()),
                ("docs/LOCAL_GATES.md", "gates\n".into()),
                ("tests/config/gate.ts", "export const gate = 1;\n".into()),
                ("tests/keep.spec.ts", format!("{pw}import {{ readFileSync }} from 'node:fs';\ntest('reads gates', () => {{ readFileSync(new URL('../docs/LOCAL_GATES.md', import.meta.url)); }});\n")),
                ("tests/old1.spec.ts", format!("{pw}test('old one', () => {{}});\n")),
                ("tests/old2.spec.ts", format!("{pw}test('old two', () => {{}});\n")),
            ], vec![("docs/LOCAL_GATES.md", "gates, fewer\n".into()), ("tests/config/gate.ts", "// kept\nexport const gate = 1;\n".into())],
            vec!["tests/old1.spec.ts", "tests/old2.spec.ts"]),
            ("#2362", vec![
                ("package.json", "{}".into()), ("docs/qa/journeys.yaml", REGISTRY.into()),
                ("tests/journeys/playwright.config.ts", "export default {};\n".into()),
                ("tests/journeys/flows.ts", "export const flow = () => 1;\n".into()),
                ("tests/journeys/O1.spec.ts", format!("{pw}import {{ flow }} from './flows';\ntest('deletes workspace', () => {{ flow(); }});\n")),
                ("tests/journeys/Q1.spec.ts", format!("{pw}import {{ flow }} from './flows';\ntest('audits shapes', () => {{ flow(); }});\n")),
            ], vec![
                ("tests/journeys/flows.ts", "export const flow = () => 2;\n".into()),
                ("tests/journeys/O1.spec.ts", format!("{pw}import {{ flow }} from './flows';\ntest('deletes workspace', () => {{ flow(); flow(); }});\n")),
            ], vec![]),
            // A named Rust selection that runs zero tests.
            ("rust", vec![
                ("Cargo.toml", "[package]\nname='fixture'\nversion='0.1.0'\nautotests=false\n".into()),
                ("src/lib.rs", "#[test]\nfn kept() { let before = 0; }\n".into()),
            ], vec![("src/lib.rs", "#[test]\nfn kept() {}\n".into())], vec![]),
            // A changed test in an explicit harness whose file name differs
            // from the harness name (`autotests = false`).
            ("harness", vec![
                ("Cargo.toml", "[package]\nname='fixture'\nversion='0.1.0'\nautotests=false\n[[test]]\nname='integration_cli'\npath='tests/cli_test.rs'\n".into()),
                ("src/lib.rs", "pub fn run() {}\n".into()),
                ("tests/cli_test.rs", "#[test]\nfn runs() { let before = 0; }\n".into()),
            ], vec![("tests/cli_test.rs", "#[test]\nfn runs() {}\n".into())], vec![]),
            ("#2378", vec![
                ("package.json", "{}".into()),
                ("a.test.mjs", "import { test } from 'node:test';\ntest('fixed', () => {});\n".into()),
            ], vec![("a.test.mjs", "import { test } from 'node:test';\nconst name = ['dyn'].join('');\ntest(name, () => {});\n".into())], vec![]),
        ];
        let mut failures = Vec::new();
        for (issue, base_files, delivered, deleted) in rows {
            let f = fixture(&mut env, &base_files, &delivered, &deleted);
            let head = f.head.as_str();
            let (closer, close) = if issue == "#2378" {
                git(&f.project, &["merge", "-q", "--ff-only", LANE]);
                git(&f.project, &["push", "-q", "origin", "main"]);
                (&f.supervisor, serde_json::json!({"action": "close", "id": ID, "commit_receipt": head,
                    "supervisor_override": true, "reason": "historical delivery; worker-check ran in its worktree"}))
            } else {
                (&f.worker, serde_json::json!({"action": "close", "id": ID, "reason": "fixture delivery"}))
            };
            let held = call(closer, close).await;
            let status = open_task_store(&f.project.join(".cas")).unwrap().get(ID).unwrap().status;
            let accepted = if issue == "#2378" {
                status == TaskStatus::Closed
            } else {
                status == TaskStatus::AwaitingMerge
            };
            if !accepted { failures.push((issue, held)); }
        }
        assert!(failures.is_empty(), "{failures:#?}");
}

const UNIT: &str = "hub-web/src/pair.test.ts";
const UNIT_BODY: &str = "import { it, expect } from 'vitest';\nit('pairs', () => expect(true).toBe(true));\n";

fn record_vitest(fixture: &Fixture, file: &str, name: &str) {
    let cas_root = fixture.project.join(".cas");
    stability::record(&cas_root, &cas_root.join("worktrees").join(WORKER), &fixture.head, Proof {
        runner: "vitest".into(), tests: vec![Identity::exact(file, name)],
        consecutive_passes: stability::REQUIRED_PASSES, elapsed_ms: 0, inactive: Vec::new(),
    }).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn web_park_assigns_journeys_to_qa_and_keeps_vitest_cas_15b6() {
    let mut env = TestEnvGuard::temp_home();
    let journey = "hub-web/e2e/pair.journey.ts";
    let dynamic = "hub-web/e2e/perf.spec.ts";
    let playwright = "import { test } from '@playwright/test';\n";
    let registry = format!("journeys:\n- id: pair\n  status: live\n  owners: ['{journey}']\n  spec: {journey}\n");
    for unit_passed in [false, true] {
        let fixture = fixture(&mut env, &[
            ("docs/qa/journeys.yaml", registry.clone()),
            ("hub-web/package.json", "{}".into()),
            ("hub-web/vitest.config.ts", "export default {};\n".into()),
            ("hub-web/playwright.config.ts", "export default { testDir: 'e2e', webServer: { command: 'npm run preview' } };\n".into()),
        ], &[
            (journey, format!("{playwright}test('pairs a device', () => {{}});\n")),
            (dynamic, format!("{playwright}const name = ['perf'].join('');\ntest(name, () => {{}});\n")),
            (UNIT, UNIT_BODY.into()),
        ], &[]);
        if unit_passed { record_vitest(&fixture, UNIT, "pairs"); }
        let result = call(&fixture.worker, serde_json::json!({"action": "close", "id": ID, "reason": "fixture delivery"})).await;
        let tasks = open_task_store(&fixture.project.join(".cas")).unwrap();
        let parked = tasks.get(ID).unwrap();
        assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{result}");
        assert_eq!(crate::gates::codes_in(&parked.notes).contains(&"G-61"), !unit_passed, "{}", parked.notes);
        let state = tasks.get_execution_state(ID).unwrap().unwrap();
        assert_eq!(state["qa_impact"]["head_sha"], fixture.head);
        assert!(state["qa_impact"]["journeys"].as_array().unwrap().iter().any(|entry| {
            entry["id"] == "pair" && entry["status"] == "live" && entry["spec"] == journey
        }));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn web_park_carries_source_test_receipt_over_dist_only_cas_15b6() {
    let mut env = TestEnvGuard::temp_home();
    let bundle = "hub-web/dist/app.js";
    let bundle_test = "hub-web/src/dist-manifest.test.ts";
    let bundle_join_test = "hub-web/src/preview-isolation.test.ts";
    let bundle_import_test = "hub-web/src/asset-import.test.ts";
    let source = "hub-web/src/pair.ts";
    let source_title_test = "hub-web/src/toast-placement.test.ts";
    for source_changed in [false, true] {
        let fixture = fixture(&mut env, &[
            ("hub-web/package.json", "{}".into()),
            ("hub-web/vitest.config.ts", "export default {};\n".into()),
            (bundle, "// old build\n".into()),
            (source, "export const value = 1;\n".into()),
            (bundle_test, "import { readFileSync } from 'node:fs';\nimport { it } from 'vitest';\nit('ships app', () => readFileSync(new URL(process.env.DIST_URL ?? '../dist/app.js', import.meta.url)));\n".into()),
            (bundle_join_test, "import { join } from 'node:path';\nimport { readFileSync } from 'node:fs';\nimport { it } from 'vitest';\nit('ships app', () => readFileSync(join(__dirname, '..', 'dist', 'app.js')));\n".into()),
            (bundle_import_test, "import { it } from 'vitest';\nimport '../dist/app.js';\nit('ships app', () => {});\n".into()),
        ], &[
            (UNIT, UNIT_BODY.into()),
            (source_title_test, "import { it } from 'vitest';\n// Historical comparison used '../dist/app.js'.\nit('toast stays below brand row (dist 3126b032)', () => {});\n".into()),
        ], &[]);
        record_vitest(&fixture, UNIT, "pairs");
        record_vitest(&fixture, source_title_test, "toast stays below brand row (dist 3126b032)");
        for reader in [bundle_test, bundle_join_test, bundle_import_test] { record_vitest(&fixture, reader, "ships app"); }
        let cas_root = fixture.project.join(".cas");
        let worker = cas_root.join("worktrees").join(WORKER);
        std::fs::write(worker.join(bundle), "// regenerated build\n").unwrap();
        if source_changed { std::fs::write(worker.join(source), "export const value = 2;\n").unwrap(); }
        git(&worker, &["commit", "-qam", &format!("fix({ID}): refresh the bundle")]);
        git(&worker, &["push", "-q", "origin", LANE]);
        let tip = git(&worker, &["rev-parse", "HEAD"]);
        let result = call(&fixture.worker, serde_json::json!({"action": "close", "id": ID, "reason": "fixture delivery"})).await;
        let parked = open_task_store(&cas_root).unwrap().get(ID).unwrap();
        assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{result}");
        assert_eq!(crate::gates::codes_in(&parked.notes).contains(&"G-61"), source_changed, "{}", parked.notes);
        let receipts = &parked.deliverables.test_receipts;
        assert_eq!(receipts.len(), if source_changed { 0 } else { 2 });
        if !source_changed {
            let paths = receipts.iter().map(|receipt| {
                assert_eq!(receipt.head, tip);
                assert_eq!(receipt.tested_head, fixture.head);
                receipt.stability.as_ref().unwrap()["tests"][0]["path"].as_str().unwrap()
            }).collect::<std::collections::BTreeSet<_>>();
            assert_eq!(paths, std::collections::BTreeSet::from([UNIT, source_title_test]));
        }
    }
}
