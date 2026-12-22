//! The second pass on a rejection's blockers (cas-0628aca5).

use super::*;

const UNMET: &str = "AC1: NOT VERIFIED. Paths with parentheses lose their tail.";

/// A review of a train delivery with three blockers and an unmet criterion.
fn blocked_review() -> String {
    let blocker = |file: &str, problem: &str| serde_json::json!({"file":file, "line":3, "category":"correctness",
        "severity":"blocking", "impact":"correctness", "problem":problem,
        "triage":{"severity":"broken", "reach":"secondary", "repro":"open a path with parentheses"}});
    serde_json::json!({"status":"rejected", "coverage":{"task goal":"findings"},
        "summary":UNMET,
        "issues":serde_json::json!([blocker("src/links.rs", "The label is cut off"), blocker("src/old.rs", "The cache never expires"),
            blocker("src/guard.rs", "A missing file panics")]).to_string()}).to_string()
}

fn second_pass_answer(checks: &[(&str, &str)]) -> String {
    let checks: Vec<_> = checks.iter().map(|(id, outcome)| serde_json::json!({"id":id, "outcome":outcome,
        "file":"src/links.rs", "line":7, "why":format!("Reason {id}.")})).collect();
    serde_json::json!({"checks":checks}).to_string()
}

fn enable_second_pass(root: &Path) {
    let config = root.join("config.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + "second_pass = true\n").unwrap();
}

/// cas-0a24: three good deliveries (c3ca, cf73, e5c6) were rejected in both runs
/// for blockers nobody would hold a merge for, each beside a NOT VERIFIED line.
#[test]
fn a_blocker_stops_a_merge_only_when_a_second_agent_cannot_argue_it_away_cas_0628aca5() {
    use cas_types::SecondPassOutcome::{AlreadyThere, False, NotWorthStopping, Stands};
    let all = second_pass_answer(&[("1", "not_worth_stopping"), ("2", "already_there"), ("3", "false")]);
    let partly = second_pass_answer(&[("1", "false"), ("3", "false")]);
    for (enabled, answer, status, outcomes) in [
        (true, &all, VerificationStatus::Approved, vec![NotWorthStopping, AlreadyThere, False]),
        (true, &partly, VerificationStatus::Rejected, vec![False, Stands, False]),
        (false, &all, VerificationStatus::Rejected, vec![]),
    ] {
        let delivery = train_delivery("epic/train", None, None);
        let (core, root, dispatch) = (&delivery.core, &delivery.root, &delivery.dispatch);
        if enabled { enable_second_pass(root); }
        let output = root.join("verification-runs").join(&dispatch.id).join("attempt-review/verdict.json");
        std::fs::create_dir_all(output.parent().unwrap()).unwrap();
        let prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (seen, answer) = (prompts.clone(), answer.clone());
        automatic::launch_with_runner(core, &delivery.task, dispatch, output, move |_, prompt, output| {
            let input = prompt.write_for(cas_mux::SupervisorCli::Claude, output)?;
            let mut seen = seen.lock().unwrap();
            seen.push(std::fs::read_to_string(input).unwrap());
            let mut run = Command::new("true").output().map_err(|e| e.to_string())?;
            run.stdout = if seen.len() == 1 { blocked_review() } else { answer.clone() }.into_bytes();
            Ok((automatic::HarnessRun::Exited(run), None))
        }).unwrap().unwrap().join().unwrap();

        let verdict = cas_store::get_verification_for_dispatch(root, &dispatch.id).unwrap().unwrap();
        assert_eq!(verdict.status, status, "{}", verdict.summary);
        let passes: Vec<_> = verdict.issues.iter().filter_map(|issue| issue.triage.second_pass.as_ref()).collect();
        assert_eq!(passes.iter().map(|pass| pass.outcome).collect::<Vec<_>>(), outcomes);
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1 + usize::from(enabled));
        if !enabled { continue; }
        assert!(verdict.issues.iter().map(|issue| &issue.problem).chain([&delivery.candidate.target_sha])
            .all(|given| prompts[1].contains(given)), "{}", prompts[1]);
        if status == VerificationStatus::Rejected {
            assert_eq!(verdict.issues.iter().map(|issue| issue.is_blocking()).collect::<Vec<_>>(), [false, true, false]);
            continue;
        }
        // The criterion the reviewer marked unmet is listed above its own summary.
        assert_eq!(verdict.summary.matches(UNMET).count(), 2, "{}", verdict.summary);
        assert!(passes.iter().all(|pass| pass.harness.as_deref() == Some("claude")));
        let notices = crate::store::open_supervisor_queue_store(root).unwrap().poll(&dispatch.owner_agent_id, 20).unwrap();
        assert!(notices.iter().any(|notice| {
            let detail = serde_json::from_str::<serde_json::Value>(&notice.payload).unwrap()["detail"].to_string();
            ["Reason 1.", "Reason 2.", "Reason 3.", UNMET].iter().all(|text| detail.contains(text))
        }), "{notices:?}");
        core.record_review_improvements(&delivery.task).unwrap();
        let followup = core.open_task_store().unwrap().get("cas-f638-improvements").unwrap().description;
        assert_eq!(["The label is cut off", "The cache never expires", "A missing file panics"].map(|problem| followup.contains(problem)),
            [true, true, false], "{followup}");
    }
}

/// A restart loses the thread waiting on a reviewer, not the reviewer or its
/// output (cas-0e5bcabf). Losing it before or during the second pass still
/// ends in one verdict from one review.
#[cfg(target_os = "linux")]
#[test]
fn second_pass_survives_a_daemon_restart_cas_0628aca5() {
    use crate::mcp::tools::core::workflow::premerge_verification::{DispatchTiming, record_ended_reviews, run_harness_with_timing};
    use chrono::Duration as Span;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    const SESSION: &str = "second-pass";
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    let harness = |root: &Path, id: &str| {
        let verifier = cas_store::get_verification_dispatch(root, id).unwrap().verifier_agent_id.unwrap();
        cas_runtime::agent_liveness::verifier_harness(&crate::store::open_agent_store(root).unwrap().get(&verifier).unwrap()).unwrap()
    };

    // Re-enter this test binary as the server that is replaced in place.
    if let Some(root) = std::env::var_os("CAS_0628_ROOT").map(PathBuf::from) {
        let during = std::env::var_os("CAS_0628_DURING").is_some();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let task = core.open_task_store().unwrap().get("cas-f638").unwrap();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        core.set_agent_id_for_testing(dispatch.owner_agent_id.clone());
        let output = root.join("verification-runs").join(&dispatch.id).join("attempt-review/verdict.json");
        std::fs::create_dir_all(output.parent().unwrap()).unwrap();
        let (cas_dir, mut runs) = (root.clone(), 0);
        let _wait = automatic::launch_with_runner(&core, &task, &dispatch, output, move |dispatch, prompt, output| {
            runs += 1;
            let input = prompt.write_for(cas_mux::SupervisorCli::Claude, output)?;
            if runs == 2 && !during {
                std::fs::write(cas_dir.join("lost"), "").unwrap();
                loop { std::thread::park(); }
            }
            let mut command = Command::new("sh");
            command.current_dir(&cas_dir).args(["-c", if runs == 1 { "echo review >> starts; cat review.json" }
                else { "echo pass >> starts; until [ -e finish ]; do sleep 0.02; done; cat pass.json" }]);
            if runs == 2 { std::fs::write(cas_dir.join("lost"), "").unwrap(); }
            let run = run_harness_with_timing(&cas_dir, dispatch, &mut command, &input, output, None,
                DispatchTiming { ceiling: Span::minutes(30), extension: Span::minutes(10), extension_lead: Span::minutes(2) }, None)?;
            Ok((automatic::HarnessRun::Exited(run), None))
        }).unwrap();
        until("the second pass is reached", &|| root.join("lost").exists()
            && (!during || std::fs::read_to_string(root.join("starts")).unwrap().contains("pass") && harness(&root, &dispatch.id).running));
        panic!("{}", Command::new("sh").args(["-c", ": > \"$0\"; exec sleep 300"]).arg(root.join("restarted")).exec());
    }

    for during in [false, true] {
        let mut delivery = train_delivery("epic/train", Some(SESSION), None);
        let (root, id) = (delivery.root.clone(), delivery.dispatch.id.clone());
        enable_second_pass(&root);
        std::fs::write(root.join("review.json"), blocked_review()).unwrap();
        std::fs::write(root.join("pass.json"), second_pass_answer(&[("1", "false"), ("2", "stands"), ("3", "false")])).unwrap();
        // The reviewer the restarted server finds: only a second pass may start.
        let account = delivery._env.home().join(".claude-review");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::write(account.join(".credentials.json"), "{}").unwrap();
        std::fs::write(account.join(".cas-claude-usage.json"), serde_json::json!({"identity":null, "observed_at":chrono::Utc::now(),
            "windows":[{"name":"5h", "used_percent":0.0, "spend_dollars":null,
                "reset_at":(chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()}]}).to_string()).unwrap();
        let bin = delivery._env.home().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        std::fs::write(&claude, r#"#!/bin/sh
case "$1" in
    --version) echo '9.9.9 (Claude Code)' ;;
    auth) echo '{"loggedIn":true}' ;;
    -p) if grep -q '^## The findings'; then echo pass; else echo review; fi >> "@ROOT@/starts"; cat "@ROOT@/pass.json" ;;
esac
"#.replace("@ROOT@", root.to_str().unwrap())).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        delivery._env.set("CAS_TEST_HUB_PATH", &bin);
        delivery._env.set("CAS_TEST_CLAUDE_BIN", &claude);

        let exact = format!("{}::second_pass_survives_a_daemon_restart_cas_0628aca5", module_path!().split_once("::").unwrap().1);
        let mut server = Command::new(std::env::current_exe().unwrap());
        server.args(["--exact", &exact, "--nocapture", "--test-threads=1"]).env("CAS_0628_ROOT", &root);
        if during { server.env("CAS_0628_DURING", "1"); }
        let mut server = server.spawn().unwrap();
        until("the server is replaced", &|| root.join("restarted").exists());
        if during {
            assert!(record_ended_reviews(&root, SESSION).unwrap().is_empty(), "the pass still runs");
            std::fs::write(root.join("finish"), "").unwrap();
            until("the pass ends", &|| !harness(&root, &id).running);
        }
        for submitted in [1, 0] {
            let submitting = record_ended_reviews(&root, SESSION).unwrap();
            assert_eq!(submitting.len(), submitted, "during={during}");
            submitting.into_iter().for_each(|verdict| verdict.join().unwrap());
        }
        let _ = server.kill();
        let _ = server.wait();
        let verdicts = crate::store::open_verification_store(&root).unwrap().get_for_task("cas-f638").unwrap();
        let [verdict] = &verdicts[..] else { panic!("{verdicts:?}") };
        assert_eq!(verdict.status, VerificationStatus::Rejected);
        assert_eq!(verdict.issues.iter().map(|issue| issue.triage.argued_away().is_some()).collect::<Vec<_>>(), [true, false, true],
            "during={during}: {}", verdict.summary);
        assert_eq!(std::fs::read_to_string(root.join("starts")).unwrap().lines().collect::<Vec<_>>(), ["review", "pass"], "during={during}");
    }
}
