use crate::hooks::handlers::handle_pre_tool_use;
use cas_core::hooks::types::{HookInput, HookOutput};

fn input(command: &str, role: &str) -> HookInput {
    HookInput {
        session_id: "test-session".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(serde_json::json!({"command": command})),
        agent_role: Some(role.into()),
        ..HookInput::default()
    }
}

fn deny_reason(out: &HookOutput) -> Option<String> {
    let value = serde_json::to_value(out.hook_specific_output.as_ref()?).ok()?;
    if value.get("permissionDecision")?.as_str()? != "deny" {
        return None;
    }
    value
        .get("permissionDecisionReason")
        .and_then(|reason| reason.as_str())
        .map(str::to_string)
}

#[test]
fn worker_rust_builds_are_denied_naming_the_assembly_rule() {
    for command in [
        // cas-b538: the shapes once rewritten to the capped runner are refused too.
        "cargo check -p cas --lib",
        "cargo check -p cas --tests > target/worker-check.log 2>&1 &",
        "cargo nextest run -p cas --lib -E 'test(one)'",
        "cargo nextest run -p cas --test cli_test -E 'test(one)' > target/tests.log 2>&1 &",
        "env -u NEON_API_KEY -u NEON_TOKEN -u VERCEL_TOKEN -u VERCEL_API_TOKEN XDG_CONFIG_HOME=/private/config cargo nextest run -p cas --lib -E 'test(one)'",
        "cargo nextest run -p cas -E 'all()'",
        "cargo nextest run -p cas -E ''",
        "cargo nextest run -p cas -E 'test()'",
        "cargo nextest run -p cas -E 'test(one) | all()'",
        "cargo nextest run -p cas -p cas --lib -E 'test(one)'",
        "cargo nextest run --workspace -E 'test(one)'",
        "cargo nextest run -p cas --release -E 'test(one)'",
        "cargo nextest run -p cas --test one --test two -E 'test(one)'",
        "cargo nextest run -p cas --lib --test one -E 'test(one)'",
        "cargo nextest run -p cas --no-fail-fast",
        "cargo nextest run -p cas --no-fail-fast -E 'test(one)'",
        "cargo nextest run -p cas -E test(one)",
        "cargo nextest run -p cas -E \"test($NAME)\"",
        "env -u X cargo nextest run -p cas --test integration_cli -E 'test(x)'",
        // cas-cfd6: env/sudo options that take a value must not hide cargo.
        "env -u CAS_AGENT_NAME -u CLAUDE_X cargo nextest run -p cas --lib -E 'test(x)'",
        "env --unset CAS_AGENT_NAME cargo check -p cas --lib",
        "env -C cas-cli cargo nextest run -p cas -E 'test(one)'",
        "env --chdir cas-cli cargo check -p cas --tests",
        "env -i PATH=/usr/bin cargo check -p cas --lib",
        "env -S 'cargo nextest run -p cas -E test(one)'",
        "env --split-string='cargo check -p cas --lib'",
        "/usr/bin/env -u X cargo-nextest nextest run -p cas -E 'test(one)'",
        "sudo -u root cargo nextest run -p cas -E 'test(one)'",
        "timeout 60 env -u X cargo check -p cas --lib",
        "CARGO_BUILD_JOBS=64 cargo nextest run -p cas -E 'test(one)'",
        "cargo nextest run -p cas -E 'test(one)' && cargo build",
        "cargo nextest run -p cas -E 'test(one)'; cargo build",
        "cargo nextest run -p cas -E 'test(one)' | tee check.log",
        "cargo nextest run\n-p cas -E 'test(one)'",
        "cargo nextest run -p cas -E 'test(one)'\ncargo build",
        "cargo test",
        "cargo test -p cas --no-fail-fast",
        "cargo check -p cas --lib --tests",
        "cargo check -p cas --tests --lib",
        "cargo check -p cas --lib --lib",
        "cargo check -p cas --lib --all-targets",
        "cargo check -p cas --lib --workspace",
        "cargo check -p cas --lib --config build.jobs=64",
        "CARGO_BUILD_JOBS=64 cargo check -p cas --lib",
        "cargo check -p cas --lib && cargo test",
        "cargo check -p cas --lib; cargo build",
        "cargo check -p cas --lib | tee check.log",
        "cargo check -p cas --tests --workspace",
        "cargo check -p '*' --tests",
        "cargo +nightly check -p cas --tests",
        "cargo check -p cas --tests && cargo test",
        "cargo check -p cas --tests; cargo build",
        "cargo check -p cas --tests | tee check.log",
        "cargo check -p cas --tests --config build.jobs=64",
        "CARGO_BUILD_JOBS=64 cargo check -p cas --tests",
        "bash -c 'cargo check -p cas --tests'",
        "nice -n 10 cargo check -p cas --tests",
        "/usr/bin/cargo check -p cas --tests",
        "cargo build --release",
        "cargo +nightly clippy -p cas",
        "cargo -C cas-cli check",
        "RUSTC_WRAPPER=sccache cargo nextest run -p cas",
        "cd cas-cli && cargo check",
        "timeout 580 cargo check -p cas --lib --tests",
        "timeout -s KILL 60 cargo test",
        "nice -n 10 cargo build",
        "cargo test -p cas --test cli_test --no-run",
        "scripts/run-scoped-tests.sh -p cas --lib hooks::",
        "bash scripts/run-scoped-tests.sh -p cas --lib hooks::",
        "SCOPED_PROOF_BASE=abc scripts/run-scoped-tests.sh --proof -p cas --lib",
        "scripts/run-verified-tests.sh test -p cas --doc",
        "rustc src/main.rs",
        "make -C cas-cli test-scoped SCOPED_ARGS='-p cas --lib x'",
        "make test-release-panic",
        "bash -c 'cargo check -p cas'",
        "sh -lc \"cd cas-cli && cargo test\"",
        // cas-cd6b: a build inside a quoted substitution, backticks, `eval` or a heredoc expansion.
        "echo \"$(cargo build)\"",
        "x=\"$(cargo test -p cas)\"",
        "echo `cargo build`",
        "echo \"$(echo \"$(cargo build)\")\"",
        "eval \"cargo build\"",
        "eval cargo build",
        "eval -- \"cargo build\"",
        // Nested past the scan bound: refused unread, not skipped.
        "eval eval eval eval 'cargo build'",
        "cat <<EOF\n$(cargo build)\nEOF",
    ] {
        let out = handle_pre_tool_use(&input(command, "worker"), None).expect("handler ok");
        let reason = deny_reason(&out).unwrap_or_else(|| panic!("expected deny for {command:?}"));

        assert!(reason.contains("cas-4cbb"), "{reason}");
    }
    // The complete provider profile does not admit identity/build overrides.
    for extra in [
        "-u CAS_SESSION_ID",
        "CAS_AGENT_ROLE=supervisor",
        "CARGO_BUILD_JOBS=64",
    ] {
        let command = format!(
            "env -u NEON_API_KEY -u NEON_TOKEN -u VERCEL_TOKEN -u VERCEL_API_TOKEN {extra} XDG_CONFIG_HOME=/private/config cargo nextest run -p cas --lib -E 'test(one)'"
        );
        let reason = deny_reason(&handle_pre_tool_use(&input(&command, "worker"), None).unwrap())
            .expect("extra environment authority must refuse");
        let expected = if extra.starts_with("CAS_AGENT_ROLE=") {
            "ROLE SPOOF REFUSED"
        } else {
            "NO WORKER RUST BUILDS"
        };
        assert!(reason.contains(expected), "{command}: {reason}");
    }
}

/// GH #2597: a worker that needs a binary is refused Cargo and told the one
/// admitted route (the `candidate_request` action); test and lint runs are not.
#[test]
fn binary_producing_cargo_refusal_names_the_candidate_route_gh_2597() {
    for command in [
        "cargo build -p cas --bin cas",
        "cargo build --release -p cas --bin cas > build.log 2>&1 &",
        "cargo install --path cas-cli",
        "cargo run -p cas -- update --sync",
        "timeout 600 cargo build -p cas --bin cas",
    ] {
        let out = handle_pre_tool_use(&input(command, "worker"), None).expect("handler ok");
        let reason = deny_reason(&out).unwrap_or_else(|| panic!("expected deny for {command:?}"));
        assert!(reason.contains("H-03") && reason.contains("candidate_request"), "{command}: {reason}");
    }
    for command in ["cargo test -p cas", "cargo clippy -p cas", "cargo nextest run -p cas -E 'all()'",
        "cargo check -p cas --lib --manifest-path ../Cargo.toml",
        "cargo nextest run -p cas -E 'test(one)' --manifest-path /tmp/Cargo.toml",
    ] {
        let out = handle_pre_tool_use(&input(command, "worker"), None).expect("handler ok");
        let reason = deny_reason(&out).unwrap_or_else(|| panic!("expected deny for {command:?}"));
        assert!(reason.contains("H-03") && !reason.contains("candidate_request"), "{command}: {reason}");
    }
}

#[test]
fn worker_read_only_and_non_build_commands_are_not_denied() {
    // The explicit HookInput role exercises the Rust command guard. Ambient
    // factory identity would additionally reject this fixture's /test Git cwd.
    let _env = crate::test_env_guard::TestEnvGuard::new();
    for command in [
        "cargo fmt --all -- --check",
        "rustfmt --edition 2024 --check --config skip_children=true src/lib.rs",
        "cargo metadata --format-version 1",
        "cargo tree -p cas",
        "cargo --version",
        "rustc --version",
        "echo 'cargo test'",
        "git commit -m \"skip cargo check in the brief\"",
        "grep -rn 'cargo build' docs",
        "make -C cas-cli install-tools",
        "npm test",
        "npx vitest run",
    ] {
        let out = handle_pre_tool_use(&input(command, "worker"), None).expect("handler ok");
        assert!(
            deny_reason(&out).is_none(),
            "read-only/non-Rust command must not be denied: {command:?}: {out:?}"
        );
    }
}

/// cas-38e7: the shared-host memory admission is retired. A worker's browser
/// or JS suite is never rewritten through scripts/worker-memory.py, even when
/// the checkout still ships it, and no "admission unavailable" warning is
/// added; the original command's own denials still apply.
#[test]
fn worker_suites_run_unwrapped_without_memory_admission_cas_38e7() {
    use crate::test_env_guard::TestEnvGuard;
    for harness in ["claude", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let _env = TestEnvGuard::with_vars(&[("CAS_HOOK_HARNESS", harness), ("CAS_CLONE_PATH", cwd)]);
        let root = dir.path().join(".cas");
        std::fs::create_dir(&root).unwrap();
        for has_helper in [false, true] {
            if has_helper {
                std::fs::create_dir(dir.path().join("scripts")).unwrap();
                std::fs::write(dir.path().join("scripts/worker-memory.py"), "# fixture, never executed\n").unwrap();
            }
            // An unfiltered Playwright suite is denied to workers by the
            // browser tier guard, so a named spec stands in for it.
            for command in ["npm test", "npx playwright test e2e/journeys/answer-ask.journey.ts", "vitest run", "npm run build", "tsc --noEmit"] {
                let mut request = input(command, "worker");
                request.cwd = cwd.into();
                let out = handle_pre_tool_use(&request, Some(&root)).unwrap();
                assert!(deny_reason(&out).is_none(), "{command}: {out:?}");
                let value = serde_json::to_value(&out).unwrap();
                assert!(value.pointer("/hookSpecificOutput/updatedInput").is_none(), "{harness}: {command}: {out:?}");
                assert!(
                    !out.system_message.as_deref().is_some_and(|message| message.contains("memory admission")),
                    "{out:?}"
                );
            }
        }
        let mut request = input("npm test; node -e 'require(\"fs\").writeFileSync(\"secrets.json\", \"FIXTURE\")'", "worker");
        request.cwd = cwd.into();
        let out = handle_pre_tool_use(&request, Some(&root)).unwrap();
        let reason = deny_reason(&out).expect("credential write remains denied");
    }
}

#[test]
fn supervisor_retains_full_suite_authority() {
    // cas-803f: a supervisor's long run goes in the background (H-49).
    let mut request = input("cargo nextest run -p cas", "supervisor");
    request.tool_input = Some(serde_json::json!({"command": "cargo nextest run -p cas", "run_in_background": true}));
    let out = handle_pre_tool_use(&request, None)
        .expect("handler ok");
    assert!(deny_reason(&out).is_none());
}

/// cas-cf70 fixture: a Makefile with one script-only target and the shapes
/// that must stay refused.
fn cf70_makefile_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("cas-cli")).unwrap();
    std::fs::write(
        dir.path().join("cas-cli/Makefile"),
        "CARGO ?= cargo\n\
         .PHONY: test-ci-tiers test-rust\n\
         \n\
         # Script-only CI fixtures.\n\
         test-ci-tiers:\n\
         \tcd .. && bash scripts/test-a.sh\n\
         \tcd .. && python3 scripts/test-b.py\n\
         \tcd .. && ./scripts/test-c.sh\n\
         \n\
         test-rust:\n\
         \t$(CARGO) nextest run -p cas\n\
         \n\
         test-literal-cargo:\n\
         \tcargo test -p cas\n\
         \n\
         test-needs-rust: test-rust\n\
         \tcd .. && bash scripts/test-a.sh\n\
         \n\
         test-submake:\n\
         \tmake test-rust\n\
         \n\
         test-variable:\n\
         \t$(RUNNER) scripts/test-a.sh\n\
         \n\
         check:\n\
         \t$(CARGO) check -p cas\n",
    )
    .unwrap();
    dir
}

/// cas-cf70: `make -C cas-cli test-ci-tiers` runs only Python and Bash CI
/// fixtures, which the Makefile shows; the build guard admits it, read from
/// the target's own recipe.
#[test]
fn script_only_make_target_is_admitted_cas_cf70() {
    let _env = crate::test_env_guard::TestEnvGuard::new();
    let dir = cf70_makefile_dir();
    let mut request = input("make -C cas-cli test-ci-tiers", "worker");
    request.cwd = dir.path().to_str().unwrap().into();
    let out = handle_pre_tool_use(&request, None).expect("handler ok");
    assert!(deny_reason(&out).is_none(), "{out:?}");

    // The real target in this repository, as reported.
    let root = crate::test_paths::workspace_root();
    let mut request = input("make -C cas-cli test-ci-tiers", "worker");
    request.cwd = root.to_str().unwrap().into();
    let out = handle_pre_tool_use(&request, None).expect("handler ok");
    assert!(deny_reason(&out).is_none(), "{out:?}");
}

/// cas-cf70: the admission comes from the target, not from `make`: Rust
/// recipes, Rust prerequisites, sub-makes, unexpanded variables, unknown
/// targets, a mixed target list and an unreadable Makefile stay refused.
#[test]
fn rust_or_unprovable_make_targets_stay_refused_cas_cf70() {
    let dir = cf70_makefile_dir();
    for command in [
        "make -C cas-cli test-rust",
        "make -C cas-cli test-literal-cargo",
        "make -C cas-cli test-needs-rust",
        "make -C cas-cli test-submake",
        "make -C cas-cli test-variable",
        "make -C cas-cli test-unknown",
        "make -C cas-cli check",
        "make -C cas-cli test-ci-tiers test-rust",
        "make -C missing test-ci-tiers",
        "bash -c 'make -C cas-cli test-rust'",
    ] {
        let mut request = input(command, "worker");
        request.cwd = dir.path().to_str().unwrap().into();
        let out = handle_pre_tool_use(&request, None).expect("handler ok");
        let reason = deny_reason(&out).unwrap_or_else(|| panic!("expected deny for {command:?}"));
    }
}
