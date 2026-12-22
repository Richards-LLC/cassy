use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn quoted_read_only_regex_keeps_shell_boundaries_gh_1583() {
    let command = r#"rg -n "name=\"content\"|:label=.*content|Content'|Content\"|tour" app/page.vue app/components/IdeaUnified* | head -65; ps -p 12345 -o pid=,etime=,stat=; tail -4 /task-artifacts/read-only.log; grep -E "item=\"value\"|=>" app/data.log"#;
    let cwd = Path::new("/fixture/worktree");
    let effects = shell_effects::collect(command, cwd).expect("read-only regex must resolve");
    assert!(effects.writes.is_empty() && effects.edits.is_empty() && effects.deletes.is_empty());
    let effects = shell_effects::collect(&format!("{command}; printf x > /outside/file"), cwd)
        .expect("a following write must still resolve");
    assert!(effects.writes.iter().any(|(path, _)| path == "/outside/file"));
}

/// cas-cf4f: `rm` is deletion, not creation. A worker may delete inside
/// its sanctioned roots and stale Cassy runtime files (sockets, locks,
/// pid and session files) under ~/.cas; the supervisor may also clear
/// caches under /tmp. `$HOME`, `/`, `/tmp`, the repository and the
/// worktree root are never deletable, and every other delete is refused
/// as a deletion with its reason, never as "file creation".
#[test]
fn rm_is_classified_as_deletion_decision_table_cas_cf4f() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().expect("canonical fixture root");
    let home = root_path.join("home");
    let main = root_path.join("main");
    let worktree = main.join(".cas/worktrees/solid-condor-23");
    let artifacts = root_path.join("artifacts");
    for dir in [home.join(".cas/sessions"), worktree.join("src"), artifacts.join("cas-cf4f/old"), main.join("node_modules")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::os::unix::fs::symlink(main.join("node_modules"), worktree.join("node_modules")).unwrap();
    for file in [
        home.join(".cas/factory-qa4cd6.gui.sock"),
        home.join(".cas/sessions/qa4cd6.json.lock"),
        home.join(".cas/sessions/qa4cd6.json"),
        home.join(".cas/daemon.pid"),
        home.join(".zshrc"),
        worktree.join("src/stale.rs"),
    ] {
        std::fs::write(file, b"").unwrap();
    }
    let tmp_cache = tempfile::Builder::new()
        .prefix("cas-cf4f-cache")
        .tempdir_in("/tmp")
        .expect("/tmp cache dir");
    let tmp_cache_path = tmp_cache.path().display().to_string();

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let artifacts_root = Some(artifacts.display().to_string());
    let decide = |command: &str, supervisor: bool| {
        factory_write_violation(
            &bash_input(command, &worktree),
            &artifacts_root,
            None,
            supervisor,
            Some(worktree.as_path()),
        )
    };

    let allowed: Vec<(&str, String, bool)> = vec![
        ("stale socket and lock under ~/.cas", "rm -f ~/.cas/factory-qa4cd6.gui.sock ~/.cas/sessions/qa4cd6.json.lock".into(), false),
        ("stale session file", "rm ~/.cas/sessions/qa4cd6.json".into(), false),
        ("stale pid file via $HOME", "rm -f $HOME/.cas/daemon.pid".into(), false),
        ("a file in the worktree", "rm -f src/stale.rs".into(), false),
        // GH #2528: rm unlinks the worktree's symlink, not its target.
        ("a worktree symlink to a main-checkout directory", "rm -r node_modules".into(), false),
        ("task-scoped artifacts", format!("rm -rf {}", artifacts.join("cas-cf4f/old").display()), false),
        ("supervisor clears a /tmp cache", format!("rm -rf {tmp_cache_path}"), true),
    ];
    for (case, command, supervisor) in &allowed {
        assert_eq!(decide(command, *supervisor), None, "{case}: {command}");
    }

    let refused: Vec<(&str, String, bool, &str)> = vec![
        ("all of $HOME", "rm -rf ~".into(), false, "protected"),
        ("all of $HOME via the variable", "rm -rf $HOME".into(), true, "protected"),
        ("the main checkout", format!("rm -rf {}", main.display()), true, "protected"),
        ("the worktree root", "rm -rf .".into(), false, "protected"),
        ("/tmp itself", "rm -rf /tmp".into(), true, "protected"),
        ("the whole ~/.cas directory", "rm -rf ~/.cas".into(), false, "outside"),
        ("an unrelated home file", "rm ~/.zshrc".into(), false, "outside"),
        ("a symlink's target through a trailing slash", "rm -rf node_modules/".into(), false, "outside"),
        ("a worker clearing /tmp", format!("rm -rf {tmp_cache_path}"), false, "outside"),
    ];
    for (case, command, supervisor, rule) in &refused {
        let violation = decide(command, *supervisor).unwrap_or_else(|| panic!("{case} must be refused: {command}"));
        assert!(violation.matched_rule.starts_with("deletion"), "{case}: {violation:?}");
        assert!(violation.matched_rule.contains(rule), "{case}: {violation:?}");
        let denial = factory_workspace_contract_denial(
            &bash_input(command, &worktree),
            &violation,
            artifacts_root.as_deref(),
            None,
            Some(worktree.as_path()),
        );
        assert!(
            denial.contains("deletion") && !denial.contains("file creation"),
            "{case}: a delete is refused as a deletion, with its reason: {denial}"
        );
    }

    // Creation keeps its own rule: `touch` of the same socket path is
    // still refused as file creation outside the sanctioned roots.
    let created = decide("touch ~/.cas/factory-qa4cd6.gui.sock", false).expect("creation is still guarded");
    assert_eq!(created.matched_rule, "none");
}

/// cas-aa4e: a ~/.cas runtime leftover may be deleted only when it is
/// stale. A socket someone still listens on, a lock someone holds or
/// whose recorded pid is alive, a pid file or session record whose pid is
/// alive: all refused with the reason. Stale ones are allowed.
#[cfg(unix)]
#[test]
fn runtime_leftover_delete_requires_staleness_decision_table_cas_aa4e() {
    use fs2::FileExt;
    // Unix socket paths are short-limited (about 104 bytes on macOS).
    let root = tempfile::Builder::new().prefix("aa4e").tempdir_in("/tmp").expect("short root");
    let home = root.path().canonicalize().unwrap().join("h");
    let cas = home.join(".cas");
    let worktree = root.path().canonicalize().unwrap().join("wt");
    std::fs::create_dir_all(cas.join("sessions")).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();

    // A pid that has exited.
    let mut child = crate::bounded_process::Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();
    let live_pid = std::process::id();

    let stale_sock = cas.join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&stale_sock).unwrap());
    let live_sock = cas.join("live.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&live_sock).unwrap();
    let free_lock = cas.join("free.lock");
    std::fs::write(&free_lock, b"").unwrap();
    let held_lock = cas.join("held.lock");
    std::fs::write(&held_lock, b"").unwrap();
    let holder = std::fs::File::open(&held_lock).unwrap();
    holder.lock_exclusive().unwrap();
    let pid_lock_live = cas.join("runner.lock");
    std::fs::write(&pid_lock_live, format!("{live_pid}\n")).unwrap();
    let pid_lock_dead = cas.join("old-runner.lock");
    std::fs::write(&pid_lock_dead, format!("{dead_pid}\n")).unwrap();
    let live_pidfile = cas.join("daemon.pid");
    std::fs::write(&live_pidfile, format!("{live_pid}\n")).unwrap();
    let dead_pidfile = cas.join("old-daemon.pid");
    std::fs::write(&dead_pidfile, format!("{dead_pid}\n")).unwrap();
    let live_session = cas.join("sessions/live.json");
    std::fs::write(&live_session, format!("{{\"daemon_pid\": {live_pid}}}")).unwrap();
    let dead_session = cas.join("sessions/dead.json");
    std::fs::write(&dead_session, format!("{{\"daemon_pid\": {dead_pid}}}")).unwrap();

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let artifacts_root = Some(root.path().join("artifacts").display().to_string());
    let decide = |path: &std::path::Path| {
        factory_write_violation(
            &bash_input(&format!("rm -f {}", path.display()), &worktree),
            &artifacts_root,
            None,
            false,
            Some(worktree.as_path()),
        )
    };

    for (case, path) in [
        ("socket with connect() refused", &stale_sock),
        ("lock nobody holds", &free_lock),
        ("lock recording a dead pid", &pid_lock_dead),
        ("pid file of a dead pid", &dead_pidfile),
        ("session record of a dead daemon", &dead_session),
    ] {
        assert_eq!(decide(path), None, "{case}: a stale leftover is deletable");
    }
    for (case, path, reason) in [
        ("socket with a live listener", &live_sock, "the socket has a listener"),
        ("lock held by another handle", &held_lock, "the lock is held"),
        ("lock recording a live pid", &pid_lock_live, "the lock's recorded pid is alive"),
        ("pid file of a live pid", &live_pidfile, "its recorded pid is alive"),
        ("session record of a live daemon", &live_session, "its recorded pid is alive"),
    ] {
        let violation = decide(path).unwrap_or_else(|| panic!("{case} must be refused"));
        assert_eq!(violation.matched_rule, live_runtime_rule(reason), "{case}: {violation:?}");
    }
    drop(holder);
}

#[test]
fn home_paths_in_read_only_commands_are_not_write_targets() {
    for command in [
        r#"printenv CLAUDE_CONFIG_DIR || echo "unset - using default ~/.claude""#,
        "grep -n claude ~/.zshrc | head",
        "file ~/.local/bin/claude; head -c 400 ~/.local/bin/claude | strings | head",
        "echo cp ~/.zshrc",
    ] {
        assert!(
            bash_write_targets(command).is_empty(),
            "read-only command must not identify a write target: {command}"
        );
    }
}

#[test]
fn quoted_redirect_character_is_not_a_redirect() {
    assert!(bash_write_targets(r#"echo "a > ~/.claude""#).is_empty());
}

#[test]
fn merged_parser_keeps_both_sides_fail_closed_write_forms() {
    let targets = bash_write_targets(
        "env MODE=test touch /tmp/from-env && printf proof >> /tmp/append-log; (/usr/bin/mkdir /tmp/from-path)",
    );
    for target in ["/tmp/from-env", "/tmp/append-log", "/tmp/from-path"] {
        assert!(
            targets.iter().any(|actual| actual == target),
            "merged parser must retain guarded target {target:?}: {targets:?}"
        );
    }
}

/// `env` takes any `NAME=value` operand, not only shell identifiers, so such
/// an operand is never the program (cas-d6ae). Commands are parsed, never run.
#[test]
fn env_operands_with_non_shell_names_are_not_the_program() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().unwrap();
    let worktree = root_path.join("worktree");
    let outside = root_path.join("outside");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let mut mismatches = Vec::new();
    for prefix in [
        "env MODE=x",
        "env fixture-key=x",
        "env -i fixture.key=x MODE=y",
        "sudo env -- fixture-key=x",
        "env -S 'fixture-key=x PROGRAM'",
        "env -S 'env -S \"PROGRAM\"'",
        "env -S 'MODE=x nice env -S \"fixture-key=x PROGRAM\"'",
    ] {
        let run = |program: &str| if prefix.contains("PROGRAM") {
            prefix.replace("PROGRAM", program)
        } else {
            format!("{prefix} {program}")
        };
        let command = run("printf sample");
        let found = shell_invocations(&command);
        if !found.iter().any(|(name, args)| name == "printf" && args == &["sample"]) {
            mismatches.push(format!("{command}: {found:?}"));
        }
        let command = run("cargo build");
        if worker_command_rust_build(&command, &worktree).is_none() {
            mismatches.push(format!("{command}: build not seen"));
        }
        let file = outside.join("file").display().to_string();
        let command = run(&format!("sed -i s/a/b/ {file}"));
        let edits = shell_effects::collect(&command, &worktree).map(|effects| effects.edits);
        if edits != Ok(vec![file]) {
            mismatches.push(format!("{command}: {edits:?}"));
        }
        for program in ["touch", "tee"] {
            for (dir, refused) in [(&worktree, false), (&outside, true)] {
                let command = run(&format!("{program} {}/file", dir.display()));
                let violation = factory_write_violation(
                    &bash_input(&command, &worktree), &None, None, true, Some(&worktree),
                );
                if violation.as_ref().map(|v| v.resolved_path.clone())
                    != refused.then(|| dir.join("file"))
                {
                    mismatches.push(format!("{command}: refused={refused}, got {violation:?}"));
                }
            }
        }
    }
    // Outside `env`, the shell reads a non-identifier name as the command.
    let found = shell_invocations("fixture-key=x printf sample");
    assert!(found.iter().all(|(name, _)| name != "printf"), "{found:?}");
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn cas_2366_chained_assignments_resolve_before_workspace_checks() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().unwrap();
    let worktree = root_path.join("worktree");
    let artifacts = root_path.join("artifacts");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&artifacts).unwrap();
    let artifacts_root = Some(artifacts.display().to_string());

    for (suffix, command) in [
        ("cas-2366/post", format!("R={}; P=$R/cas-2366/post; mkdir -p $P", artifacts.display())),
        ("cas-2366/post/more", format!("R={}; P=$R/cas-2366/post; Q=${{P}}/more; mkdir -p \"$Q\"", artifacts.display())),
    ] {
        assert_eq!(bash_write_targets(&command), vec![artifacts.join(suffix).display().to_string()]);
        assert_eq!(factory_write_violation(
            &bash_input(&command, &worktree), &artifacts_root, None, true, Some(&worktree)
        ), None, "known assignment chain must resolve inside artifacts: {command}");
    }

    let command = "R=..; mkdir -p $R/x";
    assert_eq!(bash_write_targets(command), vec!["../x"]);
    let violation = factory_write_violation(
        &bash_input(command, &worktree), &artifacts_root, None, true, Some(&worktree)
    ).expect("resolved path outside the worktree remains guarded");
    assert_eq!(violation.resolved_path, root_path.join("x"));
    assert_eq!(violation.matched_rule, "none");

    let command = "P=$UNKNOWN/x; mkdir -p $P";
    let violation = factory_write_violation(
        &bash_input(command, &worktree), &artifacts_root, None, true, Some(&worktree)
    ).expect("unknown values remain guarded");
    assert_eq!(violation.matched_rule, "unresolved shell variable");

    // cas-9bae: only a leading run of literal assignments binds, once for
    // links, executables, directories and writes, with loops elsewhere.
    let decide = |command: &str| factory_write_violation(
        &bash_input(command, &worktree), &artifacts_root, None, true, Some(&worktree)
    );
    let (scratch, root) = (artifacts.join("cas-9bae").display().to_string(), root_path.display());
    for command in [
        format!("X=\"{scratch}\"; ln -s a \"$X/b\""),
        "A=\"/usr/bin/true\"; \"$A\" --help; while false; do \"$A\" x; done".to_string(),
        // The test commands spelled `[` and `[[` are not glob brackets.
        "T=/usr/bin/true; [ -x \"$T\" ] && \"$T\" arg".to_string(),
        "T=/usr/bin/true; [[ -x \"$T\" ]] && \"$T\" arg".to_string(),
        format!("AB_DIR=\"{scratch}\"; AB=\"$AB_DIR/node_modules/.bin/agent-browser\"; \"$AB\" --help"),
        format!("D={scratch} && cd \"$D\" && printf x > out"),
        format!("D='{scratch}'; printf x > \"${{D}}/out\""),
        // The initial PWD binds inside the run; cd takes the directory
        // model's value of an unmodified OLDPWD.
        "B=$PWD/out; printf y > \"$B\"".to_string(),
        format!("cd {scratch} && cd \"$OLDPWD\" && printf x > out"),
    ] {
        assert_eq!(decide(&command), None, "a literal binding resolves: {command}");
    }
    for (command, landing) in [
        (format!("X=\"{root}\"; ln -s a \"$X/b\""), root_path.join("b")),
        ("A=/usr/bin/touch; if true; then \"$A\" ../x; fi".to_string(), root_path.join("x")),
    ] {
        let violation = decide(&command).expect("the bound path outside the roots stays guarded");
        assert_eq!((violation.resolved_path, violation.matched_rule), (landing, "none"), "{command}");
    }
    // Each would land outside the worktree while a looser binding says it
    // stays inside: a later reassignment, an assignment-like argument, a
    // conditional, a skipped prefix, a builtin mutation, field splitting, a
    // piped group, a quoted reference or a default. A hard stop or a leading
    // minus leaves even a safe value unbound. A defined HOME, OLDPWD or PWD
    // is unknown, and PWD binds only inside the leading run. Assigning any
    // protected environment name anywhere also drops those directory cases.
    for command in [
        "D=/etc; echo hi > \"$D/f\"; D=$P/x".to_string(),
        "D=../..; printf x > \"$D/config.toml\"; D=.".to_string(),
        "D=../..; echo D=.; printf x > \"$D/config.toml\"".to_string(),
        "D=../..; if false; then D=.; fi; printf x > \"$D/config.toml\"".to_string(),
        "D=../..; D=. true; printf x > \"$D/config.toml\"".to_string(),
        "D=.; read -r D <<< ../..; printf x > \"$D/config.toml\"".to_string(),
        "D=\"x ../../config.toml\"; touch $D".to_string(),
        "D=../..; { D=.; } >/dev/null | cat; printf x > \"$D/config.toml\"".to_string(),
        format!("R={root}; B=worktree/x; ln -s a \"$R\"'/$B'"),
        "X=; : \"${X:=../}\"; printf x > \"${X}x\"".to_string(),
        format!("D={scratch}; eval true; printf x > \"$D/out\""),
        format!("D={scratch}; for f in $(ls); do printf x > \"$D/$f\"; done"),
        "D=-x; printf y > \"$D\"".to_string(),
        format!("D={scratch}; printf x > '$D/out'"),
        format!("HOME={root}; printf x > \"$HOME/x\""),
        format!("cd {scratch}; OLDPWD={root}; cd \"$OLDPWD\"; printf x > x"),
        format!("PWD={root}; B=$PWD/x; printf y > \"$B\""),
        format!("cd {root}; printf y > \"$PWD/x\""),
        format!("cd {scratch} && cd \"$OLDPWD\" && printf x > out; PATH=/usr/bin"),
        "B=$PWD/out; printf y > \"$B\"; IFS=:".to_string(),
    ] {
        assert!(decide(&command).is_some(), "an unbound value stays refused: {command}");
    }
}

/// cas-9bae repair 5: a binding is used only when the whole script is in the
/// supported grammar. Each row would land outside the worktree, or could under
/// a rebinding the guard cannot see, while a looser binding says it stays in.
#[test]
fn cas_9bae_unproven_bindings_and_roots_stay_unresolved() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().unwrap();
    let worktree = root_path.join("worktree");
    let artifacts = root_path.join("artifacts");
    for dir in [worktree.join("src"), artifacts.join("cas-9bae"), root_path.join("outside")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut env = TestEnvGuard::new();
    env.remove("CDPATH");
    let artifacts_root = Some(artifacts.display().to_string());
    let decide = |command: &str| factory_write_violation(
        &bash_input(command, &worktree), &artifacts_root, None, true, Some(&worktree)
    );
    let (scratch, outside) = (artifacts.join("cas-9bae").display().to_string(), root_path.join("outside").display().to_string());
    let mut mismatches = Vec::new();
    for command in [
        // R8: the six reported cases after a directory change. An unresolved
        // leading `$` is never joined to the effective directory.
        "cd src; D=../../..; printf x > \"$D/config.toml\"; D=.".to_string(),
        "cd src; D=../../..; echo D=.; printf x > \"$D/config.toml\"".to_string(),
        "cd src; D=../../..; if false; then D=.; fi; printf x > \"$D/config.toml\"".to_string(),
        "cd src; D=../../..; D=. true; printf x > \"$D/config.toml\"".to_string(),
        "cd src; D=.; read -r D <<< ../../..; printf x > \"$D/config.toml\"".to_string(),
        "cd src; D=\"x ../../../config.toml\"; touch $D".to_string(),
        // R1: with a background job, an `&&`-joined or backgrounded
        // assignment binds nothing in the parent.
        format!("D={scratch} && true & printf x > \"$D/x\""),
        format!("D={scratch} & printf x > \"$D/x\""),
        format!("{{ D={scratch}; }} & printf x > \"$D/x\""),
        // A redefinition inside or after a background list still counts.
        format!("D={scratch}; {{ D={outside}; }} & printf x > \"$D/x\""),
        format!("D={scratch}; true & D={outside}; printf x > \"$D/x\""),
        // R2: a dynamic command word must resolve to a path, and printf or
        // wait with an unresolved option word or a variable option may rebind.
        format!("D={scratch}; C=read; $C D <<< {outside}; printf x > \"$D/x\""),
        format!("D={scratch}; O=-v; printf $O D {outside}; printf x > \"$D/x\""),
        format!("D={scratch}; W=-p; wait $W D; printf x > \"$D/x\""),
        format!("D={scratch}; printf \"$F\" D x; printf x > \"$D/x\""),
        // Only `[` and `[[` spelled as the command word are test commands; a
        // variable holding a bracket or a bracket glob stays unresolved.
        format!("D={scratch}; B=[; $B -x x ]; printf x > \"$D/x\""),
        format!("D={scratch}; [a] x; printf x > \"$D/x\""),
        // R3: builtins that change names, aliases or command lookup.
        format!("D={scratch}; shopt -s expand_aliases; printf x > \"$D/x\""),
        format!("D={scratch}; alias ll=ls; printf x > \"$D/x\""),
        format!("D={scratch}; enable -n printf; printf x > \"$D/x\""),
        format!("D={scratch}; hash -r; printf x > \"$D/x\""),
        format!("D={scratch}; let n=1; printf x > \"$D/x\""),
        // R4: an assignment to any name bash sets or reads.
        format!("D={scratch}; POSIXLY_CORRECT=1; printf x > \"$D/x\""),
        format!("D={scratch}; EXECIGNORE=x; printf x > \"$D/x\""),
        format!("D={scratch}; BASH_CMDS[printf]=/bin/true; printf x > \"$D/x\""),
        // R5: a default assignment defines its name, and a directory
        // variable is trusted only while it is proven unchanged.
        format!("D={scratch}; : \"${{D:=x}}\"; printf y > \"$D/x\""),
        ": \"${CDPATH:=..}\"; cd outside && printf x > x".to_string(),
        "declare \"$(printf 'CD%s' PATH)=..\"; cd outside && printf x > x".to_string(),
        // R6: a child binds only under a proven parent and a clean invocation.
        format!("env BASH_ENV={outside}/env.sh bash -c 'D={scratch}; printf y; printf x > \"$D/x\"'"),
        format!("X=1 bash -c 'D={scratch}; printf x > \"$D/x\"'"),
        format!("true & bash -c 'D={scratch}; printf x > \"$D/x\"'"),
        // cas-6d0f: a prefix binds only the child it reaches, until the child redefines it.
        "X=.. bash -c 'printf x > \"$X/new.rs\"'".to_string(),
        "X=src bash -c 'true; X=..; printf x > \"$X/new.rs\"'".to_string(),
        "X=src bash -c 'true'; printf x > \"$X/new.rs\"".to_string(),
        "X=src sudo bash -c 'printf x > \"$X/new.rs\"'".to_string(),
        "BASH_ENV=x X=src bash -c 'printf x > \"$X/new.rs\"'".to_string(),
    ] {
        if decide(&command).is_none() {
            mismatches.push(format!("allowed, expected refused: {command}"));
        }
    }
    // Retained: literal links, absolute executables, ordinary bare cd, a
    // foreground prefix beside a background job, printf data after its
    // format, and a sanctioned static prefix with an inline dynamic suffix.
    for command in [
        format!("D={scratch}; true & echo hi > \"$D/f\""),
        format!("D={scratch}\nnohup true > \"$D/log\" 2>&1 & printf '%s\\n' \"$!\" > \"$D/pid\""),
        format!("X=\"{scratch}\"; ln -s a \"$X/b\""),
        "A=\"/usr/bin/true\"; \"$A\" --help".to_string(),
        "cd src && ln -s . local && printf x > local/new.rs".to_string(),
        "cd src; for f in a b; do echo \"$f\"; done; printf x > new.rs".to_string(),
        format!("cd {scratch} && mkdir -p run-$$ && printf x > run-$$/all.jsonl"),
    ] {
        if let Some(violation) = decide(&command) {
            mismatches.push(format!("refused, expected allowed: {command}: {violation:?}"));
        }
    }
    // R8: after a directory change the effect keeps an unresolved root
    // rather than joining the new directory onto it.
    let effects = shell_effects::collect("cd src; printf x > \"$D/x\"", &worktree).expect("collects");
    if effects.writes.is_empty() || !effects.writes.iter().all(|(path, _)| path == "$D/x") {
        mismatches.push(format!("unresolved root joined to the cwd: {:?}", effects.writes));
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// cas-9bae R4: every name a clean host bash sets is protected, so assigning
/// any of them leaves a script without literal bindings.
#[test]
fn protected_names_cover_clean_host_bash_variables() {
    let output = std::process::Command::new("bash")
        .env_clear()
        .args(["--noprofile", "--norc", "-c", "compgen -v"])
        .output()
        .expect("bash runs");
    assert!(output.status.success(), "{output:?}");
    let missing: Vec<String> = String::from_utf8_lossy(&output.stdout).lines()
        .filter(|name| !shell_effects::PROTECTED_NAMES.contains(name))
        .map(String::from)
        .collect();
    assert!(missing.is_empty(), "clean bash names missing from PROTECTED_NAMES: {missing:?}");
    for name in shell_effects::ENVIRONMENT_DIRECTORIES {
        assert!(shell_effects::PROTECTED_NAMES.contains(&name), "{name}");
    }
}

#[test]
fn bash_rm_targets_expand_loop_variables() {
    // cas-cf4f: rm operands are deletion targets, still expanded and guarded.
    let targets: Vec<String> = bash_delete_targets(
        "B=cas-cli/src/builtins; for h in codex grok; do for sk in cas-html-reports cas-dataviz; do rm -rf $B/$h/skills/$sk; done; done",
    )
    .into_iter()
    .map(|(target, recursive)| {
        assert!(recursive, "-rf is recursive");
        target
    })
    .collect();
    for target in [
        "cas-cli/src/builtins/codex/skills/cas-html-reports",
        "cas-cli/src/builtins/codex/skills/cas-dataviz",
        "cas-cli/src/builtins/grok/skills/cas-html-reports",
        "cas-cli/src/builtins/grok/skills/cas-dataviz",
    ] {
        assert!(
            targets.iter().any(|actual| actual == target),
            "rm target should be expanded and guarded: {target:?}; got {targets:?}"
        );
    }
}

#[test]
fn bash_python_heredoc_extracts_open_rewrite_target() {
    let targets = bash_write_targets(
        "python3 - <<'PY'\np='cas-cli/src/builtins/skills/example.html'; s=open(p).read(); open(p,'w').write(s)\nPY",
    );
    assert!(
        targets
            .iter()
            .any(|target| target == "cas-cli/src/builtins/skills/example.html"),
        "Python heredoc open() target must be guarded: {targets:?}"
    );
}

#[test]
fn bash_heredoc_js_regex_literal_is_not_a_write_target() {
    let targets =
        bash_write_targets("cat > scripts/x.mjs <<'EOF'\nconst ok = /s/.test(\"s\");\nEOF");

    assert_eq!(targets, vec!["scripts/x.mjs"]);
}

#[test]
fn bash_heredoc_body_paths_are_opaque_but_redirect_target_is_guarded() {
    let cwd = tempfile::tempdir().expect("worktree");
    std::fs::create_dir(cwd.path().join("scripts")).expect("scripts directory");
    let body_only = bash_input(
        "cat > scripts/x.mjs <<'EOF'\nconst output = \"/etc/x\";\ntouch /etc/cas-heredoc-body\nEOF",
        cwd.path(),
    );
    assert_eq!(
        factory_write_violation(&body_only, &None, None, false, Some(cwd.path())),
        None,
        "an absolute path in heredoc content is not a write target"
    );

    let outside_redirect =
        bash_input("cat > /etc/x <<'EOF'\nconst ok = true;\nEOF", cwd.path());
    assert_eq!(
        factory_write_violation(&outside_redirect, &None, None, false, Some(cwd.path()))
            .map(|violation| violation.resolved_path),
        canonicalize_for_containment(std::path::Path::new("/etc/x")),
        "an absolute redirect target must remain guarded"
    );
}

#[test]
fn issue_payload_script_text_is_not_a_workspace_target() {
    let cwd = tempfile::tempdir().expect("worktree");
    let target = cwd.path().join("tests/generated.ts");
    std::fs::create_dir_all(target.parent().expect("target parent")).expect("target dir");
    let target = target.to_string_lossy();
    let commands = [
        format!("cat > '{target}' <<'EOF'\nconst closing = '</script>';\nEOF"),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nsource = source.replace(\"${{canonicalEmail}}\", canonical_email)\nPath(path).write_text(source)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nsource = \"target.$transaction(async () => true)\"\nPath(path).write_text(source)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nreplacement = \"{{{{ a }}}} / {{{{ b }}}}\"\nPath(path).write_text(replacement)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nreplacement = \"/{{{{ learnerCards.length }}}}\"\nPath(path).write_text(replacement)\nPY"
        ),
        format!(
            "python3 - <<'PY'\nfrom pathlib import Path\npath = '{target}'\nsource = \"learner:${{s.workspaceId}}:${{s.projectSlug}}:${{s.itemId}}\"\nPath(path).write_text(source)\nPY"
        ),
    ];

    for command in commands {
        let input = bash_input(&command, cwd.path());
        assert_eq!(
            bash_write_targets(&command),
            vec![target.to_string()],
            "only the actual output file is a target: {command}"
        );
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path())),
            None,
            "in-worktree issue payload must be allowed: {command}"
        );
    }
}

#[test]
fn script_write_targets_are_structural_and_outside_paths_remain_denied() {
    let cwd = tempfile::tempdir().expect("worktree");
    let inside = cwd.path().join("generated.ts");
    for command in [
        format!(
            "python3 -c 'from pathlib import Path; Path(\"{}\").write_text(\"/{{{{ not a path }}}}\")'",
            inside.display()
        ),
        format!(
            "node -e 'require(\"fs\").writeFileSync(\"{}\", \"target.$transaction\")'",
            inside.display()
        ),
    ] {
        let input = bash_input(&command, cwd.path());
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path())),
            None,
            "embedded script strings must not become targets: {command}"
        );
    }

    for (command, expected) in [
        (
            "python3 -c 'from pathlib import Path; Path(\"/tmp/cas-script-escape\").write_text(\"ok\")'",
            "/tmp/cas-script-escape",
        ),
        (
            "node -e 'require(\"fs\").writeFileSync(\"/tmp/cas-script-escape\", \"ok\")'",
            "/tmp/cas-script-escape",
        ),
        (
            "install -D source /tmp/cas-install-escape",
            "/tmp/cas-install-escape",
        ),
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path()))
                .map(|violation| violation.resolved_path),
            canonicalize_for_containment(std::path::Path::new(expected)),
            "outside script/install targets must remain denied: {command}"
        );
    }
}

/// cas-becd (GH #922): the factory hook refused a heredoc'd Node script
/// that wrote a temp file named `${file}.${process.pid}.tmp`: the JS
/// template literal reached the shell expander and read as an unresolved
/// shell variable outside the worktree. Replays that shape (heredoc and
/// `-e`) and keeps literal-prefix escapes denied.
#[test]
fn template_literal_script_targets_resolve_as_javascript_cas_becd() {
    let cwd = tempfile::tempdir().expect("worktree");
    for command in [
        "node - <<'EOF'\nconst fs = require('fs');\nfor (const file of process.argv.slice(2)) {\n  const tmp = `${file}.${process.pid}.tmp`;\n  fs.writeFileSync(`${file}.${process.pid}.tmp`, fs.readFileSync(file));\n  fs.renameSync(tmp, file);\n}\nEOF",
        "node -e 'require(\"fs\").writeFileSync(`${file}.tmp`, \"x\")'",
        "node - <<'EOF'\nconst fs = require('fs');\nfs.writeFileSync(`out/${name}.json`, '{}');\nEOF",
        "node - <<'EOF'\nconst dir = \"generated\";\nrequire('fs').writeFileSync(`${dir}/${name}.ts`, '');\nEOF",
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(cwd.path())),
            None,
            "an in-worktree template-literal write must be allowed: {command}"
        );
    }

    for (command, expected) in [
        (
            "node - <<'EOF'\nrequire('fs').writeFileSync(`/tmp/cas-template-escape-${name}`, 'x');\nEOF",
            "/tmp/cas-template-escape-_",
        ),
        (
            "node - <<'EOF'\nconst dir = \"/tmp\";\nrequire('fs').writeFileSync(`${dir}/cas-template-escape`, 'x');\nEOF",
            "/tmp/cas-template-escape",
        ),
    ] {
        let input = bash_input(command, cwd.path());
        let violation = factory_write_violation(&input, &None, None, false, Some(cwd.path()))
            .unwrap_or_else(|| panic!("an outside template-literal write must stay denied: {command}"));
        assert_eq!(violation.evaluated_path, expected, "{command}");
        assert_eq!(violation.matched_rule, "none", "resolved as a path, not a shell variable");
    }

    let no_assignments = std::collections::HashMap::new();
    assert_eq!(script_template_target("${file}.${process.pid}.tmp", &no_assignments), None);
    assert_eq!(
        script_template_target("out/${a}-${b}.json", &no_assignments).as_deref(),
        Some("out/_-_.json")
    );
    assert_eq!(script_template_target("out/${unterminated", &no_assignments), None);
}

#[test]
fn sed_substitution_expression_is_not_a_write_target() {
    assert!(bash_write_targets("sed 's/a/b/' input.txt").is_empty());
}

#[test]
fn factory_guard_allows_variable_rm_and_heredoc_inside_registered_worktree() {
    let cwd = tempfile::tempdir().expect("worktree");
    let mut env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", None)]);
    env.set("CAS_CLONE_PATH", cwd.path());
    for command in [
        "B=cas-cli/src/builtins; rm -rf $B/codex/skills/cas-dataviz $B/grok/skills/cas-dataviz",
        "python3 - <<'PY'\np='cas-cli/src/builtins/skills/example.html'; open(p,'w').write('ok')\nPY",
        "B=cas-cli/src/builtins; for h in codex grok; do rm -rf $B/$h/skills/cas-dataviz; done",
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_unsanctioned_write_path(&input, &None, None, false),
            None,
            "registered worktree write should be sanctioned: {command}"
        );
    }
    // Each loop value is judged, and one from a command stays unresolved.
    for words in ["codex ../../../../outside", "$(ls)"] {
        let looped = format!("B=cas-cli/src/builtins; for h in {words}; do rm -rf $B/$h/skills; done");
        assert!(factory_unsanctioned_write_path(&bash_input(&looped, cwd.path()), &None, None, false).is_some(), "{looped}");
    }
}

#[test]
fn actual_write_destinations_still_resolve_to_unsanctioned_paths() {
    let home = tempfile::tempdir().expect("home");
    let cwd = tempfile::tempdir().expect("worktree");
    let mut env = TestEnvGuard::with_optional_vars(&[("HOME", None)]);
    env.set("HOME", home.path());

    for (command, expected) in [
        ("echo hi > ~/stray", "stray"),
        ("cp source ~/copy", "copy"),
        ("mv source ~/moved", "moved"),
        ("tee ~/captured", "captured"),
        ("touch ~/touched", "touched"),
        ("mkdir ~/created", "created"),
    ] {
        let input = bash_input(command, cwd.path());
        assert_eq!(
            factory_unsanctioned_write_path(&input, &None, None, false),
            canonicalize_for_containment(&home.path().join(expected)),
            "write must remain guarded: {command}"
        );
    }
}

#[test]
fn configured_scratch_root_allows_its_children_and_denies_escape() {
    let cwd = tempfile::tempdir().expect("worktree");
    let input = bash_input("true", cwd.path());
    let scratch = std::path::PathBuf::from("/var/lib/cas-3bd6-scratch");
    let scratch_root = scratch.to_string_lossy().to_string();
    let outside = std::path::PathBuf::from("/var/lib/cas-3bd6-outside/stray.log");

    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            Some(&scratch_root),
            false,
            &scratch.join("logs/build.log").to_string_lossy(),
        ),
        None,
        "configured scratch root must permit nested output"
    );
    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            Some(&scratch_root),
            false,
            &scratch.join("../escape.log").to_string_lossy(),
        ),
        canonicalize_for_containment(&scratch.parent().unwrap().join("escape.log")),
        "a lexical parent traversal must not escape the configured root"
    );
    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            Some(&scratch_root),
            false,
            &outside.to_string_lossy(),
        ),
        canonicalize_for_containment(&outside),
        "configured scratch enforcement must deny unrelated host paths"
    );
}

#[test]
fn sanctioned_static_prefix_allows_dynamic_creation_suffixes_cas_6ada() {
    let _env = TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("worktree");
    let artifacts = root.path().join("artifacts");
    let scratch = root.path().join("scratch");
    for path in [&worktree, &artifacts, &scratch] { std::fs::create_dir_all(path).unwrap(); }
    let artifacts_root = Some(artifacts.display().to_string());
    let scratch_root = scratch.display().to_string();
    for base in [&worktree, &artifacts, &scratch] {
        for command in [
            format!("mkdir -p {}/run-$$; printf proof > {}/run-$$/all.jsonl", base.display(), base.display()),
            format!("printf proof > {}/run-${{RUN_ID}}/all.jsonl", base.display()),
            format!("S={}/violet-logs; mkdir -p \"$S\"; printf proof > \"$S/all.jsonl\"", base.display()),
        ] {
            assert_eq!(factory_write_violation(&bash_input(&command, &worktree), &artifacts_root,
                Some(&scratch_root), true, Some(&worktree)), None, "sanctioned static prefix: {command}");
        }
        // cas-9bae: only a literal value binds, so an assigned dynamic suffix
        // stays unresolved. Writing the suffix inline keeps working.
        for command in [
            format!("S={}/violet-logs-$$; mkdir -p \"$S\"; printf proof > \"$S/all.jsonl\"", base.display()),
            format!("R={}; S=$R/violet-logs-$RUN_ID; mkdir -p $S; printf proof > $S/all.jsonl", base.display()),
        ] {
            assert!(factory_write_violation(&bash_input(&command, &worktree), &artifacts_root,
                Some(&scratch_root), true, Some(&worktree)).is_some(), "assigned dynamic suffix: {command}");
        }
    }
}

#[test]
fn variable_root_denial_names_the_unexpanded_variable_cas_6ada() {
    let _env = TestEnvGuard::temp_home();
    let worktree = tempfile::tempdir().unwrap();
    let input = bash_input("printf proof > $UNKNOWN_ROOT/all.jsonl", worktree.path());
    let violation = factory_write_violation(&input, &None, None, false, Some(worktree.path())).unwrap();
    let reason = factory_workspace_contract_denial(&input, &violation, None, None, Some(worktree.path()));
    assert!(reason.contains("$UNKNOWN_ROOT"));
}

#[test]
fn dynamic_creation_prefix_keeps_boundary_traversal_and_delete_guards_cas_6ada() {
    use std::os::unix::fs::symlink;
    let _env = TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("worktree");
    let scratch = root.path().join("scratch");
    let outside = root.path().join("outside");
    for path in [&worktree, &scratch, &outside] { std::fs::create_dir_all(path).unwrap(); }
    symlink(&outside, scratch.join("escape")).unwrap();
    let scratch_root = scratch.display().to_string();
    for command in [
        format!("printf proof > {}$ROOT_SUFFIX/file", scratch.display()),
        format!("printf proof > {}-lookalike/$RUN/file", scratch.display()),
        format!("printf proof > {}/run-$RUN/../../outside/file", scratch.display()),
        format!("printf proof > {}/escape/run-$RUN/file", scratch.display()),
        format!("rm -rf {}/run-$$", scratch.display()),
        "printf proof > ${UNKNOWN_ROOT}/file".to_string(),
    ] {
        assert!(factory_write_violation(&bash_input(&command, &worktree), &None,
            Some(&scratch_root), false, Some(&worktree)).is_some(), "must retain guard: {command}");
    }
}

#[test]
fn relative_worktree_writes_remain_sanctioned_and_bare_tmp_is_denied() {
    let cwd = tempfile::tempdir().expect("worktree");
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", None)]);
    let input = bash_input("true", cwd.path());

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, "relative-output.log"),
        None,
        "relative outputs resolve inside the current worktree"
    );
    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            None,
            false,
            &std::env::temp_dir()
                .join("cas-3bd6-tool-temp.log")
                .to_string_lossy(),
        ),
        canonicalize_for_containment(&std::env::temp_dir().join("cas-3bd6-tool-temp.log")),
        "bare system temp must remain outside the workspace contract"
    );
}

#[test]
fn registered_worktree_allows_sibling_subtrees_when_cwd_is_nested() {
    let cwd = tempfile::tempdir().expect("worktree");
    let frontend = cwd.path().join("apps/frontend");
    let backend = cwd.path().join("apps/backend");
    std::fs::create_dir_all(&frontend).expect("frontend");
    std::fs::create_dir_all(&backend).expect("backend");
    let clone_path = cwd.path().to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", &backend);

    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            None,
            false,
            &frontend.join("new-component.ts").to_string_lossy(),
        ),
        None,
        "the registered worktree root must permit every nested subtree"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_registered_worktree_root_is_canonicalized() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("parent");
    let real_root = parent.path().join("real-worktree");
    let linked_root = parent.path().join("linked-worktree");
    std::fs::create_dir_all(real_root.join("apps/frontend")).expect("real root");
    std::fs::create_dir_all(real_root.join("apps/backend")).expect("real subtrees");
    symlink(&real_root, &linked_root).expect("worktree symlink");
    let clone_path = linked_root.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", &linked_root.join("apps/backend"));

    assert_eq!(
        unsanctioned_factory_path(
            &input,
            &None,
            None,
            false,
            &linked_root
                .join("apps/frontend/new-component.ts")
                .to_string_lossy(),
        ),
        None,
        "symlinked registered roots must compare by their canonical target"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_worktree_subtree_that_escapes_is_denied() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("parent");
    let worktree = parent.path().join("worktree");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::create_dir_all(&outside).expect("outside");
    symlink(&outside, worktree.join("link-out")).expect("escape symlink");
    let clone_path = worktree.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", worktree.as_path());
    let target = worktree.join("link-out/escape.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy(),),
        canonicalize_for_containment(&outside.join("escape.txt")),
        "canonical containment must reject a symlinked subtree outside the worktree"
    );
}

#[cfg(unix)]
#[test]
fn dangling_symlink_write_is_denied() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().expect("parent");
    let worktree = parent.path().join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    symlink(worktree.join("missing-target"), worktree.join("dangling"))
        .expect("dangling symlink");
    let clone_path = worktree.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", worktree.as_path());
    let target = worktree.join("dangling/escape.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy()),
        Some(target),
        "unresolvable symlink targets must fail closed"
    );
}

#[test]
fn refreshed_registered_worktree_is_used_mid_session() {
    let cas_root = tempfile::tempdir().expect("cas root");
    let first_root = tempfile::tempdir().expect("first worktree");
    let second_root = tempfile::tempdir().expect("refreshed worktree");
    let first_path = first_root.path().to_string_lossy().to_string();
    let second_path = second_root.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_SESSION_ID", Some("refresh-session")),
        ("CAS_CLONE_PATH", Some(first_path.as_str())),
    ]);

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new("refresh-session".to_string(), "refresh-worker".to_string());
    agent.role = AgentRole::Worker;
    agent
        .metadata
        .insert("clone_path".to_string(), first_path.clone());
    agent_store.register(&agent).expect("register worker");

    let input = bash_input("true", &second_root.path().join("apps/backend"));
    assert_eq!(
        registered_factory_worktree_root(&mut ToolHookStores::new(cas_root.path()), &input,)
            .as_deref(),
        Some(first_root.path()),
        "the initial durable registration should be authoritative"
    );

    agent
        .metadata
        .insert("clone_path".to_string(), second_path.clone());
    agent_store.update(&agent).expect("refresh worker");
    let mut stores = ToolHookStores::new(cas_root.path());
    let refreshed = registered_factory_worktree_root(&mut stores, &input)
        .expect("refreshed registered root");
    assert_eq!(refreshed, second_root.path());
    assert_eq!(
        unsanctioned_factory_path_with_worktree(
            &input,
            &None,
            None,
            false,
            &second_root
                .path()
                .join("apps/frontend/new-component.ts")
                .to_string_lossy(),
            Some(&refreshed),
        ),
        None,
        "PreToolUse must see a refreshed worktree binding without a new process"
    );
}

#[test]
fn pre_tool_uses_registered_worktree_for_nested_cwd() {
    let cas_root = tempfile::tempdir().expect("cas root");
    let worktree = tempfile::tempdir().expect("worktree");
    let frontend = worktree.path().join("apps/frontend");
    let backend = worktree.path().join("apps/backend");
    std::fs::create_dir_all(&frontend).expect("frontend");
    std::fs::create_dir_all(&backend).expect("backend");
    let clone_path = worktree.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_SESSION_ID", Some("registered-session")),
        ("CAS_CLONE_PATH", None),
    ]);

    let agent_store = open_agent_store(cas_root.path()).expect("agent store");
    let mut agent = Agent::new(
        "registered-session".to_string(),
        "registered-worker".to_string(),
    );
    agent.role = AgentRole::Worker;
    agent.metadata.insert("clone_path".to_string(), clone_path);
    agent_store.register(&agent).expect("register worker");
    let mut task = cas_types::Task::new("cas-nested".into(), "Nested cwd edit".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("registered-session".into());
    crate::store::open_task_store(cas_root.path()).expect("task store").add(&task).expect("task");

    let input = HookInput {
        session_id: "native-session-id".to_string(),
        cwd: backend.to_string_lossy().to_string(),
        hook_event_name: "PreToolUse".to_string(),
        tool_name: Some("Write".to_string()),
        tool_input: Some(serde_json::json!({
            "file_path": frontend.join("new-component.ts")
        })),
        agent_role: Some("worker".to_string()),
        ..HookInput::default()
    };

    let output = handle_pre_tool_use(&input, Some(cas_root.path())).expect("handler ok");
    let value = serde_json::to_value(output).expect("hook output JSON");
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "allow",
        "a registered worktree sibling must not be rejected: {value}"
    );
}

#[test]
fn outside_worktree_with_similar_prefix_stays_denied() {
    let parent = tempfile::tempdir().expect("parent");
    let worktree = parent.path().join("worktree");
    let sibling = parent.path().join("worktree-sibling");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::create_dir_all(&sibling).expect("sibling");
    let clone_path = worktree.to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", worktree.as_path());
    let target = sibling.join("not-allowed.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy(),),
        canonicalize_for_containment(&target),
        "a sibling path sharing the root's string prefix must remain outside"
    );
}

#[test]
fn cwd_outside_registered_worktree_stays_denied() {
    let worktree = tempfile::tempdir().expect("worktree");
    let outside = tempfile::tempdir().expect("outside");
    let clone_path = worktree.path().to_string_lossy().to_string();
    let _env =
        TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(clone_path.as_str()))]);
    let input = bash_input("true", outside.path());
    let target = outside.path().join("not-allowed.txt");

    assert_eq!(
        unsanctioned_factory_path(&input, &None, None, false, &target.to_string_lossy()),
        canonicalize_for_containment(&target),
        "an out-of-worktree cwd must not become a sanctioned write root"
    );
}

#[test]
fn workspace_rejection_log_contains_path_rule_and_payload_size() {
    let cas_root = tempfile::tempdir().expect("cas root");
    let outside = tempfile::tempdir().expect("outside");
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_SESSION", Some("workspace-contract-test")),
        ("CAS_AGENT_NAME", Some("test-worker")),
        ("CAS_AGENT_ROLE", Some("worker")),
    ]);
    let input = HookInput {
        session_id: "test-session".to_string(),
        cwd: outside.path().to_string_lossy().to_string(),
        tool_name: Some("Write".to_string()),
        tool_input: Some(serde_json::json!({
            "file_path": "/not-sanctioned/escape.txt",
            "content": "payload"
        })),
        ..HookInput::default()
    };
    let violation = FactoryWriteViolation {
        evaluated_path: "/not-sanctioned/escape.txt".to_string(),
        resolved_path: std::path::PathBuf::from("/not-sanctioned/escape.txt"),
        matched_rule: "none",
    };

    log_factory_workspace_rejection(cas_root.path(), &input, &violation);
    let log_path = cas_root.path().join(format!(
        "logs/factory-session-{}.log",
        chrono::Utc::now().format("%Y-%m-%d")
    ));
    let line = std::fs::read_to_string(log_path).expect("workspace rejection log");
    let record: serde_json::Value = serde_json::from_str(line.trim()).expect("JSON event");
    let expected_payload_bytes = serde_json::to_vec(input.tool_input.as_ref().unwrap())
        .unwrap()
        .len()
        .to_string();
    assert_eq!(record["event"], "workspace_contract_rejection");
    assert_eq!(record["evaluated_path"], "/not-sanctioned/escape.txt");
    assert_eq!(record["resolved_path"], "/not-sanctioned/escape.txt");
    assert_eq!(record["matched_rule"], "none");
    assert_eq!(record["payload_bytes"], expected_payload_bytes);
}
