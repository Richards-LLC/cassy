use cas_store::{EventStore, SqliteEventStore};
use chrono::Utc;

use super::{Family, REGISTRY, UNCODED, codes_in, facts, gate_audit, override_tag, tag};

#[test]
fn approval_stamp_applies_registry_policy_and_survives_carry_cas_278a() {
    use super::{ApprovalPolicy, DELIVERY_STAGES, RegistryVersion, check_applies, registry_version_in_force};

    #[derive(Clone)]
    struct Approval { stamp: RegistryVersion }

    let current = registry_version_in_force();
    let mut old = current.clone();
    // The registry itself supplies both the new checks and expected policy;
    // no handwritten gate list can conceal an unclassified delivery row.
    for policy in [ApprovalPolicy::AsOf, ApprovalPolicy::Integrity] {
        assert!(REGISTRY.iter().any(|row| row.approval_policy == Some(policy)));
    }
    old.0.retain(|code| super::find(code).unwrap().approval_policy.is_none());
    let approved = Approval { stamp: old };
    let carried = approved.clone();
    let persisted = serde_json::to_string(&approved.stamp).unwrap();
    let restored: RegistryVersion = serde_json::from_str(&persisted).unwrap();
    assert_eq!(carried.stamp, restored);
    assert_eq!(current, registry_version_in_force());

    for row in REGISTRY {
        assert_eq!(row.approval_policy.is_some(), DELIVERY_STAGES.contains(&row.stage), "{}", row.code);
        let expected = row.approval_policy != Some(ApprovalPolicy::AsOf)
            || approved.stamp.0.contains(row.code);
        assert_eq!(check_applies(row.code, Some(&carried.stamp)).unwrap(), expected, "{}", row.code);
        assert!(check_applies(row.code, Some(&current)).unwrap());
        assert!(check_applies(row.code, None).unwrap());
    }
    assert!(check_applies("unknown", Some(&carried.stamp)).is_err());
}

#[test]
fn audited_retirements_match_the_measured_registry() {
    let audit: serde_json::Value = serde_json::from_str(include_str!("retirements.json")).unwrap();
    use std::collections::BTreeSet;
    let baseline: BTreeSet<_> = audit["baseline_codes"].as_array().unwrap().iter()
        .map(|code| code.as_str().unwrap()).collect();
    let removed: BTreeSet<_> = audit["rows"].as_array().unwrap().iter()
        .filter(|row| row["action"] == "remove").map(|row| row["code"].as_str().unwrap()).collect();
    let live: BTreeSet<_> = REGISTRY.iter().map(|row| row.code).collect();
    assert_eq!(baseline.len(), audit["baseline_total"].as_u64().unwrap() as usize);
    assert!(removed.is_subset(&baseline));
    assert!(removed.is_disjoint(&live), "{:?}", removed.intersection(&live).collect::<Vec<_>>());
    // Later independent additions/deletions must not invalidate this task's
    // historical retirement receipt. Its own removed IDs can never reappear.
    let unrelated_removed = baseline.difference(&live).filter(|code| !removed.contains(*code)).count();
    let unrelated_added = live.difference(&baseline).count();
    assert_eq!(REGISTRY.len(), baseline.len() - removed.len() - unrelated_removed + unrelated_added);
    eprintln!("registry: baseline={} retired={} other_removed={} other_added={} measured={}",
        baseline.len(), removed.len(), unrelated_removed, unrelated_added, REGISTRY.len());
}

#[test]
fn test_shape_gate_codes_match_generated_registry() {
    let root = crate::test_paths::crate_root().join("..");
    let script = root.join("scripts/check-test-shape.py");
    if !script.is_file() {
        eprintln!("SKIP test-shape registry parity: source checkout unavailable in this test archive");
        return;
    }
    let output = crate::bounded_process::Command::new("python3")
        .arg(script)
        .arg("--print-gate-codes")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let codes = String::from_utf8(output.stdout).unwrap();
    let actual = codes.lines().collect::<std::collections::BTreeSet<_>>();
    let expected = REGISTRY.iter().map(|row| row.code).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(actual, expected);
}

/// The registry is measured from code: every row comes from one declaration,
/// and every refusing check (gates and guards declared in Rust) emits its
/// code, so its refusals are recorded under that code and not as uncoded.
#[test]
fn every_registered_refusal_site_emits_its_code() {
    for family in [Family::Gate, Family::Guard, Family::Watchdog, Family::Notice, Family::Ci] {
        assert!(REGISTRY.iter().any(|row| row.family() == family), "no {family:?} row registered");
    }
    if !crate::test_paths::crate_root().join("src/gates").is_dir() {
        eprintln!("SKIP gate emission scan: source checkout unavailable in this test archive");
        return;
    }
    // The same inventory that audits the checkout must reject a new bypass
    // without a code, and a declared bypass without its successful tag.
    let fixture = tempfile::tempdir().unwrap();
    let source_dir = fixture.path().join("cas-cli/src");
    std::fs::create_dir_all(&source_dir).unwrap();
    let fixture_registry = vec![("G-01".into(), "park".into(), "Fixture policy".into(), "cas-cli/src/probe.rs:1".into())];
    for (refusal, accepted, covered) in [
        (r#"Err("REFUSED")"#, r#"Ok("accepted")"#, false),
        (r#"Err(tag("G-01", "REFUSED"))"#, r#"Ok("accepted")"#, false),
        (r#"Err(tag("G-01", "REFUSED"))"#, r#"Ok(override_tag("G-01", "accepted"))"#, true),
    ] {
        let source = format!("fn status(verbose: bool) {{ if verbose {{ println!(\"REFUSED\"); }} }}\nfn unrelated() {{ override_tag(\"G-01\", \"accepted\"); }}\n// gate-audit[supervisor_override]: bypass G-01 Accepts an otherwise refused request.\nfn probe(supervisor_override: bool) {{ if !supervisor_override {{ {refusal} }} else {{ {accepted} }} }}");
        std::fs::write(source_dir.join("probe.rs"), source).unwrap();
        let result = gate_audit::scan(fixture.path(), &fixture_registry);
        assert_eq!(result.gaps.is_empty(), covered, "{:?}", result.gaps);
    }
    // Replay the unmarked worker authority refusal that escaped the original
    // declaration/bypass inventory, even beside an unrelated registered tag.
    let policy_dir = source_dir.join("cli");
    std::fs::create_dir_all(&policy_dir).unwrap();
    std::fs::remove_file(source_dir.join("probe.rs")).unwrap();
    for (body, covered) in [
        (r#"if role == Worker { anyhow::bail!("denied"); }"#, false),
        (r#"if role == Worker { return Err("denied"); }"#, false),
        (r#"anyhow::ensure!(role != Worker, "denied");"#, false),
        (r#"Ok(CallToolResult::error(vec![]))"#, true),
        (r#"if role == Worker { Ok(CallToolResult::error(vec![])) }"#, false),
        (r#"if role == Worker { if read_failed { anyhow::bail!("io failed"); } }"#, true),
        (r#"let allowed = may_run(role); if !allowed { anyhow::bail!("denied"); }"#, false),
        (r#"if role == Worker { return Err(tag("G-01", "denied")); }"#, true),
        (r#"if input.is_empty() { return Err("required"); }"#, true),
        (r#"if model.role == Worker || model.owner == expected { return Err("metadata"); }"#, true),
        (r#"if incidental() { return Err("ordinary"); }"#, true),
        (r#"if actual_caller() { return Err("denied"); }"#, false),
        (r#"let caller = self.resolve_registered_caller()?; if caller.role == Worker { return Err("denied"); }"#, false),
        (r#"let caller = self.get_agent_id()?; if task.assignee != caller { return Err("denied"); }"#, false),
    ] {
        let source = format!("fn may_run(value: Role) -> bool {{ value != Worker }}\nfn incidental() -> bool {{ let unused = std::env::var(\"CAS_AGENT_ROLE\"); false }}\nfn actual_caller() -> bool {{ let role = std::env::var(\"CAS_AGENT_ROLE\"); role.is_ok() }}\nfn probe() {{ let role = std::env::var(\"CAS_AGENT_ROLE\"); tag(\"G-01\", \"unrelated\"); {body} }}");
        std::fs::write(policy_dir.join("gates_cmd.rs"), source).unwrap();
        let result = gate_audit::scan(fixture.path(), &fixture_registry);
        assert_eq!(result.gaps.is_empty(), covered, "{body}: {:?}", result.gaps);
    }
    // Caller binding forms share the real scanner; counts also catch leaked
    // provenance across positions, shadowed names and unrelated pattern fields.
    let mut binding_failures = Vec::new();
    for (case, source, expected) in [
        ("let", r#"fn probe() { let caller = self.get_agent_id()?; if denied(caller) { return Err("denied"); } }"#, 1),
        ("let_mut", r#"fn probe() { let mut caller = self.get_agent_id()?; if denied(caller) { return Err("denied"); } }"#, 1),
        ("shadow_position", r#"fn probe() { let caller = self.get_agent_id()?; if denied(caller) { return Err("denied"); } let caller = ordinary(); if denied(caller) { return Err("ordinary"); } }"#, 1),
        ("scope_restore", r#"fn probe() { let caller = self.get_agent_id()?; { let caller = ordinary(); if denied(caller) { return Err("ordinary"); } } if denied(caller) { return Err("denied"); } }"#, 1),
        ("scope_exit", r#"fn probe() { let caller = ordinary(); { let caller = self.get_agent_id()?; } if denied(caller) { return Err("ordinary"); } }"#, 0),
        ("tuple", r#"fn probe() { let (caller, model) = (self.get_agent_id()?, ordinary()); if denied(caller) { return Err("denied"); } if model.role == Worker { return Err("ordinary"); } }"#, 1),
        ("struct", r#"fn probe() { let Pair { caller, model } = Pair { caller: self.get_agent_id()?, model: ordinary() }; if denied(caller) { return Err("denied"); } if model.role == Worker { return Err("ordinary"); } }"#, 1),
        ("if_let", r#"fn probe() { if let Some(caller) = self.resolve_registered_caller()? { if caller.role == Worker { return Err("denied"); } } }"#, 1),
        ("match_arm", r#"fn probe() { match self.resolve_registered_caller()? { Some(caller) if caller.role == Worker => Err("denied"), _ => Ok(()) } }"#, 1),
        ("parameter", r#"fn probe(caller: InvocationContext) { if caller.role == Worker { return Err("denied"); } }"#, 1),
        ("parameter_tuple", r#"fn probe((caller, model): (InvocationContext, Model)) { if caller.role == Worker { return Err("denied"); } if model.role == Worker { return Err("ordinary"); } }"#, 1),
        ("parameter_id", r#"fn probe(caller_id: &str) { if task.assignee != caller_id { return Err("denied"); } }"#, 1),
        ("closure_capture", r#"fn probe() { let caller = self.get_agent_id()?; let run = || { if denied(caller) { return Err("denied"); } }; }"#, 1),
        ("closure_parameter", r#"fn probe() { let run = |caller: InvocationContext| { if caller.role == Worker { return Err("denied"); } }; }"#, 1),
        ("closure_shadow", r#"fn probe() { let caller = self.get_agent_id()?; let run = |caller| { if denied(caller) { return Err("ordinary"); } }; }"#, 0),
        ("closure_predicate", r#"fn probe() { let caller = self.get_agent_id()?; let denied = || denied(caller); if denied() { return Err("denied"); } }"#, 1),
        ("reassign_source", r#"fn probe() { let mut caller = ordinary(); caller = self.get_agent_id()?; if denied(caller) { return Err("denied"); } }"#, 1),
        ("reassign_clear", r#"fn probe() { let mut caller = self.get_agent_id()?; caller = ordinary(); if denied(caller) { return Err("ordinary"); } }"#, 0),
        ("reassign_position", r#"fn probe() { let mut caller = ordinary(); if denied(caller) { return Err("ordinary"); } caller = self.get_agent_id()?; }"#, 0),
        ("branch_assignment", r#"fn probe() { let mut caller = ordinary(); if input { caller = self.get_agent_id()?; } if denied(caller) { return Err("denied"); } }"#, 1),
        ("let_else", r#"fn probe() { let Some(caller) = self.resolve_registered_caller()? else { return Ok(()); }; if caller.role == Worker { return Err("denied"); } }"#, 1),
        ("for_pattern", r#"fn probe() { for caller in self.resolve_registered_caller()? { if denied(caller) { return Err("denied"); } } }"#, 1),
        ("slice_reference", r#"fn probe() { let &[ref caller, _] = &[self.get_agent_id()?, ordinary()]; if denied(caller) { return Err("denied"); } }"#, 1),
        ("tuple_rest", r#"fn probe() { let (.., caller) = (ordinary(), ordinary(), self.get_agent_id()?); if denied(caller) { return Err("denied"); } }"#, 1),
        ("assign_pattern", r#"fn probe() { let (mut caller, mut model) = (ordinary(), ordinary()); (caller, model) = (self.get_agent_id()?, ordinary()); if denied(caller) { return Err("denied"); } if model.role == Worker { return Err("ordinary"); } }"#, 1),
        ("field_assignment", r#"fn probe() { let mut data = Pair { caller: ordinary(), model: ordinary() }; data.caller = self.get_agent_id()?; if denied(data.caller) { return Err("denied"); } if data.model.role == Worker { return Err("ordinary"); } }"#, 1),
        ("while_let", r#"fn probe() { while let Some(caller) = self.resolve_registered_caller()? { if caller.role == Worker { return Err("denied"); } } }"#, 1),
        ("let_else_refusal", r#"fn probe() { let Some(caller) = self.resolve_registered_caller()? else { anyhow::bail!("denied"); }; }"#, 1),
        ("compound_assignment", r#"fn probe() { let mut allowed = true; allowed &= self.is_supervisor_from_env(); if !allowed { return Err("denied"); } }"#, 1),
        ("verification_tools", r#"fn probe() { if terminal { let caller_id = self.get_agent_id()?; } let caller_id = self.get_agent_id()?; let mut caller = agent_store.get(&caller_id)?; if !caller.is_alive() { return Err(McpError { code: INVALID_REQUEST }); } let direct = caller.role == Supervisor; let handoff = caller.role == Standard && caller.parent_id != caller_id; if !direct && !handoff { return Err(McpError { code: INVALID_PARAMS }); } }"#, 2),
    ] {
        std::fs::write(policy_dir.join("gates_cmd.rs"), format!("fn unrelated() {{ tag(\"G-01\", \"unrelated\"); }}\n{source}")).unwrap();
        let result = gate_audit::scan(fixture.path(), &fixture_registry);
        let actual = result.authority_uncoded.values().sum::<usize>();
        if actual != expected { binding_failures.push((case, actual, expected)); }
    }
    // The seed is a counted inventory, not a function-wide waiver. Wording
    // edits preserve it; duplicate/new guards exceed it, and Git history
    // prevents a later commit growing the allowance again.
    let legacy = r#"fn probe() {
        let role = std::env::var("CAS_AGENT_ROLE");
        tag("G-01", "unrelated");
        if role == Worker && diagnostic_label("old label") { anyhow::bail!("old diagnostic"); }
    }"#;
    let probe = policy_dir.join("gates_cmd.rs");
    std::fs::write(&probe, legacy).unwrap();
    let result = gate_audit::scan(fixture.path(), &fixture_registry);
    assert!(!result.gaps.is_empty());
    assert_eq!(result.authority_uncoded.values().sum::<usize>(), 1);
    let seed = result.authority_uncoded;
    let baseline = fixture.path().join("cas-cli/gate-audit-authority-baseline.json");
    let write_baseline = |sites: &std::collections::BTreeMap<String, usize>| {
        std::fs::write(&baseline, serde_json::to_vec_pretty(&serde_json::json!({"schema":1,"sites":sites})).unwrap()).unwrap();
    };
    write_baseline(&seed);
    std::fs::write(&probe, legacy.replace("old diagnostic", "reworded diagnostic").replace("old label", "new label")).unwrap();
    assert!(gate_audit::scan(fixture.path(), &fixture_registry).gaps.is_empty());
    let duplicate = format!("{} if role == Worker && diagnostic_label(\"another label\") {{ anyhow::bail!(\"another diagnostic\"); }} }}", legacy.trim_end_matches('}'));
    std::fs::write(&probe, duplicate).unwrap();
    assert!(!gate_audit::scan(fixture.path(), &fixture_registry).gaps.is_empty());
    std::fs::write(&probe, legacy.replace("old diagnostic", "first").replace(
        "if role == Worker", "if role == Supervisor")).unwrap();
    assert!(!gate_audit::scan(fixture.path(), &fixture_registry).gaps.is_empty());
    let grown = gate_audit::scan(fixture.path(), &fixture_registry).authority_uncoded;
    let git = |args: &[&str]| {
        assert!(crate::bounded_process::Command::new("git").current_dir(fixture.path())
            .args(["-c","user.name=Fixture","-c","user.email=fixture@example.test"])
            .args(args).status().unwrap().success());
    };
    git(&["init","-q"]);
    git(&["commit", "--allow-empty", "-qm", "unseeded target"]);
    git(&["branch", "unseeded"]);
    git(&["add","cas-cli/gate-audit-authority-baseline.json"]);
    git(&["commit","-qm","initial baseline"]);
    // First landing: no target baseline yet, regardless of delivery history.
    std::fs::write(&probe, legacy).unwrap();
    assert!(gate_audit::scan_against(fixture.path(), &fixture_registry, "unseeded").gaps.is_empty());
    git(&["branch", "landed"]);
    write_baseline(&grown);
    git(&["add","cas-cli/gate-audit-authority-baseline.json"]);
    git(&["commit","-qm","attempted baseline growth"]);
    assert!(!gate_audit::scan_against(fixture.path(), &fixture_registry, "landed").gaps.is_empty());
    write_baseline(&std::collections::BTreeMap::new());
    std::fs::write(&probe, "fn unrelated() { tag(\"G-01\", \"unrelated\"); }").unwrap();
    assert!(gate_audit::scan_against(fixture.path(), &fixture_registry, "landed").gaps.is_empty());
    // A landed deletion consumes all allowance; restoring an older seed
    // cannot regain it, even when the old seed had never been edited.
    git(&["restore", "cas-cli/gate-audit-authority-baseline.json"]);
    git(&["checkout", "-qb", "deletion", "HEAD^"]);
    std::fs::write(&probe, legacy).unwrap();
    std::fs::remove_file(&baseline).unwrap();
    git(&["add", "-u"]);
    git(&["commit", "-qm", "delete baseline"]);
    git(&["branch", "-f", "landed"]);
    if gate_audit::scan_against(fixture.path(), &fixture_registry, "landed").gaps.is_empty() {
        binding_failures.push(("baseline_deleted", 0, 1));
    }
    write_baseline(&seed);
    git(&["add", "cas-cli/gate-audit-authority-baseline.json"]);
    git(&["commit", "-qm", "restore old seed"]);
    if gate_audit::scan_against(fixture.path(), &fixture_registry, "landed").gaps.is_empty() {
        binding_failures.push(("baseline_restored", 0, 1));
    }
    assert!(binding_failures.is_empty(), "{binding_failures:?}");
    std::fs::remove_file(&baseline).unwrap();
    std::fs::remove_file(policy_dir.join("gates_cmd.rs")).unwrap();
    let scripts_dir = fixture.path().join("scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    for (exit, covered) in [
        ("exit 1", true),
        ("if [ \"$CAS_AGENT_ROLE\" = worker ]; then\nexit 1\nfi", false),
        ("echo '[G-01] denied' >&2\nexit 1", true),
        ("if [ -z \"$INPUT\" ]; then\nexit 2\nfi", true),
        ("if [ \"$CAS_AGENT_ROLE\" = worker ]; then\necho '[G-01] denied' >&2\nexit 1\nfi", true),
    ] {
        std::fs::write(scripts_dir.join("release-probe.sh"), exit).unwrap();
        // Keep an independently tagged producer so registry completeness does
        // not manufacture the failure being tested at the new exit site.
        std::fs::write(source_dir.join("probe.rs"), "fn unrelated() { tag(\"G-01\", \"unrelated\"); }").unwrap();
        let result = gate_audit::scan(fixture.path(), &fixture_registry);
        assert_eq!(result.gaps.is_empty(), covered, "{exit}: {:?}", result.gaps);
    }
    let registry = REGISTRY.iter().map(|r| (r.code.into(), r.stage.into(), r.title.into(), r.source.into())).collect::<Vec<_>>();
    let root = crate::test_paths::crate_root().join("..");
    let audit = gate_audit::scan(&root, &registry);
    let report = root.join("target/gate-audit.md");
    std::fs::create_dir_all(report.parent().unwrap()).unwrap();
    std::fs::write(&report, audit.markdown(REGISTRY.len())).unwrap();
    std::fs::write(root.join("target/gate-audit-gaps.txt"), audit.gaps.join("\n")).unwrap();
    let authority_rows = audit.rows.iter().filter(|row| row[0].starts_with("authority refusal (")).map(|row| row.join("\t")).collect::<Vec<_>>();
    std::fs::write(root.join("target/gate-audit-authority.tsv"), authority_rows.join("\n")).unwrap();
    std::fs::write(root.join("target/gate-audit-authority-candidates.json"), serde_json::to_vec_pretty(
        &serde_json::json!({"schema":1,"sites":audit.authority_uncoded})).unwrap()).unwrap();
    assert!(audit.gaps.is_empty(), "mechanical gate audit gaps:\n{}", audit.gaps.join("\n"));
    // Replay the two uncoded script boundaries from the rejected delivery.
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    assert!(crate::bounded_process::Command::new("git").args(["init", "-q"]).arg(repo).status().unwrap().success());
    assert!(crate::bounded_process::Command::new("git").current_dir(repo)
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-qm", "fixture"])
        .status().unwrap().success());
    assert!(crate::bounded_process::Command::new("git").current_dir(repo).args(["checkout", "--detach", "-q"]).status().unwrap().success());
    let scripts = crate::test_paths::crate_root().join("../scripts");
    let release = crate::bounded_process::Command::new("bash").arg(scripts.join("release.sh"))
        .current_dir(repo).env("CAS_BIN", repo.join("missing-cas")).output().unwrap();
    assert!(!release.status.success());
    assert!(codes_in(&String::from_utf8_lossy(&release.stderr)).contains(&"C-34"));
    let mut hook = crate::bounded_process::Command::new("bash").arg(scripts.join("fast-rows-pre-push.sh"))
        .current_dir(repo).env_remove("CAS_SKIP_FAST_ROWS").env("CAS_BIN", repo.join("missing-cas"))
        .stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    use std::io::Write;
    writeln!(hook.stdin.take().unwrap(), "refs/heads/factory/fixture {} refs/heads/factory/fixture {}", "1".repeat(40), "0".repeat(40)).unwrap();
    let hook = hook.wait_with_output().unwrap();
    assert!(!hook.status.success());
    assert!(codes_in(&String::from_utf8_lossy(&hook.stderr)).contains(&"H-38"));
}

/// cas-9293: `cas gates audit` is the fast check over the same scan. An uncoded
/// authority refusal fails it at its file:line; the same source with its code passes.
#[test]
fn gates_audit_refuses_an_uncoded_refusal_and_accepts_a_coded_one() {
    // clap's command builder outgrows the 2 MB test-thread stack in debug builds.
    std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        use clap::Parser;
        let fixture = tempfile::tempdir().unwrap();
        let source_dir = fixture.path().join("cas-cli/src/cli");
        std::fs::create_dir_all(&source_dir).unwrap();
        let audit = |refusal: &str| {
            let source = format!("// gate[G-01 close]: Fixture policy\nfn other() {{ tag(\"G-01\", \"x\"); }}\nfn probe() {{\n    let role = std::env::var(\"CAS_AGENT_ROLE\");\n    if role == Worker {{ return {refusal}; }}\n}}\n");
            std::fs::write(source_dir.join("gates_cmd.rs"), source).unwrap();
            let root = fixture.path().to_str().unwrap();
            let cli = crate::cli::Cli::try_parse_from(["cas", "gates", "audit", "--root", root]).unwrap();
            let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("not a gates command"); };
            crate::cli::gates_cmd::execute(command, &cli, None)
        };
        let error = format!("{:#}", audit(r#"Err("denied")"#).unwrap_err());
        assert!(error.contains("cas-cli/src/cli/gates_cmd.rs:5"), "{error}");
        audit(r#"Err(tag("G-01", "denied"))"#).unwrap();
    }).unwrap().join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

/// A refusal, its override and a declared false positive are counted under
/// the refused code; a refusal with no code is counted as uncoded.
#[test]
fn refusals_overrides_and_false_positives_are_counted_per_code() {
    // In debug builds the body's async frame plus clap's command builder, one
    // frame per `Cli` subcommand, outgrow the 2 MB test-thread stack.
    std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
            .block_on(refusals_overrides_and_false_positives_body())
    }).unwrap().join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

async fn refusals_overrides_and_false_positives_body() {
    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set("CAS_ROOT", dir.path());
    let store = SqliteEventStore::open(dir.path()).unwrap();
    store.init().unwrap();
    let before = Utc::now() - chrono::Duration::seconds(1);
    let code = REGISTRY.iter().find(|row| row.family() == Family::Gate).unwrap().code;

    facts::record_refusal(&store, Some("cas-1"), &tag(code, "REFUSED")).unwrap();
    facts::record_refusal(&store, Some("cas-1"), "a refusal without a code").unwrap();
    facts::record_refusal(&store, Some("cas-1"), &tag(code, "REFUSED again")).unwrap();
    assert_eq!(facts::record_override(&store, "cas-1", "reviewed-drop: abc").unwrap(), vec![code]);
    facts::record_false_positive(&store, code, Some("cas-1"), "fixture was right").unwrap();
    assert!(facts::record_false_positive(&store, "G-999", None, "x").is_err());

    let counts = facts::summarize(&store, before).unwrap();
    assert_eq!(counts[code], facts::Counts { refused: 2, overridden: 1, false_positive: 1, shadowed: 0 });
    assert_eq!(counts[UNCODED].refused, 1);

    // Replay the denied CLI command through its parser, handler and existing
    // shared refusal observer; the authority refusal must count exactly once.
    use clap::Parser;
    env.set("CAS_AGENT_ROLE", "worker");
    let cli = crate::cli::Cli::try_parse_from([
        "cas", "gates", "false-positive", code, "--reason", "fixture",
    ]).unwrap();
    let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("not a gates command"); };
    let error = crate::cli::gates_cmd::execute(command, &cli, Some(dir.path())).unwrap_err();
    facts::observe_refusal(dir.path(), None, &format!("{error:#}"));
    assert_eq!(facts::summarize(&store, before).unwrap().get("G-153"),
        Some(&facts::Counts { refused: 1, ..Default::default() }));

    // Exercise the real MCP transport/router with a non-task tool, so a
    // per-task observer cannot make the boundary test pass.
    use rmcp::ServiceExt;
    let core = crate::mcp::CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    use cas_store::{AgentStore, TaskStore};
    use cas_types::{Agent, AgentRole, Task, TaskStatus, Priority};
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_MODE", "1");
    std::fs::write(dir.path().join("config.toml"), "[verification]\nenabled=true\n[qa]\nmode='per_task'\n").unwrap();
    crate::store::open_store(dir.path()).unwrap().init().unwrap();
    crate::store::open_rule_store(dir.path()).unwrap().init().unwrap();
    crate::store::open_skill_store(dir.path()).unwrap().init().unwrap();
    let agents = crate::store::open_agent_store(dir.path()).unwrap();
    agents.init().unwrap();
    let mut actor = Agent::new_with_role("gate-supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    actor.metadata.insert("supervisor_cli".into(), "codex".into());
    agents.register(&actor).unwrap();
    core.set_agent_id_for_testing("gate-supervisor".into());
    assert!(core.load_config().verification_enabled());
    crate::store::open_verification_store(dir.path()).unwrap();
    let tasks = crate::store::open_task_store(dir.path()).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-override".into(), "External repair measured".into());
    task.priority = Priority(0);
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/proof".into());
    tasks.add(&task).unwrap();
    let service = crate::mcp::tools::service::CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let work = service.tool_work.clone();
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        service.serve(server_io).await.unwrap().waiting().await.unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "name":"verification", "arguments":{"action":"batch_receipt"},
    })).unwrap();
    let response = client.call_tool(request).await;
    assert!(response.is_err());
    assert!(codes_in(&format!("{response:?}")).contains(&"G-116"));
    let request = serde_json::from_value(serde_json::json!({
        "name":"task", "arguments":{"action":"show", "id":"cas-does-not-exist"},
    })).unwrap();
    let response = client.call_tool(request).await;
    assert!(response.as_ref().map_or(true, |answer| answer.is_error == Some(true)));
    work.wait_idle().await;
    let uncoded = store.list_by_type(cas_types::EventType::GateRefused, 100).unwrap().into_iter()
        .find(|event| event.entity_id == UNCODED && event.metadata.as_ref().is_some_and(|m| m["task_id"] == "cas-does-not-exist"))
        .expect("uncoded MCP refusal must be retained");
    let refusal_id = uncoded.id.to_string();
    let metadata = uncoded.metadata.unwrap();
    assert_eq!(metadata["actor"], "gate-supervisor");
    assert_eq!(metadata["role"], "supervisor");
    assert_eq!(metadata["harness"], "codex");
    assert_eq!(metadata["tool"], "task");
    assert_eq!(metadata["action"], "show");
    let retry_args = serde_json::json!({"action":"close","id":task.id});
    facts::observe_tool_result_as(dir.path(), retry_args.as_object(),
        &Ok(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(tag("G-68","fixture"))])),
        Some(&crate::agent_model::AgentModel::from_agent(&actor)), Some("task"));
    let retry_refusal = store.list_by_type(cas_types::EventType::GateRefused, 100).unwrap().into_iter()
        .find(|event| event.entity_id == "G-68" && event.metadata.as_ref().is_some_and(|m| m["task_id"] == task.id)).unwrap().id.to_string();

    // The real task-close producer must identify the verification gate it
    // waived, and the common MCP observer must persist exactly one fact.
    let request = serde_json::from_value(serde_json::json!({
        "name":"task", "arguments":{"action":"close", "id":task.id,
            "supervisor_override":true, "reason":"External repair measured"},
    })).unwrap();
    let response = client.call_tool(request).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed);
    // COMMITTED can precede the final router result. Await the production
    // handler-drain signal, including its observer, rather than polling facts.
    work.wait_idle().await;
    assert_eq!(facts::summarize(&store, before).unwrap().get("G-68"),
        Some(&facts::Counts { refused: 1, overridden: 1, false_positive: 0, shadowed: 0 }), "{response:?}; {:?}", tasks.get(&task.id).unwrap().notes);
    let db = rusqlite::Connection::open(dir.path().join("cas.db")).unwrap();
    let recovered = |id: &str| db.query_row("SELECT count(*) FROM efficiency_observations WHERE kind='refusal_recovered' AND observation_key=?1",
        [id], |row| row.get::<_,i64>(0)).unwrap();
    assert_eq!(recovered(&retry_refusal),1);
    assert_eq!(recovered(&refusal_id),0);
    client.cancel().await.unwrap();
    server.await.unwrap();
    assert_eq!(facts::summarize(&store, before).unwrap().get("G-116"),
        Some(&facts::Counts { refused: 1, ..Default::default() }));

    // Invalid native input returns H-01 before the inner handle_hook route.
    let output = crate::cli::hook::process_hook_input("PreToolUse", Ok("{".into()), true).unwrap();
    assert!(facts::hook_denial(&output).is_some_and(|reason| codes_in(reason).contains(&"H-01")));
    assert_eq!(facts::summarize(&store, before).unwrap().get("H-01"),
        Some(&facts::Counts { refused: 1, ..Default::default() }));

    // Drive an allowed stored publication override through the real outer
    // hook path; no Violet operation executes in this fixture.
    let mut epic = Task::new("cas-publication".into(), "Publication fixture".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.pending_verification = true;
    epic.notes = format!("[{}] DECISION: PUBLICATION OVERRIDE: fixture approval", Utc::now().format("%Y-%m-%d %H:%M"));
    tasks.add(&epic).unwrap();
    let input = serde_json::json!({"session_id":"gate-fixture", "cwd":dir.path(), "tool_name":"violet_post",
        "tool_input":{"kind":"file", "deliverable":true, "epic_id":epic.id}}).to_string();
    let output = crate::cli::hook::process_hook_input("PreToolUse", Ok(input.clone()), false).unwrap();
    assert!(facts::hook_denial(&output).is_none());
    assert_eq!(facts::summarize(&store, before).unwrap().get("H-07"),
        Some(&facts::Counts { refused: 0, overridden: 1, false_positive: 0, shadowed: 0 }));
    // Task notes are append-preserving; use a fresh epic with no approval.
    epic.id = "cas-publication-held".into();
    epic.notes.clear();
    tasks.add(&epic).unwrap();
    let mut input: serde_json::Value = serde_json::from_str(&input).unwrap();
    input["tool_input"]["epic_id"] = serde_json::json!(epic.id);
    // H-07 is demoted: the call proceeds and its refusal is still one counted fact.
    let output = crate::cli::hook::process_hook_input("PreToolUse", Ok(input.to_string()), false).unwrap();
    assert!(facts::hook_denial(&output).is_none());
    assert_eq!(facts::summarize(&store, before).unwrap().get("H-07"),
        Some(&facts::Counts { refused: 1, overridden: 1, false_positive: 0, shadowed: 0 }));

    // The shared observer distinguishes a tagged accepted override from a
    // successful read quoting the same code.
    let override_reply = Ok(rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(tag("G-108", "accepted"))]));
    facts::observe_tool_result(dir.path(), None, &override_reply);
    assert!(!facts::summarize(&store, before).unwrap().contains_key("G-108"));
    let arguments = serde_json::json!({"supervisor_override":true,"task_id":"cas-ci","reason":"reviewed"});
    facts::observe_tool_result(dir.path(), arguments.as_object(), &override_reply);
    assert!(!facts::summarize(&store, before).unwrap().contains_key("G-108"));
    let override_reply = Ok(rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
        override_tag("G-108", override_tag("G-108", tag("G-108", "accepted"))))]));
    facts::observe_tool_result(dir.path(), None, &override_reply);
    assert_eq!(facts::summarize(&store, before).unwrap()["G-108"],
        facts::Counts { refused: 0, overridden: 1, false_positive: 0, shadowed: 0 });

    // Replay CAS_SKIP_FAST_ROWS through the real hook. Capture only the
    // executable boundary, then dispatch its exact argv through the real CLI
    // parser/handler, so the test needs no separately built cas binary.
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use crate::bounded_process::Command;
        use std::process::Stdio;
        use clap::Parser;

        assert!(Command::new("git").args(["init", "-q"]).arg(dir.path()).status().unwrap().success());
        let fake_cas = dir.path().join("fixture-cas");
        let argv = dir.path().join("argv");
        std::fs::write(&fake_cas, "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$FACT_ARGS\"\n").unwrap();
        std::fs::set_permissions(&fake_cas, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = dir.path().join("fast-rows-pre-push.sh");
        std::fs::write(&script, include_str!("../../../scripts/fast-rows-pre-push.sh")).unwrap();
        std::fs::write(dir.path().join("worker-run.sh"), include_str!("../../../scripts/worker-run.sh")).unwrap();
        for accepts_fact in [true, false] {
            if !accepts_fact {
                std::fs::write(&fake_cas, "#!/bin/sh\nexit 1\n").unwrap();
            }
            let mut hook = Command::new("bash").arg(&script).current_dir(dir.path())
                .env("CAS_BIN", &fake_cas).env("FACT_ARGS", &argv).env_remove("CAS_ROOT")
                .env("CAS_SKIP_FAST_ROWS", "fixture hotfix")
                .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            writeln!(hook.stdin.take().unwrap(), "refs/heads/factory/fixture {} refs/heads/factory/fixture {}", "1".repeat(40), "0".repeat(40)).unwrap();
            let result = hook.wait_with_output().unwrap();
            assert_eq!(result.status.success(), accepts_fact, "{}", String::from_utf8_lossy(&result.stderr));
            if accepts_fact {
                let captured = std::fs::read(&argv).unwrap();
                let args = std::iter::once("cas".to_string()).chain(captured.split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty()).map(|arg| String::from_utf8(arg.to_vec()).unwrap()));
                let cli = crate::cli::Cli::try_parse_from(args).unwrap();
                let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("hook did not invoke gates"); };
                crate::cli::gates_cmd::execute(command, &cli, Some(dir.path())).unwrap();
            } else {
                assert!(codes_in(&String::from_utf8_lossy(&result.stderr)).contains(&"H-38"));
            }
        }
        // Refusal reporters must call the fact CLI, but neither a missing
        // executable nor a failed recording may replace the original exit.
        std::fs::write(&fake_cas, "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$FACT_ARGS\"\n").unwrap();
        let release = dir.path().join("release.sh");
        std::fs::write(&release, include_str!("../../../scripts/release.sh")).unwrap();
        assert!(Command::new("git").current_dir(dir.path())
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-qm", "fixture"])
            .status().unwrap().success());
        assert!(Command::new("git").current_dir(dir.path()).args(["checkout", "--detach", "-q"]).status().unwrap().success());
        for (reporter, code) in [(&release, "C-34"), (&script, "H-38")] {
            std::fs::remove_file(&argv).ok();
            let mut child = Command::new("bash").arg(reporter).current_dir(dir.path())
                .env("CAS_BIN", &fake_cas).env("FACT_ARGS", &argv).env_remove("CAS_SKIP_FAST_ROWS")
                .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            if reporter == &script {
                writeln!(child.stdin.take().unwrap(), "factory/f {} refs/heads/factory/f {}", "1".repeat(40), "0".repeat(40)).unwrap();
            }
            let result = child.wait_with_output().unwrap();
            assert_eq!(result.status.code(), Some(1));
            assert!(codes_in(&String::from_utf8_lossy(&result.stderr)).contains(&code));
            let captured = std::fs::read(&argv).expect("refusal reporter did not invoke the fact CLI");
            let args = std::iter::once("cas".to_string()).chain(captured.split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty()).map(|arg| String::from_utf8(arg.to_vec()).unwrap()));
            let cli = crate::cli::Cli::try_parse_from(args).unwrap();
            let Some(crate::cli::Commands::Gates(command)) = &cli.command else { panic!("reporter did not invoke gates"); };
            crate::cli::gates_cmd::execute(command, &cli, Some(dir.path())).unwrap();
            assert_eq!(facts::summarize(&store, before).unwrap()[code].refused, 1);

            let failed = dir.path().join("failed-cas");
            std::fs::write(&failed, "#!/bin/sh\nexit 7\n").unwrap();
            std::fs::set_permissions(&failed, std::fs::Permissions::from_mode(0o755)).unwrap();
            for bin in [failed, dir.path().join("missing-cas")] {
                let mut child = Command::new("bash").arg(reporter).current_dir(dir.path())
                    .env("CAS_BIN", bin).env_remove("CAS_SKIP_FAST_ROWS")
                    .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
                if reporter == &script {
                    writeln!(child.stdin.take().unwrap(), "factory/f {} refs/heads/factory/f {}", "1".repeat(40), "0".repeat(40)).unwrap();
                }
                assert_eq!(child.wait_with_output().unwrap().status.code(), Some(1));
            }
        }
        let counts = facts::summarize(&store, before).unwrap();
        assert_eq!(counts["H-38"], facts::Counts { refused: 1, overridden: 1, false_positive: 0, shadowed: 0 });
    }
    assert!(facts::summarize(&store, Utc::now() + chrono::Duration::seconds(5)).unwrap().is_empty());
}

/// cas-722b: the pre-push check's facts were stored under C-07 and H-38 together.
/// The report counts each once, under H-38, and a lone C-07 row folds into it.
#[test]
fn a_retired_alias_counts_once_under_its_successor_cas_722b() {
    use cas_types::{Event, EventEntityType, EventType};

    let dir = tempfile::tempdir().unwrap();
    let store = SqliteEventStore::open(dir.path()).unwrap();
    store.init().unwrap();
    let before = Utc::now() - chrono::Duration::seconds(1);
    let record = |kind: EventType, code: &str, codes: serde_json::Value| {
        store.record(&Event::new(kind, EventEntityType::Gate, code, "fixture")
            .with_metadata(serde_json::json!({ "codes": codes }))).unwrap();
    };
    for code in ["C-07", "H-38"] {
        record(EventType::GateRefused, code, serde_json::json!(["C-07", "H-38"]));
        record(EventType::GateOverridden, code, serde_json::json!(["C-07", "H-38"]));
    }
    record(EventType::GateRefused, "C-07", serde_json::json!(["C-07"]));

    let counts = facts::summarize(&store, before).unwrap();
    assert!(!counts.contains_key("C-07"));
    assert_eq!(counts["H-38"], facts::Counts { refused: 2, overridden: 1, false_positive: 0, shadowed: 0 });
}

/// Selection probe for capped worker checks (scripts/worker-proof-guards.py):
/// writes 1 when the commits after CAS_GATE_AUDIT_SELECT_BASE touch anything
/// the scan audits, else 0. Without both variables there is nothing to select.
#[test]
fn delivery_touches_audited_site() {
    let (Ok(base), Ok(out)) = (std::env::var("CAS_GATE_AUDIT_SELECT_BASE"), std::env::var("CAS_GATE_AUDIT_SELECT_OUT")) else {
        return;
    };
    let registry = REGISTRY.iter().map(|r| (r.code.into(), r.stage.into(), r.title.into(), r.source.into())).collect::<Vec<_>>();
    // The guard names the checkout it checks; the compiled one is the default.
    let root = std::env::var_os("CAS_GATE_AUDIT_SELECT_ROOT").map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::test_paths::crate_root().join(".."));
    let touched = gate_audit::touches_audited(&root, &base, &registry).unwrap_or_else(|error| {
        eprintln!("gate-audit select: {error}; selecting the registry tests");
        true
    });
    std::fs::write(out, if touched { "1" } else { "0" }).unwrap();
}

/// cas-19792: worker checks select this module from the scan's own inventory,
/// so forms a line pattern misses are selected and test-only or ordinary
/// error code is not.
#[test]
fn delivery_selection_follows_the_scan_inventory_cas_19792() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    let git = |args: &[&str]| assert!(crate::bounded_process::Command::new("git").current_dir(repo)
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test"]).args(args)
        .status().unwrap().success(), "{args:?}");
    let src = repo.join("cas-cli/src");
    std::fs::create_dir_all(src.join("factory")).unwrap();
    std::fs::write(src.join("guard.rs"), "pub fn guard() {\n    tag(\"G-01\", \"denied\");\n}\n").unwrap();
    // An unchanged authority helper resolves across files, as in the full scan.
    std::fs::write(src.join("role.rs"), "pub fn is_boss() -> bool { std::env::var(\"CAS_AGENT_ROLE\") == Ok(\"supervisor\".into()) }\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    for (file, source, selected) in [
        ("deny.rs", "pub fn deny() -> CallToolResult { CallToolResult::error(Vec::new()) }\n", true),
        ("merge.rs", "pub fn merge(pushed_proof: bool) -> Result<(), String> { if pushed_proof { return Err(\"x\".into()); } Ok(()) }\n", true),
        // Deleting a tag is read against the base revision.
        ("guard.rs", "pub fn guard() {\n}\n", true),
        ("parse.rs", "pub fn parse(s: &str) -> Result<u32, String> { if s.is_empty() { return Err(\"empty\".into()); } s.parse().map_err(|_| \"bad\".into()) }\n", false),
        ("probe.rs", "pub fn ok() {}\n#[cfg(test)]\nmod probe { fn refuse(force: bool) -> Result<(), String> { if force { return Err(\"x\".into()); } Ok(()) } }\n", false),
        ("flags.rs", "pub const ENABLED: bool = true;\npub struct Options { pub force: bool }\n", false),
        ("factory/deny.rs", "pub fn deny() -> Result<(), String> { if is_boss() { return Err(\"x\".into()); } Ok(()) }\n", true),
        ("declared.rs", "// gate-audit[force]: fixture\npub fn ok() {}\n", true),
        // The scan excludes *_tests.rs, so its declarations cannot move the verdict.
        ("probe_tests.rs", "// gate-audit[force]: fixture\npub fn ok() {}\n", false),
    ] {
        std::fs::write(src.join(file), source).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", file]);
        assert_eq!(gate_audit::touches_audited(repo, "HEAD~1", &[]).unwrap(), selected, "{file}");
        git(&["reset", "-q", "--hard", "HEAD~1"]);
    }
}
