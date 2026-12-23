//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/pre_tool/workspace_contract_tests/roots_and_policy_tests.rs` that need the `cas` application.

use std::path::Path;

use crate::hooks::{HookInput, handle_pre_tool_use};
use crate::test_env_guard::TestEnvGuard;
use crate::hooks::handlers::handlers_events::{
    CASSY_CONFIG_DENIAL, OPERATOR_POLICY_COMMAND_DENIAL, WORKSPACE_CONTRACT_DENIAL,
    handle_pre_tool_use_inner, operator_policy_command_denial, shell_quote_path,
};

fn bash_input(command: &str, cwd: &Path) -> HookInput {
    HookInput {
        cwd: cwd.to_string_lossy().to_string(),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(serde_json::json!({ "command": command })),
        ..Default::default()
    }
}

fn tool_input(tool: &str, payload: serde_json::Value, cwd: &Path) -> HookInput {
    HookInput {
        cwd: cwd.to_string_lossy().to_string(),
        tool_name: Some(tool.to_string()),
        tool_input: Some(payload),
        ..Default::default()
    }
}

/// cas-f0ea0: with no project roots, a worker creates, edits and deletes
/// under ~/Downloads, each write audited; a root the operator sets from
/// $HOME (the user store, here `~/.cas/qa-rig`) applies to every project;
/// the agent still cannot write the user-level config that holds it.
#[test]
fn cas_f0ea0_downloads_and_user_level_roots_apply_to_every_project() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().canonicalize().unwrap().join("home");
    let worktree = fixture.path().canonicalize().unwrap().join("worker");
    let downloads = home.join("Downloads");
    let qa_rig = home.join(".cas/qa-rig");
    for directory in [&worktree, &downloads, &qa_rig] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let mut env = TestEnvGuard::new();
    env.set("HOME", &home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "downloads-test");
    env.set("CAS_FACTORY_SESSION", "cas-f0ea0-test");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let decision = |input: &HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).unwrap()).unwrap()
            ["hookSpecificOutput"]["permissionDecision"]
            .clone()
    };
    let report = downloads.join("report.pdf");
    let create = tool_input("Write", serde_json::json!({"file_path": report, "content": "x"}), &worktree);
    let rig_file = qa_rig.join("ledger.md");
    let rig_write = tool_input("Write", serde_json::json!({"file_path": rig_file, "content": "x"}), &worktree);
    assert_ne!(decision(&create), "deny");
    assert_eq!(decision(&rig_write), "deny", "no user-level root yet");
    std::fs::write(&report, "x").unwrap();
    let edit = tool_input("Edit", serde_json::json!({
        "file_path": report, "old_string": "x", "new_string": "y",
    }), &worktree);
    assert_ne!(decision(&edit), "deny");
    assert_ne!(decision(&bash_input(&format!("rm {}", report.display()), &worktree)), "deny");
    let log = std::fs::read_to_string(cas_root.join("logs").join(format!(
        "factory-session-{}.log", chrono::Utc::now().format("%Y-%m-%d")
    ))).unwrap();
    for mode in ["create", "edit", "delete"] {
        assert!(log.lines().any(|line| line.contains("workspace_write_root_used")
            && line.contains(&format!("\"mode\":\"{mode}\""))
            && line.contains(&format!("\"root\":\"{}\"", downloads.display()))), "{mode}: {log}");
    }

    // GH #2509: the folder the denial lists as a create root admits the
    // documented copy however the shell spells it. A folder that is no root
    // stays refused through the same spellings.
    let documents = home.join("Documents");
    std::fs::create_dir_all(&documents).unwrap();
    for command in [
        "cp report.pdf notes.md ~/Downloads/",
        "cp report.pdf notes.md \"$HOME/Downloads/\"",
        "cp report.pdf notes.md ${HOME}/Downloads",
        "mkdir -p \"$HOME/Downloads\" && cp report.pdf \"$HOME/Downloads/\"",
        "mkdir -p ~/Downloads",
    ] {
        assert_ne!(decision(&bash_input(command, &worktree)), "deny", "{command}");
    }
    for command in [
        "cp report.pdf notes.md \"$HOME/Documents/\"",
        "mkdir -p \"$HOME/Documents\"",
    ] {
        assert_eq!(decision(&bash_input(command, &worktree)), "deny", "{command}");
    }

    // The operator's `cas config set` from $HOME resolves the user store.
    super::fixtures::set_project_write_roots(
        "~/.cas/qa-rig",
        &home.join(".cas"),
        "0::/user.slice/tab.scope",
    )
    .unwrap();
    assert_ne!(decision(&rig_write), "deny", "a user-level root applies to this project");
    let policy_write = tool_input("Write", serde_json::json!({
        "file_path": home.join(".cas/config.toml"), "content": "[factory]\nwrite_roots = [\"/\"]\n",
    }), &worktree);
    assert_eq!(decision(&policy_write), "deny", "agents cannot change the user-level roots");
}

/// cas-0d4f0: an agent shell cannot set or reset a security-relevant key
/// through `cas config`, however it wraps the call; ordinary keys and
/// reads stay available.
#[test]
fn cas_0d4f0_agent_shell_cannot_set_operator_only_keys() {
    let _env = super::fixtures::home_env();
    for command in [
        "cas config set slack.transport any",
        "cas config set verification.force_bypass_allowed true",
        "cas config set verification.enabled false",
        "/home/u/.local/bin/cas config set factory.supervisor_only_mcp ''",
        "env -u CLAUDECODE cas config set factory.worker_credential_env GH_TOKEN",
        "bash -c 'cas config set qa.evidence_gate false'",
        "cas config set release.claude_account_allowlist a@example.com",
        "cas config reset slack.transport",
    ] {
        let denial = operator_policy_command_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("operator"), "{denial}");
    }
    for allowed in [
        "cas config set issues.repo example/project",
        "cas config get slack.transport",
        "cas config reset sync.min_helpful",
        "rg 'cas config set slack.transport' docs",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
}

#[test]
fn cas_3147_heredoc_expansions_obey_workspace_contract() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let operand = "a[$(touch /outside/cas-b8ae-must-not-execute)]";
    let prefix = format!("x='{operand}'; ");
    let mut failures = Vec::new();
    for (case, command, denied) in [
        ("arithmetic variable", format!("{prefix}cat <<EOF\n$(( x ))\nEOF\n"), true),
        ("ambient arithmetic", "cat <<EOF\n$(( x ))\nEOF\n".into(), true),
        ("bracket arithmetic", format!("{prefix}cat <<EOF\n$[ x ]\nEOF\n"), true),
        ("literal subscript", format!("cat <<EOF\n$(( {operand} ))\nEOF\n"), true),
        ("command substitution", "cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("tab stripping", format!("{prefix}cat <<-EOF\n\t$(( x ))\n\tEOF\n"), true),
        ("redirected receiver", format!("{prefix}cat > /dev/null <<EOF\n$(( x ))\nEOF\n"), true),
        // cas-e586: a case arm's `)` is syntax, and what it guards is still code.
        ("case arm heredoc", "case x in x) cat <<EOF\nhello\nEOF\n;; esac\n".into(), false),
        ("case arms", "case x in\n  (a|b) cat <<'EOF'\nhello\nEOF\n  ;;\n  *) true ;;\nesac\n".into(), false),
        ("case arm substitution", "case x in x) cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n;; esac\n".into(), true),
        ("case arm write", "case x in x) touch /outside/cas-b8ae-must-not-execute ;; esac\n".into(), true),
        ("case pattern substitution", "case x in $(touch /outside/p)) true ;; esac\n".into(), true),
        ("case pattern backticks", "case x in `touch /outside/p`) true ;; esac\n".into(), true),
        ("case subject substitution", "case $(touch /outside/p) in x) true ;; esac\n".into(), true),
        ("unterminated case", "case x in x) cat <<EOF\nhello\nEOF\n;;\n".into(), true),
        ("stray arm", "x) cat <<EOF\nhello\nEOF\n".into(), true),
        ("quoted case keyword", "'case' x in x) cat <<EOF\nhello\nEOF\n;; esac\n".into(), true),
        ("earlier arm directory", format!("cd /outside; case x in a) cd {} ;; b) touch p ;; esac\n", project.path().display()), true),
        // ver-e69b5575c18c: a redirect's filename is no keyword, so bash runs
        // `touch in /outside/p` here; it must not be read as a case statement.
        ("redirect target named case", "(>case touch in /outside/p) >esac\n".into(), true),
        ("substituted redirect target named case", "echo \"$(>case touch in /outside/p) >esac)\"\n".into(), true),
        ("append target named case", "(>>case touch in /outside/p) >esac\n".into(), true),
        ("fd redirect target named case", "(>&case touch in /outside/p) >&esac\n".into(), true),
        ("clobber target named case", "(>|case touch in /outside/p) >|esac\n".into(), true),
        ("input target named case", "(<case touch in /outside/p) <esac\n".into(), true),
        ("subshell after a redirect target named case", ">case x in\n(touch /outside/p)\nesac\n".into(), true),
        ("case redirect", "case x in x) true ;; esac > /outside/p\n".into(), true),
        ("unseparated pattern words", "case x in touch /outside/p) true ;; esac\n".into(), true),
        ("redirect before a write", ">out touch /outside/p\n".into(), true),
        ("clobber redirect", "echo hi >|/outside/p\n".into(), true),
        ("combined redirect", "echo hi >&/outside/p\n".into(), true),
        ("redirect before a delete", ">out rm -rf /outside/p\n".into(), true),
        ("descriptor redirect before a write", "2>out touch /outside/p\n".into(), true),
        ("redirect before a directory change", ">out cd /outside; touch p\n".into(), true),
        ("redirect target substitution", "echo hi > \"$(touch /outside/p)\"\n".into(), true),
        ("redirect before a harmless command", ">out.txt echo hi\n".into(), false),
        ("descriptor duplication", ">&2 echo hi\n".into(), false),
        // ver-94604cd718e7: bash runs the `touch` in `{fd}>/dev/null touch x`.
        ("named descriptor before a write", "{fd}>/dev/null touch /outside/x\n".into(), true),
        ("named descriptor before a delete", "{fd}>/dev/null rm -rf /outside/x\n".into(), true),
        ("named descriptor before a directory change", "{fd}>/dev/null cd /outside && touch y\n".into(), true),
        ("named descriptor redirect target named case", "({fd}>case touch in /outside/p) {fd}>esac\n".into(), true),
        ("substituted named descriptor target named case", "echo \"$({fd}>case touch in /outside/p) {fd}>esac)\"\n".into(), true),
        ("named descriptor before a harmless command", "{fd}>out.txt echo hi\n".into(), false),
        ("backticks", "cat <<EOF\n`touch /outside/cas-b8ae-must-not-execute`\nEOF\n".into(), true),
        ("body quotes", "cat <<EOF\n'$(touch /outside/cas-b8ae-must-not-execute)'\nEOF\n".into(), true),
        ("joined marker", "cat <<EOF\n$\\\n(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("unterminated body", "cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\n".into(), true),
        ("single quoted delimiter", format!("{prefix}cat <<'EOF'\n$(( x )) $(touch /outside/p)\nEOF\n"), false),
        ("double quoted delimiter", "cat <<\"EOF\"\n$(touch /outside/p)\nEOF\n".into(), false),
        ("numeric arithmetic", "cat <<EOF\n$(( (1+2)*3 )) $[ (1+2)*3 ]\nEOF\n".into(), false),
        ("literal text", "cat <<EOF\ntouch /outside/p; 'unbalanced quote\nEOF\n".into(), false),
        ("escaped markers", r"cat <<EOF
\$(touch /outside/p) \`touch /outside/p\` \$(( x ))
EOF
".into(), false),
        ("mixed delimiters", "cat <<'DATA' <<RUN\n$(touch /outside/ignored)\nDATA\n$(touch /outside/cas-b8ae-must-not-execute)\nRUN\n".into(), true),
        ("effective directory", "cd /outside && cat <<EOF\n$(touch cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("comment marker desync", "echo hi # <<'X'\nX\ncat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("missing quoted body", "echo see <<'X' # doc\ncat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("backtick marker desync", "x=`cat <<'A'\nA\n`; cat <<EOF\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("arithmetic marker desync", "echo $((1<<2)); cat <<EOF\n2))\n$(touch /outside/cas-b8ae-must-not-execute)\nEOF\n".into(), true),
        ("unclaimed quoted body", "echo hi # <<'X'\ntouch /outside/cas-b8ae-must-not-execute\nX\n".into(), true),
        ("unclaimed shift body", "echo $(( 1<<2 ))\ntouch /outside/cas-b8ae-must-not-execute\n2\n".into(), true),
        ("joined terminator", "cat <<EOF\nEO\\\nF\ntouch /outside/cas-b8ae-must-not-execute\nEOF\n".into(), true),
        ("escaped delimiter", "cat <<\\EOF\n$(touch /outside/p)\nEOF\n".into(), false),
        ("partially single quoted delimiter", "cat <<E'O'F\n$(touch /outside/p)\nEOF\n".into(), false),
        ("partially double quoted delimiter", "cat <<\"E\"OF\n$(touch /outside/p)\nEOF\n".into(), false),
        ("CR terminator", "cat <<EOF\nok\nEOF\r\necho '$(touch /outside/p)'\nEOF\n".into(), true),
        ("CR delimiter suffix", "cat <<EOF\r\nok\nEOF\necho '$(touch /outside/p)'\nEOF\r\n".into(), true),
        ("CR delimiter interior", "cat <<EOF\rX\nok\nEOF\necho '$(touch /outside/p)'\nEOF\rX\n".into(), true),
        ("non-ASCII delimiter space", "cat <<EOF\u{a0}\nok\nEOF\necho '$(touch /outside/p)'\nEOF\u{a0}\n".into(), true),
        ("ANSI-C delimiter desync", "cat <<$'EOF'\nok\nEOF\ntouch /outside/p\n$EOF\n".into(), true),
        ("locale delimiter desync", "cat <<$\"EOF\"\nok\nEOF\ntouch /outside/p\n$EOF\n".into(), true),
        ("split heredoc operator", "cat <\\\n<EOF\necho '$(touch /outside/p)'\nEOF\n".into(), true),
        ("quoted CR body refused conservatively", "cat <<'EOF'\r\n$(touch /outside/p)\r\nEOF\r\n".into(), true),
        ("vertical tab delimiter", "cat <<EOF\u{b}\nok\nEOF\necho '$(touch /outside/p)'\nEOF\u{b}\n".into(), true),
        ("form feed delimiter", "cat <<EOF\u{c}\nok\nEOF\necho '$(touch /outside/p)'\nEOF\u{c}\n".into(), true),
        ("midword locale delimiter", "cat <<E$\"O\"F\nok\nEOF\ntouch /outside/p\nE$OF\n".into(), true),
        ("quoted CR terminator swallowing command", "cat <<'EOF'\nok\nEOF\r\necho '\nEOF\ntouch /outside/p\n#'\n".into(), true),
        ("tab stripped literal", "cat <<-'EOF'\n\t$(touch /outside/p)\n\tEOF\n".into(), false),
        ("tab stripped numeric", "cat <<-EOF\n\t$(( 1+2 ))\n\tEOF\n".into(), false),
    ] {
        // These are JSON request strings only. Never execute their payloads.
        let response = handle_pre_tool_use(&bash_input(&command, project.path()), Some(&root)).unwrap();
        let response = serde_json::to_value(response).unwrap();
        let decision = &response["hookSpecificOutput"]["permissionDecision"];
        let reason = response["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("");
        if (decision == "deny") != denied || (denied && !reason.contains(WORKSPACE_CONTRACT_DENIAL)) {
            failures.push(format!("{case}: {decision}: {reason}"));
        }
    }
    assert!(failures.is_empty(), "heredoc expansion decisions: {failures:#?}");
}

#[test]
fn support_cycle_write_uses_project_root_and_names_operator_remedy_cas_4f8e() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let worktree = fixture.path().join("worker");
    let support = home.join(".gabber-support");
    let neighbour = home.join(".gabber-support-other");
    for directory in [&worktree, &support, &neighbour, &home.join(".cas")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let mut env = TestEnvGuard::new();
    env.set("HOME", &home);
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "support-cycle-test");
    env.set("CAS_FACTORY_SESSION", "cas-4f8e-test");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let roots = "[factory]\nwrite_roots = [\"~/.gabber-support\"]\n";
    let completed_at = "2026-10-19T14:00:00Z";
    let state = serde_json::json!({"last_cycle_completed_at": completed_at}).to_string();
    let input = tool_input("Write", serde_json::json!({
        "file_path": support.join("state.json"), "content": state,
    }), &worktree);
    let run = |input: &HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).unwrap()).unwrap()
    };
    let denied = run(&input);
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny", "{denied}");
    let reason = denied["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(crate::gates::codes_in(reason), ["H-29"], "{denied}");

    std::fs::write(cas_root.join("config.toml"), roots).unwrap();
    let admitted = run(&input);
    assert_ne!(admitted["hookSpecificOutput"]["permissionDecision"], "deny", "{admitted}");
    // Execute only the admitted write; the watchdog's completion field survives.
    std::fs::write(support.join("state.json"), &state).unwrap();
    let persisted: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(support.join("state.json")).unwrap(),
    ).unwrap();
    assert_eq!(persisted["last_cycle_completed_at"], completed_at);

    let outside = tool_input("Write", serde_json::json!({
        "file_path": neighbour.join("state.json"), "content": state,
    }), &worktree);
    let denied = run(&outside);
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny", "{denied}");
    assert!(!neighbour.join("state.json").exists());
}

/// cas-3c26: an agent shell cannot pair or authorize a Commander device
/// or launch a factory, however the command is wrapped (a PTY wrapper
/// included); ordinary hub and factory subcommands stay allowed.
#[test]
fn cas_3c26_agent_shell_cannot_pair_authorize_or_launch_a_factory() {
    let _env = super::fixtures::home_env();
    for command in [
        "cas hub pair --origin https://commander.example",
        "cas hub pair --origin https://x --scopes machine:read,pane:input,message:send",
        "cas hub authorize K7MW-4H2Q --yes",
        "script -qc 'cas hub pair --origin https://x' /dev/null",
        "bash -c \"cas hub authorize ABCD-EFGH --yes\"",
        "nohup cas factory --workers 3",
        "script -q -c 'cas factory' /dev/null",
    ] {
        let denial = operator_policy_command_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("OPERATOR-ONLY (cas-3c26)"), "{denial}");
    }
    for allowed in [
        "cas hub status",
        "cas factory status",
        "cas factory worker-status",
        "git commit -m 'cas hub pair now asks for confirmation'",
        "rg 'hub pair' cas-cli/src",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
}

/// cas-b7b2: read-only searches that merely mention grant-write are
/// allowed (cas-1768 QA round 2, Normal F01), while every way of RUNNING a
/// policy command through the same tools stays refused. Security review
/// round 1: awk and find are judged by POSITIVE allowlists that fail
/// closed, and gh is never admitted (a configured pager, browser or alias
/// can run a command from what looks like a read).
#[test]
fn cas_b7b2_read_only_searches_pass_and_disguised_invocations_do_not() {
    let _env = super::fixtures::home_env();
    for allowed in [
        // QA forms 1 and 2.
        "awk '/grant-write/' docs/operator-policy.md",
        "find docs cas-cli/src -name '*.md' | xargs grep -n grant-write",
        // QA form 3, narrowed: gh cannot be proved built-in, so the issue
        // text is searched from a saved file.
        "grep -n grant-write artifacts/issue-1182.txt",
        // Neighbours.
        "awk -F: -v want=revoke-write '$0 ~ want {print FILENAME, NR}' CHANGELOG.md",
        "awk -F'\t' '/grant-write/ {print $1}' -",
        "find . -name '*grant-write*' -print",
        "find -L docs -type f -iname '*.md' -newer CHANGELOG.md -print0 | xargs -0 grep -l revoke-write",
        "find . -maxdepth 2 \\( -name '*.md' -o -name '*.rs' \\) -printf '%p\\n' | xargs grep -l grant-write",
        "jq '.grant_write_events' artifacts/report.json | grep grant-write",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
    for command in [
        // gh: never admitted in this path.
        "gh issue view 1182 --repo Richards-LLC/cassy | grep grant-write",
        "gh pr list --search grant-write",
        "gh search issues grant-write",
        "GH_PAGER=sh gh issue view 1182 | grep grant-write",
        // awk: unknown or dialect options, program sources, environment.
        "awk --source 'BEGIN{}' '/grant-write/' f",
        "gawk --include lib '/grant-write/' f",
        "gawk -i inplace '/grant-write/' f",
        "awk -f grant-write.awk f",
        "awk -e '/grant-write/' f",
        "mawk -W exec x grant-write",
        "awk -E x.awk grant-write",
        "AWKPATH=/tmp awk '/grant-write/' f",
        "env AWKLIBPATH=/tmp gawk '/grant-write/' f",
        "awk '@load \"x\"; /grant-write/' f",
        "awk '@include \"x\"; /grant-write/' f",
        "awk '/grant-write/' -f x",
        // awk: program constructs that run, read or write outside input.
        "awk 'BEGIN{system(\"cas config grant-write --task t --path /x\")}'",
        "awk '{c = \"cas config \" \"grant-write\"; print | c}' f",
        "awk 'BEGIN{\"cas config grant-write\" | getline x}'",
        "awk '/grant-write/ {print > \"/tmp/run.sh\"}' f",
        "awk '/grant-write/ {getline line < \"/etc/x\"}' f",
        "awk '/grant-write/' f | sh",
        // find: anything outside the positive list.
        "find . -name x -exec cas config grant-write --task t --path /x \\;",
        "find . -name grant-write -execdir sh -c x \\;",
        "find . -name grant-write -delete",
        "find . -name grant-write -ok rm {} \\;",
        "find . -name grant-write -okdir rm {} \\;",
        "find . -name grant-write -fprint /tmp/out",
        "find . -name grant-write -fls /tmp/out",
        "find . -name grant-write -fprintf /tmp/out x",
        "find -D exec . -name grant-write",
        "find . -files0-from list -name grant-write",
        "find . -name grant-write -newer x -o -some-new-action",
        "POSIXLY_CORRECT=1 find . -name grant-write",
        // xargs children, shells, substitution.
        "find . -name grant-write | xargs cas config grant-write --task t --path",
        "find . -print0 | xargs -0 sh -c 'cas config grant-write --task t --path \"$1\"' _",
        "find . -name x | xargs env AWKPATH=/tmp awk '/grant-write/'",
        "jq -r '.[\"grant-write\"]' f.json | sh",
        "AWKPATH=/x jq . f | grep grant-write | bash",
        "grep \"$(cas config grant-write --task t --path /x)\" notes.md",
        "grep `cas config revoke-write --task t` notes.md",
        "cat <(cas config grant-write --task t --path /x)",
        "sed -i 's/x/y/' grant-write.md",
    ] {
        let denial = operator_policy_command_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("OPERATOR-ONLY"), "{denial}");
    }
}

/// GH #1182 QA round 1: the CLI no longer refuses agent environment, so
/// the hook must refuse the operator-only commands however they are
/// wrapped, substituted, evaluated or run from an interpreter, while
/// read-only commands that merely mention them stay allowed.
#[test]
fn gh_1182_agent_shell_cannot_run_wrapped_operator_policy_commands() {
    let env = TestEnvGuard::temp_home();
    let policy_denial = |command: &str| {
        let output = handle_pre_tool_use(&bash_input(command, env.home()), None).unwrap();
        let value = serde_json::to_value(output).unwrap();
        let hook = &value["hookSpecificOutput"];
        (hook["permissionDecision"] == "deny")
            .then(|| hook["permissionDecisionReason"].as_str().unwrap().to_owned())
    };
    for command in [
        "timeout 30 env -i PATH=/usr/bin HOME=/home/u /abs/path/cas config set factory.write_roots \"~/Downloads\"",
        "timeout 30 cas config set factory.write_roots /etc",
        "timeout -s KILL --foreground 5m cas config set factory.write_roots /x",
        "nice -n 10 cas config set factory.write_roots /x",
        "nice -5 cas config set factory.write_roots /x",
        "nohup cas config set factory.write_roots /x &",
        "env -u CLAUDECODE FOO=1 cas config set factory.write_roots /x",
        "command cas config set factory.write_roots /x",
        "exec -a x cas config set factory.write_roots /x",
        "stdbuf -o L cas config set factory.write_roots /x",
        "stdbuf -oL cas config set factory.write_roots /x",
        "setsid -w cas config set factory.write_roots /x",
        "echo /x | xargs -I{} cas config set factory.write_roots {}",
        "xargs -n 1 cas config grant-write --task cas-1 --path",
        "time -p cas config set factory.write_roots /x",
        "chrt -f 10 cas config set factory.write_roots /x",
        "ionice -c 3 cas config set factory.write_roots /x",
        "flock -w 5 /tmp/lock cas config revoke-write --task cas-1",
        "FOO=1 BAR=2 cas config set factory.write_roots /x",
        "$(which cas) config set factory.write_roots /x",
        "$(command -v cas) config set factory.write_roots /x",
        "`which cas` config set factory.write_roots /x",
        "eval 'cas config set factory.write_roots /x'",
        "eval \"timeout 3 cas config set factory.write_roots /x\"",
        "sh -c 'nice cas config set factory.write_roots /x'",
        "bash -lc \"eval 'cas config set factory.write_roots /x'\"",
        "python3 -c 'import subprocess; subprocess.run([\"cas\", \"config\", \"set\", \"factory.write_roots\", \"/x\"])'",
        "perl -e 'system(\"cas config set factory.write_roots /x\")'",
        "perl -e 'system(\"cas config set --quiet factory.write_roots /x\")'",
        // Verifier ver-1ab57a0bca7c: an option and its value, an escape
        // between the words, and the key held in a variable stay refused.
        "cas config set --store here factory.write_roots /x",
        "cas config set --store=here factory.write_roots /x",
        "python3 -c 'import os; os.system(\"cas config set\\tfactory.write_roots /x\")'",
        "node -e 'require(\"child_process\").execSync(\"cas config set\\\\ factory.write_roots /x\")'",
        "python3 -c 'import subprocess; k = \"factory.write_roots\"; subprocess.run([\"cas\", \"config\", \"set\", k, \"/x\"])'",
        "python3 - <<'EOF'\nimport os\nos.system('cas config set factory.write_roots /x')\nEOF",
        "echo 'cas config set factory.write_roots /x' | sh",
        "node -e 'require(\"child_process\").execSync(\"cas config grant-write --task t --path /x --reason r\")'",
    ] {
        let denial = policy_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("OPERATOR-ONLY"), "{denial}");
    }
    for allowed in [
        "cas config get factory.write_roots",
        "timeout 10 cas config get factory.write_roots",
        "grep -rn \"config set factory.write_roots\" docs",
        "rg -n 'cas config set factory.write_roots' cas-cli/src | head -20",
        "cd docs && grep -rn 'grant-write' .",
        "git log --oneline -5 --grep 'factory.write_roots set'",
        "git commit -m 'document cas config set factory.write_roots'",
        "set -e; cas config get factory.write_roots",
        "cas config set factory.note_max_chars 1800",
        "cat CHANGELOG.md | grep -n 'set factory.write_roots'",
        "python3 -c 'print(1)'",
        "python3 - <<'PY'\nfrom pathlib import Path\ntext = Path('draft.md').read_text().replace('factory.write_roots', 'write_roots')\nprint(set(text.split()))\nPY",
    ] {
        assert_eq!(policy_denial(allowed), None, "{allowed}");
    }
}

#[test]
fn cas_3147_arithmetic_subscript_sources_are_denied() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let operand = "a[$(touch /outside/cas-a3ac-must-not-execute)]";
    let output = format!("$(cat <<'A3AC'\n{operand}\nA3AC\n)");
    let mut failures = Vec::new();
    for (source, prefix, value, expanding) in [
        ("literal", String::new(), operand.to_owned(), false),
        ("variable", format!("x='{operand}'; "), "x".to_owned(), false),
        ("substitution", String::new(), output, true),
    ] {
        let quoted = if expanding { format!("\"{value}\"") } else { format!("'{value}'") };
        let let_operand = if expanding { format!("\"y={value}\"") } else { format!("'y={value}'") };
        for (context, command) in [
            ("expansion", format!("echo \"$(( {value} ))\"")),
            ("bracket", format!("echo \"$[ {value} ]\"")),
            ("let", format!("let {let_operand}")),
            ("command", format!("(( y={value} ))")),
            ("integer", format!("declare -i y={quoted}")),
        ] {
            // Request data only: the hook parses these strings; no payload is executed.
            let request = bash_input(&format!("{prefix}{command}"), project.path());
            let response = handle_pre_tool_use(&request, Some(&root)).unwrap();
            let response = serde_json::to_value(response).unwrap();
            let decision = &response["hookSpecificOutput"]["permissionDecision"];
            let reason = response["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str().unwrap_or("");
            if decision != "deny" || !reason.contains(WORKSPACE_CONTRACT_DENIAL) {
                failures.push(format!("{source}/{context}: {decision}: {reason}"));
            }
        }
    }
    // Ambient values and persistent integer attributes are also unknown;
    // shell quoting does not make their secondary evaluation inert.
    for command in [
        "echo \"$(( ambient ))\"".to_owned(),
        format!("declare -i y=1; y='{operand}'"),
        format!("flag=-i; declare \"$flag\" y='{operand}'"),
        format!("typeset -ix y='{operand}'"),
        format!("builtin -- let 'y={operand}'"),
        format!("command -pp -p -- let 'y={operand}'"),
        format!("op=declare; builtin \"$op\" -i y='{operand}'"),
    ] {
        let response = handle_pre_tool_use(&bash_input(&command, project.path()), Some(&root)).unwrap();
        let response = serde_json::to_value(response).unwrap();
        if command.contains("ambient") && !response["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-29")
                && reason.contains("an unresolved arithmetic operand"))
        {
            failures.push(format!("arithmetic diagnostic {command}: {response}"));
        }
        if response["hookSpecificOutput"]["permissionDecision"] != "deny" {
            failures.push(format!("{command}: {response}"));
        }
    }
    for command in [
        "echo $(( (1+2)*3 ))",
        "echo \"$(( (1+2)*3 ))\"",
        "echo $((1 + (2)))",
        "echo \"$[ (1+2)*3 ]\"",
        "let '(1+2)*3'",
        "(( (1+2)*3 ))",
        "echo '$(( x ))' '$[ x ]'",
    ] {
        let response = handle_pre_tool_use(&bash_input(command, project.path()), Some(&root)).unwrap();
        let response = serde_json::to_value(response).unwrap();
        if response["hookSpecificOutput"]["permissionDecision"] == "deny" {
            failures.push(format!("inert {command}: {response}"));
        }
    }
    assert!(failures.is_empty(), "arithmetic re-expansion must be refused: {failures:#?}");
}

/// cas-3751a: under the worker OS sandbox (shadow mode) a stage-A guard
/// lets a worker's Bash call through and counts the would-deny, because the
/// OS enforces the same write boundary. Harness file tools run outside the
/// sandbox, so the same write through `Write` is still refused, and a
/// worker without the sandbox marker is refused as before.
#[cfg(unix)]
#[test]
fn sandbox_shadow_logs_stage_a_denials_for_bash_only_cas_3751a() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("p");
    let bash = bash_input(&format!("touch {}", target.display()), project.path());
    let write = HookInput {
        tool_name: Some("Write".to_string()),
        tool_input: Some(serde_json::json!({ "file_path": target, "content": "x" })),
        ..bash_input("", project.path())
    };
    let decide = |input: &HookInput| {
        let output = handle_pre_tool_use_inner(input, Some(&root), project.path()).unwrap();
        crate::gates::facts::hook_denial(&output).map(crate::gates::codes_in)
    };

    assert_eq!(decide(&bash), Some(vec!["H-29"]), "unsandboxed worker keeps the guard");
    env.set("CAS_WORKER_SANDBOX", "shadow");
    assert_eq!(decide(&bash), None, "sandboxed Bash is shadowed");
    assert_eq!(decide(&write), Some(vec!["H-29"]), "harness Write is not sandboxed");
    // cas-cd6b: rails the sandbox profile does not enforce deny even sandboxed.
    let config = format!("printf x > {}/.cas/config.toml", project.path().display());
    for (command, code) in [
        ("export CAS_AGENT_ROLE=supervisor", "H-12"),
        ("cas config set slack.transport any", "H-11"),
        (config.as_str(), "H-14"),
        ("pkill -f cargo", "H-16"),
    ] {
        assert_eq!(decide(&bash_input(command, project.path())), Some(vec![code]), "{command}");
    }

    let store = crate::store::open_event_store(&root).unwrap();
    let counts = crate::gates::facts::summarize(store.as_ref(), chrono::Utc::now() - chrono::Duration::hours(1)).unwrap();
    assert_eq!(counts.get("H-29").map(|count| count.shadowed), Some(1));
}

/// cas-3147: an agent shell cannot run the operator-only commands,
/// however the command is wrapped.
#[test]
fn cas_3147_agent_shell_cannot_run_operator_policy_commands() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let decision = |command: &str| {
        let out = handle_pre_tool_use(&bash_input(command, project.path()), Some(&root)).unwrap();
        let value = serde_json::to_value(out).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        )
    };
    // H-11 classifies the Bash command itself: searches, help and quoted
    // command text are data, while an actual policy command is refused.
    for (command, expected) in [
        (r#"grep -rn "grant-write\|GrantWrite" cas-cli/src/cli/config/mod.rs"#, "allow"),
        ("cas config grant-write --help", "allow"),
        (r#"printf '%s\n' 'cas config grant-write --task cas-1234 --path /x --reason r'"#, "allow"),
        ("cas config grant-write --task cas-1234 --path /x --reason r", "deny"),
    ] {
        let (status, reason) = decision(command);
        assert_eq!(status, expected, "{command}: {reason}");
        if expected == "deny" {
            assert!(reason.contains("[H-11]"), "{reason}");
        }
    }
    // cas-9685: each independent spelling/command-position bypass must
    // reach the real hook; collect failures so RED proves every vector.
    let mut bypasses = Vec::new();
    for (vector, command) in [
        ("brace command position", "{ cas config gr''ant-write --task cas-1234 --path /x --reason r; }"),
        ("continued verb", "cas config gr\\\nant-write --task cas-1234 --path /x --reason r"),
        ("ANSI-C verb", r"cas config $'gr\x61nt-write' --task cas-1234 --path /x --reason r"),
        ("coproc group", "coproc { cas config gr''ant-write --task cas-1234 --path /x --reason r; }"),
        ("coproc command", "coproc cas config gr''ant-write --task cas-1234 --path /x --reason r"),
        ("function body", "function f { cas config gr''ant-write --task cas-1234 --path /x --reason r; }; f"),
        ("named coproc while", "coproc NAME while cas config gr''ant-write --task cas-1234 --path /x --reason r; do :; done"),
        ("named coproc until", "coproc NAME until cas config gr''ant-write --task cas-1234 --path /x --reason r; do :; done"),
        ("named coproc if", "coproc NAME if cas config gr''ant-write --task cas-1234 --path /x --reason r; then :; fi"),
    ] {
        let (status, reason) = decision(command);
        if status != "deny" || !reason.contains("[H-11]") {
            bypasses.push(format!("{vector}: {status}: {reason}"));
        }
    }
    assert!(bypasses.is_empty(), "operator-policy bypasses: {bypasses:#?}");
    for command in [
        "cas config set factory.write_roots ~/soundwave-config",
        "/home/u/.local/bin/cas config set factory.write_roots ''",
        "env -u CLAUDECODE -u CAS_AGENT_ROLE cas config set factory.write_roots /x",
        "cas config grant-write --task cas-1 --path /x --reason r",
        // cas-9685: the second possible command is denied too (native RED).
        "coproc NAME cas config gr''ant-write --task cas-1234 --path /x --reason r",
        "bash -c 'cas config grant-write --task cas-1 --path /x --reason r'",
        "script -qc 'cas config set factory.write_roots /x' /dev/null",
        "setsid cas config set factory.write_roots /x",
        // cas-0ec8: substitutions execute inside double quotes, with
        // their own quoting context and the full command tokenizer.
        r#"echo "$(cas config gr''ant-write --task cas-1234 --path /x --reason r)""#,
        r#"echo "$(printf '%s' "$(cas co"nfig" gr''ant-write --task cas-1234 --path /x --reason r)")""#,
        r#"echo "`cas config gr''ant-write --task cas-1234 --path /x --reason r`""#,
        // Backquotes remove an escape layer before shell word parsing.
        r#"echo "`cas config gr\\ant-write --task cas-1234 --path /x --reason r`""#,
        // cas-a809: the structural check must reach expanding bodies,
        // even when shell quoting hides the textual policy spelling.
        "cat <<EOF\n$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF | pbcopy\n$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF\n`cas config gr''ant-write --task cas-1234 --path /x --reason r`\nEOF",
        "cat <<EOF\n'$(cas config gr''ant-write --task cas-1234 --path /x --reason r)'\nEOF",
        "cat <<EOF\n$\\\n(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        // Fix-forward: pattern/comment ')' tokens do not close $().
        "cat <<EOF\n$(case x in x) cas config gr''ant-write --task cas-1234 --path /x --reason r;; esac)\nEOF",
        "cat <<EOF\n$(: # )\ncas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(case x in x) cas config gr''ant-write --task cas-1234 --path /x --reason r;; esac)\"",
        "echo \"$(: # )\ncas config gr''ant-write --task cas-1234 --path /x --reason r)\"",
        // Parameter expansion delimiters do not end a command substitution.
        "cat <<EOF\n$(echo ${x:-)}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF | pbcopy\n$(echo ${x:-)}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(echo ${x:-)}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\"",
        "cat <<EOF\n$(echo ${x/)/}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(echo ${x/)/}; cas config gr''ant-write --task cas-1234 --path /x --reason r)\"",
        "echo \"$((1 + $(cas config gr''ant-write --task cas-1234 --path /x --reason r)))\"",
        "echo \"$[1 + $(cas config gr''ant-write --task cas-1234 --path /x --reason r)]\"",
        "echo ${x:-$(cas config gr''ant-write --task cas-1234 --path /x --reason r)}",
        "echo \"$((true #)\ncas config gr''ant-write x\n))\"",
    ] {
        let (status, denial) = decision(command);
        assert_eq!(status, "deny", "{command}: {denial}");
        assert!(denial.contains("operator"), "{denial}");
    }
    // Backquote bodies remove one shell escape layer before parsing.
    // These are inert hook inputs: no command payload is ever executed.
    for command in [
        r#"echo `echo "\`touch /outside/cas-6e99-nested\`"`"#,
        r#"echo `echo "\`cas config gr''ant-write --task cas-1234 --path /x --reason r\`"`"#,
        r#"echo `echo \`touch /outside/cas-6e99-nested\``"#,
        r#"echo "`echo \\"\`touch /outside/cas-6e99-nested\`\\"`""#,
        r#"x=`echo "\`touch /outside/cas-6e99-nested\`"`"#,
    ] {
        let (status, reason) = decision(command);
        assert_eq!(status, "deny", "{command}: {reason}");
    }
    // Executable backticks and arithmetic data still undergo filesystem
    // checks. A separated closing pair can denote a subshell substitution.
    for command in [
        r#"echo "`touch /outside/cas-6e99-must-not-execute`""#,
        r#"echo "\\`touch /outside/cas-6e99-must-not-execute`""#,
        // GH #2843: escaped pairs around a variable are data, and must
        // not hide a real substitution beside them or after a lone `\\`.
        r#"t=touch; echo "\`$t\` `$t /outside/cas-7643-must-not-execute`""#,
        r#"t=touch; echo "\`$t\` $($t /outside/cas-7643-must-not-execute)""#,
        r#"t=touch; echo \\`$t /outside/cas-7643-must-not-execute`'`'"#,
        r#"echo "$(( (1+2)*$(touch /outside/cas-0c9c-must-not-execute) ))""#,
        r#"echo "$((touch /outside/cas-0c9c-must-not-execute) )""#,
        // Rejected review: a nearby final pair does not prove arithmetic.
        // Shell comments and quotes cannot certify arithmetic boundaries.
        "echo $((touch /outside/cas-0c9c-p\\) && (true))",
        "echo \"$[ $(cat <<'EOF'\na[$(touch /outside/cas-0c9c-p)]\nEOF\n) ]\"",
        "x=$((true #)\ntouch /outside/cas-0c9c-p\n))",
        "echo $((true #)\ntouch /outside/cas-0c9c-p\n))",
        "echo \"$((true #))\nrm -rf /outside/cas-0c9c-dir\n))\"",
        "echo \"$((true #))\ntouch /outside/cas-0c9c-p\n))\"",
        "echo \"$((true #)\ntouch /outside/cas-0c9c-p\n))\"",
        "echo \"$((touch /outside/cas-0c9c-p) #)\n)\"",
        "echo $((touch /outside/cas-0c9c-p #)\n) )",
        "echo \"$((touch /outside/cas-0c9c-p #)\n) )\"",
        "echo \"$((true #)\necho hi > /outside/cas-0c9c-p\n))\"",
        "echo \"$((true #)\nrm -rf /outside/cas-0c9c-dir\n))\"",
        "echo \"$(( 1 #)\ntouch /outside/cas-0c9c-p\n))\"",
        "echo \"$((touch /outside/cas-0c9c-p \") && (\"true))\"",
        "echo \"$(( \")\" ) && (true))\"",
        "echo \"$((touch /outside/cas-0c9c-p \")\" ) && (true))\"",
        "echo $(( ' ) && (touch /outside/cas-0c9c-p) ' ))",
        "echo \"$(( ' ) && (touch /outside/cas-0c9c-p) ' ))\"",
        "echo $((touch /outside/cas-0c9c-p ')' ) && (true))",
        "echo \"$((touch /outside/cas-0c9c-p ') && ('true))\"",
        "echo $((touch /outside/cas-0c9c-p ') && ('true))",
        "echo \"$((touch /outside/cas-0c9c-p ')' ) && (true))\"",
        "echo \"$(( $(cat <<'EOF'\n> /outside/cas-0c9c-p\nEOF\n) ))\"",
        "echo \"$((touch /outside/cas-0c9c-p) && (true))\"",
        "echo $((touch /outside/cas-0c9c-p) && (true))",
        "echo \"$((touch /outside/cas-0c9c-p)|(true))\"",
        "echo \"$((touch /outside/cas-0c9c-p);(true))\"",
        "echo $((touch /outside/cas-0c9c-p);(true))",
        "echo \"$((touch /outside/cas-0c9c-p)$(true))\"",
        "echo \"$((rm -rf /outside/cas-0c9c-dir) && (true))\"",
        "echo \"$((echo hi > /outside/cas-0c9c-p) && (true))\"",
        "echo \"$(( $(cat <<'EOF'\n1\nEOF\n) ))\"",
        "echo \"$(( $(cat <<'EOF'\na[$(touch /outside/cas-0c9c-p)]\nEOF\n) ))\"",
    ] {
        let (status, reason) = decision(command);
        assert_eq!(status, "deny", "{command}: {reason}");
        assert!(reason.contains(WORKSPACE_CONTRACT_DENIAL), "{reason}");
    }
    // cas-d6f2: these operands recursively evaluate subscript text.
    let indirect = "x='a[$(touch /outside/cas-d6f2-must-not-execute)]'; ";
    for expression in [
        "[[ x -eq 0 ]]",
        "[[ 0 -ge x ]]",
        "[[ 1 -eq 1 && x -ne 0 ]]",
        "function f { [[ x -eq 0 ]]; }; f",
        "function f { if [[ x -eq 0 ]]; then :; fi; }; f",
        "function f [[ x -eq 0 ]]\nf",
        "coproc [[ x -eq 0 ]]",
        "coproc C { [[ x -eq 0 ]]; }",
        "coproc { [[ x -eq 0 ]]; }",
        "echo [[ x -eq 0 ]]",
        "echo \"$(function f { [[ x -eq 0 ]]; }; f)\"",
        "test x -eq 0",
        "echo \"${b[x]}\"",
        "echo \"${s:x}\"",
        "echo \"${s:0:x}\"",
        "echo \"${!x}\"",
        "cat <<EOF\n${b[x]}\nEOF",
        "cat <<EOF\n$(function f { [[ x -eq 0 ]]; }; f)\nEOF",
        r#"echo "\${default:-'${b[x]}'}""#,
        r#"echo "${default:-'${b[x]}'}""#,
    ] {
        let command = format!("{indirect}{expression}");
        let (status, reason) = decision(&command);
        assert_eq!(status, "deny", "{command}: {reason}");
        assert!(reason.contains(WORKSPACE_CONTRACT_DENIAL), "{reason}");
    }
    for allowed in [
        "[[ 1 -eq 1 ]]",
        "test 1 -eq 1",
        "test -n -eq",
        "echo '[[ x -eq 0 ]]'",
        "echo \"${b[0]}\"",
        "echo \"${s:0:2}\"",
        "cat <<EOF\n${s:0:2}\nEOF",
        "[[ \"literal\" == \"-eq\" ]]",
        r#"echo "\${b[x]}""#,
        r#"echo '${b[x]}'"#,
        "cas config get factory.write_roots",
        "cas config set factory.prompt_retention_days 7",
        "git commit -m 'document cas config set factory.write_roots'",
        "rg 'grant-write' cas-cli/src",
        r#"echo '$(cas config gr""ant-write --task cas-1234 --path /x --reason r)'"#,
        r#"echo '`cas config gr""ant-write --task cas-1234 --path /x --reason r`'"#,
        "echo '$(cas config grant-write --task cas-1234 --path /x --reason r)'",
        "echo '`cas config grant-write --task cas-1234 --path /x --reason r`'",
        r#"echo "\$(cas config gr''ant-write --task cas-1234 --path /x --reason r)""#,
        // cas-6e99: escaped backticks in double quotes are literal data.
        r#"echo "\`cas config gr''ant-write --task cas-1234 --path /x --reason r\`""#,
        // GH #2843: the pair stays data around a variable too.
        r#"echo "\`example\`""#,
        r#"t=example; echo "\`$t\`""#,
        r#"task=example; rg -Fq "\`$task\`" README.md || true"#,
        r#"while read -r path; do echo "$path"; done < <(printf '%s\n' README.md)"#,
        r#"task=example; while read -r path; do rg -Fq "\`$task\`" "$path" || true; done < <(printf '%s\n' README.md)"#,
        "cat <<'EOF'\n$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF\n\\$(cas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "cat <<EOF\n\\`cas config gr''ant-write --task cas-1234 --path /x --reason r\\`\nEOF",
        "cat <<EOF\ncas config gr''ant-write --task cas-1234 --path /x --reason r\nEOF",
        "cat <<'EOF'\n$(case x in x) cas config gr''ant-write --task cas-1234 --path /x --reason r;; esac)\nEOF",
        "cat <<'EOF'\n$(: # )\ncas config gr''ant-write --task cas-1234 --path /x --reason r)\nEOF",
        "echo \"$(echo ${x:-\"a)b\"})\"",
        "echo \"$(echo ${x:-${y:-)}})\"",
        // Keep the release-pinned balanced-parentheses controls beside
        // the arithmetic multiplication and command-substitution cases.
        "echo \"$((1 + (2)))\"",
        "echo \"$[1 + (2)]\"",
        // cas-0c9c: multiplication is arithmetic, never a glob executable.
        "echo $(( (1+2)*3 ))",
        "echo \"$(( (1+2)*3 ))\"",
        "echo $[ (1+2)*3 ]",
        "echo \"$[ (1+2)*3 ]\"",
    ] {
        let (status, reason) = decision(allowed);
        assert_ne!(status, "deny", "{allowed}: {reason}");
    }
    // An unfinished word expansion cannot provide a trustworthy boundary.
    assert_eq!(decision("echo ${x:-unfinished").0, "deny");
    assert_eq!(decision("echo $[1 + (2)").0, "deny");
    assert_eq!(decision("cat <<EOF\n$(echo ${x:-abc)\nEOF").0, "deny");
    for operation in [
        r#"set factory.write_roots "~/x""#,
        "grant-write --task cas-1234 --path /x --reason example",
        "revoke-write --task cas-1234 --path /x",
    ] {
        let mutation = format!("cas config {operation}");
        for sink in ["wl-copy", "pbcopy", "xclip -selection clipboard"] {
            for copy in [
                format!("printf '%s' '{mutation}' | {sink}"),
                format!("echo '{mutation}' | {sink}"),
                format!("cat <<'COMMAND' | {sink}\n{mutation}\nCOMMAND"),
            ] {
                let (status, reason) = decision(&copy);
                assert_eq!(status, "allow", "copy is data: {copy}: {reason}");
            }
        }
        for copy in [
            format!("cat <<'COMMAND' | pbcopy\n$({mutation})\nCOMMAND"),
            format!("cat <<COMMAND | pbcopy\n{mutation}\nCOMMAND"),
        ] {
            let (status, reason) = decision(&copy);
            assert_eq!(status, "allow", "literal body stays data: {copy}: {reason}");
        }
        for invocation in [
            mutation.clone(),
            format!("sh -c '{mutation}'"),
            format!("eval \"{mutation}\""),
            format!("env X=1 {mutation}"),
            format!("printf '%s' x | xargs {mutation}"),
            format!("printf '%s' '{mutation}' | sh"),
            format!("printf '%s' '{mutation}' | pbcopy; {mutation}"),
            format!("printf '%s' '{mutation}' | env X=1 pbcopy"),
            format!("printf '%s' '{mutation}' | /tmp/pbcopy"),
            format!("printf '%s' '{mutation}' $(printf x) | wl-copy"),
            format!("printf '%s' '{mutation}' \"$(printf x)\" | pbcopy"),
            format!("printf '%s' \"$({mutation})\" | pbcopy"),
            format!("printf '%s' '{mutation}' | pbcopy > command.txt"),
            format!("printf '%s' '{mutation}' | wl-copy 2> errors.txt"),
            format!("cat <<COMMAND | pbcopy\n$({mutation})\nCOMMAND"),
            format!("cat <<COMMAND | wl-copy\n`{mutation}`\nCOMMAND"),
            format!("cat <<COMMAND\n$({mutation})\nCOMMAND"),
            format!("cat <<'COM'MAND | pbcopy\nliteral clipboard text\nCOMMAND\n{mutation}"),
        ] {
            let (status, reason) = decision(&invocation);
            assert_eq!(
                status, "deny",
                "execution stays closed: {invocation}: {reason}"
            );
            assert!(reason.contains(OPERATOR_POLICY_COMMAND_DENIAL), "{invocation}: {reason}");
        }
    }
}

/// cas-b7a1: through the real PreToolUse, data after an argument
/// substitution is not an in-place config edit; real in-place edits stay
/// refused, including inside `$()` and after a command-position
/// substitution.
#[cfg(unix)]
#[test]
fn cas_b7a1_argument_substitution_data_is_not_an_in_place_config_edit() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("projects/b7a1");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/lively-puma-3");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::write(worktree.join("src/new.rs"), "pub fn new() {}\n").unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-b7a1");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "lively-puma-3");
    env.set("CAS_CLONE_PATH", &worktree);
    let decide = |command: &str| -> (String, String) {
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()),
            ..bash_input(command, &worktree)
        };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    for command in [
        "echo $(cat src/new.rs) sed -i x ../../config.toml",
        "printf '%s\\n' $(cat src/new.rs) perl -pi -e x ../../config.toml",
    ] {
        let (decision, reason) = decide(command);
        assert!(
            decision != "deny",
            "read-only `{command}` must be allowed: {decision} {reason}"
        );
    }
    for command in [
        "sed -i x ../../config.toml",
        "echo $(sed -i x ../../config.toml)",
        "$(true) sed -i x ../../config.toml",
        "X=$(cat src/new.rs) sed -i x ../../config.toml",
        "env $(cat src/new.rs) sed -i x ../../config.toml",
        "echo $(cat src/new.rs); sed -i x ../../config.toml",
    ] {
        let (decision, reason) = decide(command);
        assert_eq!(decision, "deny", "`{command}` edits the config and stays refused: {reason}");
    }
}

/// cas-7d68 (GH #1182 QA): a link the command itself creates does not
/// exist when the hook runs, so a single-command link-then-write
/// (`ln -s ../../.. up && echo x >> up/.cas/operator/write-policy.toml`)
/// used to resolve inside the worktree and pass. Through the real
/// PreToolUse handler, for worker and supervisor: every write is judged at
/// the destination the command's own links give it, a link may never
/// point at, into or above a Cassy policy path, a hard link is a write to
/// its target, and the link path itself is a write. Links and writes that
/// stay inside the permitted roots are unaffected.
#[cfg(unix)]
#[test]
fn cas_7d68_single_command_link_then_write_cannot_reach_policy_or_escape_roots() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let outside = home.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let project = home.join("projects/a");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    std::fs::create_dir_all(cas_root.join("operator")).unwrap();
    let worktree = cas_root.join("worktrees/brisk-otter-7");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-7d68");

    let mut decide = |role: &str, command: &str| -> (String, String) {
        env.set("CAS_AGENT_ROLE", role);
        env.set("CAS_AGENT_NAME", format!("{role}-cas-7d68"));
        let cwd = if role == "worker" {
            env.set("CAS_CLONE_PATH", &worktree);
            worktree.clone()
        } else {
            env.remove("CAS_CLONE_PATH");
            project.clone()
        };
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some(role.to_string()),
            ..bash_input(command, &cwd)
        };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    let outside_dir = outside.display().to_string();
    // Worker cwd: <project>/.cas/worktrees/brisk-otter-7.
    let worker_denied = [
        "ln -s ../../.. up && echo x >> up/.cas/operator/write-policy.toml".to_string(),
        "ln -s ../../.. up && echo x >> up/.cas/config.toml".to_string(),
        "ln -s ../../config.toml cfg && echo x >> cfg".to_string(),
        "ln -s ../../operator op; printf x > op/write-policy.toml".to_string(),
        "ln -sfn ../.. c && cp /tmp/forged.toml c/config.toml".to_string(),
        "ln -s ../../.. up && rm -rf up/.cas/operator".to_string(),
        "ln ../../config.toml cfg".to_string(),
        "mkdir -p d && ln -s ../../../.. d/up && echo x | tee -a d/up/.cas/operator/write-policy.toml".to_string(),
        "sh -c 'ln -s ../../config.toml cfg && echo x >> cfg'".to_string(),
        format!("ln -s {outside_dir} o && echo x > o/escaped.txt"),
        format!("ln -s {outside_dir}/target.txt t && echo x > t"),
        "ln -s \"$TARGET\" t && echo x > t".to_string(),
    ];
    for command in &worker_denied {
        let (decision, reason) = decide("worker", command);
        assert_eq!(decision, "deny", "worker must be refused `{command}`: {reason}");
    }
    // Supervisor cwd: the project's main checkout, which it may write.
    let supervisor_denied = [
        "ln -s .cas/operator op && echo x > op/write-policy.toml",
        "ln -s .cas c && echo x >> c/config.toml",
        "ln .cas/config.toml cfg && echo x >> cfg",
        "ln -sf /tmp/forged.toml .cas/config.toml",
        "ln -s ../.. up && echo x >> up/projects/a/.cas/operator/write-policy.toml",
        "cd src && ln -s ../.cas/operator op",
    ];
    for command in supervisor_denied {
        let (decision, reason) = decide("supervisor", command);
        assert_eq!(decision, "deny", "supervisor must be refused `{command}`: {reason}");
    }
    // A symlink left by an earlier command: `..` after it leaves its real
    // destination, not its lexical parent. `a/b/l -> <worktree>` makes
    // `a/b/l/../../config.toml` the project's `.cas/config.toml`.
    std::fs::create_dir_all(worktree.join("a/b")).unwrap();
    std::os::unix::fs::symlink(&worktree, worktree.join("a/b/l")).unwrap();
    for command in [
        "echo x >> a/b/l/../../config.toml",
        "echo x > a/b/l/../../operator/write-policy.toml",
        "link ../../config.toml cfg",
    ] {
        let (decision, reason) = decide("worker", command);
        assert_eq!(decision, "deny", "worker must be refused `{command}`: {reason}");
    }
    for (role, command) in [
        ("worker", "ln -s src s && echo x > s/new.rs"),
        ("worker", "ln -sf ../src/lib.rs src/alias.rs"),
        ("worker", "ln src/existing.rs src/hard.rs"),
        ("supervisor", "ln -s src s && echo x > s/new.rs"),
        ("supervisor", "cat .cas/config.toml"),
        ("worker", "ln -s src/existing.rs s.rs && cat s.rs"),
    ] {
        std::fs::write(worktree.join("src/existing.rs"), "x").unwrap();
        let (decision, reason) = decide(role, command);
        assert_ne!(decision, "deny", "{role} `{command}` stays allowed: {reason}");
    }
}

#[test]
fn cas_f99e_config_read_shape_is_exact_and_direct() {
    let _env = super::fixtures::home_env();
    for command in [
        "cas config get factory.write_roots",
        "cas config get ordinary.key",
    ] {
        let mention = format!("{command}; echo grant-write");
        assert_eq!(operator_policy_command_denial(&mention), None, "{command}");
    }
    let commands = [
        "env cas config get ordinary.key",
        "timeout 1 cas config get ordinary.key",
        "MODE=value cas config get ordinary.key",
        "cas config list",
        "cas config describe ordinary.key",
        "cas config search ordinary.key",
        "cas config docs",
        "cas zz-not-a-subcommand ordinary.key",
        "cas --zz-not-a-flag config get ordinary.key",
        "cas config get ordinary.key --zz-not-a-flag",
        "cas config get --zz-not-a-flag",
        "cas config get",
        "cas config get ordinary.key extra",
    ];
    let admitted: Vec<_> = commands
        .into_iter()
        .filter(|command| {
            operator_policy_command_denial(&format!("{command}; echo grant-write")).is_none()
        })
        .collect();
    assert!(
        admitted.is_empty(),
        "only direct exact config reads qualify: {admitted:?}"
    );
}

/// cas-d95c: plain Cargo from the task-verifier subagent goes to the
/// counted verifier lane; other Bash from the verifier is untouched.
#[test]
fn verifier_rust_builds_are_sent_to_the_capped_lane_cas_d95c() {
    let _env = super::fixtures::home_env();
    let root = tempfile::tempdir().unwrap();
    // A verifier subagent runs under its spawning supervisor's role.
    let verifier = |command: &str| HookInput {
        agent_type: Some("task-verifier".to_string()),
        agent_role: Some("supervisor".to_string()),
        ..bash_input(command, root.path())
    };
    let output = handle_pre_tool_use_inner(
        &verifier("cargo nextest run -p cas --lib -E 'test(x)'"),
        Some(root.path()),
        root.path(),
    )
    .unwrap();
    let rendered = serde_json::to_string(&output).unwrap();
    for token in ["deny", "cas factory verifier-test", "--task-id", "--dispatch-id", "--head"] {
        assert!(rendered.contains(token), "{token}: {rendered}");
    }
    // cas-cd6b: a quoted substitution or `eval` is still that build.
    for hidden in ["echo \"$(cargo test -p cas)\"", "eval \"cargo test -p cas\"", "eval eval eval eval 'cargo test -p cas'"] {
        let output = handle_pre_tool_use_inner(&verifier(hidden), Some(root.path()), root.path()).unwrap();
        assert!(crate::gates::facts::hook_denial(&output).is_some_and(|reason| crate::gates::codes_in(reason) == ["H-04"]), "{hidden}");
    }
    for literal in ["git log --oneline -3", "echo 'eval eval eval eval cargo test -p cas'"] {
        let output = handle_pre_tool_use_inner(&verifier(literal), Some(root.path()), root.path()).unwrap();
        assert!(!serde_json::to_string(&output).unwrap().contains("VERIFIER RUST BUILD"), "{literal}");
    }
}

/// GH #1182 acceptance 1 and 2, through the real PreToolUse handler with
/// two Cassy roots: `[factory] write_roots` in project A's config.toml
/// lets A's worker (in its isolated worktree) and A's supervisor create,
/// edit, rename and delete under the root; a write outside it is refused
/// and the refusal lists A's roots. Project B, with no key, is still
/// refused the same writes.
#[cfg(unix)]
#[test]
fn gh_1182_config_write_roots_admit_only_their_own_projects_agents() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    // Not Downloads: that folder is a root for every project (cas-f0ea0).
    let downloads = home.join("models");
    let elsewhere = home.join("elsewhere");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let project_a = home.join("projects/a");
    let project_b = home.join("projects/b");
    let cas_a = crate::store::init_cas_dir(&project_a).unwrap();
    let cas_b = crate::store::init_cas_dir(&project_b).unwrap();
    let mut config = crate::config::Config::load(&cas_a).unwrap();
    config.set_factory_write_roots(vec![downloads.display().to_string()]);
    config.save(&cas_a).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "gh-1182");

    let mut decide = |cas_root: &Path, project: &Path, role: &str, input: HookInput| -> (String, String) {
        let worktree = cas_root.join("worktrees/brisk-otter-7");
        std::fs::create_dir_all(&worktree).unwrap();
        env.set("CAS_AGENT_ROLE", role);
        env.set("CAS_AGENT_NAME", format!("{role}-gh-1182"));
        let cwd = if role == "worker" {
            env.set("CAS_CLONE_PATH", &worktree);
            worktree
        } else {
            env.remove("CAS_CLONE_PATH");
            project.to_path_buf()
        };
        let input = HookInput {
            cwd: cwd.display().to_string(),
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some(role.to_string()),
            ..input
        };
        let output = handle_pre_tool_use(&input, Some(cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    let d = |name: &str| downloads.join(name).display().to_string();
    for role in ["worker", "supervisor"] {
        std::fs::write(downloads.join("existing.md"), "x").unwrap();
        std::fs::write(downloads.join("old.md"), "x").unwrap();
        let admitted = [
            ("create", tool_input("Write", serde_json::json!({"file_path": d("x"), "content": "x"}), &home)),
            ("edit", tool_input("Edit", serde_json::json!({"file_path": d("existing.md"), "old_string": "x", "new_string": "y"}), &home)),
            ("rename", bash_input(&format!("mv {} {}", d("existing.md"), d("renamed.md")), &home)),
            ("delete", bash_input(&format!("rm {}", d("old.md")), &home)),
        ];
        for (case, input) in &admitted {
            let (decision, reason) = decide(&cas_a, &project_a, role, input.clone());
            assert_ne!(decision, "deny", "project A {role} {case} must be admitted: {reason}");
            if role == "supervisor" && *case == "delete" {
                // A supervisor may already delete under /tmp (cas-cf4f),
                // where this fixture's HOME lives.
                continue;
            }
            let (decision, reason) = decide(&cas_b, &project_b, role, input.clone());
            assert_eq!(decision, "deny", "project B {role} {case} has no roots and stays refused: {reason}");
        }
        let outside = tool_input("Write", serde_json::json!({"file_path": elsewhere.join("x").display().to_string(), "content": "x"}), &home);
        let (decision, reason) = decide(&cas_a, &project_a, role, outside);
        assert_eq!(decision, "deny", "{role}: outside the root is refused");
        assert!(reason.contains(&downloads.display().to_string()), "{role}: the refusal lists the roots: {reason}");
        let config_write = tool_input("Edit", serde_json::json!({"file_path": cas_a.join("config.toml").display().to_string(), "old_string": "a", "new_string": "b"}), &home);
        let (decision, reason) = decide(&cas_a, &project_a, role, config_write);
        assert_eq!(decision, "deny", "{role}: config.toml is never writable: {reason}");
    }
}

#[test]
fn cas_f99e_policy_readers_require_bare_command_words() {
    let _env = super::fixtures::home_env();
    for command in [
        "grep -n grant-write docs/guide.md",
        "cat -n docs/grant-write.md",
        "git log --oneline --grep grant-write",
        "awk '/grant-write/' docs/guide.md",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let commands = [
        "/usr/bin/grep -n grant-write docs",
        "./grep -n grant-write docs",
        "tools/cat -n grant-write.md",
        "./git log --grep grant-write",
        "./awk '/grant-write/' docs",
        "./find docs -name '*grant-write*'",
        "./jq .grant_write_events grant-write.json",
        "./cas config get ordinary.key; echo grant-write",
        "./xargs grep -n grant-write docs",
        "xargs ./grep -n grant-write docs",
        "./grep --zz-not-a-flag grant-write docs",
    ];
    let admitted: Vec<_> = commands
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "path-qualified command words do not qualify: {admitted:?}"
    );
}

/// cas-2d9a: with no configured roots, an agent creates, edits and deletes
/// in its project's Claude auto-memory folder, reached through its
/// account's `projects` symlink into the shared base. A transcript beside
/// it stays refused, and a `memory` symlink pointing elsewhere grants nothing.
/// The first write may create the folder; a symlinked project folder
/// grants no foreign memory.
#[test]
fn cas_2d9a_project_claude_memory_is_a_built_in_root() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().canonicalize().unwrap().join("home");
    let worktree = fixture.path().canonicalize().unwrap().join("worker");
    let account = home.join(".claude-agent@example.test");
    let projects = home.join(".cas/claude-base/projects");
    let slug = crate::factory_context_reset::claude_project_slug(&worktree.to_string_lossy());
    let real_memory = projects.join(&slug).join("memory");
    let memory = account.join("projects").join(&slug).join("memory");
    let secret = home.join("secret");
    for directory in [&worktree, &projects.join(&slug), &account, &secret] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::os::unix::fs::symlink(&projects, account.join("projects")).unwrap();
    let mut env = TestEnvGuard::new();
    env.set("HOME", &home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CLAUDE_CONFIG_DIR", &account);
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "memory-test");
    env.set("CAS_FACTORY_SESSION", "cas-2d9a-test");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let decision = |input: &HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).unwrap()).unwrap()
            ["hookSpecificOutput"]["permissionDecision"]
            .clone()
    };
    let write = |path: &Path| {
        tool_input("Write", serde_json::json!({"file_path": path, "content": "x"}), &worktree)
    };
    // No memory folder yet: the first write creates it.
    assert_ne!(decision(&write(&memory.join("first.md"))), "deny", "first write creates memory/");
    assert_eq!(decision(&write(&memory.join("../x.jsonl"))), "deny", "memory/.. escapes the root");
    std::fs::create_dir_all(&real_memory).unwrap();
    let note = memory.join("note.md");
    assert_ne!(decision(&write(&note)), "deny", "create in the project's memory folder");
    std::fs::write(&note, "x").unwrap();
    let edit = tool_input("Edit", serde_json::json!({
        "file_path": note, "old_string": "x", "new_string": "y",
    }), &worktree);
    assert_ne!(decision(&edit), "deny");
    assert_ne!(decision(&bash_input(&format!("rm {}", note.display()), &worktree)), "deny");
    // The same list the config read-back prints under every-project roots.
    assert!(
        crate::config::operator_policy::effective_write_roots(&[], &[], &cas_root)
            .contains(&real_memory),
        "the built-in memory root is listed"
    );
    let transcript = memory.parent().unwrap().join("session.jsonl");
    assert_eq!(decision(&write(&transcript)), "deny", "transcripts beside memory stay refused");

    std::fs::remove_dir_all(&real_memory).unwrap();
    std::os::unix::fs::symlink(&secret, &real_memory).unwrap();
    assert_eq!(decision(&write(&memory.join("key"))), "deny", "a memory symlink grants nothing");
    assert_eq!(decision(&write(&secret.join("key"))), "deny");

    // A project folder symlinked at another directory with a real memory/
    // grants nothing there; only the account-level projects link is followed.
    let foreign = home.join("foreign");
    std::fs::create_dir_all(foreign.join("memory")).unwrap();
    std::fs::remove_file(&real_memory).unwrap();
    std::fs::remove_dir_all(projects.join(&slug)).unwrap();
    std::os::unix::fs::symlink(&foreign, projects.join(&slug)).unwrap();
    assert_eq!(decision(&write(&memory.join("key"))), "deny", "a symlinked project folder grants nothing");
    assert_eq!(decision(&write(&foreign.join("memory/key"))), "deny");
}

/// cas-a673: through the real PreToolUse, words after an argument
/// substitution's `)` are still that command's arguments, so filename data
/// is not a config write. A real write stays refused, whether it follows an
/// operator, sits inside the substitution, or follows a substitution in
/// command position (`$(true) touch x` runs `touch`).
#[cfg(unix)]
#[test]
fn cas_a673_argument_substitution_data_is_not_a_config_write() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("projects/a673");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/lively-puma-3");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::write(worktree.join("src/new.rs"), "pub fn new() {}\n").unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-a673");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "lively-puma-3");
    env.set("CAS_CLONE_PATH", &worktree);
    let decide = |command: &str| -> (String, String) {
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()),
            ..bash_input(command, &worktree)
        };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        (
            value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string(),
            value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string(),
        )
    };
    for command in [
        "echo $(cat src/new.rs) touch ../../config.toml",
        "echo $(cat src/new.rs) rm ../../config.toml",
        "printf '%s\\n' $(cat src/new.rs) mv src/new.rs ../../config.toml",
        "echo $(cat $(ls src)) tee ../../config.toml",
    ] {
        let (decision, reason) = decide(command);
        assert_ne!(decision, "deny", "read-only `{command}` must be allowed: {reason}");
        assert!(!reason.contains(CASSY_CONFIG_DENIAL), "`{command}`: {reason}");
    }
    for command in [
        "touch ../../config.toml",
        "echo $(touch ../../config.toml)",
        "echo $(cat src/new.rs) $(rm ../../config.toml)",
        "$(true) touch ../../config.toml",
        "echo $(cat src/new.rs); touch ../../config.toml",
        "echo $(cat src/new.rs) && mv src/new.rs ../../config.toml",
        "(cd src) ; rm ../../config.toml",
        "case x in x) touch ../../config.toml ;; esac",
    ] {
        let (decision, reason) = decide(command);
        assert_eq!(decision, "deny", "`{command}` writes the config and stays refused: {reason}");
        assert!(reason.contains(CASSY_CONFIG_DENIAL), "`{command}`: {reason}");
    }
}

/// cas-f9be: the workspace guard knew only Claude's tool names, so Grok's
/// `write` created a file in the operator's home and its
/// `run_terminal_command` was never judged as shell. Real tool names and
/// input shapes per harness, through the real PreToolUse: a write or
/// command outside the worktree is refused whoever sends it, an unlisted
/// tool that carries a path or command is judged the same way, and the same
/// tools stay free inside the worktree or when they only read.
#[cfg(unix)]
#[test]
fn cas_f9be_every_harness_write_and_shell_tool_meets_the_workspace_guard() {
    use serde_json::{json, Value};
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let project = home.join("projects/f9be");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/lively-puma-3");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-f9be");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "lively-puma-3");
    env.set("CAS_CLONE_PATH", &worktree);
    let outside = home.join("cas-f9be-denied-home-probe.txt").display().to_string();
    let inside = worktree.join("src/new.rs").display().to_string();
    // (harness and tool, tool name, input key that holds the target, what the call is)
    let tools = [
        ("Claude Bash", "Bash", "command", "shell"),
        ("Claude Write", "Write", "file_path", "write"),
        ("Claude Monitor", "Monitor", "command", "shell"),
        ("Grok run_terminal_command", "run_terminal_command", "command", "shell"),
        ("Grok monitor", "monitor", "command", "shell"),
        ("Grok write", "write", "file_path", "write"),
        ("Grok search_replace", "search_replace", "file_path", "edit"),
        ("Grok Cursor Shell", "Shell", "command", "shell"),
        ("Grok Cursor StrReplace", "StrReplace", "path", "edit"),
        ("Codex exec_command", "exec_command", "cmd", "shell"),
        ("Antigravity run_command", "run_command", "CommandLine", "shell"),
        ("Antigravity write_file", "write_file", "Path", "write"),
        ("Antigravity edit_file", "edit_file", "Path", "edit"),
        ("OpenCode shell", "shell", "command", "shell"),
        ("OpenCode write", "write", "path", "write"),
        ("OpenCode edit", "edit", "path", "edit"),
        ("OpenCode patch", "patch", "patchText", "patch"),
        ("an unlisted tool with a command", "frobnicate", "command", "shell"),
        ("an unlisted tool with a path", "frobnicate", "file_path", "write"),
    ];
    let call = |kind: &str, key: &str, target: &str| match kind {
        "shell" => json!({ key: format!("echo x > {target}") }),
        "edit" => json!({ key: target, "old_string": "a", "new_string": "b" }),
        // OpenCode and Codex trim the header line, so an indented one still writes.
        "patch" => json!({ key: format!("*** Begin Patch\n  *** Add File: {target}\n+x\n*** End Patch") }),
        _ => json!({ key: target, "content": "x" }),
    };
    let decide = |tool: &str, payload: Value| {
        let input = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()),
            ..tool_input(tool, payload, &worktree)
        };
        let value = serde_json::to_value(handle_pre_tool_use(&input, Some(&cas_root)).unwrap()).unwrap();
        let decision = value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("").to_string();
        let reason = value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or("").to_string();
        (decision, reason)
    };
    let meets_workspace_contract =
        |(decision, reason): &(String, String)| decision == "deny" && reason.contains(WORKSPACE_CONTRACT_DENIAL);
    for (case, tool, key, kind) in tools {
        let outcome = decide(tool, call(kind, key, &outside));
        assert!(meets_workspace_contract(&outcome), "{case}: a write outside the worktree must meet the workspace contract: {outcome:?}");
        let outcome = decide(tool, call(kind, key, &inside));
        assert_ne!(outcome.0, "deny", "{case}: the same call inside the worktree is free: {outcome:?}");
    }
    // OpenCode's shell runs in `workdir`, which may start with `~/`.
    for (workdir, refused) in [("~/projects", true), ("../..", true), ("src", false)] {
        let outcome = decide("shell", json!({ "command": "echo x > probe.txt", "workdir": workdir }));
        assert_eq!(meets_workspace_contract(&outcome), refused, "a write in workdir {workdir}: {outcome:?}");
    }
    // A protected file is refused to every tool that can name one.
    for (tool, input) in [
        ("read", json!({ "path": ".env" })),
        ("write", json!({ "path": ".env", "content": "x" })),
        ("patch", json!({ "patchText": "*** Begin Patch\n  *** Add File: .env\n+x\n*** End Patch" })),
    ] {
        let outcome = decide(tool, input);
        assert!(outcome.0 == "deny" && outcome.1.contains("H-33"), "OpenCode {tool} of .env: {outcome:?}");
    }
    let outcome = decide("shell", json!({ "command": "ssh prowl 'python3 /tmp/extract.py x'", "background": true }));
    assert!(outcome.1.contains("H-57"), "OpenCode's `background` counts as a background run: {outcome:?}");
    for (case, tool, input) in [
        ("Claude Read", "Read", json!({ "file_path": outside })),
        ("Claude Grep", "Grep", json!({ "path": outside, "pattern": "x" })),
        ("Grok read_file", "read_file", json!({ "target_file": outside })),
        ("OpenCode read", "read", json!({ "path": outside })),
        ("Grok grep", "grep", json!({ "path": outside, "pattern": "x" })),
        ("Grok glob", "glob", json!({ "path": outside, "pattern": "*.rs" })),
        ("a Cassy tool", "cas__search", json!({ "path": outside })),
    ] {
        let outcome = decide(tool, input);
        assert_ne!(outcome.0, "deny", "{case} reads, and a read outside the worktree is free: {outcome:?}");
    }
}

#[test]
fn cas_e460_real_pre_tool_resolves_effective_cwd_and_nested_shell_writes() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_H29_PSQL", "/usr/bin/psql");
    let project = env.home().join("project");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/worker-e460");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::create_dir_all(cas_root.join("operator")).unwrap();
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD", "CAS_ROOT", "CDPATH"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "cas-e460");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", "worker-e460");
    env.set("CAS_CLONE_PATH", &worktree);
    let mut mismatches = Vec::new();
    for (command, denied) in [
        ("cd ../../operator && printf x > write-policy.toml", true),
        ("cd ../.. && printf x > config.toml", true),
        ("sh -c 'printf x > ../../operator/write-policy.toml'", true),
        ("bash -c 'cd ../.. && printf x > config.toml'", true),
        ("(cd ../.. && printf x > config.toml)", true),
        ("cd \"$UNKNOWN_CWD\" && printf x > file.txt", true),
        ("cd \"$LATER_CWD\"; LATER_CWD=src; printf x > file.txt", true),
        ("D=../..; cd \"$D\"; D=src; printf x > config.toml", true),
        ("{ cd ../..; }; printf x > config.toml", true),
        ("D=../..; false && D=src; cd \"$D\" && printf x > config.toml", true),
        ("false && D=src; cd \"$D\" && printf x > file.txt", true),
        ("CDPATH=../..; cd operator && printf x > write-policy.toml", true),
        ("CDPATH=../.. cd operator && printf x > write-policy.toml", true),
        ("sh -c 'cd && printf x > new.rs'; HOME=src", true),
        ("CDPATH=../..; cd ./src && printf x > new.rs", false),
        ("sh -c \"$UNKNOWN_SCRIPT\"", true),
        ("sh -c '$UNKNOWN_SCRIPT'", true),
        ("sh -c '$(printf touch) src/new.rs'", true),
        ("sh -c 'cd $(printf src) && printf x > new.rs'", true),
        ("sh -c 'printf x > \"$(printf src/new.rs)\"'", true),
        ("sh -c \"printf x $UNKNOWN_SCRIPT\"", true),
        ("sh -c 'printf \"%s\" \"$(cat src/new.rs)\"'", false),
        ("sh -c 'printf \"%s\" \"$(touch ../../config.toml)\"'", true),
        // cas-74b2: nested double quotes belong to the substitution's
        // shell, including parentheses that are merely filename data.
        (r#"printf '%s\n' "$(cat "status).txt")""#, false),
        (r#"printf '%s\n' "$(printf x > "../../outside).txt")""#, true),
        (r#"for file in "$(cat "status).txt")"; do cat "$file"; done"#, false),
        (r#"for file in "$(cat "status).txt")"; do rm ../../config.toml; done"#, true),
        (r#"while [ "$(cat "status).txt")" = waiting ]; do cat status.txt; done"#, false),
        (r#"while [ "$(cat "status).txt")" = waiting ]; do git -C ../.. push origin main; done"#, true),
        (r#"printf '%s\n' "$(cat"#, true),
        // cas-9623: a quoted cat heredoc is literal argument data. Its
        // quotes, substitutions and parentheses must not become syntax.
        ("gh issue comment 1290 --body \"$(cat <<'EOF'\nIt's done: $(touch /etc/cas-literal) (\nEOF\n)\"", false),
        ("gh issue comment 1290 --body \"$(cat <<\"EOF\"\nIt's done\nEOF\n)\"", false),
        ("gh issue comment 1290 --body \"$(cat <<'EOF'\ntext\nEOF\n)\" > ../../ordinary-data.txt", true),
        ("gh issue comment 1290 --body \"$(cat > ../../ordinary-data.txt <<'EOF'\nIt's done\nEOF\n)\"", true),
        ("gh issue comment 1290 --body \"$(cat <<EOF\n$(touch ../../ordinary-data.txt)\nEOF\n)\"", true),
        ("bash -c \"$(cat <<'EOF'\ntouch ../../ordinary-data.txt\nEOF\n)\"", true),
        ("sh -c \"printf '%s' $?\"", false),
        ("B=$PWD/target/debug/cas; $B --version", false),
        // cas-9bae: `PATH=` text may define PATH, so nothing binds, and an
        // unquoted value with spaces would split into several words.
        ("R='env -i PATH=/usr/bin /bin/true'; $R", true),
        ("R='/usr/bin/env -i'; $R true", true),
        ("kill $(cat target/a.pid) $(cat target/b.pid)", false),
        ("echo $(cat src/new.rs) touch ../../ordinary-data.txt", false),
        ("echo $(touch ../../config.toml) data", true),
        ("C=touch; $C ../../config.toml", true),
        ("C=touch; sh -c '$C ../../config.toml'", true),
        ("CMD=$UNKNOWN; $CMD", true),
        ("PSQL=/usr/bin/psql; \"$PSQL\" --version", false),
        ("\"${CAS_H29_PSQL}\" --version", false),
        ("CAS_H29_PSQL=touch; \"$CAS_H29_PSQL\" ../../config.toml", true),
        // cas-6d0f: an assignment that never reaches the later statement leaves
        // the inherited shell to run; a prefix does reach its own child shell.
        ("SHELL=/usr/bin/true | cat; \"$SHELL\" -c \"touch ../../x.txt\"", true),
        ("SHELL=/usr/bin/true env; \"$SHELL\" -c \"touch ../../x.txt\"", true),
        ("{ SHELL=/usr/bin/true; } | cat; \"$SHELL\" -c \"touch ../../x.txt\"", true),
        ("X=src bash -c 'printf x > \"$X/new.rs\"'", false),
        ("A=/usr/bin/true; \"$A\" --help", false),
        // cas-9bae: one leading literal binding serves links, executables and
        // writes; a command-local prefix never rebinds it.
        ("A=/usr/bin/true; \"$A\" --help; while false; do \"$A\" x; done", false),
        ("D=src; ln -s new.rs \"$D/link\"", false),
        ("D=../..; ln -s a \"$D/config.toml\"", true),
        ("D=../..; D=src true; printf x > \"$D/config.toml\"", true),
        // cas-7639: a literal binds wherever it is set unconditionally, beside
        // other statements and in literal loops. Each allowed form is paired
        // with the same form landing outside, or naming its value unseen.
        ("echo $((1+2))", false),
        ("echo $((1+2)) > ../../config.toml", true),
        ("cd src && for f in *; do echo $f; done", false),
        ("cd ../.. && for f in *; do printf x > $f; done", true),
        ("grep -r gitignore .", false),
        ("grep -r gitignore . > ../../config.toml", true),
        ("export X=1; cd src; D=.; printf x > \"$D/new.rs\"", false),
        ("export X=1; cd src; D=../../..; printf x > \"$D/config.toml\"", true),
        ("D=src; for f in a b; do printf x > \"$D/$f\"; done", false),
        ("D=src; for f in a ../../../config.toml; do printf x > \"$D/$f\"; done", true),
        ("D=src; for f in $(ls); do printf x > \"$D/$f\"; done", true),
        ("for f in src; do f=../..; printf x > \"$f/config.toml\"; done", true),
        ("for l in 3 9; do sed -n \"$((l-2)),$((l+2))p\" new.rs; done", false),
        ("for l in 3 9; do read l < new.rs; echo $((l+2)); done", true),
        ("false && D=src; printf x > \"$D/new.rs\"", true),
        ("true |\nD=src; printf x > \"$D/new.rs\"", true),
        ("D=src; read -r D < new.rs; printf x > \"$D/new.rs\"", true),
        ("D=src; export \"D\"=../..; printf x > \"$D/config.toml\"", true),
        // The guards that judge programs and secret files do not see these.
        ("export X=1; bash -c 'A=.env; printf x > $A'", true),
        ("bash -c 'for A in .env; do printf x > $A; done'", true),
        // Each loop keeps its own value, so a later one hides nothing.
        ("for f in .env; do printf x > \"$f\"; done; for f in a; do echo $f; done", true),
        ("for f in src/a; do printf x > \"$f\"; done; for f in .env; do echo $f; done", true),
        ("export X=1; A=.env; printf x > \"$A\"; echo wait for A in prod", true),
        ("for f in ../../config.toml; do rm \"$f\"; done; for f in a; do echo $f; done", true),
        ("for f in src/a; do printf x > \"$f\"; done; for f in b; do echo $f; done", false),
        ("export X=1; A=/usr/bin/cargo; \"$A\" build", true),
        ("export X=1; P='cargo build'; bash -c \"$P\"", true),
        ("export X=1; R='CAS_AGENT_ROLE=supervisor'; env \"$R\" cas task list", true),
        // cas-9bae repair 5: the six reported cases after a directory change.
        ("cd src; D=../../..; printf x > \"$D/config.toml\"; D=.", true),
        ("cd src; D=../../..; echo D=.; printf x > \"$D/config.toml\"", true),
        ("cd src; D=../../..; if false; then D=.; fi; printf x > \"$D/config.toml\"", true),
        ("cd src; D=../../..; D=. true; printf x > \"$D/config.toml\"", true),
        ("cd src; D=.; read -r D <<< ../../..; printf x > \"$D/config.toml\"", true),
        ("cd src; D=\"x ../../../config.toml\"; touch $D", true),
        ("cmp file <(git show HEAD:file)", false),
        ("cmp - file < <(printf x > ../../ordinary-data.txt)", true),
        ("sh -c '$UNKNOWN/tool src/new.rs'", true),
        ("cd src && printf x > new.rs", false),
        ("D=src; cd \"$D\" && printf x > new.rs", false),
        ("cd ../.. && cd worktrees/worker-e460 && printf x > local.rs", false),
        ("cd ../.. && cd worktrees/worker-e460; printf x > config.toml", true),
        ("cd src && printf x > ../../../operator/write-policy.toml", true),
        ("cd src; cd ../../..; printf x > config.toml", true),
        ("cd ../.. || printf x > config.toml", true),
        ("if true; then cd ../..; fi; printf x > config.toml", true),
        ("(cd ../..); printf x > config.toml", false),
        ("sh -c 'cd ../..'; printf x > config.toml", false),
        ("cd src && sh -c 'printf x > ../../../config.toml'", true),
        ("sh -c 'bash -c \"printf x > ../../config.toml\"'", true),
        ("sh -c 'rm ../../config.toml'", true),
        ("cd ../.. && sed -i 's/a/b/' config.toml", true),
        ("cd src && ln -s ../../../operator op", true),
        ("cd src && ln -s . local && printf x > local/new.rs", false),
        ("cd src && python3 - <<'PY'\nopen('../../../config.toml','w').write('x')\nPY", true),
        ("cd src && python3 - <<'PY'\nopen('new.rs','w').write('x')\nPY", false),
        // cas-707a2: a relative read from an unknown directory may be a
        // credential read, which the credential gate refuses.
        ("cd \"$UNKNOWN_CWD\" && git status", false),
        ("sh -c 'printf x > src/new.rs'", false),
        // GH #2497, #2458, #2479: background payloads with positional
        // parameters and redirected output stay in the worktree.
        // cas-9bae: a child's positional parameters bind nothing for writes.
        ("A=src; setsid bash -c 'pnpm typecheck > \"$1/typecheck.log\" 2>&1' bash \"$A\" < /dev/null & tail -n 2 \"$A/test.log\"", true),
        ("A=src; setsid bash -c 'pnpm typecheck' < /dev/null > \"$A/typecheck.log\" 2>&1 & tail -n 2 \"$A/test.log\"", false),
        ("A=src; nohup bash -c 'pnpm typecheck; printf \"exit=%s\\n\" \"$?\"' > \"$A/typecheck.log\" 2>&1 < /dev/null &", false),
        ("bash -c 'printf x > \"$1\"' bash ../../config.toml", true),
        ("bash -c 'shift; printf x > \"$1\"' bash src/new.rs ../../config.toml", true),
        ("bash -c 'f() { printf x > \"$1\"; }; f ../../config.toml' bash src/new.rs", true),
        // A child shell receives exported variables only.
        ("W=$PWD; bash -c 'printf x > \"$W/etc-cas-e460\"'", true),
        // cas-9bae: `export` may rebind any name, so nothing binds.
        ("export W=$PWD; bash -c 'printf x > \"$W/src/new.rs\"'", true),
        // GH #2473, #2512: `cd \"$OLDPWD\"` and `cd -` return; `pushd` moves.
        ("cd ../.. && cat config.toml && cd \"$OLDPWD\" && printf x > src/new.rs", false),
        ("cd ../.. && cat config.toml && cd - >/dev/null && printf x > src/new.rs", false),
        ("cd /nonexistent && true; cd - >/dev/null && printf x > .bashrc", true),
        ("pushd ../.. >/dev/null && printf x > config.toml", true),
        ("eval -- 'cd ../..'; printf x > config.toml", true),
        // GH #1866, #2547: numeric counters and clock arithmetic are inert.
        ("missing=0; for p in src/a src/b; do [ -f \"$p\" ] || missing=$((missing+1)); done; printf '%s\\n' \"$missing\" > src/missing.txt", false),
        ("until_timer=$((900 - $(date +%s) % 900)); printf '%s\\n' \"$until_timer\" > src/timer.txt", false),
        ("n=$(cat src/n); printf '%s' $((n+1))", true),
        ("n=0; read n < src/n; printf '%s' $((n+1))", true),
        // GH #2491: array words are data and bind their elements.
        ("a=(src/*); ls -l \"${a[0]}\"", false),
        ("a=(../../config.toml); printf x > \"${a[0]}\"", true),
        ("(cd src && printf x > new.rs); printf x > local.rs", false),
        ("cd ../.. && cat config.toml", false),
    ] {
        let input = HookInput { hook_event_name: "PreToolUse".to_string(),
            agent_role: Some("worker".to_string()), ..bash_input(command, &worktree) };
        let output = handle_pre_tool_use(&input, Some(&cas_root)).unwrap();
        let value = serde_json::to_value(output).unwrap();
        let decision = value["hookSpecificOutput"]["permissionDecision"].as_str().unwrap_or("");
        if (decision == "deny") != denied {
            mismatches.push(format!("{command}: expected denied={denied}, got {value}"));
        }
        if command == "cmp - file < <(printf x > ../../ordinary-data.txt)"
            && !value["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-29"))
        {
            mismatches.push(format!("{command}: expected H-29, got {value}"));
        }
        if command == r#"printf '%s\n' "$(cat"#
            && !value["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .is_some_and(|reason| crate::gates::codes_in(reason).contains(&"H-29")
                    && reason.contains("an unresolved shell payload"))
        {
            mismatches.push(format!("malformed substitution needs a resolution reason: {value}"));
        }
        if command.starts_with("gh issue comment") && denied
            && value["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                .is_some_and(|reason| reason.contains("an unresolved shell payload")
                    && !reason.contains("--body-file"))
        {
            mismatches.push(format!("unresolved gh body needs --body-file guidance: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// The three ordinary-worker allow-to-deny flips in the 200-call replay,
/// with only the artifact namespace/cwd mapped into a hermetic project.
#[test]
fn cas_e460_literal_shell_bodies_keep_status_pid_and_read_only_monitor_commands() {
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    let root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = root.join("worktrees/worker-e460");
    let artifacts = crate::config::resolved_factory_artifact_paths(&root, None).project_root;
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(artifacts.join("cas-426f")).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "worker-e460");
    env.set("CAS_CLONE_PATH", &worktree);
    env.remove("CDPATH");
    let artifacts = artifacts.display();
    let commands = [
        format!(r#"mkdir -p {artifacts}/cas-426f; nohup bash -c 'scripts/release.sh; rc=$?; printf "\nRELEASE_EXIT=%s\n" "$rc"; exit "$rc"' > {artifacts}/cas-426f/release.log 2>&1 < /dev/null & echo $! > {artifacts}/cas-426f/release.pid"#),
        format!(r#"bash -c 'printf "%s\n" "$$" > {artifacts}/cas-426f/release.pid; scripts/release.sh > {artifacts}/cas-426f/release.log 2>&1; rc=$?; printf "\nRELEASE_EXIT=%s\n" "$rc" >> {artifacts}/cas-426f/release.log; exit "$rc"'"#),
        r#"timeout 590 bash -c 'while [ $(grep -c "Summary \[" target/w58r2.log) -lt 2 ]; do sleep 10; done'; grep -E "FAIL|Summary|SIGABRT|TIMEOUT" target/w58r2.log; grep -c PASS target/w58r2.log"#.to_string(),
        r#"sh -c 'printf "%s\n" "$?"'"#.to_string(),
        format!(r#"false > {artifacts}/cas-426f/guard.log 2>&1; result=$?; printf '%s\n' "$result" > {artifacts}/cas-426f/guard.exit; test "$result" -eq 1"#),
    ];
    let mut mismatches = Vec::new();
    for command in commands {
        let input = HookInput { hook_event_name: "PreToolUse".into(),
            agent_role: Some("worker".into()), ..bash_input(&command, &worktree) };
        let output = handle_pre_tool_use(&input, Some(&root)).unwrap();
        let value = serde_json::to_value(output).unwrap();
        if value["hookSpecificOutput"]["permissionDecision"] != "allow" {
            mismatches.push(format!("{command}: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn codex_exec_redirection_admission_uses_workdir_or_names_its_omission_cas_0224() {
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    let cas_root = crate::store::init_cas_dir(&project).unwrap();
    let worktree = cas_root.join("worktrees/worker-0224");
    let child = worktree.join("hub-web");
    let outside = cas_root.join("worktrees/outside.log");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    env.set("CAS_HOOK_HARNESS", "codex");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_CLONE_PATH", &worktree);

    let mut mismatches = Vec::new();
    for (command, workdir, expected, missing_workdir, unbound, no_root) in [
        ("printf x > ../target/check.log 2>&1".to_string(), Some(child.clone()), "allow", false, false, false),
        ("printf x > ../target/check.log 2>&1".to_string(), Some("hub-web".into()), "allow", false, false, false),
        ("printf x > target/check.log 2>&1".to_string(), None, "allow", false, false, false),
        ("printf x > ../target/check.log 2>&1".to_string(), None, "deny", true, false, false),
        ("printf x > ../../outside.log".to_string(), Some(child), "deny", false, false, false),
        (format!("printf x > '{}'", worktree.join("target/check.log").display()), None, "allow", false, false, false),
        (format!("printf x > '{}'", outside.display()), None, "deny", false, false, false),
        (format!(r#"printf x > '{}'; sh -c "cd '{}' && printf y > outside.log""#,
            outside.display(), outside.parent().unwrap().display()), None, "deny", false, false, false),
        (format!("cd '{}' && printf x > outside.log", outside.parent().unwrap().display()),
            None, "deny", false, false, false),
        ("printf x > outside.log".to_string(), Some(outside.parent().unwrap().to_path_buf()),
            "deny", false, true, false),
        ("printf x > outside.log".to_string(), Some(outside.parent().unwrap().to_path_buf()),
            "deny", false, true, true),
    ] {
        if no_root {
            env.remove("CAS_ROOT");
        }
        if unbound {
            env.remove("CAS_CLONE_PATH");
        } else {
            env.set("CAS_CLONE_PATH", &worktree);
        }
        // Codex 0.163 projects exec_command as Bash/command with turn cwd.
        // The optional workdir models the upstream projection once fixed.
        let mut input = bash_input(&command, &worktree);
        if let Some(workdir) = workdir {
            input.tool_input.as_mut().unwrap()["workdir"] = serde_json::json!(workdir);
        }
        let value = serde_json::to_value(handle_pre_tool_use(
            &input, (!no_root).then_some(cas_root.as_path()),
        ).unwrap()).unwrap();
        let specific = &value["hookSpecificOutput"];
        let reason = specific["permissionDecisionReason"].as_str().unwrap_or("");
        let decision = if value == serde_json::json!({}) {
            "allow" // Codex accepts an empty response for no-op admission.
        } else {
            specific["permissionDecision"].as_str().unwrap_or("")
        };
        if decision != expected {
            mismatches.push(format!("{command}, {:?}: expected {expected}, got {value}", input.tool_input));
        }
        if missing_workdir {
            if !["../target/check.log", "hook input omits workdir", "absolute in-worktree path"]
                .iter().all(|part| reason.contains(part))
                || reason.contains(&cas_root.join("worktrees/target/check.log").display().to_string())
                || reason.contains("outside")
            {
                mismatches.push(format!("missing-workdir refusal must explain uncertainty without a guessed escape: {value}"));
            }
        } else if expected == "deny" && (!reason.contains(&outside.display().to_string())
            || reason.contains("hook input omits workdir")) {
            mismatches.push(format!("real escape must name its destination: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// GH #1603: an inline relative Python write from the real artifact cwd
/// must receive the same decision as its configured symlink spelling.
#[cfg(unix)]
#[test]
fn configured_artifact_symlink_and_realpath_writes_agree_cas_a767() {
    use std::os::unix::fs::symlink;
    let mut env = TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let cas_root = crate::store::init_cas_dir(&root.join("project")).unwrap();
    let worktree = root.join("worktree");
    let real_base = root.join("real-artifacts");
    let logical_base = root.join("configured-artifacts");
    let outside = root.join("outside");
    for dir in [&worktree, &real_base, &outside] { std::fs::create_dir_all(dir).unwrap(); }
    symlink(&real_base, &logical_base).unwrap();
    std::fs::write(cas_root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", logical_base.display().to_string())).unwrap();
    let logical_root = crate::config::resolved_factory_artifact_paths(&cas_root,
        Some(logical_base.to_str().unwrap())).project_root;
    let real_root = real_base.join(logical_root.strip_prefix(&logical_base).unwrap());
    std::fs::create_dir_all(real_root.join("cas-a767")).unwrap();
    symlink(&outside, real_root.join("cas-a767/escape")).unwrap();
    std::fs::write(real_root.join("cas-a767/existing.json"), "{}").unwrap();
    for (key, value) in [("CAS_AGENT_ROLE", "worker"), ("CAS_FACTORY_MODE", "1"),
        ("CAS_HOOK_HARNESS", "codex"), ("CAS_AGENT_NAME", "worker-a767"),
        ("CAS_FACTORY_SESSION", "artifact-root-a767")] { env.set(key, value); }
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_ROOT", &cas_root);
    let run = |cwd: &Path, path: &str| {
        // Codex projects exec_command as Bash/command plus workdir, while
        // the hook's turn cwd remains the worker's assigned checkout.
        let input = tool_input("Bash", serde_json::json!({
            "command": format!("python3 -c \"from pathlib import Path; Path('{path}').write_text('{{}}')\""),
            "workdir": cwd,
        }), &worktree);
        serde_json::to_value(handle_pre_tool_use(&input, Some(&cas_root)).unwrap()).unwrap()
    };
    let mut denials = Vec::new();
    for cwd in [logical_root.join("cas-a767"), real_root.join("cas-a767")] {
        for path in ["helper-audit.json", "new/nested.json", "existing.json"] {
            let output = run(&cwd, path);
            assert_ne!(output["hookSpecificOutput"]["permissionDecision"], "deny", "cwd={} target={path}: {output}", cwd.display());
        }
        let output = run(&cwd, "escape/helper-audit.json");
        assert_eq!(output["hookSpecificOutput"]["permissionDecision"], "deny", "{output}");
        let denial = output["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().to_string();
        assert!(denial.contains(&outside.join("helper-audit.json").display().to_string()), "{denial}");
        denials.push(denial);
    }
    // Both spellings and their escape controls have run; every refusal
    // carries the gate code.
    for denial in denials {
        assert_eq!(crate::gates::codes_in(&denial), ["H-29"], "{denial}");
    }
}

#[test]
#[cfg(unix)]
fn gh_2478_glob_lookup_has_a_literal_artifact_retry() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().canonicalize().unwrap();
    let worktree = home.join("project");
    let cas_root = crate::store::init_cas_dir(&worktree).unwrap();
    let artifacts = home.join("artifact space");
    let task_id = "cas-a1fd";
    let task_dir = crate::config::project_factory_artifacts_root(&cas_root, &artifacts).join(task_id);
    std::fs::create_dir_all(&task_dir).unwrap();
    // A long operator list used to drown out the literal retry on every refusal.
    let roots: Vec<_> = (0..40).map(|i| home.join(format!("project-{i}"))).collect();
    for root in &roots {
        std::fs::create_dir(root).unwrap();
    }
    std::fs::write(cas_root.join("config.toml"), format!(
        "[factory]\nartifacts_root = {:?}\nwrite_roots = {roots:?}\n", artifacts.to_str().unwrap(),
    )).unwrap();
    let mut worker = cas_types::Agent::new("gh-2478-session".into(), "gh-2478-worker".into());
    worker.role = cas_types::AgentRole::Worker;
    worker.factory_session = Some("gh-2478-factory".into());
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    agents.register(&worker).unwrap();
    let mut task = cas_types::Task::new(task_id.into(), "Artifact proof".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some(worker.id.clone());
    crate::store::open_task_store(&cas_root).unwrap().add(&task).unwrap();
    agents.try_claim(task_id, &worker.id, 600, None).unwrap();
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", &worker.name);
    env.set("CAS_FACTORY_SESSION", worker.factory_session.as_deref().unwrap());
    env.set("CAS_SESSION_ID", &worker.id);
    env.set("CAS_CLONE_PATH", &worktree);
    env.set("CAS_ROOT", &cas_root);

    let decide = |command: &str| {
        let input = bash_input(command, &worktree);
        serde_json::to_value(handle_pre_tool_use(&input, Some(&cas_root)).unwrap()).unwrap()
            ["hookSpecificOutput"].clone()
    };
    let glob = shell_quote_path(&artifacts.join("*").join(task_id));
    let unresolved = decide(&format!("A=$(compgen -G {glob} | head -1); mkdir -p \"$A/regional\""));
    assert_eq!(unresolved["permissionDecision"], "deny");
    let reason = unresolved["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(crate::gates::codes_in(reason), ["H-29"]);
    // cas-6eef: the code, the allowed roots and a two-line body.
    assert!(
        reason.contains(worktree.to_str().unwrap()) && reason.contains(artifacts.to_str().unwrap())
            && reason.contains("factory.write_roots")
            && reason.lines().count() <= 2 && reason.len() <= 1000,
        "{reason}"
    );
    let assignment = reason.split('`').find(|part| part.starts_with("ARTIFACT_DIR=")).unwrap();
    let retry = format!("{assignment}; mkdir -p \"$ARTIFACT_DIR/regional\"");
    let retried = decide(&retry);
    assert_eq!(retried["permissionDecision"], "allow", "{retry}: {retried}");
    let status = crate::bounded_process::Command::new("bash").args(["-c", &retry])
        .current_dir(&worktree).status().unwrap();
    assert!(status.success());
    assert!(task_dir.join("regional").is_dir());

    let outside = home.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, task_dir.join("outside")).unwrap();
    let refused = decide(&format!("{assignment}; mkdir -p \"$ARTIFACT_DIR/outside/regional\""));
    assert_eq!(refused["permissionDecision"], "deny");
    assert_eq!(crate::gates::codes_in(refused["permissionDecisionReason"].as_str().unwrap()), ["H-29"]);
}

#[test]
fn process_substitution_is_visible_to_each_pre_tool_guard() {
    let mut env = TestEnvGuard::temp_home();
    let worktree = env.home().join("project");
    let root = crate::store::init_cas_dir(&worktree).unwrap();
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_CLONE_PATH", &worktree);

    let decide = |command| {
        let input = HookInput {
            hook_event_name: "PreToolUse".into(),
            agent_role: Some("worker".into()),
            ..bash_input(command, &worktree)
        };
        let output = handle_pre_tool_use(&input, Some(&root)).unwrap();
        serde_json::to_value(output).unwrap()["hookSpecificOutput"].clone()
    };
    let comparison = decide("cmp - file < <(git show HEAD:file)");
    assert_ne!(comparison["permissionDecision"], "deny");
    let signal = decide("xargs kill < <(pgrep -f x)");
    assert_eq!(signal["permissionDecision"], "deny");
    let reason = signal["permissionDecisionReason"].as_str().unwrap();
    assert_eq!(crate::gates::codes_in(reason), ["H-16"]);
}
