use super::*;
use crate::test_env_guard::TestEnvGuard;

/// Point the manager at a temp directory instead of `~/.claude/teams/...`
/// so the test doesn't collide with real factory sessions. We keep the
/// production constructor in place and just override the internal paths;
/// that also exercises the real file layout the supervisor CLI sees.
fn manager_in(tmp: &std::path::Path, name: &str) -> TeamsManager {
    let teams_dir = tmp.join(".claude").join("teams").join(name);
    let inboxes_dir = teams_dir.join("inboxes");
    TeamsManager {
        team_name: name.to_string(),
        teams_dir,
        inboxes_dir,
        config: std::sync::Mutex::new(None),
    }
}

fn owned_team_in(home: &std::path::Path, name: &str, pid: u32) -> TeamsManager {
    let manager = manager_in(home, name);
    manager
        .init_team_config(
            &["first-worker".into()],
            home,
            &std::collections::HashMap::new(),
            "live-lead-session",
        )
        .unwrap();
    let mut config = manager.config.lock().unwrap();
    let roster = config.as_mut().unwrap();
    roster.cas_home = Some(home.to_path_buf());
    roster.cas_daemon_pid = Some(pid);
    std::fs::write(
        manager.teams_dir.join("config.json"),
        serde_json::to_string_pretty(roster).unwrap(),
    )
    .unwrap();
    drop(config);
    manager
}

// app-test #[test]
pub fn foreign_home_cleanup_never_deletes_shared_claude_teams() {
    let owner = tempfile::tempdir().unwrap();
    let rig_home = tempfile::tempdir().unwrap();
    let manager = owned_team_in(owner.path(), "live-session", std::process::id());
    // Missing sockets in a QA HOME previously deleted this entire tree.
    let root = owner.path().join(".claude/teams");
    TeamsManager::cleanup_orphans_in(
        rig_home.path(),
        &root,
        std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
    );
    assert!(manager.teams_dir.join("config.json").is_file());
    assert!(manager.inboxes_dir.join("supervisor.json").is_file());
}

// app-test #[test]
pub fn orphan_cleanup_requires_owner_dead_pid_and_old_tree() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".claude/teams");
    let live = owned_team_in(home.path(), "live", std::process::id());
    let dead_pid = i32::MAX as u32;
    assert!(!cas_runtime::process_liveness::pid_alive(dead_pid));
    let dead = owned_team_in(home.path(), "dead", dead_pid);
    let socket = owned_team_in(home.path(), "socket", dead_pid);
    std::fs::create_dir_all(home.path().join(".cas")).unwrap();
    std::fs::write(
        home.path().join(".cas/factory-socket.sock"),
        "socket marker",
    )
    .unwrap();
    // A foreign or legacy Claude tree is never ours to reap.
    let legacy = owned_team_in(home.path(), "legacy", dead_pid);
    let mut config = legacy.config.lock().unwrap().clone().unwrap();
    config.cas_home = None;
    std::fs::write(
        legacy.teams_dir.join("config.json"),
        serde_json::to_string(&config).unwrap(),
    )
    .unwrap();

    TeamsManager::cleanup_orphans_in(home.path(), &root, std::time::SystemTime::now());
    assert!(
        dead.teams_dir.exists(),
        "recent startup without a socket is not orphaned"
    );
    TeamsManager::cleanup_orphans_in(
        home.path(),
        &root,
        std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
    );
    assert!(
        live.teams_dir.exists(),
        "a live PID wins over an absent socket"
    );
    assert!(
        !dead.teams_dir.exists(),
        "old owned dead teams can still be reclaimed"
    );
    assert!(socket.teams_dir.exists());
    assert!(legacy.teams_dir.exists());
}

// app-test #[test]
pub fn deleted_team_tree_repairs_from_current_roster_on_next_merge_relay() {
    let home = tempfile::tempdir().unwrap();
    let manager = owned_team_in(home.path(), "relay-session", std::process::id());
    manager.add_member("parked-worker", home.path(), 1).unwrap();
    manager.remove_member("first-worker").unwrap();
    std::fs::remove_dir_all(&manager.teams_dir).unwrap();
    let start = std::time::Instant::now();
    manager
        .write_to_inbox_for_merge_alert(
            "supervisor",
            "parked-worker",
            "Ready for merge",
            Some("parked delivery"),
            None,
            "cas-5569",
        )
        .unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(60));
    let restored: TeamConfig = serde_json::from_str(
        &std::fs::read_to_string(manager.teams_dir.join("config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(restored.lead_session_id, "live-lead-session");
    assert!(
        restored
            .members
            .iter()
            .any(|member| member.name == "parked-worker")
    );
    assert!(
        !restored
            .members
            .iter()
            .any(|member| member.name == "first-worker")
    );
    assert!(manager.inboxes_dir.join("parked-worker.json").exists());
    assert!(manager.teams_dir.join("supervisor-settings.json").exists());
    manager
        .write_to_inbox_for_merge_alert(
            "supervisor",
            "parked-worker",
            "Ready for merge",
            Some("parked delivery"),
            None,
            "cas-5569",
        )
        .unwrap();
    let rows = read_rows(&manager.teams_dir, "supervisor");
    assert_eq!(rows.len(), 1, "recovery/retry must not duplicate the relay");
    assert_eq!(rows[0]["retract_task"], "cas-5569");
}

// app-test #[test]
pub fn repair_preserves_unread_inboxes_and_existing_harness_config() {
    let home = tempfile::tempdir().unwrap();
    let manager = owned_team_in(home.path(), "partial-loss", std::process::id());
    manager
        .write_to_inbox("supervisor", "worker", "unread", None, None)
        .unwrap();
    std::fs::remove_file(manager.teams_dir.join("config.json")).unwrap();
    manager.ensure_team_tree().unwrap();
    assert_eq!(
        read_rows(&manager.teams_dir, "supervisor")[0]["text"],
        "unread"
    );
    let config_path = manager.teams_dir.join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    config["harnessExtension"] = serde_json::json!("preserve me");
    let bytes = serde_json::to_vec(&config).unwrap();
    std::fs::write(&config_path, &bytes).unwrap();
    std::fs::remove_dir_all(&manager.inboxes_dir).unwrap();
    manager.ensure_team_tree().unwrap();
    assert_eq!(std::fs::read(&config_path).unwrap(), bytes);
    assert!(manager.inboxes_dir.join("supervisor.json").is_file());
}

// app-test #[test]
pub fn teammate_spawn_restores_deleted_team_before_join_flags() {
    let home = tempfile::tempdir().unwrap();
    let manager = owned_team_in(home.path(), "spawn-session", std::process::id());
    std::fs::remove_dir_all(&manager.teams_dir).unwrap();
    let flags = manager.spawn_config_for("first-worker", "general-purpose", "blue", None);
    assert_eq!(flags.team_name, "spawn-session");
    assert!(manager.teams_dir.join("config.json").is_file());
    assert!(std::path::Path::new(flags.settings_path.as_ref().unwrap()).is_file());
}

// ---- cas-7aa2 (GH #176): the cross-config-dir dual-write shape ----
//
// Reproduces the live 2026-08-08 specimen: warm-stork-30 was spawned with
// `config_dir: "~/.claude"` (spawn_queue id=582) while the daemon and the
// supervisor ran under `~/.claude-alt`. Its native SendMessage rows piled
// up unread in `~/.claude/teams/cas-src-zealous-finch-10/inboxes/
// supervisor.json` — a tree holding nothing but `inboxes/`, no
// `config.json` — where no reader has ever existed.

/// Build a teams tree with no `config.json`: exactly what a native
/// `SendMessage` conjures in a sender's config dir when the factory lives
/// elsewhere. Rows carry the native-only `msgV`/`msg_id`/`type` fields the
/// typed `InboxMessage` does not model, so the test also pins that the
/// sweep does not silently drop them.
fn stranded_tree(tmp: &std::path::Path, session: &str) -> std::path::PathBuf {
    let team_dir = tmp.join(".claude").join("teams").join(session);
    std::fs::create_dir_all(team_dir.join("inboxes")).expect("inboxes dir");
    team_dir
}

fn write_native_rows(team_dir: &std::path::Path, inbox: &str, rows: serde_json::Value) {
    std::fs::write(
        team_dir.join("inboxes").join(format!("{inbox}.json")),
        serde_json::to_string_pretty(&rows).expect("serialize"),
    )
    .expect("write inbox");
}

fn read_rows(team_dir: &std::path::Path, inbox: &str) -> Vec<serde_json::Value> {
    let content =
        std::fs::read_to_string(team_dir.join("inboxes").join(format!("{inbox}.json")))
            .expect("read inbox");
    serde_json::from_str(&content).expect("parse inbox")
}

fn native_row(from: &str, text: &str, read: bool) -> serde_json::Value {
    serde_json::json!({
        "from": from,
        "text": text,
        "summary": "s",
        "timestamp": "2026-08-08T01:05:35.531Z",
        "color": "magenta",
        "msgV": 1,
        "msg_id": "f73987b4-7acb-41a9-91b2-47acd433f109",
        "type": "message",
        "read": read,
    })
}

// app-test #[test]
pub fn stranded_native_copies_in_a_non_factory_tree_are_made_inert_cas_7aa2() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
    write_native_rows(
        &team_dir,
        "supervisor",
        serde_json::json!([
            native_row("warm-stork-30", "ACK cas-e679 — started.", false),
            native_row("warm-stork-30", "cas-e679 DONE.", false),
        ]),
    );

    let reaped = reap_stranded_native_inbox_copies_in(
        &team_dir,
        &["warm-stork-30".to_string()],
    );

    assert_eq!(reaped, 2, "both unread strays must be neutralised");
    let rows = read_rows(&team_dir, "supervisor");
    assert!(
        rows.iter().all(|r| r["read"] == serde_json::json!(true)),
        "a read row is never injected by the harness and becomes retention-eligible: {rows:?}"
    );
    assert_eq!(
        rows[0]["msg_id"],
        serde_json::json!("f73987b4-7acb-41a9-91b2-47acd433f109"),
        "native-only fields must survive the rewrite — reserializing through \
         InboxMessage would drop msgV/msg_id/type"
    );
    assert_eq!(
        rows[0]["text"],
        serde_json::json!("ACK cas-e679 — started."),
        "the evidence text is preserved, not deleted"
    );
}

/// THE REGRESSION GUARD. In the factory's own tree the daemon's delivery
/// copy lives in these same files; marking it read would silently destroy
/// real delivery. `config.json` is the discriminator.
// app-test #[test]
pub fn the_factory_owned_tree_is_never_swept_cas_7aa2() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
    std::fs::write(team_dir.join("config.json"), "{}").expect("config.json");
    write_native_rows(
        &team_dir,
        "supervisor",
        serde_json::json!([native_row("brave-fox-53", "undelivered work", false)]),
    );

    let reaped = reap_stranded_native_inbox_copies_in(&team_dir, &[]);

    assert_eq!(reaped, 0, "presence of config.json means the daemon delivers here");
    let rows = read_rows(&team_dir, "supervisor");
    assert_eq!(
        rows[0]["read"],
        serde_json::json!(false),
        "an undelivered message in the factory's own tree must stay unread"
    );
}

// app-test #[test]
pub fn the_callers_own_inboxes_are_left_exactly_as_found_cas_7aa2() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
    write_native_rows(
        &team_dir,
        "warm-stork-30",
        serde_json::json!([native_row("brave-fox-53", "for you", false)]),
    );
    write_native_rows(
        &team_dir,
        "supervisor",
        serde_json::json!([native_row("warm-stork-30", "stray", false)]),
    );

    // The supervisor alias is passed alongside the pane name because that
    // is the file a supervisor's own mail arrives under.
    let reaped = reap_stranded_native_inbox_copies_in(
        &team_dir,
        &["warm-stork-30".to_string()],
    );

    assert_eq!(reaped, 1, "only the stray in another agent's inbox is swept");
    assert_eq!(
        read_rows(&team_dir, "warm-stork-30")[0]["read"],
        serde_json::json!(false),
        "an inbox the caller may legitimately read is never touched"
    );
    assert_eq!(
        read_rows(&team_dir, "supervisor")[0]["read"],
        serde_json::json!(true)
    );
}

// app-test #[test]
pub fn already_read_rows_are_not_recounted_and_a_missing_tree_is_a_noop_cas_7aa2() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let team_dir = stranded_tree(tmp.path(), "cas-src-zealous-finch-10");
    write_native_rows(
        &team_dir,
        "supervisor",
        serde_json::json!([native_row("warm-stork-30", "already inert", true)]),
    );

    assert_eq!(
        reap_stranded_native_inbox_copies_in(&team_dir, &[]),
        0,
        "the sweep is idempotent — a second pass reaps nothing"
    );
    assert_eq!(
        reap_stranded_native_inbox_copies_in(&tmp.path().join("no-such-tree"), &[]),
        0,
        "no tree at all is a silent no-op, never an error"
    );
}

// ---- cas-3585: team dir must follow the active CLAUDE_CONFIG_DIR ----

// app-test #[test]
pub fn config_dir_defaults_to_dot_claude_when_env_unset() {
    let home = std::path::Path::new("/home/tester");
    assert_eq!(
        claude_config_dir_from(home, None),
        home.join(".claude"),
        "no override must keep the historical ~/.claude layout"
    );
    assert_eq!(
        claude_config_dir_from(home, Some("   ")),
        home.join(".claude"),
        "blank override must not produce a bare-home teams tree"
    );
}

// app-test #[test]
pub fn config_dir_expands_tilde_and_relative_overrides_against_home() {
    let home = std::path::Path::new("/home/tester");
    assert_eq!(
        claude_config_dir_from(home, Some("~/.claude-alt")),
        home.join(".claude-alt")
    );
    assert_eq!(
        claude_config_dir_from(home, Some(".claude-alt")),
        home.join(".claude-alt")
    );
    assert_eq!(
        claude_config_dir_from(home, Some("/srv/claude-cfg")),
        std::path::PathBuf::from("/srv/claude-cfg")
    );
}

/// AC1 + AC3: with `CLAUDE_CONFIG_DIR=~/.claude-alt` the team dir, inbox
/// dir and every `--settings` path handed to `claude` live under the alt
/// config dir — and nothing is written under the default `~/.claude`.
// app-test #[test]
pub fn team_paths_follow_non_default_config_dir() {
    let mut guard = TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    guard.set("CLAUDE_CONFIG_DIR", home.join(".claude-alt"));

    let session = "cas-src-alt-account-01";
    let alt_team_dir = home.join(".claude-alt").join("teams").join(session);

    let tm = TeamsManager::new(session);
    assert_eq!(tm.teams_dir, alt_team_dir);
    assert_eq!(tm.inboxes_dir, alt_team_dir.join("inboxes"));

    assert_eq!(
        TeamsManager::supervisor_settings_path_for(session),
        alt_team_dir.join("supervisor-settings.json")
    );
    assert_eq!(
        TeamsManager::worker_settings_path_for(session, "worker-1"),
        alt_team_dir.join("worker-1-settings.json")
    );

    // The eager pre-write invariant must hold in the alt dir too: the
    // `--settings` path in the spawn config has to exist on disk.
    let workers = vec!["worker-1".to_string()];
    let (configs, _lead) = TeamsManager::build_configs_for_mux(session, "supervisor", &workers);
    for (name, cfg) in &configs {
        let path = std::path::PathBuf::from(
            cfg.settings_path
                .as_ref()
                .unwrap_or_else(|| panic!("{name} has no settings path")),
        );
        assert!(
            path.starts_with(&alt_team_dir),
            "{name} settings path {path:?} escaped the alt config dir"
        );
        assert!(path.is_file(), "{name} settings file was not pre-written");
    }

    // GH #239: the director-message/team-spawn shape launches the
    // supervisor with this alt-profile `--settings` file. It must retain
    // the same SessionStart hook that a directly launched session gets,
    // or `handle_session_start` (and thus session context) has no
    // chance to run at all.
    let supervisor_settings = std::fs::read_to_string(
        alt_team_dir.join("supervisor-settings.json"),
    )
    .expect("alt-profile supervisor settings must be readable");
    let supervisor_settings: serde_json::Value =
        serde_json::from_str(&supervisor_settings).expect("settings must be valid JSON");
    let session_start_command = supervisor_settings["hooks"]["SessionStart"][0]["hooks"][0]
        ["command"]
        .as_str();
    assert_eq!(
        session_start_command,
        Some("cas hook SessionStart"),
        "the director-message alt-profile supervisor must invoke the same SessionStart handler as direct launches"
    );

    assert!(
        !home.join(".claude").join("teams").exists(),
        "nothing may be written under the default config dir when an override is active"
    );
}

/// AC3: with no override the historical `~/.claude/teams/...` layout is
/// byte-for-byte unchanged.
// app-test #[test]
pub fn team_paths_default_to_dot_claude_without_override() {
    let mut guard = TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    guard.remove("CLAUDE_CONFIG_DIR");

    let session = "cas-src-default-account-01";
    let default_team_dir = home.join(".claude").join("teams").join(session);

    let tm = TeamsManager::new(session);
    assert_eq!(tm.teams_dir, default_team_dir);
    assert_eq!(tm.inboxes_dir, default_team_dir.join("inboxes"));
    assert_eq!(
        TeamsManager::supervisor_settings_path_for(session),
        default_team_dir.join("supervisor-settings.json")
    );
    assert_eq!(
        TeamsManager::worker_settings_path_for(session, "worker-1"),
        default_team_dir.join("worker-1-settings.json")
    );
}

// ---- cas-c73d (GH #177): deliver into the RECIPIENT's config dir --------
//
// Live specimen (2026-08-08, v2.52.0): spawn_queue id=605 spawned
// zen-merlin-47 with `config_dir: "~/.claude"` while the daemon ran under
// `~/.claude-alt`. Its inbox rows were written to the alt tree; its harness
// polled `~/.claude/teams/<session>/inboxes/zen-merlin-47.json`, which the
// daemon had never created. The worker booted deaf: three normal
// deliveries produced no turn at all, and only an urgent PTY interrupt
// reached it.

/// A daemon rooted in `.claude-alt` plus the recipient's own `~/.claude`
/// tree, both under one temp HOME.
fn cross_config_dir_session(label: &str) -> (TestEnvGuard, TeamsManager, String) {
    let mut guard = TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    guard.set("CLAUDE_CONFIG_DIR", home.join(".claude-alt"));
    let session = format!("cas-c73d-{label}");
    let daemon = TeamsManager::new(&session);
    std::fs::create_dir_all(&daemon.inboxes_dir).expect("daemon inboxes");
    std::fs::write(daemon.teams_dir.join("config.json"), r#"{"name":"team"}"#)
        .expect("daemon config.json");
    (guard, daemon, session)
}

// app-test #[test]
pub fn view_for_config_dir_is_none_for_the_daemons_own_tree_cas_c73d() {
    let (guard, daemon, _session) = cross_config_dir_session("same-tree");
    let home = guard.home().to_path_buf();

    assert!(
        daemon.view_for_config_dir(None).is_none(),
        "a worker with no config_dir override must keep using the daemon's tree"
    );
    assert!(
        daemon.view_for_config_dir(Some("   ")).is_none(),
        "a blank override must not redirect delivery"
    );
    assert!(
        daemon.view_for_config_dir(Some("~/.claude-alt")).is_none(),
        "the daemon's OWN config dir, spelled differently, is still the daemon's tree"
    );
    assert!(
        daemon
            .view_for_config_dir(Some(home.join(".claude-alt").to_str().unwrap()))
            .is_none(),
        "an absolute spelling of the daemon's config dir must also resolve to no redirect"
    );
}

/// The core fix: a normal (non-urgent) inbox write for a `config_dir`
/// worker lands in the file that worker's harness polls, not the daemon's.
// app-test #[test]
pub fn normal_delivery_reaches_a_config_dir_workers_own_inbox_cas_c73d() {
    let (guard, daemon, session) = cross_config_dir_session("delivery");
    let home = guard.home().to_path_buf();
    let worker = "zen-merlin-47";

    let view = daemon
        .view_for_config_dir(Some("~/.claude"))
        .expect("a different config dir must produce a redirected view");
    view.provision_mirror_from(&daemon, worker)
        .expect("provision the recipient's tree");
    view.write_to_inbox(worker, DIRECTOR_AGENT_NAME, "start cas-aecf", None, None)
        .expect("write to the recipient's inbox");

    let recipient_inbox = home
        .join(".claude")
        .join("teams")
        .join(&session)
        .join("inboxes")
        .join(format!("{worker}.json"));
    let rows: Vec<InboxMessage> =
        serde_json::from_str(&std::fs::read_to_string(&recipient_inbox).expect("read inbox"))
            .expect("parse inbox");
    assert_eq!(rows.len(), 1, "the harness's own inbox file must hold the message");
    assert_eq!(rows[0].text, "start cas-aecf");
    assert!(!rows[0].read, "a fresh delivery must be unread");

    assert!(
        !daemon
            .inboxes_dir
            .join(format!("{worker}.json"))
            .exists(),
        "nothing may be written into the daemon's tree for a worker that never reads it"
    );
    // The presence check the deferred-consume path runs (cas-ceae) must
    // agree with the write, or a row the recipient has not seen is
    // consumed as delivered.
    assert!(
        view.inbox_has_unread_copy(worker, DIRECTOR_AGENT_NAME, "start cas-aecf"),
        "the receipt check must read the same tree the delivery wrote"
    );
    assert!(
        !daemon.inbox_has_unread_copy(worker, DIRECTOR_AGENT_NAME, "start cas-aecf"),
        "the daemon's tree knows nothing about this row — pinning why the check must be redirected"
    );
}

/// AC3: the cas-7aa2 dead-letter sweep must not reap a tree the daemon now
/// delivers into. `config.json` is that sweep's discriminator, so the
/// mirror has to carry it — otherwise another agent running in the
/// recipient's config dir would mark real, undelivered rows read.
// app-test #[test]
pub fn mirrored_tree_is_off_limits_to_the_dead_letter_sweep_cas_c73d() {
    let (guard, daemon, session) = cross_config_dir_session("sweep");
    let home = guard.home().to_path_buf();
    let worker = "zen-merlin-47";

    let view = daemon.view_for_config_dir(Some("~/.claude")).expect("view");
    view.provision_mirror_from(&daemon, worker).expect("provision");
    view.write_to_inbox(worker, DIRECTOR_AGENT_NAME, "assignment", None, None)
        .expect("deliver");

    let mirrored = home.join(".claude").join("teams").join(&session);
    assert!(
        mirrored.join("config.json").is_file(),
        "the mirror must carry the factory's roster: the harness reads it, and the \
         cas-7aa2 sweep keys on it"
    );
    // A different agent in that config dir sweeping (its own inbox is not
    // the worker's) must leave the delivery alone.
    assert_eq!(
        reap_stranded_native_inbox_copies_in(&mirrored, &["someone-else".to_string()]),
        0,
        "a tree the daemon delivers into is not a dead-letter tree"
    );
    let rows: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mirrored.join("inboxes").join(format!("{worker}.json")))
            .expect("read"),
    )
    .expect("parse");
    assert!(!rows[0].read, "the sweep must not have made a live delivery inert");
}

/// Native `SendMessage` strays the worker's own harness wrote into its
/// config dir (`inboxes/supervisor.json` — the supervisor never runs
/// there) are made inert when the mirror is provisioned, because mirroring
/// `config.json` permanently exempts this tree from the cas-7aa2 sweep.
// app-test #[test]
pub fn provisioning_the_mirror_neutralises_native_strays_cas_c73d() {
    let (_guard, daemon, _session) = cross_config_dir_session("strays");
    let worker = "zen-merlin-47";

    let view = daemon.view_for_config_dir(Some("~/.claude")).expect("view");
    std::fs::create_dir_all(&view.inboxes_dir).expect("inboxes");
    write_native_rows(
        &view.teams_dir,
        "supervisor",
        serde_json::json!([native_row(worker, "cas-aecf done", false)]),
    );

    view.provision_mirror_from(&daemon, worker).expect("provision");

    let rows = read_rows(&view.teams_dir, "supervisor");
    assert_eq!(
        rows[0].get("read").and_then(|v| v.as_bool()),
        Some(true),
        "a stray addressed to an agent that never runs in this tree must be inert"
    );
    assert_eq!(
        rows[0].get("msg_id").and_then(|v| v.as_str()),
        Some("f73987b4-7acb-41a9-91b2-47acd433f109"),
        "native-only fields must survive the rewrite"
    );
}

#[cfg(unix)]
struct ForkedDescriptorHolder {
    pid: libc::pid_t,
    release_fd: libc::c_int,
}

#[cfg(unix)]
impl Drop for ForkedDescriptorHolder {
    fn drop(&mut self) {
        let byte = 1u8;
        unsafe {
            let _ = libc::write(
                self.release_fd,
                (&byte as *const u8).cast::<libc::c_void>(),
                1,
            );
            libc::close(self.release_fd);
            let mut status = 0;
            let _ = libc::waitpid(self.pid, &mut status, 0);
        }
    }
}

#[cfg(unix)]
fn fork_while_lock_is_held() -> ForkedDescriptorHolder {
    let mut pipe_fds = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
    let child = unsafe { libc::fork() };
    assert!(
        child >= 0,
        "fork failed: {}",
        std::io::Error::last_os_error()
    );
    if child == 0 {
        unsafe {
            libc::close(pipe_fds[1]);
            let mut byte = 0u8;
            let _ = libc::read(
                pipe_fds[0],
                (&mut byte as *mut u8).cast::<libc::c_void>(),
                1,
            );
            libc::close(pipe_fds[0]);
            libc::_exit(0);
        }
    }

    unsafe { libc::close(pipe_fds[0]) };
    ForkedDescriptorHolder {
        pid: child,
        release_fd: pipe_fds[1],
    }
}

#[cfg(unix)]
// app-test #[test]
pub fn inbox_lock_releases_after_post_lock_write_error_with_forked_child() {
    let tmp = tempfile::tempdir().unwrap();
    let inbox_path = tmp.path().join("supervisor.json");
    std::fs::write(&inbox_path, "[]").unwrap();
    let invalid_write_target = tmp.path().join("write-target-is-a-directory");
    std::fs::create_dir(&invalid_write_target).unwrap();

    let mut child = None;
    let error = TeamsManager::with_exclusive_inbox_lock(&inbox_path, || {
        child = Some(fork_while_lock_is_held());
        std::fs::write(&invalid_write_target, "force an error after LOCK_EX")?;
        Ok(())
    })
    .unwrap_err();
    assert!(
        error.downcast_ref::<std::io::Error>().is_some(),
        "the injected post-lock failure must remain an I/O error: {error:#}"
    );

    // cas-c312: writers serialize on the stable sibling lock file.
    let contender = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(inbox_lock_path(&inbox_path))
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&contender)
        .expect("an error exit must release LOCK_EX even while a forked child retains the fd");
    fs2::FileExt::unlock(&contender).unwrap();
    drop(child.take());
}

fn c312_manager(root: &std::path::Path) -> TeamsManager {
    let inboxes_dir = root.join("inboxes");
    std::fs::create_dir_all(&inboxes_dir).unwrap();
    TeamsManager {
        team_name: "cas-src-test".to_string(),
        teams_dir: root.to_path_buf(),
        inboxes_dir,
        config: std::sync::Mutex::new(None),
    }
}

/// cas-c312: CI run 38948837325 read a worker inbox while a job thread
/// was writing it and parsed an empty file ("EOF while parsing"). Readers
/// take no lock (the harness, `inbox_has_unread_copy`, `unread_alerts`),
/// so a write must replace the file whole, never truncate it first.
// app-test #[test]
pub fn concurrent_inbox_reader_never_sees_an_empty_or_partial_file_cas_c312() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let teams = c312_manager(tmp.path());
    teams.write_to_inbox("worker", "supervisor", "seed", None, None).unwrap();
    let path = teams.inboxes_dir.join("worker.json");
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let reader = {
        let done = done.clone();
        std::thread::spawn(move || {
            let (mut reads, mut torn) = (0usize, Vec::new());
            while !done.load(Ordering::Acquire) {
                reads += 1;
                match std::fs::read_to_string(&path) {
                    Ok(content) => {
                        if serde_json::from_str::<Vec<InboxMessage>>(&content).is_err() {
                            torn.push(content.len());
                        }
                    }
                    Err(error) => torn.push(error.raw_os_error().unwrap_or(-1) as usize),
                }
            }
            (reads, torn)
        })
    };
    let padding = "x".repeat(2048);
    for index in 0..300 {
        teams
            .write_to_inbox("worker", "supervisor", &format!("message {index} {padding}"), None, None)
            .unwrap();
    }
    done.store(true, Ordering::Release);
    let (reads, torn) = reader.join().unwrap();
    assert!(reads > 0, "the reader must have overlapped the writes");
    assert!(torn.is_empty(), "{} of {reads} reads saw a torn inbox: {torn:?}", torn.len());
}

/// cas-c312: replacing the file swaps its inode, so writers serialize on
/// a stable sibling lock file instead. Every contended writer waits its
/// turn and lands its row: none gives up, none overwrites another.
// app-test #[test]
pub fn concurrent_inbox_writers_keep_every_row_across_file_replacement_cas_c312() {
    let tmp = tempfile::tempdir().unwrap();
    c312_manager(tmp.path())
        .write_to_inbox("worker", "supervisor", "seed", None, None)
        .unwrap();
    let writers: Vec<_> = (0..8)
        .map(|writer| {
            let root = tmp.path().to_path_buf();
            std::thread::spawn(move || {
                let teams = c312_manager(&root);
                for index in 0..40 {
                    teams
                        .write_to_inbox("worker", "supervisor", &format!("writer {writer} row {index}"), None, None)
                        .unwrap();
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let rows: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join("inboxes/worker.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rows.len(), 1 + 8 * 40, "a concurrent write lost rows");
    // The inbox directory holds the inbox and its lock file, nothing staged.
    let mut entries: Vec<String> = std::fs::read_dir(tmp.path().join("inboxes"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, [".worker.json.cas-lock", "worker.json"]);
}

/// cas-ceae (GH #124): the write-time dedup guard sees only copies the
/// harness has NOT taken yet, so it cannot be the storm guard on its own.
/// This pins the complementary signal the delivery path needs: the exact
/// observed sequence — write, harness drains the file, daemon polls again —
/// must report "no unread copy" so the queue row is consumed instead of
/// re-appended, and `write_to_inbox` must indeed re-append once drained
/// (which is the bug, and why the queue row has to be consumed first).
// app-test #[test]
pub fn drained_inbox_copy_is_reported_gone_so_the_row_can_be_consumed_cas_ceae() {
    let tmp = tempfile::tempdir().unwrap();
    let inboxes_dir = tmp.path().join("inboxes");
    std::fs::create_dir_all(&inboxes_dir).unwrap();
    let teams = TeamsManager {
        team_name: "cas-src-test".to_string(),
        teams_dir: tmp.path().to_path_buf(),
        inboxes_dir: inboxes_dir.clone(),
        config: std::sync::Mutex::new(None),
    };
    let worker = "loyal-heron-7";
    let text = "Start task cas-ceae — worker inbox storm.";

    assert!(
        !teams.inbox_has_unread_copy(worker, "supervisor", text),
        "nothing written yet: an absent inbox must never look like a pending copy"
    );

    teams
        .write_to_inbox(worker, "supervisor", text, None, None)
        .unwrap();
    assert!(
        teams.inbox_has_unread_copy(worker, "supervisor", text),
        "the copy we just wrote is unread — the row must stay pending"
    );
    assert!(
        !teams.inbox_has_unread_copy(worker, "supervisor", "a different message"),
        "presence is keyed on (from, text), like the write-time dedup guard"
    );
    assert!(
        !teams.inbox_has_unread_copy("proud-tiger-29", "supervisor", text),
        "another worker's inbox is not evidence about this recipient"
    );

    // Claude Code takes the row into its context and removes it — observed
    // every ~2s in the live reproduction.
    std::fs::write(inboxes_dir.join(format!("{worker}.json")), "[]").unwrap();
    assert!(
        !teams.inbox_has_unread_copy(worker, "supervisor", text),
        "after the drain the recipient HAS the message: this is what makes the \
         inbox write a completed delivery"
    );

    // And this is the 385x mechanism: with the row still pending, the very
    // next write appends a brand-new copy, because the dedup guard has
    // nothing left to match on.
    teams
        .write_to_inbox(worker, "supervisor", text, None, None)
        .unwrap();
    let rows: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(inboxes_dir.join(format!("{worker}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "a drained inbox accepts the identical message again — hence the queue row \
         must be consumed at the drain, not re-delivered"
    );
}

/// A row the harness marked read (rather than removing) is equally received:
/// treating it as "still pending" would keep the row alive forever.
// app-test #[test]
pub fn a_read_inbox_copy_is_not_pending_cas_ceae() {
    let tmp = tempfile::tempdir().unwrap();
    let inboxes_dir = tmp.path().join("inboxes");
    std::fs::create_dir_all(&inboxes_dir).unwrap();
    let teams = TeamsManager {
        team_name: "cas-src-test".to_string(),
        teams_dir: tmp.path().to_path_buf(),
        inboxes_dir: inboxes_dir.clone(),
        config: std::sync::Mutex::new(None),
    };
    teams
        .write_to_inbox("supervisor", "wise-phoenix-2", "merge request", None, None)
        .unwrap();
    let path = inboxes_dir.join("supervisor.json");
    let mut rows: Vec<InboxMessage> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    rows[0].read = true;
    std::fs::write(&path, serde_json::to_string_pretty(&rows).unwrap()).unwrap();

    assert!(
        !teams.inbox_has_unread_copy("supervisor", "wise-phoenix-2", "merge request"),
        "a read row has been seen by the recipient — the queue row is done"
    );
}

/// `supervisor_settings_contents()` must cover every tool family whose
/// approvals would otherwise hang on the phantom `team-lead` mailbox.
/// Workers learned the same lesson (Read/Glob/Grep were the original
/// screenshot's blockers), and the supervisor hits the same ops while
/// auditing its own `.claude/settings.json`.
// app-test #[test]
pub fn supervisor_settings_contents_covers_expected_tools() {
    let body = TeamsManager::supervisor_settings_contents();
    let allow = body
        .get("permissions")
        .and_then(|p| p.get("allow"))
        .and_then(|a| a.as_array())
        .expect("permissions.allow present");
    let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
    for tool in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"] {
        assert!(
            names.contains(&tool),
            "supervisor allowlist must include {tool}, got {names:?}"
        );
    }
}

/// Worker allowlist must cover the same filesystem tool families so
/// every Write/Edit/Read/Glob/Grep/Bash op auto-approves instead of
/// escalating to the phantom `team-lead`.
// app-test #[test]
pub fn worker_settings_contents_covers_expected_tools() {
    let body = TeamsManager::worker_settings_contents();
    let allow = body
        .get("permissions")
        .and_then(|p| p.get("allow"))
        .and_then(|a| a.as_array())
        .expect("permissions.allow present");
    let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
    for tool in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"] {
        assert!(
            names.contains(&tool),
            "worker allowlist must include {tool}, got {names:?}"
        );
    }
    for tool in ["SendMessage", "Agent"] {
        assert!(
            !names.contains(&tool),
            "worker allowlist must not auto-allow intercept-only tool {tool}: {names:?}"
        );
    }
}

/// Both per-role settings bodies must wire the factory auto-approve
/// hooks. Without these entries, `cas hook PreToolUse` and
/// `cas hook PermissionRequest` are never invoked and the team-mode
/// UG9 escalation self-deadlocks on every permission gate (the bug that
/// regressed when `715891c` stripped project-level hooks expecting them
/// to live in per-member settings, but the per-member settings writer
/// never had them).
///
/// Emitter must produce shell-form `"command": "cas hook <event>"` so
/// /doctor accepts the entry on every CC version. The earlier exec-form
/// shape (cas-9a60) put `"cas"` inside `args` with no `command` field,
/// which is malformed regardless of #58441 state.
// app-test #[test]
pub fn settings_contents_wire_factory_auto_approve_hooks() {
    for (role, body) in [
        ("supervisor", TeamsManager::supervisor_settings_contents()),
        ("worker", TeamsManager::worker_settings_contents()),
    ] {
        let hooks = body
            .get("hooks")
            .unwrap_or_else(|| panic!("{role} settings missing `hooks` block: {body}"));

        assert_eq!(hooks["SubagentStart"][0]["hooks"][0]["command"], "cas hook SubagentStart");

        let pre = hooks
            .get("PreToolUse")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .unwrap_or_else(|| panic!("{role} hooks missing PreToolUse entry: {hooks}"));
        let pre_command = pre
            .get("hooks")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|h| h.get("command"))
            .and_then(|c| c.as_str())
            .unwrap_or_else(|| panic!("{role} PreToolUse missing shell-form command: {pre}"));
        assert_eq!(
            pre_command, "cas hook PreToolUse",
            "{role} PreToolUse must invoke `cas hook PreToolUse` via shell-form command"
        );
        assert_eq!(
            pre["hooks"][0]["onFailure"], "block",
            "{role} PreToolUse guard must fail closed (cas-9c16)"
        );
        let matcher = pre
            .get("matcher")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("{role} PreToolUse missing matcher: {pre}"));
        for tool in [
            "Read",
            "Write",
            "Edit",
            "Glob",
            "Grep",
            "Bash",
            "NotebookEdit",
            "SendMessage",
            "Agent",
            "TodoWrite",
            "EnterPlanMode",
        ] {
            assert!(
                matcher.contains(tool),
                "{role} PreToolUse matcher must cover {tool}, got {matcher:?}"
            );
        }

        assert!(
            matcher.contains(crate::config::hooks::SLACK_POLICY_MATCHER),
            "{role} factory hook must reach Slack tools and CAS proxy dispatches"
        );

        let perm = hooks
            .get("PermissionRequest")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .unwrap_or_else(|| panic!("{role} hooks missing PermissionRequest entry: {hooks}"));
        let perm_command = perm
            .get("hooks")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|h| h.get("command"))
            .and_then(|c| c.as_str())
            .unwrap_or_else(|| {
                panic!("{role} PermissionRequest missing shell-form command: {perm}")
            });
        assert_eq!(
            perm_command, "cas hook PermissionRequest",
            "{role} PermissionRequest must invoke `cas hook PermissionRequest` via shell-form command"
        );
    }
}

/// `build_configs_for_mux` must populate `settings_path` on every worker
/// entry (not just the supervisor). Before this fix workers got `None` and
/// every filesystem tool call escalated to `team-lead`, a mailbox that
/// doesn't exist, and hung forever.
// app-test #[test]
pub fn build_configs_for_mux_sets_settings_path_on_every_worker() {
    let _env = TestEnvGuard::new();
    // Use unique session name so parallel test runs don't race.
    let uniq = format!(
        "worker-allowlist-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let (configs, _lead) = TeamsManager::build_configs_for_mux(
        &uniq,
        "supervisor",
        &["worker-a".to_string(), "worker-b".to_string()],
    );

    for worker in ["worker-a", "worker-b"] {
        let w = configs.get(worker).expect("worker config");
        let path = w
            .settings_path
            .as_ref()
            .unwrap_or_else(|| panic!("worker {worker} must carry settings_path"));
        assert!(
            path.ends_with(&format!("{worker}-settings.json")),
            "worker {worker} settings_path should end with {worker}-settings.json, got {path}"
        );
        assert!(
            path.contains(&uniq),
            "worker {worker} settings_path must live under session dir, got {path}"
        );
    }

    // Cleanup
    let root = TeamsManager::supervisor_settings_path_for(&uniq);
    if let Some(dir) = root.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Worker settings files must be written to disk at the moment
/// `build_configs_for_mux` returns — before any worker PTY is spawned.
/// A missing file at spawn time means `claude --settings <path>` silently
/// falls back to the stock allowlist, recreating the hang.
// app-test #[test]
pub fn build_configs_for_mux_writes_worker_settings_files_eagerly() {
    let _env = TestEnvGuard::new();
    let uniq = format!(
        "worker-eager-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let worker_a_path = TeamsManager::worker_settings_path_for(&uniq, "worker-a");
    let worker_b_path = TeamsManager::worker_settings_path_for(&uniq, "worker-b");
    assert!(!worker_a_path.exists(), "precondition: worker-a settings file absent");
    assert!(!worker_b_path.exists(), "precondition: worker-b settings file absent");

    let _ = TeamsManager::build_configs_for_mux(
        &uniq,
        "supervisor",
        &["worker-a".to_string(), "worker-b".to_string()],
    );

    assert!(
        worker_a_path.exists(),
        "worker-a settings must be written eagerly at {worker_a_path:?}"
    );
    assert!(
        worker_b_path.exists(),
        "worker-b settings must be written eagerly at {worker_b_path:?}"
    );

    // Cleanup
    if let Some(dir) = worker_a_path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

// app-test #[test]
pub fn worker_settings_enable_the_projects_language_server_plugin_cas_c8ed5() {
    let mut env = TestEnvGuard::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut settings_for = |marker: &str| {
        let project = tmp.path().join(marker.replace(['.', '/'], "-"));
        std::fs::create_dir_all(project.join(".cas")).expect("project .cas");
        let marker_path = project.join(marker);
        std::fs::create_dir_all(marker_path.parent().expect("parent")).expect("marker dir");
        std::fs::write(marker_path, "").expect("marker");
        env.set("CAS_ROOT", project.join(".cas"));
        let path = project.join("worker-settings.json");
        TeamsManager::write_worker_settings_to(&path, "session", "worker").expect("write settings");
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).expect("read settings"))
            .expect("json")
    };

    let typescript = settings_for("tsconfig.json");
    assert_eq!(
        typescript["enabledPlugins"],
        serde_json::json!({ (crate::claude_lsp::TYPESCRIPT.plugin): true })
    );
    let nested = settings_for("apps/frontend/package.json");
    assert_eq!(nested["enabledPlugins"], typescript["enabledPlugins"]);
    let python = settings_for("pyproject.toml");
    assert_eq!(
        python["enabledPlugins"],
        serde_json::json!({ (crate::claude_lsp::PYTHON.plugin): true })
    );
    assert!(settings_for("Cargo.toml").get("enabledPlugins").is_none());
}

/// Dynamically-spawned workers go through `spawn_config_for` instead of
/// `build_configs_for_mux`; that path must also write + populate
/// `settings_path` or the deadlock recurs for runtime-added workers.
// app-test #[test]
pub fn spawn_config_for_writes_worker_settings_and_populates_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let uniq = "dynamic-worker-test";
    let tm = manager_in(tmp.path(), uniq);

    let config =
        tm.spawn_config_for("late-joiner", "general-purpose", "blue", Some("lead-xyz"));

    let path = config
        .settings_path
        .as_ref()
        .expect("spawn_config_for must populate settings_path for workers");
    assert!(path.ends_with("late-joiner-settings.json"));

    let on_disk = std::path::PathBuf::from(path);
    assert!(
        on_disk.exists(),
        "spawn_config_for must eagerly write the worker settings file at {on_disk:?}"
    );
}

// app-test #[test]
pub fn init_team_config_writes_supervisor_settings_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let tm = manager_in(tmp.path(), "deadlock-test-team");
    let (_configs, lead_session_id) =
        TeamsManager::build_configs_for_mux("deadlock-test-team", "supervisor", &[]);

    tm.init_team_config(&[], tmp.path(), &std::collections::HashMap::new(), &lead_session_id)
        .expect("init");

    let settings_path = tm.teams_dir.join("supervisor-settings.json");
    assert!(
        settings_path.exists(),
        "supervisor-settings.json should be written next to config.json"
    );

    let body = std::fs::read_to_string(&settings_path).expect("read settings");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    let allow = parsed
        .get("permissions")
        .and_then(|p| p.get("allow"))
        .and_then(|a| a.as_array())
        .expect("permissions.allow array present");

    let names: Vec<&str> = allow.iter().filter_map(|v| v.as_str()).collect();
    // Every filesystem tool family the routing deadlock is observed on.
    // The list was expanded from the original 4 (Write/Edit/Bash/
    // NotebookEdit) after cas-e15d: Read/Glob/Grep were also hanging
    // when the supervisor audited `.claude/settings.json`.
    for tool in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "NotebookEdit"] {
        assert!(
            names.contains(&tool),
            "supervisor allow must include {tool}, got {names:?}"
        );
    }
}

// app-test #[test]
pub fn build_configs_for_mux_sets_supervisor_settings_path() {
    let _env = TestEnvGuard::new();
    let uniq = format!(
        "routing-supervisor-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let (configs, _lead_session_id) = TeamsManager::build_configs_for_mux(
        &uniq,
        "supervisor",
        &["worker-1".to_string(), "worker-2".to_string()],
    );

    let sup = configs.get("supervisor").expect("supervisor config");
    let path = sup
        .settings_path
        .as_ref()
        .expect("supervisor must carry a settings_path so --settings is emitted");
    assert!(
        path.ends_with("supervisor-settings.json"),
        "settings_path should point at supervisor-settings.json, got {path}"
    );
    assert!(
        path.contains(&uniq),
        "settings_path should live under the session's team dir, got {path}"
    );

    // Cleanup
    let root = TeamsManager::supervisor_settings_path_for(&uniq);
    if let Some(dir) = root.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Core invariant: the supervisor settings file must exist on disk by the
/// time `build_configs_for_mux` returns, because that's the latest moment
/// before the factory calls `FactoryApp::new` → `Mux::factory` and spawns
/// the supervisor PTY with `--settings <path>`. A missing file at spawn
/// time means `claude` silently falls back to the stock allowlist and the
/// deadlock recurs.
// app-test #[test]
pub fn build_configs_for_mux_writes_settings_file_eagerly() {
    let _env = TestEnvGuard::new();
    // Use a unique session name so parallel test runs don't race each
    // other on the same path in $HOME/.claude/teams/. The test cleans
    // up after itself at the end.
    let uniq = format!(
        "deadlock-eager-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let expected_path = TeamsManager::supervisor_settings_path_for(&uniq);
    assert!(
        !expected_path.exists(),
        "precondition: settings file must not exist before build_configs_for_mux"
    );

    let (_configs, _lead_id) =
        TeamsManager::build_configs_for_mux(&uniq, "supervisor", &[]);

    assert!(
        expected_path.exists(),
        "build_configs_for_mux must write supervisor-settings.json eagerly; \
         missing at {expected_path:?} would cause --settings to resolve to \
         nothing when the supervisor PTY spawns"
    );

    // Cleanup
    if let Some(dir) = expected_path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Cross-refresh replay: identical (from, text) writes must no-op while
/// the original remains in the inbox. Core regression guard for
/// cas-7f57 / cas-73c8 — workers observed "You have been assigned cas-X"
/// messages replayed for tasks that were already Closed.
// app-test #[test]
pub fn write_to_inbox_dedups_identical_messages_within_window() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t1");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();
    mgr.ensure_inbox("swift-fox").unwrap();

    let msg = "You have been assigned cas-7f57\nTask: dup guard";
    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, msg, None, None)
        .unwrap();
    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, msg, None, None)
        .unwrap();
    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, msg, None, None)
        .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        inbox.len(),
        1,
        "identical writes must dedupe down to one entry; inbox={inbox:?}"
    );

    // A genuinely different payload still gets through.
    mgr.write_to_inbox(
        "swift-fox",
        DIRECTOR_AGENT_NAME,
        "Worker is idle — pick up a task",
        None,
        None,
    )
    .unwrap();
    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 2, "distinct payload must not be deduped");

    // Intentional redelivery marker changes text → allowed through.
    mgr.write_to_inbox(
        "swift-fox",
        DIRECTOR_AGENT_NAME,
        "[redelivery] You have been assigned cas-7f57\nTask: dup guard",
        None,
        None,
    )
    .unwrap();
    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        inbox.len(),
        3,
        "redelivery-marked payload must not be content-deduped"
    );
}

/// Writes from different senders with the same text are independent —
/// dedup keys on (from, text). Guards against overly aggressive
/// collapse that would swallow legitimate cross-sender broadcasts.
// app-test #[test]
pub fn write_to_inbox_dedup_is_per_sender() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t2");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();
    mgr.ensure_inbox("swift-fox").unwrap();

    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "ping", None, None)
        .unwrap();
    mgr.write_to_inbox("swift-fox", "supervisor", "ping", None, None)
        .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("swift-fox.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        inbox.len(),
        2,
        "same text from different senders must both be retained; inbox={inbox:?}"
    );
}

// --- cas-ed6c: write_to_inbox_for_worker_idle + prune_stale_idle_alerts -

/// A tagged write carries `retract_worker` in the persisted row so a
/// later sweep can find it.
// app-test #[test]
pub fn write_to_inbox_for_worker_idle_tags_the_row() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_tag");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_worker_idle(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "Worker swift-fox is idle with no assigned tasks.",
        None,
        None,
        "swift-fox",
    )
    .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].retract_worker.as_deref(), Some("swift-fox"));
}

/// A plain (untagged) `write_to_inbox` write leaves `retract_worker`
/// `None` — the tag is opt-in, not a default every message gets.
// app-test #[test]
pub fn write_to_inbox_plain_write_has_no_retract_worker_tag() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_notag");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox("supervisor", DIRECTOR_AGENT_NAME, "hello", None, None)
        .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox[0].retract_worker, None);
}

/// The core cas-ed6c fix: a queued, unread WorkerIdle-class alert about
/// a worker who has since gained a real assignment is retracted by
/// `prune_stale_idle_alerts` — this is the exact live-incident shape
/// (three workers announced idle/ready ~7 minutes after each had a
/// genuine InProgress assignment) reproduced at the inbox layer.
// app-test #[test]
pub fn prune_stale_idle_alerts_retracts_row_for_now_assigned_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_prune");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_worker_idle(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "Worker swift-fox is idle with no assigned tasks.",
        None,
        None,
        "swift-fox",
    )
    .unwrap();

    let removed = mgr
        .prune_stale_idle_alerts("supervisor", |worker| worker == "swift-fox")
        .unwrap();
    assert_eq!(removed, 1, "the stale swift-fox alert must be retracted");

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert!(
        inbox.is_empty(),
        "retracted row must be removed from the inbox file, got {inbox:?}"
    );
}

/// Negative control: a tagged alert for a worker who is STILL idle
/// (predicate returns false) must survive the sweep — this must not
/// trade false positives for silence (AC#3).
// app-test #[test]
pub fn prune_stale_idle_alerts_preserves_row_for_still_idle_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_prune_keep");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_worker_idle(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "Worker swift-fox is idle with no assigned tasks.",
        None,
        None,
        "swift-fox",
    )
    .unwrap();

    let removed = mgr
        .prune_stale_idle_alerts("supervisor", |_worker| false)
        .unwrap();
    assert_eq!(removed, 0, "a genuinely still-idle worker's alert must survive");

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 1);
}

/// Untagged messages (no `retract_worker`) and messages tagged for a
/// DIFFERENT worker must never be touched by the sweep — it only ever
/// retracts the specific kind of row it was built for.
// app-test #[test]
pub fn prune_stale_idle_alerts_ignores_untagged_and_other_worker_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_prune_selective");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox("supervisor", "supervisor", "an unrelated peer message", None, None)
        .unwrap();
    mgr.write_to_inbox_for_worker_idle(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "Worker other-worker is idle with no assigned tasks.",
        None,
        None,
        "other-worker",
    )
    .unwrap();
    mgr.write_to_inbox_for_worker_idle(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "Worker swift-fox is idle with no assigned tasks.",
        None,
        None,
        "swift-fox",
    )
    .unwrap();

    // Only swift-fox is now assigned; other-worker is still idle.
    let removed = mgr
        .prune_stale_idle_alerts("supervisor", |worker| worker == "swift-fox")
        .unwrap();
    assert_eq!(removed, 1);

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 2, "unrelated + other-worker rows must survive: {inbox:?}");
    assert!(inbox.iter().any(|m| m.text.contains("unrelated peer message")));
    assert!(inbox.iter().any(|m| m.text.contains("other-worker")));
    assert!(!inbox.iter().any(|m| m.text.contains("swift-fox")));
}

/// A `read: true` row must never be retracted even if it matches a
/// stale predicate — once (hypothetically) marked read, a human may
/// already have seen it; retracting it after the fact would be a
/// different, worse bug than the one this fixes.
// app-test #[test]
pub fn prune_stale_idle_alerts_never_touches_read_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_prune_read");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    let seeded = vec![InboxMessage {
        from: DIRECTOR_AGENT_NAME.to_string(),
        text: "Worker swift-fox is idle with no assigned tasks.".to_string(),
        summary: None,
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        color: "green".to_string(),
        read: true,
        retract_worker: Some("swift-fox".to_string()),
        retract_task: None,
        retract_epic: None,
    }];
    let inbox_path = mgr.inboxes_dir.join("supervisor.json");
    std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

    let removed = mgr
        .prune_stale_idle_alerts("supervisor", |_worker| true)
        .unwrap();
    assert_eq!(removed, 0, "a read row must never be retracted");
}

// --- cas-e48f: write_to_inbox_for_merge_alert + prune_stale_merge_alerts

/// A tagged merge-alert write carries `retract_task` in the persisted
/// row, and deliberately does NOT set `retract_worker` — the two tags
/// are mutually exclusive (see `InboxMessage::retract_task` doc).
// app-test #[test]
pub fn write_to_inbox_for_merge_alert_tags_the_row_with_task_id() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_merge_tag");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_merge_alert(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "MERGE REQUIRED for cas-1234",
        None,
        None,
        "cas-1234",
    )
    .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].retract_task.as_deref(), Some("cas-1234"));
    assert_eq!(
        inbox[0].retract_worker, None,
        "a merge alert row must not also carry retract_worker"
    );
}

/// The core cas-e48f fix: a queued, unread MERGE REQUIRED alert whose
/// task the caller's predicate now reports stale (merge landed, or task
/// left AwaitingMerge) is retracted by `prune_stale_merge_alerts`.
// app-test #[test]
pub fn prune_stale_merge_alerts_retracts_row_for_stale_task() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_merge_prune");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_merge_alert(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "MERGE REQUIRED for cas-1234",
        None,
        None,
        "cas-1234",
    )
    .unwrap();

    let removed = mgr
        .prune_stale_merge_alerts("supervisor", |task_id| task_id == "cas-1234")
        .unwrap();
    assert_eq!(removed, 1, "the stale merge alert must be retracted");

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert!(
        inbox.is_empty(),
        "retracted row must be removed from the inbox file, got {inbox:?}"
    );
}

/// Negative control: a merge alert whose task is STILL genuinely
/// AwaitingMerge (predicate returns false) must survive the sweep.
// app-test #[test]
pub fn prune_stale_merge_alerts_preserves_row_for_still_outstanding_task() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_merge_prune_keep");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_merge_alert(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "MERGE REQUIRED for cas-1234",
        None,
        None,
        "cas-1234",
    )
    .unwrap();

    let removed = mgr
        .prune_stale_merge_alerts("supervisor", |_task_id| false)
        .unwrap();
    assert_eq!(removed, 0, "a genuinely still-outstanding merge alert must survive");

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 1);
}

/// Untagged messages and `WorkerIdle`-tagged (`retract_worker`) messages
/// must never be touched by `prune_stale_merge_alerts` — it only keys on
/// `retract_task`, and a plain WorkerIdle row about the SAME worker name
/// as a stale task id must not be collaterally removed.
// app-test #[test]
pub fn prune_stale_merge_alerts_ignores_untagged_and_worker_idle_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_merge_prune_selective");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox("supervisor", "supervisor", "an unrelated peer message", None, None)
        .unwrap();
    mgr.write_to_inbox_for_worker_idle(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "Worker swift-fox is idle with no assigned tasks.",
        None,
        None,
        "swift-fox",
    )
    .unwrap();
    mgr.write_to_inbox_for_merge_alert(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "MERGE REQUIRED for cas-1234",
        None,
        None,
        "cas-1234",
    )
    .unwrap();

    // Predicate would ALSO match "swift-fox" if it were consulted for
    // the WorkerIdle row — proving the sweep only ever looks at
    // `retract_task`, never `retract_worker`.
    let removed = mgr
        .prune_stale_merge_alerts("supervisor", |task_id| {
            task_id == "cas-1234" || task_id == "swift-fox"
        })
        .unwrap();
    assert_eq!(removed, 1);

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(mgr.inboxes_dir.join("supervisor.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 2, "unrelated + WorkerIdle rows must survive: {inbox:?}");
    assert!(inbox.iter().any(|m| m.text.contains("unrelated peer message")));
    assert!(inbox.iter().any(|m| m.text.contains("swift-fox")));
    assert!(!inbox.iter().any(|m| m.text.contains("cas-1234")));
}

/// A `read: true` merge-alert row must never be retracted — same
/// AC#3 guarantee as the WorkerIdle sweep.
// app-test #[test]
pub fn prune_stale_merge_alerts_never_touches_read_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_merge_prune_read");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    let seeded = vec![InboxMessage {
        from: DIRECTOR_AGENT_NAME.to_string(),
        text: "MERGE REQUIRED for cas-1234".to_string(),
        summary: None,
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        color: "green".to_string(),
        read: true,
        retract_worker: None,
        retract_task: Some("cas-1234".to_string()),
        retract_epic: None,
    }];
    let inbox_path = mgr.inboxes_dir.join("supervisor.json");
    std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

    let removed = mgr
        .prune_stale_merge_alerts("supervisor", |_task_id| true)
        .unwrap();
    assert_eq!(removed, 0, "a read row must never be retracted");
}

// app-test #[test]
pub fn cas06ca_epic_completion_row_carries_identity_and_retracts_only_on_positive_staleness() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_epic_completion_prune");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    mgr.write_to_inbox_for_epic_completion(
        "supervisor",
        DIRECTOR_AGENT_NAME,
        "All subtasks of cas-epic are now closed.",
        None,
        None,
        "cas-epic",
    )
    .unwrap();

    let inbox_path = mgr.inboxes_dir.join("supervisor.json");
    let inbox: Vec<InboxMessage> =
        serde_json::from_str(&std::fs::read_to_string(&inbox_path).unwrap()).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].retract_epic.as_deref(), Some("cas-epic"));
    assert_eq!(inbox[0].retract_worker, None);
    assert_eq!(inbox[0].retract_task, None);

    let removed = mgr
        .prune_stale_epic_completion_alerts("supervisor", |_epic_id| false)
        .unwrap();
    assert_eq!(
        removed, 0,
        "current or unverifiable epic state must preserve the delivered row"
    );

    let removed = mgr
        .prune_stale_epic_completion_alerts("supervisor", |epic_id| epic_id == "cas-epic")
        .unwrap();
    assert_eq!(removed, 1, "positive stale evidence must retract the unread row");

    let inbox: Vec<InboxMessage> =
        serde_json::from_str(&std::fs::read_to_string(&inbox_path).unwrap()).unwrap();
    assert!(inbox.is_empty());
}

/// Missing inbox file: `prune_stale_merge_alerts` returns `Ok(0)`.
// app-test #[test]
pub fn prune_stale_merge_alerts_missing_inbox_is_a_noop() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_merge_prune_missing");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    let removed = mgr
        .prune_stale_merge_alerts("nobody-home", |_task_id| true)
        .unwrap();
    assert_eq!(removed, 0);
}

/// Missing inbox file: `prune_stale_idle_alerts` returns `Ok(0)`, not an
/// error — "no inbox yet" is not a failure.
// app-test #[test]
pub fn prune_stale_idle_alerts_missing_inbox_is_a_noop() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_prune_missing");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    let removed = mgr
        .prune_stale_idle_alerts("nobody-home", |_worker| true)
        .unwrap();
    assert_eq!(removed, 0);
}

/// cas-73c8: identical (from, text) still present in the inbox is
/// suppressed regardless of age. A time-bounded window re-delivered
/// handled messages after 10+ minutes with no redelivery marker.
// app-test #[test]
pub fn write_to_inbox_dedups_identical_messages_regardless_of_age() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_expire");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    // Seed inbox with a 15-minute-old identical message (formerly
    // beyond the 10-min window — must still suppress).
    let old_ts = (chrono::Utc::now() - chrono::Duration::minutes(15))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let seeded = vec![InboxMessage {
        from: DIRECTOR_AGENT_NAME.to_string(),
        text: "ping".to_string(),
        summary: Some("ping".to_string()),
        timestamp: old_ts,
        color: "green".to_string(),
        // Marked read so retention is not the reason it stays —
        // dedup alone must suppress the re-write.
        read: true,
        retract_worker: None,
        retract_task: None,
        retract_epic: None,
    }];
    let inbox_path = mgr.inboxes_dir.join("swift-fox.json");
    std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap())
        .unwrap();

    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "ping", None, None)
        .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(&inbox_path).unwrap(),
    )
    .unwrap();
    assert_eq!(
        inbox.len(),
        1,
        "identical content still in inbox must be suppressed even when older than 10 minutes"
    );
}

/// Unread messages (`read: false`) survive the retention sweep even
/// when older than `INBOX_RETENTION`. Guards the cas-7f57 adversarial
/// P1 finding: a supervisor recovery prompt to a wedged worker must
/// not silently evaporate after 2h.
// app-test #[test]
pub fn write_to_inbox_retention_preserves_unread_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t_unread");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    // Seed a 3h-old UNREAD message (beyond 2h retention). Also seed
    // a 3h-old READ message to prove the distinction.
    let stale_ts = (chrono::Utc::now() - chrono::Duration::hours(3))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let seeded = vec![
        InboxMessage {
            from: "supervisor".to_string(),
            text: "unblock yourself".to_string(),
            summary: Some("unblock yourself".to_string()),
            timestamp: stale_ts.clone(),
            color: "green".to_string(),
            read: false,
            retract_worker: None,
            retract_task: None,
            retract_epic: None,
        },
        InboxMessage {
            from: DIRECTOR_AGENT_NAME.to_string(),
            text: "already-acked nag".to_string(),
            summary: Some("already-acked nag".to_string()),
            timestamp: stale_ts,
            color: "green".to_string(),
            read: true,
            retract_worker: None,
            retract_task: None,
            retract_epic: None,
        },
    ];
    let inbox_path = mgr.inboxes_dir.join("swift-fox.json");
    std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap())
        .unwrap();

    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "fresh", None, None)
        .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(&inbox_path).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 2, "inbox should retain unread + fresh, got {inbox:?}");
    assert!(
        inbox.iter().any(|m| m.text == "unblock yourself" && !m.read),
        "unread supervisor recovery message must survive retention"
    );
    assert!(
        !inbox.iter().any(|m| m.text == "already-acked nag"),
        "stale read message must still be pruned"
    );
    assert!(
        inbox.iter().any(|m| m.text == "fresh"),
        "fresh write should have landed"
    );
}

/// Retention sweep: messages older than `INBOX_RETENTION` are dropped
/// on every write so the inbox file cannot grow unbounded across
/// sessions. Simulated by seeding a message with an old timestamp and
/// then writing a fresh one.
// app-test #[test]
pub fn write_to_inbox_prunes_messages_older_than_retention() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager_in(tmp.path(), "t3");
    std::fs::create_dir_all(&mgr.inboxes_dir).unwrap();

    // Seed an inbox file with a stale message (3h ago, beyond the 2h
    // retention window).
    let stale_ts = (chrono::Utc::now() - chrono::Duration::hours(3))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let seeded = vec![InboxMessage {
        from: DIRECTOR_AGENT_NAME.to_string(),
        text: "ancient history".to_string(),
        summary: Some("ancient history".to_string()),
        timestamp: stale_ts,
        color: "green".to_string(),
        // Must be marked read — unread messages are preserved
        // regardless of age by design.
        read: true,
        retract_worker: None,
        retract_task: None,
        retract_epic: None,
    }];
    let inbox_path = mgr.inboxes_dir.join("swift-fox.json");
    std::fs::write(&inbox_path, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

    // One fresh write — the stale message should be swept on the same
    // lock pass.
    mgr.write_to_inbox("swift-fox", DIRECTOR_AGENT_NAME, "fresh", None, None)
        .unwrap();

    let inbox: Vec<InboxMessage> = serde_json::from_str(
        &std::fs::read_to_string(&inbox_path).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].text, "fresh");
}

// ---- SessionStart + turn-start hooks must be installed ----

/// A handler that never fires is not a fix. Factory settings used to omit
/// both SessionStart (ambient context, cas-bd5c / GH #239) and the
/// turn-start seam before cas-7a01. Each must be emitted for both roles.
// app-test #[test]
pub fn factory_settings_wire_session_and_turn_start_hooks_for_both_roles() {
    for (role, body) in [
        ("worker", TeamsManager::worker_settings_contents()),
        ("supervisor", TeamsManager::supervisor_settings_contents()),
    ] {
        let session_start = body["hooks"]["SessionStart"]
            .as_array()
            .unwrap_or_else(|| panic!("{role} settings install no SessionStart hook"));
        let session_start_command = session_start[0]["hooks"][0]["command"]
            .as_str()
            .expect("hook entry must carry a shell command");
        assert_eq!(
            session_start_command, "cas hook SessionStart",
            "{role}: SessionStart must dispatch to the ambient context handler"
        );

        let entries = body["hooks"]["UserPromptSubmit"]
            .as_array()
            .unwrap_or_else(|| panic!("{role} settings install no UserPromptSubmit hook"));
        let command = entries[0]["hooks"][0]["command"]
            .as_str()
            .expect("hook entry must carry a shell command");
        assert_eq!(
            command, "cas hook UserPromptSubmit",
            "{role}: turn-start hook must dispatch to the cas handler"
        );
    }
}

/// Scope guard: the factory block deliberately carries only the five
/// factory-critical events (cas-f1d6 added SubagentStart, the native child
/// ownership evidence for worker SendMessage). `cli/hook/config_gen.rs` installs many more;
/// auditing that difference is separate work, and silently widening this
/// block would change factory behaviour beyond the named seams.
// app-test #[test]
pub fn factory_hooks_block_is_limited_to_factory_critical_events() {
    let body = TeamsManager::worker_settings_contents();
    let mut events: Vec<&str> = body["hooks"]
        .as_object()
        .expect("hooks block is an object")
        .keys()
        .map(String::as_str)
        .collect();
    events.sort_unstable();
    assert_eq!(
        events,
        vec![
            "PermissionRequest",
            "PreToolUse",
            "SessionStart",
            "SubagentStart",
            "UserPromptSubmit",
        ],
        "the factory hooks block must not drift beyond the five wired events"
    );
}
