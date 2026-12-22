use super::*;
use crate::factory::notices::test_support::{native_row, read_rows, write_native_rows};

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

#[test]
fn stranded_native_copies_in_a_non_factory_tree_are_made_inert_cas_7aa2() {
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
#[test]
fn the_factory_owned_tree_is_never_swept_cas_7aa2() {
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

#[test]
fn the_callers_own_inboxes_are_left_exactly_as_found_cas_7aa2() {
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

#[test]
fn already_read_rows_are_not_recounted_and_a_missing_tree_is_a_noop_cas_7aa2() {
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

#[test]
fn config_dir_defaults_to_dot_claude_when_env_unset() {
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

#[test]
fn config_dir_expands_tilde_and_relative_overrides_against_home() {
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
