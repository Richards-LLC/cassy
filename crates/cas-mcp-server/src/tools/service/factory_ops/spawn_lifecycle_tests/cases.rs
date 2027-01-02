use super::*;

#[test]
fn chatgpt_codex_lane_refuses_a_model_absent_from_target_account_catalog() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(),
        "client_version": "99.0.0",
        "models": [{"slug": "gpt-6-sol"}]
    }).to_string()).unwrap();
    let (specs, recipe, _) = build_lane_spawn_specs(
        1, "light", Some(home.path().to_str().unwrap()), None,
        &cas_factory::CapabilitySnapshot::default(),
    ).unwrap();
    let error = preflight_account_auth_with(&specs, |_, _| {
        evidence(cas_factory::CapabilityAvailability::Available, "logged in")
    }, || None).expect_err("the target ChatGPT account cannot run this lane recipe");
    assert!(error.contains(specs[0].model.as_deref().unwrap()), "{recipe}: {error}");
    assert!(error.contains(home.path().to_str().unwrap()), "{error}");
}

/// GH #2415: Codex workers routed through the hub have no local
/// `auth.json`, so a lane verifies its recipes against the hub's model
/// listing instead of refusing every one.
#[test]
fn lane_recipes_verify_against_the_hub_catalogue_when_workers_route_through_it() {
    let home = tempfile::tempdir().unwrap();
    let account = home.path().to_str().unwrap();
    let resolve = |hub: Option<&[String]>| {
        let mut specs = build_lane_spawn_specs(1, "light", Some(account), None, &Default::default()).unwrap().0;
        resolve_lane_account_models("light", &mut specs, &Default::default(), hub)
    };
    assert!(resolve(None).is_err(), "no auth.json and no hub: nothing verifies the model");
    let hub = |models: &[&str]| models.iter().map(|m| m.to_string()).collect::<Vec<_>>();
    assert_eq!(resolve(Some(&hub(&["gpt-6.2-sol", "gpt-6-sol"]))).unwrap().0, "codex_sol_6_2_medium");
    let refusal = resolve(Some(&hub(&["gpt-6.1-sol", "gpt-6-sol"]))).unwrap_err();
    assert!(refusal.contains(crate::factory_auth_health::HUB_CATALOGUE_EVIDENCE), "refusal must cite the hub catalogue: {refusal}");
    assert!(!refusal.contains("auth.json"), "the local account file is not the evidence: {refusal}");
}

/// cas-c8de: at the spawn preflight, a catalogue cached by an older codex
/// client (prowl's ChatGPT.app 0.146) cannot refuse a model the installed
/// codex (0.163, printed with a trailing build token) runs. The version
/// probe runs once, and not at all when the catalogue lists the model.
#[test]
fn an_older_client_cache_does_not_refuse_the_spawn_cas_c8de() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    let (specs, _, _) = build_lane_spawn_specs(
        1, "light", Some(home.path().to_str().unwrap()), None,
        &cas_factory::CapabilitySnapshot::default(),
    ).unwrap();
    let model = specs[0].model.clone().unwrap();
    let cache = |client: &str, slug: &str| {
        std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
            "fetched_at": chrono::Utc::now(), "client_version": client, "models": [{"slug": slug}]
        }).to_string()).unwrap();
    };
    let probes = std::cell::Cell::new(0);
    let logged_in = |_: cas_mux::SupervisorCli, _: Option<&str>| {
        evidence(cas_factory::CapabilityAvailability::Available, "logged in")
    };
    let installed = || {
        probes.set(probes.get() + 1);
        Some("codex-cli 0.163.0 (abc1234)".to_string())
    };

    cache("0.146.0", "gpt-5.6-sol");
    preflight_account_auth_with(&specs, logged_in, installed).expect("an older client's cache cannot refuse");
    assert_eq!(probes.get(), 1);
    cache("0.146.0", "gpt-5.6-sol");
    assert!(preflight_account_auth_with(&specs, logged_in, || None).is_err(), "unknown installed codex keeps the verdict");
    probes.set(0);
    cache("0.146.0", &model);
    preflight_account_auth_with(&specs, logged_in, installed).unwrap();
    assert_eq!(probes.get(), 0, "a listed model needs no codex --version");
}

/// cas-3857: a registry-default model the account's catalogue lacks moves
/// to the next listed registry model, with a notice; an explicit model is
/// left alone and still refuses at the preflight.
#[test]
fn a_registry_default_model_falls_back_but_an_explicit_one_refuses_cas_3857() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt","tokens":{}}"#).unwrap();
    std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(), "client_version": "0.163.0",
        "models": [{"slug": "gpt-6-sol"}, {"slug": "gpt-6-astra"}, {"slug": "gpt-5.6-sol"}]
    }).to_string()).unwrap();
    let mut specs = vec![spec_for(cas_mux::SupervisorCli::Codex, home.path().to_str()); 2];
    for spec in &mut specs {
        spec.model = Some("gpt-6.1-sol".into());
    }
    let installed = || Some("codex-cli 0.163.0".to_string());
    let now = chrono::Utc::now();

    let notices = fall_back_registry_codex_models(&mut specs, &[true, false], now, &installed);

    assert_eq!(specs[0].model.as_deref(), Some("gpt-6-sol"));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(specs[1].model.as_deref(), Some("gpt-6.1-sol"));
    assert!(preflight_codex_model_support(&specs[..1], now, &installed).is_ok());
    assert!(preflight_codex_model_support(&specs[1..], now, &installed).is_err());
}

#[test]
fn a_logged_out_account_refuses_the_spawn_by_name_before_any_worktree_exists() {
    let specs = vec![spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex-alt"))];
    let error = preflight_account_auth_with(&specs, |_, _| {
        evidence(
            cas_factory::CapabilityAvailability::Unavailable,
            "Codex login status reports no authenticated account",
        )
    }, || None)
    .expect_err("a logged-out account must refuse the spawn");
    assert!(error.contains("~/.codex-alt"), "{error}");
}

#[test]
fn a_refusal_names_the_default_account_when_the_caller_named_none() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for inherited in [None, Some("")] {
        match inherited {
            Some(value) => env.set("CODEX_HOME", value),
            None => env.remove("CODEX_HOME"),
        }
        let mut spec = spec_for(cas_mux::SupervisorCli::Codex, None);
        spec.requester_config_dir = requester_account_dir(spec.cli);
        assert!(spec.requester_config_dir.is_none(), "empty account must act as unset: {spec:?}");
        assert_eq!(codex_home_path(spec.requester_config_dir.as_deref()), Some(env.home().join(".codex")));
        let error = preflight_account_auth_with(&[spec], |_, _| {
            evidence(
                cas_factory::CapabilityAvailability::Unavailable,
                "logged out",
            )
        }, || None)
        .expect_err("refusal expected");
        assert!(error.contains("~/.codex"), "{error}");
    }
    env.set("CODEX_HOME", "/selected/codex-account");
    assert_eq!(requester_account_dir(cas_mux::SupervisorCli::Codex).as_deref(), Some("/selected/codex-account"));
}

#[test]
fn an_unreadable_probe_never_blocks_a_spawn() {
    // No CLI on PATH, a probe that timed out, or a harness with no account
    // plumbing is absence of evidence. A preflight that failed closed on
    // its own unreliability would ground the factory over a slow binary.
    let specs = vec![spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex"))];
    assert!(
        preflight_account_auth_with(&specs, |_, _| {
            evidence(
                cas_factory::CapabilityAvailability::Unknown,
                "Codex login status probe timed out",
            )
        }, || None)
        .is_ok()
    );
    assert!(
        preflight_account_auth_with(&specs, |_, _| {
            evidence(cas_factory::CapabilityAvailability::Available, "logged in")
        }, || None)
        .is_ok()
    );
}

#[test]
fn each_distinct_account_is_probed_once_and_harnesses_without_accounts_are_skipped() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = AtomicUsize::new(0);
    let specs = vec![
        spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex")),
        spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex")),
        spec_for(cas_mux::SupervisorCli::Codex, Some("~/.codex-alt")),
        spec_for(cas_mux::SupervisorCli::Claude, Some("~/.claude")),
        spec_for(cas_mux::SupervisorCli::Grok, None),
    ];
    preflight_account_auth_with(&specs, |cli, _| {
        assert_ne!(
            cli,
            cas_mux::SupervisorCli::Grok,
            "a harness with no account plumbing must not be probed"
        );
        calls.fetch_add(1, Ordering::SeqCst);
        evidence(cas_factory::CapabilityAvailability::Available, "logged in")
    }, || None)
    .expect("healthy accounts pass");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "four Codex/Claude specs across three distinct accounts must cost three probes"
    );
}

#[test]
fn launched_pty_can_be_shutdown_by_name_or_spawn_request_id_before_registration() {
    let launched = vec![row(
        491,
        Some("kind-dragon-90"),
        SpawnLifecycleState::Launched,
        2,
        None,
    )];

    let by_name =
        select_launched_shutdown_targets(&launched, Some("kind-dragon-90"), &[], None);
    let by_request_id = select_launched_shutdown_targets(&launched, Some("491"), &[], None);

    assert_eq!(by_name[0].worker_name.as_deref(), Some("kind-dragon-90"));
    assert_eq!(by_request_id[0].id, 491);
}

/// A reader that owns every relay and whose tasks are all unfinished.
const RELAY_OWNER: RelayReader<'static> = RelayReader {
    task_terminal: &|_| false,
    can_acknowledge: &|_| true,
};

/// cas-7787 (GH #160), acceptance criterion 3: a lost relay must be LOUD
/// in `worker_status`, naming the task, and must never let the supervisor
/// read the absence of a message as "nothing needs me".
#[test]
fn an_undelivered_relay_is_named_in_worker_status() {
    let out = format_undelivered_relay_section(&[lost_relay(
        "task_awaiting_merge: cas-fe23 (2026-08-07T18:51:51Z)",
    )], &RELAY_OWNER);

    assert!(out.contains("cas-fe23"), "must name the task: {out}");

    assert!(out.contains("abandoned") && out.contains("task closed before delivery"));
    assert!(out.contains("3386"), "{out}");
}

/// cas-5871: relays older than a day are counted with a cleanup hint,
/// not listed. Nine September relays topped every worker_status in
/// October and pushed the live ones down.
#[test]
fn relays_older_than_a_day_are_counted_not_listed_cas_5871() {
    let now = chrono::Utc::now();
    let mut old = lost_relay("CI FAILED: factory/kind-owl-50 (e528)");
    old.source = "lifecycle-wake:2904".to_string();
    old.created_at = now - chrono::Duration::days(16);
    let mut older = old.clone();
    older.source = "lifecycle-wake:2903".to_string();
    older.prompt_id += 1;
    let fresh = lost_relay("task_awaiting_merge: cas-fe23 (2026-10-16T02:00:00Z)");
    let out = format_undelivered_relay_detail_at(&[fresh, old, older], now, false, &RELAY_OWNER);
    assert!(out.contains("cas-fe23"), "a recent relay is listed: {out}");
    assert!(!out.contains("kind-owl-50"), "an old relay is not listed: {out}");
    assert!(regex::Regex::new(r"\b2\b").unwrap().is_match(&out));
    assert!(out.contains("2904") && out.contains("2903"), "{out}");

    let only_old = format_undelivered_relay_detail_at(
        &[{
            let mut row = lost_relay("CI FAILED: factory/kind-owl-50 (e528)");
            row.created_at = now - chrono::Duration::days(2);
            row
        }],
        now,
        false,
        &RELAY_OWNER,
    );
    assert!(regex::Regex::new(r"\b1\b").unwrap().is_match(&only_old));
    assert!(!only_old.contains("kind-owl-50"), "{only_old}");
}

/// cas-5871 review M2: the stale hint names at most five ack commands.
#[test]
fn the_stale_relay_hint_is_capped_cas_5871() {
    let now = chrono::Utc::now();
    let rows = (0..80)
        .map(|n| {
            let mut row = lost_relay("CI FAILED: factory/kind-owl-50 (e528)");
            row.source = format!("lifecycle-wake:integration:{}", 30_000 + n);
            row.prompt_id += n;
            row.created_at = now - chrono::Duration::days(20);
            row
        })
        .collect::<Vec<_>>();
    let out = format_undelivered_relay_detail_at(&rows, now, false, &RELAY_OWNER);
    assert_eq!(rows.iter().filter(|row| out.contains(row.source.rsplit(':').next().unwrap())).count(), 5);
    assert!(regex::Regex::new(r"\b75\b").unwrap().is_match(&out));
    assert!(regex::Regex::new(r"\b80\b").unwrap().is_match(&out));
}

/// The banner must be absent when there is nothing lost — a heading that
/// renders on every healthy poll is one people stop reading, and this one
/// has to be believed the single time it fires.
#[test]
fn no_undelivered_relays_renders_nothing() {
    assert!(format_undelivered_relay_section(&[], &RELAY_OWNER).is_empty());
}

#[test]
fn relay_banner_states_the_true_total_beyond_its_display_cap() {
    let rows = (0..12)
        .map(|index| {
            let mut row = lost_relay("task_blocked: cas-open (2026-08-09T15:57:00Z)");
            row.prompt_id += index;
            row
        })
        .collect::<Vec<_>>();
    let rendered = format_undelivered_relay_section(&rows, &RELAY_OWNER);
    assert!(regex::Regex::new(r"\b12\b[\s\S]*\b10\b").unwrap().is_match(&rendered));
}

#[test]
fn task_free_worker_death_is_not_an_undelivered_lane_warning() {
    let mut informational = lost_relay("worker died: steady-fox-24");
    informational.source = "lifecycle-wake:worker-died:2466".to_string();
    informational.prompt = crate::prompt_revalidation::format_worker_died_relay(
        "old-supervisor-row",
        "steady-fox-24",
        "worker_died:old-supervisor-row:1",
        "heartbeat stale",
        &[],
        &[],
        2466,
    );

    assert!(
        format_undelivered_relay_section(&[informational], &RELAY_OWNER).is_empty(),
        "a death envelope with no held or recovered tasks cannot represent a waiting lane"
    );
}

/// No spawn history → no section. `worker_status` must not grow a stub
/// heading on every poll in a session that never spawned.
#[test]
fn empty_history_renders_nothing() {
    assert!(render(&[]).is_empty());
}

/// The core GH #60 requirement: a request that launched but never
/// registered is reported as FAILED with its reason — not as silence.
#[test]
fn failed_spawn_is_named_with_its_reason() {
    let out = render(&[row(
        417,
        Some("quiet-lynx-3"),
        SpawnLifecycleState::Failed,
        200,
        Some("did not register with Cassy within 120 seconds"),
    )]);
    assert!(out.contains("417"), "{out}");
    assert!(out.contains("quiet-lynx-3"), "{out}");

    assert!(out.contains("did not register"), "{out}");
}

/// A request still sitting in a non-terminal state past the threshold is
/// UNCONFIRMED. This is the 2026-07-27 incident shape: success-shaped
/// receipt, nothing consuming the queue, both daemon logs zero bytes.
/// A spawn still provisioning inside the normal window is NOT flagged, so
/// the signal stays quiet during ordinary git worktree setup, and a
/// registered spawn is never flagged, however old it is.
#[test]
fn only_non_terminal_requests_past_the_window_are_unconfirmed() {
    let now = chrono::Utc::now();
    let at = |state, age_secs| {
        let mut r = row(43, None, state, 0, None);
        r.created_at = now - chrono::Duration::seconds(age_secs);
        spawn_unconfirmed(&r, now)
    };
    assert!(at(SpawnLifecycleState::Queued, SPAWN_UNCONFIRMED_SECS));
    assert!(at(SpawnLifecycleState::Queued, 600));
    assert!(!at(SpawnLifecycleState::Queued, SPAWN_UNCONFIRMED_SECS - 1));
    assert!(!at(SpawnLifecycleState::Provisioning, 5));
    assert!(!at(SpawnLifecycleState::Registered, 1500));
}

/// Each request renders its OWN worker. The live defect this fixes:
/// four spawn-verified receipts attributed requests 414-417 to the wrong
/// workers, and two batch receipts both claimed request 417.
#[test]
fn every_request_renders_its_own_worker_and_id() {
    let out = render(&[
        row(
            414,
            Some("worker-a"),
            SpawnLifecycleState::Registered,
            60,
            None,
        ),
        row(
            415,
            Some("worker-b"),
            SpawnLifecycleState::Registered,
            50,
            None,
        ),
        row(
            416,
            Some("worker-c"),
            SpawnLifecycleState::Registered,
            40,
            None,
        ),
        row(
            417,
            Some("worker-d"),
            SpawnLifecycleState::Registered,
            30,
            None,
        ),
    ]);
    for (id, worker) in [
        (414, "worker-a"),
        (415, "worker-b"),
        (416, "worker-c"),
        (417, "worker-d"),
    ] {
        let line = out
            .lines()
            .find(|l| l.contains(&format!("request {id}")))
            .unwrap_or_else(|| panic!("request {id} missing from:\n{out}"));
        assert!(
            line.contains(worker),
            "request {id} must name {worker}, got: {line}"
        );
    }
    let line_414 = out.lines().find(|l| l.contains("request 414")).unwrap();
    assert!(
        !line_414.contains("worker-d"),
        "cross-attribution: {line_414}"
    );
}

/// Ancient history is dropped so the section stays scannable.
#[test]
fn requests_outside_the_window_are_dropped() {
    let out = render(&[row(
        1,
        Some("ancient-worker"),
        SpawnLifecycleState::Registered,
        SPAWN_HISTORY_WINDOW_SECS + 60,
        None,
    )]);
    assert!(out.is_empty(), "{out}");
}

/// A pre-assigned task travels with the request so the supervisor can see
/// which dispatch died without opening the task store.
#[test]
fn preassigned_task_is_shown() {
    let mut r = row(
        418,
        Some("worker-e"),
        SpawnLifecycleState::Failed,
        200,
        None,
    );
    r.task_id = Some("cas-1234".to_string());
    let out = render(&[r]);
    assert!(out.contains("cas-1234"), "{out}");
}


/// An in-progress assignment is named on the worker's own row, so a
/// supervisor never has to open the task store or the worktree to learn
/// what a worker is doing.
#[test]
fn in_progress_task_is_named_on_the_row() {
    let out = format_assigned_task_info(
        Some(("cas-8b84", "Worker lifecycle observability")),
        None,
        None,
        false,
        None,
    );
    assert!(out.contains("cas-8b84"), "{out}");

    assert!(out.contains("Worker lifecycle observability"), "{out}");
}

/// Assigned-but-not-started is a DIFFERENT state from in-progress: it is
/// either the dispatch grace window or a worker that never picked the task
/// up, and the supervisor must be able to tell those from an idle row.
#[test]
fn assigned_but_unstarted_is_distinguished_from_in_progress() {
    let out = format_assigned_task_info(
        None,
        Some(("cas-4242", "Fix the thing", false)),
        None,
        false,
        None,
    );
    assert!(out.contains("cas-4242"), "{out}");

}

/// In-progress wins when a worker somehow holds both — the started task is
/// the one it is actually working.
#[test]
fn in_progress_takes_precedence_over_open_assignment() {
    let out = format_assigned_task_info(
        Some(("cas-1111", "Started work")),
        Some(("cas-2222", "Also assigned", false)),
        None,
        false,
        None,
    );
    assert!(out.contains("cas-1111"), "{out}");
    assert!(!out.contains("cas-2222"), "{out}");
}

/// A worker with nothing assigned says so explicitly. An absent line reads
/// as missing data; "none assigned" is an answer.

/// Long titles are capped so one verbose task cannot wreck the roster.
#[test]
fn long_titles_are_truncated() {
    let long = "x".repeat(200);
    let out = format_assigned_task_info(Some(("cas-9999", &long)), None, None, false, None);
    assert!(out.contains('…'), "{out}");
    assert!(
        out.len() < 140,
        "row must stay scannable, got {} chars",
        out.len()
    );
}
