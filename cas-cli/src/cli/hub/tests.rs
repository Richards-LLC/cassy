use super::lifecycle::{
    HubStartDecision, cleanup_stale_launcher_files_with, decide_live_start, process_image_replaced,
    resolved_tailscale_request, running_hub_satisfies_request, settle_pending_publication,
    should_start_stopped_hub, unavailable_update_transport, update_restart_spec,
};
use super::server::publication_cause_line;
use super::*;
use crate::test_env_guard::TestEnvGuard;

fn invocation(
    ancestors: &[&str],
    tty: bool,
) -> crate::config::operator_policy::InvocationContext {
    crate::config::operator_policy::InvocationContext {
        env_names: Default::default(),
        ancestors: ancestors.iter().map(|line| line.to_string()).collect(),
        stdin_is_terminal: tty,
        stdout_is_terminal: tty,
        cgroup: String::new(),
    }
}

/// cas-3c26: only the account's own hub is gated; a fixture hub under a
/// scratch HOME is not, and an unknown account home fails closed.
#[test]
fn cas_3c26_only_the_operators_own_hub_is_gated() {
    let account = tempfile::tempdir().unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let operator_hub = HubRuntimePaths::for_home(account.path());
    std::fs::create_dir_all(operator_hub.root()).unwrap();
    assert!(pairing_targets_operator_hub(
        operator_hub.root(),
        Some(account.path())
    ));
    let fixture_hub = HubRuntimePaths::for_home(fixture.path());
    assert!(!pairing_targets_operator_hub(
        fixture_hub.root(),
        Some(account.path())
    ));
    assert!(
        pairing_targets_operator_hub(fixture_hub.root(), None),
        "unknown fails closed"
    );
    // A symlink to the operator's hub is the operator's hub.
    let link = fixture.path().join("link-home");
    std::os::unix::fs::symlink(account.path(), &link).unwrap();
    assert!(pairing_targets_operator_hub(
        HubRuntimePaths::for_home(&link).root(),
        Some(account.path())
    ));
}

/// cas-3c26: an agent context is refused before any prompt, even through
/// a PTY wrapper; the operator must confirm the origin and scopes.
#[test]
fn cas_3c26_hub_pair_refuses_agents_and_requires_operator_confirmation() {
    let scopes = [Scope::MachineRead, Scope::PaneInput, Scope::MessageSend];
    let origin = "https://commander.example";
    let mut asked = Vec::new();

    let agent = invocation(&["script -qc cas hub pair", "claude"], true);
    let refused = pairing_admission(&agent, origin, &scopes, &mut |summary| {
        asked.push(summary.to_string());
        true
    })
    .unwrap_err();
    assert!(refused.contains("refused"), "{refused}");
    assert!(asked.is_empty(), "an agent is never even asked");

    let operator = invocation(&["-bash"], true);
    let declined = pairing_admission(&operator, origin, &scopes, &mut |summary| {
        asked.push(summary.to_string());
        false
    })
    .unwrap_err();
    assert!(declined.contains("not confirmed"), "{declined}");
    let summary = asked.pop().expect("the operator was asked");
    assert!(summary.contains(origin), "{summary}");
    assert!(summary.contains("pane:input"), "{summary}");
    assert!(summary.contains("message:send"), "{summary}");
    assert!(summary.to_lowercase().contains("control"), "{summary}");

    assert_eq!(
        pairing_admission(&operator, origin, &scopes, &mut |_| true),
        Ok(())
    );
    // No terminal, so no confirmation: refused.
    assert!(
        pairing_admission(&invocation(&["-bash"], false), origin, &scopes, &mut |_| {
            true
        })
        .is_err()
    );
}

#[test]
fn hub_log_lines_carry_an_rfc3339_utc_timestamp() {
    let message = "cas hub serve starting (tailscale_serve=false, bind=127.0.0.1:4173)";
    let line = hub_log_line(message);
    let (stamp, rest) = line.split_once(' ').unwrap();
    chrono::DateTime::parse_from_rfc3339(stamp)
        .unwrap_or_else(|error| panic!("{stamp:?} is not RFC 3339: {error}"));
    assert!(stamp.ends_with('Z'), "{stamp}");
    assert_eq!(rest, message);
}

fn record(version: &str, port: u16, tailscale_serve_port: Option<u16>) -> HubProcessRecord {
    HubProcessRecord {
        pid: 42,
        sid: None,
        pgid: None,
        bind: "127.0.0.1".to_owned(),
        port,
        version: version.to_owned(),
        started_at: "2026-09-01T12:00:00Z".to_owned(),
        cgroup: None,
        launched_by: None,
        launched_at: None,
        public_url: tailscale_serve_port.map(|port| format!("https://hub.example:{port}")),
        tailscale_serve_port,
        tailscale_cli: tailscale_serve_port.map(|_| "tailscale".to_owned()),
        tailscale_serve_target: tailscale_serve_port
            .map(|port| format!("http://127.0.0.1:{port}")),
        transport_warning: None,
        nofile_limit: None,
    }
}

/// cas-b790: pairing against the live hub's Tailscale Serve shim (the
/// release incident used 127.0.0.1:34501) is refused before any invitation,
/// naming the hub origin; the hub origin and remote URLs still pair, and
/// `cas hub status` prints the local origin to pair with.
#[test]
fn cas_b790_pairing_refuses_the_tailscale_shim_and_status_names_the_hub_origin() {
    let mut live = record("9.99.1", 4173, Some(443));
    live.tailscale_serve_target = Some("http://127.0.0.1:34501".to_owned());
    let shim = "http://127.0.0.1:34501";
    for (origin, hub_url) in [(shim, Some(shim)), (shim, None), ("http://127.0.0.1:4173", Some(shim)), ("http://localhost:34501", None)] {
        let refusal = pairing_origin_refusal(Some(&live), origin, hub_url)
            .unwrap_or_else(|| panic!("{origin} / {hub_url:?} pairs through the shim and must be refused"));
        assert!(refusal.contains("34501"));

        assert!(refusal.contains("https://hub.example:443"), "names the remote URL: {refusal}");
    }
    for (origin, hub_url) in [
        ("http://127.0.0.1:4173", Some("http://127.0.0.1:4173")),
        ("https://hub.petrastella.io", Some("https://hub.example:443")),
        ("http://127.0.0.1:29925", Some("https://journey-hub.ts.net:29927")),
    ] {
        assert_eq!(pairing_origin_refusal(Some(&live), origin, hub_url), None, "{origin} / {hub_url:?}");
    }
    assert_eq!(pairing_origin_refusal(None, shim, Some(shim)), None, "no hub record: nothing to compare");

    let rendered = render_status(&live, HubDisplayState::Running, "9.99.1");
    assert!(
        rendered.contains("Pair from this machine: cas hub pair --origin http://127.0.0.1:4173 --hub-url http://127.0.0.1:4173"),
        "{rendered}"
    );
    assert!(rendered.contains("http://127.0.0.1:34501 is the Tailscale Serve shim, not a pairing origin"), "{rendered}");
}

#[test]
fn missing_runtime_receipt_is_read_only_and_unknown() {
    use crate::hub::observation::ObservationState;
    let home = tempfile::tempdir().unwrap();
    let paths = HubRuntimePaths::for_home(home.path());
    let receipt = runtime_receipt(
        &paths,
        None,
        None,
        &HubTransportReport::ok("no CAS-created route"),
        chrono::Utc::now(),
    );
    assert_eq!(receipt.hub.state, ObservationState::Unknown);
    assert_eq!(receipt.serve_publication.state, ObservationState::Unknown);
    // Phase B supports Cloud presence; this local, read-only probe has no
    // authenticated Cloud snapshot and therefore cannot know its health.
    assert_eq!(
        receipt.independent_monitoring.state,
        ObservationState::Unknown
    );
    // pin: local diagnostic receipts name why remote monitoring is unknown.
    assert_eq!(receipt.independent_monitoring.reason, "cloud_snapshot_required");
    assert!(!home.path().join(".cas").exists());
}

#[test]
fn runtime_receipt_preserves_transport_failure_beside_healthy_loopback() {
    use crate::hub::observation::ObservationState;
    let home = tempfile::tempdir().unwrap();
    let paths = HubRuntimePaths::for_home(home.path());
    let live = record(env!("CARGO_PKG_VERSION"), DEFAULT_HUB_PORT, Some(443));
    let transport = HubTransportReport::fail("owned route missing", None, None);
    let receipt = runtime_receipt(
        &paths,
        Some(&live),
        Some(HubDisplayState::Running),
        &transport,
        chrono::Utc::now(),
    );
    assert_eq!(receipt.hub.state, ObservationState::Healthy);
    assert_eq!(receipt.serve_publication.state, ObservationState::Failed);
    assert_eq!(
        receipt.external_reachability.state,
        ObservationState::Unknown
    );
    assert_eq!(receipt.factory.jobs_resumed, None);
    assert!(!receipt.boot_prerequisites.reboot_verified);
}

#[test]
fn lifecycle_preserves_serve_port_but_never_overrides_opt_out() {
    let receipt = TailscaleServeReceipt {
        schema_version: 1,
        public_url: "https://hub.example/".to_owned(),
        local_target: "http://127.0.0.1:43813".to_owned(),
        https_port: 8443,
        created_by_cas: true,
        executable: "tailscale".to_owned(),
        socket: None,
        status_before: serde_json::json!({}),
        status_after: serde_json::json!({}),
        recorded_at: "2026-09-08T00:00:00Z".to_owned(),
    };

    assert_eq!(
        resolved_tailscale_request(true, 443, Some(&receipt)),
        (true, 8443)
    );
    assert_eq!(
        resolved_tailscale_request(true, 9443, Some(&receipt)),
        (true, 9443)
    );
    assert_eq!(
        resolved_tailscale_request(false, 443, Some(&receipt)),
        (false, 443)
    );
    assert_eq!(resolved_tailscale_request(true, 443, None), (true, 443));
}

#[test]
fn serve_report_fails_when_route_target_does_not_match_live_shim() {
    let mut live = record(env!("CARGO_PKG_VERSION"), DEFAULT_HUB_PORT, Some(443));
    live.tailscale_serve_target = Some("http://127.0.0.1:43813".to_owned());
    let receipt = TailscaleServeReceipt {
        schema_version: 1,
        public_url: "https://hub.example/".to_owned(),
        local_target: "http://127.0.0.1:43813".to_owned(),
        https_port: 443,
        created_by_cas: true,
        executable: "tailscale".to_owned(),
        socket: None,
        status_before: serde_json::json!({}),
        status_after: serde_json::json!({}),
        recorded_at: "2026-09-08T00:00:00Z".to_owned(),
    };

    let report = classify_tailscale_serve(
        Some(&live),
        true,
        Some(&receipt),
        &[("/".to_owned(), "http://127.0.0.1:33427".to_owned())],
    );
    assert_eq!(report.status, "fail");

    assert_eq!(report.expected_target.as_deref(), Some("http://127.0.0.1:43813"));
    assert_eq!(report.actual_target.as_deref(), Some("http://127.0.0.1:33427"));
    assert!(report
        .remedy
        .as_deref()
        .is_some_and(|remedy| remedy.contains("cas hub restart --tailscale-serve")));
    assert!(
        render_transport_status(&report)
            .starts_with("Tailscale Serve: FAIL - route target differs from the live hub shim\n"),
        "{}",
        render_transport_status(&report)
    );

    // GH #1258: after a reboot the route still names the recorded target,
    // but no live hub owns a shim behind it. Equal targets are not a
    // mismatch; the shim is missing.
    let orphaned = classify_tailscale_serve(
        Some(&live),
        false,
        Some(&receipt),
        &[("/".to_owned(), "http://127.0.0.1:43813".to_owned())],
    );
    assert_eq!(
        render_transport_status(&orphaned),
        "Tailscale Serve: FAIL - the hub owns no live Serve shim for its route\n  \
         route: http://127.0.0.1:43813\n  \
         remedy: Run `cas hub restart --tailscale-serve` to republish the route."
    );
}

#[test]
fn transport_status_renders_healthy_route_loopback_and_unavailable_shapes() {
    let healthy = HubTransportReport::ok(
        "Tailscale Serve route targets the live hub shim at http://127.0.0.1:38063",
    );
    assert_eq!(
        render_transport_status(&healthy),
        "Tailscale Serve: OK - route targets the live hub shim at http://127.0.0.1:38063"
    );

    let loopback = HubTransportReport::ok(
        "hub is loopback-only; no CAS-created Tailscale Serve route is recorded",
    );
    assert_eq!(
        render_transport_status(&loopback),
        "Tailscale Serve: OK - loopback-only; no CAS-created route"
    );

    let unavailable = HubTransportReport::ok(
        "hub is loopback-only; Tailscale Serve publication was unavailable: tailscale is not installed",
    );
    // cas-f461: the cause rides on its own row; assert it is carried, not its wording.
    let rendered = render_transport_status(&unavailable);
    assert!(rendered.starts_with("Tailscale Serve: WARN"), "{rendered}");
    assert!(rendered.contains("tailscale is not installed"), "cause dropped: {rendered}");
    let retrying = HubTransportReport::ok(
        "hub is loopback-only; Tailscale Serve publication unavailable: tailscale command timed out; publication retries automatically",
    );
    let rendered = render_transport_status(&retrying);
    assert!(rendered.contains("tailscale command timed out"), "cause dropped: {rendered}");
}

#[test]
fn publication_failure_reaches_stderr_once_per_distinct_cause() {
    let mut last = None;
    assert!(publication_cause_line(&mut last, "tailscale is not installed")
        .is_some_and(|line| line.contains("tailscale is not installed")));
    assert!(publication_cause_line(&mut last, "tailscale is not installed").is_none());
    assert!(publication_cause_line(&mut last, "tailscale command timed out")
        .is_some_and(|line| line.contains("timed out")));
}

#[test]
fn supervised_unavailable_transport_is_a_failure_with_one_recovery_command() {
    let report = HubTransportReport::supervised_unavailable("tailscale command timed out");
    assert!(report.is_failure());

    assert!(report
        .remedy
        .as_deref()
        .is_some_and(|remedy| remedy.contains(
            "cas hub restart --tailscale-serve"
        )));
    assert_eq!(
        render_transport_status(&report),
        "Tailscale Serve: FAIL - supervised hub is not publishable\n  Cause: tailscale command timed out\n  remedy: Run `cas hub restart --tailscale-serve`."
    );
}

#[test]
fn transport_status_renders_signed_in_loopback_warning() {
    let report = HubTransportReport::ok(
        "hub is loopback-only while Tailscale is signed in; run `cas hub restart --tailscale-serve` to publish the route",
    );
    assert_eq!(
        render_transport_status(&report),
        "Tailscale Serve: WARN - Tailscale is signed in; hub remains loopback-only"
    );
}

#[test]
fn wedged_lock_report_names_holder_and_force_remedy() {
    let holder = HubLockHolder {
        pid: 804,
        age: Some(Duration::from_secs(91)),
        phase: Some("starting".to_owned()),
        command: Some("cas hub serve".to_owned()),
    };
    let report = HubTransportReport::wedged_lock(&holder, true);

    assert_eq!(report.status, "fail");

    assert!(report
        .remedy
        .as_deref()
        .is_some_and(|remedy| remedy.contains("cas hub restart --force --tailscale-serve")));
    assert_eq!(
        render_transport_status(&report),
        "Tailscale Serve: FAIL - pid 804 is wedged in startup after 91s\n  remedy: Run `cas hub restart --force --tailscale-serve` to recover the hub."
    );
}

#[test]
fn slow_tailscale_start_is_still_starting_within_ensure_budget() {
    let holder = HubLockHolder {
        pid: 804,
        age: Some(Duration::from_secs(10)),
        phase: Some("starting".to_owned()),
        command: Some("cas hub serve --tailscale-serve".to_owned()),
    };
    let report = HubTransportReport::wedged_lock(&holder, true);

    assert!(
        report.remedy.as_deref().unwrap().contains("status` again"),
        "{:?}",
        report.remedy
    );
    assert_eq!(hub_launch_timeout(false), HUB_LAUNCH_TIMEOUT);
    assert!(hub_launch_timeout(true) > Duration::from_secs(10));
}

#[test]
fn running_lock_transport_failure_does_not_claim_startup_is_wedged() {
    let holder = HubLockHolder {
        pid: 804,
        age: Some(Duration::from_secs(91)),
        phase: Some("running".to_owned()),
        command: None,
    };
    let report = HubTransportReport::wedged_lock(&holder, true);
    let rendered = render_transport_status(&report);
    assert!(rendered.contains("but not answering"), "{rendered}");
    assert!(!rendered.contains("startup is wedged"), "{rendered}");
}

#[test]
fn bare_hub_defaults_to_status() {
    assert!(matches!(default_hub_command(), HubCommands::Status));
}

/// cas-bf90: the predicate that lets a losing concurrent lifecycle command
/// stop waiting on a lock the winner's healthy hub legitimately holds.
mod running_hub_satisfies {
    use super::*;

    const VERSION: &str = env!("CARGO_PKG_VERSION");
    /// The Serve port default, mirrored from `record.tailscale_serve_port.unwrap_or(443)`.
    const TS_PORT: u16 = 443;

    fn ephemeral_args() -> HubServeArgs {
        let mut args = HubServeArgs::default();
        args.port = 0;
        args
    }

    #[test]
    fn an_ephemeral_request_is_satisfied_by_any_kernel_assigned_port() {
        // The case that matters: `--port 0` is what the concurrent
        // lifecycle callers use, so if this were false the fix would be a
        // no-op exactly where the race happens.
        let live = record(VERSION, 35053, None);
        assert!(running_hub_satisfies_request(
            &live,
            &ephemeral_args(),
            false,
            TS_PORT,
            VERSION,
            false
        ));
    }

    #[test]
    fn an_explicit_port_request_is_not_satisfied_by_a_different_port() {
        let mut args = HubServeArgs::default();
        args.port = 4173;
        let live = record(VERSION, 35053, None);
        assert!(!running_hub_satisfies_request(
            &live,
            &args,
            false,
            TS_PORT,
            VERSION,
            false
        ));
    }

    #[test]
    fn a_version_mismatch_is_never_satisfying() {
        // Version drift must still force a restart: accepting an old binary
        // here would silently keep a stale hub alive.
        let stale = record("0.0.1-old", 35053, None);
        assert!(!running_hub_satisfies_request(
            &stale,
            &ephemeral_args(),
            false,
            TS_PORT,
            VERSION,
            false
        ));
    }

    #[test]
    fn tailscale_flag_drift_in_either_direction_is_not_satisfying() {
        let with_ts = record(VERSION, 35053, Some(TS_PORT));
        let without_ts = record(VERSION, 35053, None);
        // Wanted plain, found Serve-enabled.
        assert!(!running_hub_satisfies_request(
            &with_ts,
            &ephemeral_args(),
            false,
            TS_PORT,
            VERSION,
            false
        ));
        // Wanted Serve, found plain.
        assert!(!running_hub_satisfies_request(
            &without_ts,
            &ephemeral_args(),
            true,
            TS_PORT,
            VERSION,
            false
        ));
        // Wanted Serve, found Serve on the same port.
        assert!(running_hub_satisfies_request(
            &with_ts,
            &ephemeral_args(),
            true,
            TS_PORT,
            VERSION,
            false
        ));
    }

    #[test]
    fn a_different_tailscale_serve_port_is_not_satisfying() {
        let other_port = record(VERSION, 35053, Some(8443));
        assert!(!running_hub_satisfies_request(
            &other_port,
            &ephemeral_args(),
            true,
            TS_PORT,
            VERSION,
            false
        ));
    }

    #[test]
    fn a_different_bind_address_is_not_satisfying() {
        let mut live = record(VERSION, 35053, None);
        live.bind = "0.0.0.0".to_owned();
        assert!(!running_hub_satisfies_request(
            &live,
            &ephemeral_args(),
            false,
            TS_PORT,
            VERSION,
            false
        ));
    }

    #[test]
    fn a_loopback_fallback_settles_serve_only_in_auto_mode() {
        // The hub asked for Serve and fell back to loopback with a warning.
        let mut fallback = record(VERSION, 35053, None);
        fallback.tailscale_cli = Some("tailscale".to_owned());
        fallback.transport_warning = Some("tailscale CLI not found".to_owned());
        let args = ephemeral_args();
        // Auto keeps the live fallback while publication recovers, so a
        // concurrent lifecycle command does not restart or wait it out.
        assert!(running_hub_satisfies_request(
            &fallback, &args, true, TS_PORT, VERSION, false
        ));
        // Required mode still demands publication before accepting it.
        assert!(!running_hub_satisfies_request(
            &fallback, &args, true, TS_PORT, VERSION, true
        ));
        let mut keep_args = args;
        keep_args.port = 35053;
        assert_eq!(
            decide_live_start(&fallback, &keep_args, true, TS_PORT, VERSION, false),
            HubStartDecision::Keep
        );
        assert!(matches!(
            decide_live_start(&fallback, &keep_args, true, TS_PORT, VERSION, true),
            HubStartDecision::Restart { flags_differ: true, .. }
        ));
    }
}

#[test]
fn live_start_decision_table_covers_version_and_flag_drift() {
    let same_args = HubServeArgs::default();
    let cases = [
        (
            "same version and flags",
            record(env!("CARGO_PKG_VERSION"), DEFAULT_HUB_PORT, None),
            same_args.clone(),
            false,
            443,
            HubStartDecision::Keep,
        ),
        (
            "different version",
            record("3.4.1", DEFAULT_HUB_PORT, None),
            same_args.clone(),
            false,
            443,
            HubStartDecision::Restart {
                version_drift: true,
                flags_differ: false,
            },
        ),
        (
            "different listener port",
            record(env!("CARGO_PKG_VERSION"), DEFAULT_HUB_PORT, None),
            HubServeArgs {
                port: DEFAULT_HUB_PORT + 1,
                ..same_args.clone()
            },
            false,
            443,
            HubStartDecision::Restart {
                version_drift: false,
                flags_differ: true,
            },
        ),
        (
            "different tailscale flag",
            record(env!("CARGO_PKG_VERSION"), DEFAULT_HUB_PORT, None),
            same_args,
            true,
            443,
            HubStartDecision::Restart {
                version_drift: false,
                flags_differ: true,
            },
        ),
    ];

    for (name, live, args, tailscale_serve, tailscale_port, expected) in cases {
        assert_eq!(
            decide_live_start(
                &live,
                &args,
                tailscale_serve,
                tailscale_port,
                env!("CARGO_PKG_VERSION"),
                false,
            ),
            expected,
            "case: {name}"
        );
    }
}

#[test]
fn status_rendering_shows_record_and_binary_versions() {
    let running_version = "3.4.1";
    let binary_version = "3.7.7";
    let rendered = render_status(
        &record(running_version, DEFAULT_HUB_PORT, None),
        HubDisplayState::Running,
        binary_version,
    );
    assert!(rendered.contains(running_version), "{rendered}");
    assert!(rendered.contains(binary_version), "{rendered}");

}

#[test]
fn stale_status_rendering_shows_launcher_metadata() {
    let mut stale = record("3.4.1", DEFAULT_HUB_PORT, None);
    stale.launched_by = Some("update".to_owned());
    stale.launched_at = Some("2026-09-01T12:34:56Z".to_owned());
    let rendered = render_status(&stale, HubDisplayState::Exited, "3.7.7");

    assert!(rendered.contains(stale.launched_by.as_deref().unwrap()), "{rendered}");
    assert!(rendered.contains(stale.launched_at.as_deref().unwrap()), "{rendered}");
}

#[test]
fn stale_launcher_files_are_removed_without_touching_live_files() {
    let root = tempfile::tempdir().unwrap();
    let stale_pid = 111;
    let live_pid = 222;
    for extension in ["pid", "go", "error"] {
        std::fs::write(
            root.path().join(format!(".launcher-7-{stale_pid}.{extension}")),
            b"stale",
        )
        .unwrap();
        std::fs::write(
            root.path().join(format!(".launcher-8-{live_pid}.{extension}")),
            b"live",
        )
        .unwrap();
    }
    let unrelated = root.path().join(".launcher-unrelated.error");
    std::fs::write(&unrelated, b"unrelated").unwrap();

    cleanup_stale_launcher_files_with(root.path(), |pid| pid == live_pid);

    for extension in ["pid", "go", "error"] {
        assert!(
            !root
                .path()
                .join(format!(".launcher-7-{stale_pid}.{extension}"))
                .exists()
        );
        assert!(
            root.path()
                .join(format!(".launcher-8-{live_pid}.{extension}"))
                .exists()
        );
    }
    assert!(unrelated.exists());
}

/// cas-0140: the status screen tells a quiet audit log (OK, with the last
/// row's age) from a failing writer (FAIL, with since-when and why).
#[test]
fn status_audit_line_tells_a_quiet_log_from_a_failing_writer() {
    let temp = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let empty = crate::hub::audit_writer_report(temp.path(), now);
    assert!(!empty.is_failure());
    std::fs::write(temp.path().join(crate::hub::AUDIT_LOG_FILE), b"{}\n").unwrap();
    let quiet = crate::hub::audit_writer_report(temp.path(), now + chrono::Duration::hours(18));
    assert!(!quiet.is_failure());
    let quiet_text = render_audit_status(&quiet);
    assert!(quiet_text.lines().all(|line| line.chars().count() <= 80), "{quiet_text}");
    let failure = crate::hub::AuditHealth {
        failing_since: now,
        last_failure_at: now,
        failures: 3,
        last_action: "dpop_auth".into(),
        last_error: "hub auth state must have mode 0600".into(),
    };
    std::fs::write(temp.path().join(crate::hub::AUDIT_HEALTH_FILE), serde_json::to_vec(&failure).unwrap()).unwrap();
    let failing = crate::hub::audit_writer_report(temp.path(), now);
    assert!(failing.is_failure());
    let line = render_audit_status(&failing);
    assert!(line.contains(&failure.last_action) && line.contains(&failure.last_error), "{line}");
    let json = serde_json::to_value(&failing).unwrap();
    assert_eq!(json["status"], "failing");
    assert_eq!(json["failure"]["failures"], failure.failures);
}

#[test]
fn status_text_and_json_distinguish_lifecycle_states() {
    let record = record("3.4.1", DEFAULT_HUB_PORT, None);
    for (state, kind) in [
        (HubDisplayState::Exited, "exited"),
        (HubDisplayState::Starting { age_secs: 3, wedged: false }, "starting"),
        (HubDisplayState::Starting { age_secs: 12, wedged: true }, "startup_wedged"),
        (HubDisplayState::Stopping { age_secs: 4 }, "stopping"),
        (HubDisplayState::Unresponsive { age_secs: 91 }, "unresponsive"),
        (HubDisplayState::Running, "running"),
    ] {
        let rendered = render_status(&record, state, "3.7.7");
        let json = hub_state_json(state, record.pid);
        assert!(!rendered.is_empty());
        assert_eq!(json["kind"], kind);
        assert_eq!(json["pid"], record.pid);
        if state == (HubDisplayState::Unresponsive { age_secs: 91 }) {
            let _ = json["remedy"].as_str().unwrap();
        }
    }
    let served = self::record("3.4.1", DEFAULT_HUB_PORT, Some(443));
    let rendered = render_status(&served, HubDisplayState::Exited, "3.7.7");
    let json = hub_record_state_json(&served, HubDisplayState::Exited);

    let _ = json["remedy"].as_str().unwrap();
}

#[test]
fn live_process_classification_uses_lock_phase_without_changing_readiness() {
    let temp = crate::test_paths::private_hub_tempdir();
    let paths = HubRuntimePaths::new(temp.path());
    let mut lock = paths.acquire_instance_lock().unwrap();
    let mut record = record(env!("CARGO_PKG_VERSION"), 0, None);
    record.pid = std::process::id();
    record.started_at = chrono::Utc::now().to_rfc3339();
    paths.write_process_record(&record).unwrap();

    assert!(matches!(hub_display_state(&paths, &record), HubDisplayState::Starting { wedged: false, .. }));
    lock.set_phase("running").unwrap();
    assert!(matches!(hub_display_state(&paths, &record), HubDisplayState::Unresponsive { .. }));
    record.pid = 999_999;
    assert_eq!(hub_display_state(&paths, &record), HubDisplayState::Exited);
}

#[test]
fn lock_holder_termination_label_names_its_phase() {
    let paths = HubRuntimePaths::new("/nonexistent/cas-c67c");
    let mut holder = HubLockHolder {
        pid: 804,
        age: Some(Duration::from_secs(91)),
        phase: Some("starting".to_owned()),
        command: None,
    };
    assert!(lock_holder_termination_message(&paths, &holder).contains("wedged in startup"));
    holder.phase = Some("running".to_owned());
    let message = lock_holder_termination_message(&paths, &holder);
    assert!(message.contains("but not answering"), "{message}");
    holder.phase = Some("stopping".to_owned());
    assert!(lock_holder_termination_message(&paths, &holder).contains("is stopping"));
}

#[test]
fn update_publication_policy_ignores_old_record_flags_and_honors_opt_out() {
    let old = record("3.4.1", 4310, None);
    let spec =
        update_restart_spec(Some(&old), None, HubTransportMode::Auto).unwrap();
    assert!(
        spec.transport_mode.publishes(),
        "old loopback record must adopt the default"
    );
    assert_eq!(spec.port, old.port);
    let published = record("3.4.1", 4310, Some(8443));
    let disabled = update_restart_spec(
        Some(&published),
        None,
        HubTransportMode::Loopback,
    )
    .unwrap();
    assert!(
        !disabled.transport_mode.publishes(),
        "config=false overrides old publication"
    );
    assert_eq!(disabled.tailscale_port, 8443);
    assert!(
        tailscale_policy(true, false, false),
        "explicit enable overrides config"
    );
    assert!(
        !tailscale_policy(false, true, true),
        "explicit disable overrides default"
    );
}

#[test]
fn stopped_hub_start_requires_installed_service_or_existing_identity() {
    assert!(should_start_stopped_hub(true, false));
    assert!(should_start_stopped_hub(false, true));
    assert!(!should_start_stopped_hub(false, false));
}

#[test]
fn auto_publication_failure_keeps_local_service_cas_3f03e() {
    assert!(!publication_failure_is_fatal(HubTransportMode::Auto));
    assert!(publication_failure_is_fatal(HubTransportMode::Required));
    assert!(!publication_failure_is_fatal(HubTransportMode::Loopback));
}

#[test]
fn host_hub_transport_mode_survives_config_round_trip_cas_3f03e() {
    let env = TestEnvGuard::temp_home();
    let root = env.home().join(".cas");
    let mut config = Config::default();
    assert_eq!(config.get("hub.transport_mode").as_deref(), Some("auto"));
    for mode in ["required", "loopback", "auto"] {
        config.set("hub.transport_mode", mode).unwrap();
        config.save(&root).unwrap();
        let loaded = Config::load(&root).unwrap();
        assert_eq!(loaded.get("hub.transport_mode").as_deref(), Some(mode));
        // Restart and update resolve the host file, not a stale process record.
        let policy = host_transport_mode().unwrap();
        assert_eq!(policy.as_str(), mode);
        let spec = update_restart_spec(Some(&record("old", 4310, Some(8443))), None, policy).unwrap();
        assert_eq!(spec.transport_mode, policy);
        assert_eq!(spec.transport_mode.publishes(), mode != "loopback");
        assert_eq!(policy.require_publication(false).is_err(), mode == "required");
        assert!(policy.require_publication(true).is_ok());
    }
    assert!(config.set("hub.transport_mode", "invalid").is_err());
    // Existing host opt-outs remain effective until a mode is explicitly set.
    let legacy: Config = toml::from_str("[hub]\ntailscale_serve = false\n").unwrap();
    assert_eq!(legacy.get("hub.transport_mode").as_deref(), Some("loopback"));
}

/// GH #1643: soundwave's Nov 7 update warned "inactive ... loopback-only"
/// while background publication was about to succeed. The update waits
/// for the attempt to settle; a real failure is not waited on and warns.
#[test]
fn update_waits_for_pending_publication_before_warning_gh_1643() {
    let dir = crate::test_paths::private_hub_tempdir();
    let paths = HubRuntimePaths::new(dir.path());
    let mut pending = record("9.99.0", 42047, None);
    pending.transport_warning = Some(PUBLICATION_PENDING.to_owned());
    paths.write_process_record(&pending).unwrap();
    let publisher = {
        let paths = paths.clone();
        std::thread::spawn(move || {
            paths.write_process_record(&record("9.99.0", 42047, Some(443))).unwrap();
        })
    };
    let settled = settle_pending_publication(&paths, pending, Duration::from_secs(10));
    publisher.join().unwrap();
    assert_eq!(settled.transport_warning, None);
    assert!(settled.public_url.is_some(), "the published URL is probed next");

    let mut inactive = record("9.99.0", 42047, None);
    inactive.transport_warning = Some("tailscale CLI is unavailable".to_owned());
    let settled = settle_pending_publication(&paths, inactive, Duration::from_secs(10));
    assert_eq!(unavailable_update_transport(settled.transport_warning.as_deref().unwrap()).transport_verified, Some(false));
}

#[test]
fn update_transport_failure_is_a_warning_with_working_recovery() {
    let verification = unavailable_update_transport("tailscale CLI is unavailable");
    assert_eq!(verification.transport_verified, Some(false));
    assert!(verification.transport_warning.is_some());
    assert!(verification.remedy.unwrap().contains("automatically"),
        "Auto publication recovery must not require an operator restart");
}

/// cas-c393: replacing the hub binary in place with the same version leaves
/// the running image deleted; `cas update` must see that and restart it.
#[cfg(target_os = "linux")]
#[test]
fn replaced_hub_image_is_detected_despite_matching_version() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("cas");
    // Not /bin/sleep: a uutils multicall refuses to run under another name.
    std::fs::copy("/bin/sh", &binary).unwrap();
    let mut child = (0..50)
        .find_map(|_| match std::process::Command::new(&binary)
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
        {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
                None
            }
            spawned => Some(spawned.unwrap()),
        })
        .expect("spawn copied binary");
    assert!(!process_image_replaced(child.id()));
    std::fs::remove_file(&binary).unwrap();
    std::fs::copy("/bin/sh", &binary).unwrap();
    let replaced = process_image_replaced(child.id());
    let _ = child.kill();
    let _ = child.wait();
    assert!(replaced);
}
