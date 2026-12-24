//! Cross-language parity, nondefault-settings, and single-owner tests for the
//! HUNT rows owned by cas-19d6:
//! - Four reported divergences (C-rest #1 watchdog, #3 lane job names, #6
//!   custom artifacts_root, #9 workflow trigger tables), reading both sides.
//! - CI pins and remaining cross-language constants (C3, C-rest, P5, A6).
//! - Nondefault settings effects (B6 worktrees.base_path, P1 lease durations,
//!   P2 removed max_concurrent_tasks, P3 live tool schemas).
//! - S8 claimability (`cas_tasks_available` vs `task_is_claimable_by`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cas_factory_ops::artifacts::proof::publish_park_evidence;
use cas_factory_ops::qa_ledger::{evidence_cell_name, evidence_cell_path};
use cas_factory_runtime::factory::daemon::runtime::ci_watch::PENDING_QUEUE_RUN_HORIZON_SECS;
use cas_mcp_server::server::CasCore;
use cas_mcp_server::tools::core::workflow::worktree_ops::branch_ci::DELIVERY_TIP_RUST_TEST_JOBS;
use cas_mcp_server::tools::service::{CasService, CoordinationRequest, TaskRequest};
use cas_observe::transcripts::{WorkerClonePathResolve, resolve_worker_clone_path};
use cas_project::store::{open_agent_store, open_task_store, open_worktree_store};
use cas_runtime::agent_liveness::WORKER_STALE_SECS;
use cas_runtime::config::{Config, FactoryConfig, worktree_root_for_cas_root};
use cas_runtime::is_newer_version;
use cas_types::factory_scratch::{is_project_key, parse_slot_lock_index, project_key, slot_lock_name};
use cas_types::{Agent, AgentRole, Task, TaskStatus, Worktree};
use cas_workflow::cloud::peer_mailbox::OUTBOX_TTL_SECS;
use cas_workflow::factory_worker_check::assigned_worker_checkout;
use cas_workflow::quality_ledger::estimates::PIPELINE_WORKFLOWS;
use rmcp::handler::server::wrapper::Parameters;
use serde_json::json;
use tempfile::TempDir;

use crate::test_env_guard::TestEnvGuard;

const CI_YML: &str = include_str!("../../.github/workflows/ci.yml");
const LANE_YML: &str = include_str!("../../.github/workflows/lane.yml");
const FULL_VALIDATION_YML: &str = include_str!("../../.github/workflows/full-validation.yml");
const RELEASE_YML: &str = include_str!("../../.github/workflows/release.yml");
const STALE_WATCHDOG_YML: &str =
    include_str!("../../.github/workflows/stale-queued-run-watchdog.yml");
const MAC_PROBE_YML: &str = include_str!("../../.github/workflows/mac-ci-runner-probe.yml");
const WATCHDOG_POLICY_SH: &str = include_str!("../../scripts/watchdog-policy.sh");
const INSTALL_NEXTEST_SH: &str = include_str!("../../scripts/install-cassy-actions-nextest.sh");
const INSTALL_RUNNER_SH: &str = include_str!("../../scripts/install-cassy-actions-runner.sh");
const HEAVY_ARCHIVE_SH: &str = include_str!("../../scripts/heavy-suite-archive.sh");
const CI_TEST_IMPACT_PY: &str = include_str!("../../scripts/ci-test-impact.py");
const BOOTSTRAP_ZIG_SH: &str = include_str!("../../scripts/bootstrap-zig.sh");
const PROVISION_HETZNER_SH: &str = include_str!("../../scripts/provision-hetzner.sh");
const RICH_CHART_TS: &str = include_str!("../../hub-web/src/rich-chart.ts");
const OPERATOR_REPLY_MD: &str =
    include_str!("../src/builtins/skills/cas-supervisor/references/operator-reply.md");
const SUPERVISOR_REF_MD: &str =
    include_str!("../src/builtins/skills/cas-supervisor/references/reference.md");
const WORKER_RECOVERY_MD: &str =
    include_str!("../src/builtins/skills/cas-worker/references/recovery.md");

fn yaml_on_events(yaml: &str) -> BTreeSet<String> {
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml).expect("valid workflow YAML");
    let map = doc.as_mapping().expect("workflow root mapping");
    let on = map
        .get(serde_yaml::Value::String("on".into()))
        .or_else(|| map.get(serde_yaml::Value::Bool(true)))
        .expect("workflow has `on:` trigger block");
    match on {
        serde_yaml::Value::Mapping(events) => events
            .keys()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect(),
        serde_yaml::Value::Sequence(events) => events
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        serde_yaml::Value::String(event) => BTreeSet::from([event.clone()]),
        other => panic!("unexpected `on:` shape: {other:?}"),
    }
}

fn yaml_job_names(yaml: &str) -> Vec<String> {
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml).expect("valid workflow YAML");
    doc["jobs"]
        .as_mapping()
        .expect("workflow has `jobs:` mapping")
        .values()
        .filter_map(|job| job.get("name").and_then(|v| v.as_str()).map(str::to_string))
        .collect()
}

fn extract_result_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| block.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Prove all four reported cross-language divergences from HUNT.md C-rest
/// by reading both sides of every contract, including negative controls.
#[test]
fn four_reported_divergences_agree_across_both_sides() {
    let mut env = TestEnvGuard::temp_home();

    // 1. Watchdog threshold (C-rest #1): scripts/watchdog-policy.sh vs workflow & ci_watch.
    let watchdog_default: i64 = WATCHDOG_POLICY_SH
        .lines()
        .find_map(|line| {
            let tail = line.split("CASSY_WATCHDOG_STALE_SECONDS:-").nth(1)?;
            tail.split('}').next()?.parse().ok()
        })
        .expect("WATCHDOG_THRESHOLD_SECONDS default in scripts/watchdog-policy.sh");
    assert_eq!(watchdog_default, 1200);
    assert!(
        !STALE_WATCHDOG_YML.contains("CASSY_WATCHDOG_STALE_SECONDS"),
        "stale-queued-run-watchdog.yml must inherit scripts/watchdog-policy.sh's default"
    );
    // Active merge_group run horizon in ci_watch stays strictly longer than the
    // queued-only non-merge-group watchdog timeout (3x the 1200s queued threshold).
    assert_eq!(PENDING_QUEUE_RUN_HORIZON_SECS, watchdog_default * 3);
    assert!(PENDING_QUEUE_RUN_HORIZON_SECS > watchdog_default);

    // 2. Lane job names (C-rest #3): ci.yml job names vs branch_ci::DELIVERY_TIP_RUST_TEST_JOBS.
    let ci_jobs = yaml_job_names(CI_YML);
    assert!(!DELIVERY_TIP_RUST_TEST_JOBS.is_empty());
    for required in DELIVERY_TIP_RUST_TEST_JOBS {
        assert!(
            ci_jobs.iter().any(|name| name.contains(required)),
            "DELIVERY_TIP_RUST_TEST_JOBS entry {required:?} does not match any ci.yml job: {ci_jobs:?}"
        );
    }
    // Negative control: removed stale job names must not linger on either side.
    for stale in ["Scoped Validation — impact tests", "impact own tests"] {
        assert!(!DELIVERY_TIP_RUST_TEST_JOBS.contains(&stale), "stale job {stale:?} left in Rust");
        assert!(
            !ci_jobs.iter().any(|name| name.contains(stale)),
            "stale job {stale:?} unexpectedly present in ci.yml"
        );
    }

    // 3. Artifacts root (C-rest #6): nondefault [factory] artifacts_root recognized
    //    by BOTH artifacts::proof and qa_ledger (not only literal `.cas/artifacts`).
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("demo-repo");
    let cas_root = repo.join(".cas");
    let custom_root = temp.path().join("custom-evidence-root");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::create_dir_all(&custom_root).unwrap();
    env.set("CAS_ROOT", &cas_root);
    let tasks = open_task_store(&cas_root).unwrap();
    tasks.init().unwrap();
    let artifacts_store = cas_store::SqliteArtifactStore::open(&cas_root).unwrap();
    artifacts_store.init().unwrap();
    std::fs::write(
        cas_root.join("config.toml"),
        format!("[factory]\nartifacts_root = {:?}\n", custom_root.to_str().unwrap()),
    )
    .unwrap();

    let key = project_key(&cas_root);
    assert!(is_project_key(&key), "project_key {key:?} must satisfy is_project_key");
    let sibling_dir = custom_root.join(&key).join("cas-sibling");
    std::fs::create_dir_all(&sibling_dir).unwrap();
    let existing_proof = sibling_dir.join("proof.log");
    std::fs::write(&existing_proof, b"").unwrap();
    let missing_proof = sibling_dir.join("missing.log");

    // Existing file under custom nondefault artifacts_root (outside `.cas/artifacts`) is cited & accepted.
    let mut task_ok = Task::new("cas-art1".into(), "Proof under custom root".into());
    task_ok.deliverables.parked_close_reason =
        Some(format!("Verified at {}", existing_proof.display()));
    tasks.add(&task_ok).unwrap();
    let _warning = publish_park_evidence(&cas_root, &task_ok, &repo, &[])
        .expect("existing citation under nondefault artifacts_root should succeed");
    let updated_ok = tasks.get("cas-art1").unwrap();
    assert!(
        updated_ok.notes.contains("cited/proof.log"),
        "expected cited/proof.log in persisted evidence note, got {:?}",
        updated_ok.notes
    );

    // Negative control: missing file cited under custom nondefault artifacts_root MUST fail.
    let mut task_missing = Task::new("cas-art2".into(), "Missing proof under custom root".into());
    task_missing.deliverables.parked_close_reason =
        Some(format!("Verified at {}", missing_proof.display()));
    tasks.add(&task_missing).unwrap();
    let err = publish_park_evidence(&cas_root, &task_missing, &repo, &[])
        .expect_err("missing citation under nondefault artifacts_root must be refused");
    assert!(
        err.contains(&missing_proof.display().to_string()),
        "refusal should name the missing custom-root path: {err}"
    );

    // qa_ledger: foreign-machine capture under another nondefault root resolves for same task
    // and is rejected for a different task (negative control).
    let local_task_dir = custom_root.join(&key).join("cas-art1");
    std::fs::create_dir_all(&local_task_dir).unwrap();
    std::fs::write(local_task_dir.join("shot.png"), b"png").unwrap();
    let remote_same_task = format!("/mnt/other-host/artifacts/{key}/cas-art1/shot.png");
    let remote_other_task = format!("/mnt/other-host/artifacts/{key}/cas-other/shot.png");
    assert_eq!(evidence_cell_name(&local_task_dir, &remote_same_task).as_deref(), Some("shot.png"));
    assert_eq!(
        evidence_cell_path(&local_task_dir, &remote_same_task),
        Some(local_task_dir.join("shot.png").canonicalize().unwrap())
    );
    assert_eq!(
        evidence_cell_name(&local_task_dir, &remote_other_task),
        None,
        "foreign task capture under nondefault root must be rejected"
    );

    // 4. Workflow trigger tables (C-rest #9): PIPELINE_WORKFLOWS vs actual workflow `on:` blocks.
    let workflows: BTreeMap<&str, BTreeSet<String>> = BTreeMap::from([
        ("lane.yml", yaml_on_events(LANE_YML)),
        ("full-validation.yml", yaml_on_events(FULL_VALIDATION_YML)),
        ("ci.yml", yaml_on_events(CI_YML)),
        ("release.yml", yaml_on_events(RELEASE_YML)),
    ]);
    for &(file, event, _label) in PIPELINE_WORKFLOWS {
        let events = workflows
            .get(file)
            .unwrap_or_else(|| panic!("PIPELINE_WORKFLOWS cites unknown workflow {file}"));
        assert!(
            events.contains(event),
            "PIPELINE_WORKFLOWS cites nonexistent trigger ({file}, {event}); workflow has {events:?}"
        );
    }
    // Negative controls: the two removed nonexistent triggers stay absent on both sides.
    for (file, bogus_event) in [("full-validation.yml", "push"), ("ci.yml", "merge_group")] {
        assert!(
            !PIPELINE_WORKFLOWS.iter().any(|&(f, e, _)| f == file && e == bogus_event),
            "removed trigger ({file}, {bogus_event}) reappeared in PIPELINE_WORKFLOWS"
        );
        assert!(
            !workflows[file].contains(bogus_event),
            "workflow {file} now defines {bogus_event}; update test and PIPELINE_WORKFLOWS together"
        );
    }
}

/// Pin C3 (nextest version), remaining C-rest cross-language constants, and A6.
#[test]
fn ci_pins_and_cross_language_constants_parity() {
    // C3: scripts/install-cassy-actions-nextest.sh pin == all hosted nextest steps in ci.yml.
    let nextest_version = INSTALL_NEXTEST_SH
        .lines()
        .find_map(|line| line.trim().strip_prefix("version="))
        .expect("version= pin in scripts/install-cassy-actions-nextest.sh");
    assert_eq!(nextest_version, "0.9.152");
    assert!(
        !CI_YML.contains("taiki-e/install-action@nextest"),
        "ci.yml still has an unpinned taiki-e/install-action@nextest step"
    );
    let expected_tool = format!("tool: nextest@{nextest_version}");
    let pinned_count = CI_YML.matches(&expected_tool).count();
    assert_eq!(
        pinned_count, 4,
        "expected 4 hosted steps pinned to {expected_tool} in ci.yml, found {pinned_count}"
    );

    // C-rest #2: heavy-suite-archive.sh job/step names exist in ci.yml, pickup default 90s.
    assert!(HEAVY_ARCHIVE_SH.contains("HEAVY_PICKUP_SECONDS:-90"));
    assert!(CI_YML.contains("Fast Validation — suite archive build (heavy slot)"));
    assert!(CI_YML.contains("Upload full suite archive and CLI runner"));

    // C-rest #4: heavy slot count (2) agrees across runner installer, probe workflow, and archive script.
    assert!(INSTALL_RUNNER_SH.contains("heavy_slots=\"${HEAVY_SLOTS:-2}\""));
    assert!(MAC_PROBE_YML.contains("slot: [1, 2]"));
    assert!(HEAVY_ARCHIVE_SH.contains("heavy_slots - held < 2 ? heavy_slots - held : 2"));

    // C-rest #5: SUITE_SHARDS = 6 in scripts/ci-test-impact.py.
    assert!(CI_TEST_IMPACT_PY.contains("SUITE_SHARDS = 6"));

    // C-rest #7 & #8: project_key canonical vectors + is_project_key + slot_lock_name round-trip.
    // The exact same vectors are verified across Python and Bash in scripts/test-release-env.py.
    for path in [
        "/tmp/my-project/.cas",
        "/tmp/caf\u{00e9}-repo/.cas",
        &format!("/tmp/{}/.cas", "a".repeat(60)),
        "/tmp/!!!/.cas",
        "/.cas",
    ] {
        let key = project_key(Path::new(path));
        assert!(is_project_key(&key), "key {key:?} for {path:?} must satisfy is_project_key");
    }
    assert!(!is_project_key("not-a-key"));
    assert!(!is_project_key("my-repo-1234"));
    assert_eq!(parse_slot_lock_index(&slot_lock_name(0)), Some(0));
    assert_eq!(parse_slot_lock_index(&slot_lock_name(3)), Some(3));
    assert_eq!(parse_slot_lock_index("admission.lock"), None);

    // C-rest #10: Zig version agrees between bootstrap-zig.sh and provision-hetzner.sh.
    fn extract_zig(script: &str) -> &str {
        script
            .lines()
            .find_map(|line| line.trim().strip_prefix("ZIG_VERSION="))
            .map(|v| v.trim_matches('"'))
            .expect("ZIG_VERSION")
    }
    assert_eq!(extract_zig(BOOTSTRAP_ZIG_SH), extract_zig(PROVISION_HETZNER_SH));
    assert_eq!(extract_zig(BOOTSTRAP_ZIG_SH), "0.15.2");

    // A6: single is_newer_version helper and WORKER_STALE_SECS derived from DEFAULT_HEARTBEAT_INTERVAL_SECS.
    assert!(is_newer_version("0.5.5", "0.5.4"));
    assert!(is_newer_version("v1.0.0", "0.9.9"));
    assert!(!is_newer_version("0.5.4", "0.5.4"));
    assert!(!is_newer_version("0.5.3", "0.5.4"));
    assert_eq!(WORKER_STALE_SECS, cas_types::DEFAULT_HEARTBEAT_INTERVAL_SECS as i64);
}

/// P5 cross-file parity: skill prose, chart TypeScript validator, and cas-mcp schema text
/// stay pinned to their runtime constants.
#[test]
fn skill_prose_and_chart_limits_match_enforcers() {
    // Outbox retry window: 15 minutes == OUTBOX_TTL_SECS / 60.
    let outbox_mins = OUTBOX_TTL_SECS / 60;
    assert!(
        SUPERVISOR_REF_MD.contains(&format!("up to {outbox_mins} minutes")),
        "supervisor reference.md drifted from OUTBOX_TTL_SECS ({OUTBOX_TTL_SECS}s)"
    );

    // Context checkpoint threshold: 80% == FactoryConfig::default().context_recycle_threshold_percent.
    let pct = FactoryConfig::default().context_recycle_threshold_percent;
    assert!(
        WORKER_RECOVERY_MD.contains(&format!("At {pct}% context")),
        "worker recovery.md drifted from FactoryConfig::default().context_recycle_threshold_percent ({pct})"
    );

    // Chart limits: hub-web/src/rich-chart.ts vs cas-supervisor/references/operator-reply.md.
    assert!(RICH_CHART_TS.contains("MAX_SOURCE = 65_536"));
    assert!(OPERATOR_REPLY_MD.contains("64 KiB"));
    assert!(RICH_CHART_TS.contains("MAX_POINTS = 256"));
    assert!(OPERATOR_REPLY_MD.contains("1–256 unique labels"));
    assert!(OPERATOR_REPLY_MD.contains("1–256 `points` per series"));
    assert!(RICH_CHART_TS.contains("MAX_SERIES = 8"));
    assert!(OPERATOR_REPLY_MD.contains("1–8 uniquely named series"));
    assert!(RICH_CHART_TS.contains("!label(data.title, 160)"));
    assert!(OPERATOR_REPLY_MD.contains("title 160"));
    assert!(RICH_CHART_TS.contains("!label(data.xLabel, 24)"));
    assert!(OPERATOR_REPLY_MD.contains("Axis names are at most 24 characters"));
    assert!(RICH_CHART_TS.contains("label(item, 80)"));
    assert!(OPERATOR_REPLY_MD.contains("labels and series names 80"));
}

/// Demo proof: nondefault settings in config.toml change worktree roots (B6),
/// task lease claim/clamp/heartbeat windows (P1), live tool schemas (P1/P3),
/// and legacy `agent.max_concurrent_tasks` is removed without breaking loads (P2).
#[tokio::test]
async fn nondefault_settings_control_worktrees_leases_and_tool_schemas() {
    let mut env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    let cas_root = repo.join(".cas");
    let alt_worktrees = temp.path().join("alt-worktrees");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::create_dir_all(alt_worktrees.join("worker-alpha")).unwrap();
    env.set("CAS_ROOT", &cas_root);
    env.set("GIT_CEILING_DIRECTORIES", temp.path());

    std::fs::write(
        cas_root.join("config.toml"),
        format!(
            "[agent]\nmax_concurrent_tasks = 5\n\n\
             [worktrees]\nbase_path = {:?}\n\n\
             [lease]\ndefault_duration_mins = 45\nmax_duration_mins = 60\n\n\
             [factory]\nnote_max_chars = 1800\nmessage_max_chars = 900\nmessage_max_chars_escalation = 2200\n",
            alt_worktrees.to_str().unwrap()
        ),
    )
    .unwrap();

    // P2: legacy config key is ignored on load and no longer exposed via config.get.
    let cfg = Config::load(&cas_root).expect("legacy max_concurrent_tasks must not fail load");
    assert_eq!(cfg.get("agent.max_concurrent_tasks"), None);

    // Initialize stores and register the worker before checking checkout routing.
    let task_store = open_task_store(&cas_root).unwrap();
    task_store.init().unwrap();
    let agent_store = open_agent_store(&cas_root).unwrap();
    agent_store.init().unwrap();
    let worker = Agent::new_with_role("worker-1".into(), "worker-alpha".into(), AgentRole::Worker);
    agent_store.register(&worker).unwrap();

    // B6: nondefault [worktrees] base_path is honored by runtime root, worker check, and transcripts.
    assert_eq!(worktree_root_for_cas_root(&cas_root), alt_worktrees);
    let mut wt_task = Task::new("cas-wt1".into(), "Worktree routing".into());
    wt_task.assignee = Some("worker-alpha".into());
    assert_eq!(
        assigned_worker_checkout(&cas_root, &wt_task).unwrap(),
        alt_worktrees.join("worker-alpha").canonicalize().unwrap()
    );
    match resolve_worker_clone_path(&cas_root, &worker) {
        WorkerClonePathResolve::Ready(path) => assert_eq!(path, alt_worktrees.join("worker-alpha")),
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => {
            panic!("expected Ready under alt_worktrees, got NotOnDisk({candidate:?})")
        }
    }

    let mut t_default = Task::new("cas-p1-def".into(), "Default lease".into());
    t_default.status = TaskStatus::Open;
    t_default.assignee = Some(worker.id.clone());
    task_store.add(&t_default).unwrap();

    let mut t_clamped = Task::new("cas-p1-max".into(), "Clamped lease".into());
    t_clamped.status = TaskStatus::Open;
    t_clamped.assignee = Some(worker.id.clone());
    task_store.add(&t_clamped).unwrap();

    let core = CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(worker.id.clone());
    let service = CasService::new(core, None);

    // P1 + P3: live tool_definitions() reflects nondefault config (distinct from build defaults).
    let live_tools = service.tool_definitions();
    let task_tool = live_tools.iter().find(|t| t.name == "task").expect("task tool");
    let coord_tool = live_tools
        .iter()
        .find(|t| t.name == "coordination")
        .expect("coordination tool");
    assert!(task_tool.description.as_deref().unwrap_or_default().contains("1800 characters"));
    assert!(
        task_tool.input_schema["properties"]["notes"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("Max 1800 characters per note")
    );
    assert!(
        task_tool.input_schema["properties"]["action"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("(2700s, max 3600s)")
    );
    assert!(
        coord_tool.input_schema["properties"]["message"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("Max 900/2200 blocker/merge")
    );

    // P1: task action=claim without duration_secs grants configured 45m (2700s), not 600s/1800s.
    let claim_default: TaskRequest =
        serde_json::from_value(json!({"action": "claim", "id": "cas-p1-def"})).unwrap();
    service.task(Parameters(claim_default)).await.expect("default claim succeeds");
    let lease_def = agent_store.get_lease("cas-p1-def").unwrap().expect("default lease");
    let rem_def = lease_def.remaining_secs();
    assert!(
        (2650..=2705).contains(&rem_def),
        "expected ~2700s default lease from lease.default_duration_mins=45, got {rem_def}s"
    );

    // P1 negative control: explicit over-max duration_secs is clamped to max_duration_mins (3600s).
    let claim_clamped: TaskRequest = serde_json::from_value(
        json!({"action": "claim", "id": "cas-p1-max", "duration_secs": 999_999}),
    )
    .unwrap();
    service.task(Parameters(claim_clamped)).await.expect("clamped claim succeeds");
    let lease_max = agent_store.get_lease("cas-p1-max").unwrap().expect("clamped lease");
    let rem_max = lease_max.remaining_secs();
    assert!(
        (3550..=3605).contains(&rem_max),
        "expected clamped <=3600s lease from lease.max_duration_mins=60, got {rem_max}s"
    );

    // P1 heartbeat renewal: must NOT shorten a 3600s lease down to 600s, and must extend
    // a short active lease up to the configured 2700s renewal window.
    let mut t_max = task_store.get("cas-p1-max").unwrap();
    t_max.status = TaskStatus::InProgress;
    t_max.assignee = Some(worker.name.clone());
    task_store.update(&t_max).unwrap();

    let mut t_short = Task::new("cas-p1-short".into(), "Short lease".into());
    t_short.status = TaskStatus::InProgress;
    t_short.assignee = Some(worker.name.clone());
    task_store.add(&t_short).unwrap();
    assert!(agent_store.try_claim("cas-p1-short", &worker.id, 120, None).unwrap().is_success());

    agent_store.heartbeat(&worker.id).unwrap();
    let max_after = agent_store.get_lease("cas-p1-max").unwrap().unwrap().remaining_secs();
    assert!(
        max_after >= 3540,
        "heartbeat shortened a 3600s lease down to {max_after}s"
    );
    let short_after = agent_store.get_lease("cas-p1-short").unwrap().unwrap().remaining_secs();
    assert!(
        (2650..=2705).contains(&short_after),
        "heartbeat should extend short lease to configured 2700s renewal window, got {short_after}s"
    );

    // P1 MCP heartbeat & explicit renewals must NEVER shorten already-longer worktree or task leases,
    // and MCP coordination action=heartbeat must not double-increment worktree renewal_count.
    let worktree_store = open_worktree_store(&cas_root).unwrap();
    worktree_store.init().unwrap();
    let epic_wt = Worktree::for_epic(
        "wt-p1".into(),
        "epic-p1".into(),
        "epic/p1".into(),
        "main".into(),
        alt_worktrees.join("epic-p1"),
        None,
    );
    worktree_store.add(&epic_wt).unwrap();
    agent_store.try_claim_worktree(&epic_wt.id, &worker.id, 7200).unwrap();

    let hb_req: CoordinationRequest =
        serde_json::from_value(json!({"action": "heartbeat", "id": worker.id})).unwrap();
    let hb_res = service.coordination(Parameters(hb_req)).await.expect("MCP heartbeat succeeds");
    let hb_text = extract_result_text(&hb_res);
    assert!(
        hb_text.contains("renewed 1 worktree lease(s)"),
        "MCP heartbeat must accurately report renewed worktree lease count, got:\n{hb_text}"
    );
    let wt_after_hb = agent_store.get_worktree_lease(&epic_wt.id).unwrap().expect("wt lease");
    assert!(
        wt_after_hb.remaining_secs() >= 7140,
        "MCP heartbeat shortened a 7200s worktree lease down to {}s",
        wt_after_hb.remaining_secs()
    );
    assert_eq!(
        wt_after_hb.renewal_count, 1,
        "MCP heartbeat must renew worktree lease once (not twice)"
    );

    // Sibling explicit renewals (orphan_recovery renew_lease, renew_worktree_lease, same-agent re-claim).
    agent_store.renew_lease("cas-p1-max", &worker.id, 1800).unwrap();
    assert!(
        agent_store.get_lease("cas-p1-max").unwrap().unwrap().remaining_secs() >= 3540,
        "renew_lease shortened an already-longer 3600s task lease"
    );
    agent_store.renew_worktree_lease(&epic_wt.id, &worker.id, 1800).unwrap();
    agent_store.try_claim_worktree(&epic_wt.id, &worker.id, 1800).unwrap();
    assert!(
        agent_store.get_worktree_lease(&epic_wt.id).unwrap().unwrap().remaining_secs() >= 7140,
        "worktree lease renewal shortened an already-longer 7200s worktree lease"
    );
}

/// S8: `task action=available` shares `cas_types::task_is_claimable_by`,
/// so unassigned tasks with expired un-reclaimed leases appear available while
/// tasks assigned to another worker or holding a live lease do not.
#[tokio::test]
async fn available_tasks_matches_claimability_owner() {
    let mut env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    env.set("CAS_ROOT", &cas_root);
    env.set("GIT_CEILING_DIRECTORIES", temp.path());

    let task_store = open_task_store(&cas_root).unwrap();
    task_store.init().unwrap();
    let agent_store = open_agent_store(&cas_root).unwrap();
    agent_store.init().unwrap();

    let worker_a = Agent::new_with_role("worker-a".into(), "alpha".into(), AgentRole::Worker);
    let worker_b = Agent::new_with_role("worker-b".into(), "beta".into(), AgentRole::Worker);
    agent_store.register(&worker_a).unwrap();
    agent_store.register(&worker_b).unwrap();

    // Unassigned + expired active lease (not reclaimed yet) => claimable & available.
    let t_expired = Task::new("cas-s8-exp".into(), "Expired lease task".into());
    task_store.add(&t_expired).unwrap();
    assert!(agent_store.try_claim("cas-s8-exp", &worker_a.id, -60, None).unwrap().is_success());

    // Assigned to worker_a with no live lease => NOT claimable by worker_b (negative control).
    let mut t_assigned = Task::new("cas-s8-asgn".into(), "Assigned task".into());
    t_assigned.assignee = Some(worker_a.name.clone());
    task_store.add(&t_assigned).unwrap();

    // Unassigned + live lease held by worker_a => NOT claimable by worker_b (negative control).
    let t_live = Task::new("cas-s8-live".into(), "Live leased task".into());
    task_store.add(&t_live).unwrap();
    assert!(agent_store.try_claim("cas-s8-live", &worker_a.id, 1800, None).unwrap().is_success());

    let core = CasCore::with_daemon(cas_root, None, None);
    core.set_agent_id_for_testing(worker_b.id.clone());
    let service = CasService::new(core, None);

    let req: TaskRequest = serde_json::from_value(json!({"action": "available"})).unwrap();
    let text = extract_result_text(&service.task(Parameters(req)).await.expect("available succeeds"));
    assert!(text.contains("cas-s8-exp"), "expired un-reclaimed lease should be available:\n{text}");
    assert!(!text.contains("cas-s8-asgn"), "assigned task must not appear available:\n{text}");
    assert!(!text.contains("cas-s8-live"), "live-leased task must not appear available:\n{text}");
}
