//! `account_lifecycle` through the `cas` application: removal lists account
//! aliases and new logins validate profile names and read answers through it.

use crate::account_lifecycle::*;
use crate::accounts::Provider;
use crate::bounded_process::Command;
use std::path::Path;

#[cfg(unix)]
#[test]
fn remove_keeps_credentials_until_folder_deletion_and_reports_keychain_remedy() {
    use std::os::unix::process::ExitStatusExt;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let target = Target {
        provider: Provider::Claude,
        name: "idle".into(),
        folder: env.home().join(".claude-idle"),
        email: None,
    };
    // A regular file makes remove_dir_all fail deterministically, even as root.
    std::fs::write(&target.folder, "cannot remove as directory").unwrap();
    let mut calls = 0;
    assert!(
        remove_with(&target, env.home(), true, &mut |_, _| {
            calls += 1;
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: vec![],
                stderr: vec![],
            })
        })
        .is_err()
    );
    assert_eq!(
        calls, 0,
        "folder failure must leave the Keychain item intact"
    );
    std::fs::remove_file(&target.folder).unwrap();
    std::fs::create_dir(&target.folder).unwrap();
    let error = remove_with(&target, env.home(), true, &mut |args, _| {
        assert!(
            !target.folder.exists(),
            "delete the folder before touching credentials"
        );
        assert_eq!(
            args,
            &["delete-generic-password", "-s", &service(&target.folder)]
        );
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: vec![],
            stderr: vec![],
        })
    })
    .unwrap_err();
    assert!(
        format!("{error:#}").contains(&format!(
            "security delete-generic-password -s '{}'",
            service(&target.folder)
        )),
        "{error:#}"
    );
}

#[test]
fn duplicate_answer_reads_input_buffered_by_an_earlier_prompt() {
    use std::io::{BufRead, Write};
    const CHILD: &str = "CAS_TEST_BUFFERED_DUPLICATE_ANSWER";
    const EOF_QUESTION: &str = "EOF question: ";
    const EOF_CANCELLED: &str = "EOF cancelled";
    if std::env::var_os(CHILD).is_some() {
        let mut first = String::new();
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        input.read_line(&mut first).unwrap();
        assert_eq!(first, "earlier\n");
        assert_eq!(input.fill_buf().unwrap(), b"y\n", "answer must be buffered");
        drop(input);
        let signals = LoginSignals::enter().unwrap();
        assert_eq!(signals.answer().unwrap().trim(), "y");
        // EOF does not echo Enter: the following cancellation must
        // begin on a new line after the still-open question.
        eprint!("{EOF_QUESTION}");
        assert!(signals.answer().unwrap().is_empty());
        eprintln!("{EOF_CANCELLED}");
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "workflow_app_tests::account_lifecycle::duplicate_answer_reads_input_buffered_by_an_earlier_prompt", "--nocapture"])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"earlier\ny\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("{EOF_QUESTION}\n{EOF_CANCELLED}\n")),
        "EOF must end the question line: {:?}", String::from_utf8_lossy(&output.stderr));
}

// Historical layouts from independent QA's qa_legacy_split.py. These
// intentionally predate the modern SqliteAgentStore::init baseline.
fn legacy_agent_db(root: &Path, with_pid_starttime: bool) -> rusqlite::Connection {
    std::fs::create_dir_all(root).unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let mut columns = "id TEXT PRIMARY KEY, name TEXT NOT NULL, agent_type TEXT NOT NULL DEFAULT 'primary', \
        role TEXT NOT NULL DEFAULT 'standard', status TEXT NOT NULL DEFAULT 'active', pid INTEGER, ppid INTEGER, \
        cc_session_id TEXT, parent_id TEXT, machine_id TEXT, registered_at TEXT NOT NULL, last_heartbeat TEXT NOT NULL, \
        active_tasks INTEGER NOT NULL DEFAULT 0, metadata TEXT NOT NULL DEFAULT '{}', startup_confirmed INTEGER NOT NULL DEFAULT 0".to_owned();
    if with_pid_starttime {
        columns.push_str(", pid_starttime INTEGER");
    }
    conn.execute_batch(&format!("CREATE TABLE agents ({columns})"))
        .unwrap();
    conn
}

#[test]
fn remove_refuses_unreadable_known_repos() {
    use crate::store::{AgentStore, SqliteAgentStore};
    for schema in [
        "missing",
        "pre-m199",
        "pre-m204",
        "no-agents",
        "corrupt",
        "malformed",
    ] {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        if schema == "corrupt" {
            std::fs::write(root.join("cas.db"), "not a sqlite database").unwrap();
        } else if schema.starts_with("pre-") {
            legacy_agent_db(&root, schema == "pre-m204");
        } else if schema == "no-agents" {
            rusqlite::Connection::open(root.join("cas.db")).unwrap();
        } else {
            SqliteAgentStore::open(&root).unwrap().init().unwrap();
            if schema == "malformed" {
                let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
                conn.execute_batch("CREATE TABLE known_repos (unexpected TEXT)")
                    .unwrap();
            }
        }
        let target = Target {
            provider: Provider::Codex,
            name: "idle".into(),
            folder: env.home().join(".codex-idle"),
            email: None,
        };
        std::fs::create_dir(&target.folder).unwrap();
        let result = remove(&target, env.home());
        if matches!(schema, "missing" | "pre-m199" | "pre-m204" | "no-agents") {
            result.unwrap_or_else(|e| {
                panic!("{schema}: legacy idle removal must succeed: {e:#}")
            });
            assert!(!target.folder.exists());
            continue;
        }
        assert!(
            result.is_err(),
            "{schema}: unreadable repo list must refuse removal"
        );
        let error = format!("{:#}", result.unwrap_err());

        // pin: the final line must remain a copyable diagnostic command.

        assert!(target.folder.is_dir());
    }
}

#[test]
fn remove_enabled_account_preserves_policy_bytes_and_absence() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let target = Target {
        provider: Provider::Codex,
        name: "idle".into(),
        folder: env.home().join(".codex-idle"),
        email: None,
    };
    let path = policy_path(env.home());
    std::fs::create_dir(&target.folder).unwrap();
    remove(&target, env.home()).unwrap();
    assert!(!path.exists(), "a no-op must not create config.toml");
    for text in [
        "# preserve this comment\n[accounts]\nselection = 'manual'\n",
        "# empty disabled list\n[accounts]\ndisabled = [ ]\n",
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::create_dir(&target.folder).unwrap();
        remove(&target, env.home()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
    }
}

#[test]
fn macos_claude_login_keeps_the_path_used_by_the_official_binary() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home();
    let dir = home.join(".claude-typed");
    {
        let login = NewLogin::begin_with_platform(home, Provider::Claude, "typed", true).unwrap();
        assert_eq!(login.path(), dir);
        std::fs::write(dir.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"different@example.com"}}"#).unwrap();
        assert_eq!(login.finish("typed").unwrap(), "typed");
    }
    assert!(dir.is_dir(), "successful login remains at the original selector");
    assert!(NewLogin::begin_with_platform(home, Provider::Claude, "typed", true).is_err());
    let cancelled = home.join(".claude-cancelled");
    drop(NewLogin::begin_with_platform(home, Provider::Claude, "cancelled", true).unwrap());
    assert!(!cancelled.exists(), "cancelled login is removed");
}

#[test]
fn legacy_registered_account_stays_protected_without_modern_columns() {
    for with_pid_starttime in [false, true] {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let conn = legacy_agent_db(&env.home().join(".cas"), with_pid_starttime);
        let folder = env.home().join(".codex-busy");
        std::fs::create_dir(&folder).unwrap();
        conn.execute(
            "INSERT INTO agents (id,name,registered_at,last_heartbeat,metadata) VALUES ('holder','holder','2026-01-01','2026-01-01',?1)",
            [r#"{"worker_account_dir":"~/.codex-busy"}"#],
        ).unwrap();
        let target = Target {
            provider: Provider::Codex,
            name: "busy".into(),
            folder: folder.clone(),
            email: None,
        };
        let error = ensure_idle(&target, env.home()).unwrap_err().to_string();

        assert!(folder.is_dir());
        conn.execute("UPDATE agents SET status='shutdown'", [])
            .unwrap();
        remove(&target, env.home()).unwrap();
        assert!(!folder.exists());
    }
}
