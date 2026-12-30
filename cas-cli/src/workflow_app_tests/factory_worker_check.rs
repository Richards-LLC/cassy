//! `factory_worker_check` through the `cas` application: capped runs reach
//! the host's target seed, supervisor receipts resolve the live supervisor
//! through `CasCore`, the worker hook refuses raw Cargo, and fixtures
//! re-execute tests that exist only in this binary.

use crate::factory_worker_check::*;
use crate::bounded_process::Command;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::path::{Path, PathBuf};
pub(super) use cas_workflow::test_fixtures::factory_worker_check::*;

mod capacity;

#[cfg(unix)]
#[test]
fn nested_cargo_workspace_keeps_worktree_receipts_cas_1702() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let root = env.home().join("project/.cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let repo = repo.canonicalize().unwrap();
    let app = repo.join("app");
    let package = app.join("widget");
    std::fs::create_dir_all(package.join("tests")).unwrap();
    std::fs::write(app.join("Cargo.toml"), "[workspace]\nmembers = ['widget']\n").unwrap();
    std::fs::write(package.join("Cargo.toml"), "[package]\nname = 'widget'\nversion = '0.1.0'\n").unwrap();
    std::fs::write(package.join("tests/smoke.rs"), "#[test]\nfn smoke() {}\n").unwrap();
    let outside = env.home().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("Cargo.toml"), "[workspace]\n").unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("escape")).unwrap();
    fixture_commit_as(&repo, "nested workspace fixture");
    let head = fixture_head(&repo);
    git(&repo, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
    env.set_current_dir(&repo);
    let cargo = env.home().join("cargo-fixture");
    fake_cargo(&cargo, &format!(r#"
if [ "$1" = locate-project ]; then
    test "${{6}}" = '{app}/Cargo.toml' || test "${{6}}" = '{app}/widget/Cargo.toml' || exit 1
    printf '%s\n' '{app}/Cargo.toml'
    exit 0
fi
test "$PWD" = '{app}' && test -f widget/Cargo.toml || exit 1
case "$*" in
    'check -p widget --tests') ;;
    'nextest run -p widget --test smoke -E test(=smoke)'|'nextest run -p widget --test smoke -E test(=smoke) --status-level pass --retries 0')
        printf '%s\n' 'PASS [ 0.01s] (1/1) widget::smoke smoke' 'Summary [ 0.01s] 1 test run: 1 passed, 0 skipped' ;;
    *) exit 1 ;;
esac"#, app = app.display()));
    let check = ["-p", "widget", "--tests"].map(str::to_owned);
    let test = ["nextest", "run", "-p", "widget", "--test", "smoke", "-E", "test(=smoke)"].map(str::to_owned);
    let workspace = Path::new("app");
    let check_path = check_receipt_path(&root, &repo, &head, false, Some(workspace), Some((&["widget".to_owned()], "--tests")));
    let test_path = scoped_test_receipt_path(&root, &repo, &head, &targeted_test(&test).unwrap(), Some(workspace));
    for (cwd, manifest) in [(&package, None), (&repo, Some("app/Cargo.toml"))] {
        for (selection, receipt_path) in [(&check[..], &check_path), (&test[..], &test_path)] {
            let mut args = selection.to_vec();
            if let Some(manifest) = manifest {
                args.extend(["--manifest-path".into(), manifest.into()]);
            }
            execute_at(&root, &args, cwd, &cargo).unwrap();
            let receipt: CheckReceipt = serde_json::from_slice(&std::fs::read(receipt_path).unwrap()).unwrap();
            assert_eq!(receipt.repo, repo);
            assert_eq!(receipt.head, head);
            assert_eq!(receipt.packages, ["widget"]);
            assert_eq!(receipt.test.as_ref().and_then(|test| test.workspace.as_deref()).or(receipt.workspace.as_deref()), Some(workspace));
        }
    }
    let again = PassingTests::new(&root, &repo, &head);
    assert_eq!(again.packages(), ["widget"]);
    assert_eq!(again.records().len(), 1);
    assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 1);
    let mut portable = again.portable();
    assert_eq!(portable[0].workspace.as_deref(), Some(workspace));
    let receiving_root = env.home().join("recipient");
    assert_eq!(PassingTests::new(&receiving_root, &repo, &head).with_synced(&portable).packages(), ["widget"]);
    portable[0].workspace = None;
    assert!(PassingTests::new(&receiving_root, &repo, &head).with_synced(&portable).packages().is_empty());
    let escaped = ["-p", "widget", "--tests", "--manifest-path", "escape/Cargo.toml"].map(str::to_owned);
    assert!(execute_at(&root, &escaped, &repo, &cargo).is_err());
    assert!(check_path.is_file() && test_path.is_file());
}

#[cfg(unix)]
#[test]
fn broader_failure_preserves_only_passing_stability_cas_3a252() {
    let _ambient_profile = crate::test_env_guard::AmbientEnvRestore::set("NEXTEST_PROFILE", "queue");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    // The disposable crate owns its default profile, not the outer CI queue profile.
    env.set("NEXTEST_PROFILE", "default");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project/.cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join(".config")).unwrap();
    std::fs::write(repo.join(".config/nextest.toml"), "[profile.default]\nfail-fast = false\n").unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n").unwrap();
    std::fs::write(repo.join("Cargo.lock"), "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n").unwrap();
    let base_source = r#"mod replay {
    #[test]
    fn unrelated() { assert!(!std::path::Path::new("target/fail-unrelated").exists()); }
}
"#;
    std::fs::write(repo.join("src/lib.rs"), base_source).unwrap();
    fixture_commit_as(&repo, "base");
    git(&repo, &["update-ref", "refs/remotes/origin/main", &fixture_head(&repo)]).unwrap();
    let source = base_source.replace("mod replay {", r#"mod replay {
    #[test]
    fn owned() { assert!(!std::path::Path::new("target/fail-owned").exists()); }
    #[test]
    fn owned_peer() {}
"#);
    std::fs::write(repo.join("src/lib.rs"), &source).unwrap();
    fixture_commit_as(&repo, "owned test");
    let _cwd = env.enter_dir(&repo);
    let narrow = ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(=replay::owned) | test(=replay::owned_peer)"].map(str::to_owned);
    let mut broad = narrow.clone();
    broad[6] = "test(replay::)".into();
    let identities = [stability::Identity::exact("src/lib.rs", "replay::owned"),
        stability::Identity::exact("src/lib.rs", "replay::owned_peer")];
    for row in ["unrelated", "owned", "unrun", "changed-input"] {
        execute_at(&root, &narrow, &repo, Path::new("cargo")).unwrap();
        let head = fixture_head(&repo);
        assert!(stability::missing(&PassingTests::new(&root, &repo, &head), &identities).is_empty(), "{row}: setup");
        std::fs::write(repo.join("target/fail-unrelated"), "").unwrap();
        if row == "owned" { std::fs::write(repo.join("target/fail-owned"), "").unwrap(); }
        if row == "changed-input" {
            std::fs::write(repo.join("src/lib.rs"), source.replace("fn owned() {", "fn owned() { let _changed_input = 1;")).unwrap();
            fixture_commit_as(&repo, "changed input");
        }
        let unavailable = repo.join("target/unavailable-cargo");
        fake_cargo(&unavailable, "exit 1");
        let cargo = if row == "unrun" { unavailable.as_path() } else { Path::new("cargo") };
        assert!(execute_at(&root, &broad, &repo, cargo).is_err(), "{row}");
        let head = fixture_head(&repo);
        let passing = PassingTests::new(&root, &repo, &head);
        let expected_missing = match row {
            "unrelated" => Vec::new(),
            "owned" => vec![identities[0].clone()],
            _ => identities.to_vec(),
        };
        assert_eq!(stability::missing(&passing, &identities), expected_missing, "{row}");
        assert!(!test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &targeted_test(&broad).unwrap()).exists(), "{row}: failed selection cannot mint a PASS");
        std::fs::remove_file(repo.join("target/fail-unrelated")).unwrap();
        if row == "owned" { std::fs::remove_file(repo.join("target/fail-owned")).unwrap(); }
    }
}

#[cfg(unix)]
#[test]
fn changed_tests_run_once_without_hiding_failures_cas_9e02e() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let root = env.home().join("project/.cas");
    for (seeded_failure, mixed) in [(true, false), (false, false), (false, true)] {
        let repo = root.join(format!("worktrees/worker-{seeded_failure}-{mixed}"));
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\n").unwrap();
        let prelude = if mixed { "mod uncertain;\n" } else { "" };
        if mixed {
            std::fs::write(repo.join("src/uncertain.rs"), "#[path = \"a.rs\"] mod nested;\n").unwrap();
            std::fs::write(repo.join("src/a.rs"), "#[test]\nfn opaque() {}\n").unwrap();
        }
        std::fs::write(repo.join("src/lib.rs"), format!("{prelude}#[test]\nfn untouched() {{ let raw = 1; let _borrow = &raw; }}\n")).unwrap();
        fixture_commit_as(&repo, "base");
        let base = fixture_head(&repo);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &base]).unwrap();
        std::fs::write(repo.join("src/lib.rs"), format!("{prelude}#[test]\nfn untouched() {{ let raw = 1; let _borrow = &raw; }}\n#[test]\nfn owned_new() {{}}\n")).unwrap();
        if mixed {
            // Valid Rust escape, outside the JSON string subset the
            // static module-path adapter can currently classify.
            std::fs::write(repo.join("src/uncertain.rs"), "#[path = \"\\u{0061}.rs\"] mod nested;\n").unwrap();
        }
        fixture_commit_as(&repo, "new test");
        env.set_current_dir(&repo);
        let cargo = repo.join("target/fake-cargo");
        std::fs::create_dir_all(cargo.parent().unwrap()).unwrap();
        fake_cargo(&cargo, &format!(r#"python3 - "$@" <<'PY'
from pathlib import Path
import sys
p = Path('target/attempts')
n = int(p.read_text()) + 1 if p.exists() else 1
p.write_text(str(n))
selection = sys.argv[sys.argv.index('-E') + 1] if '-E' in sys.argv else 'untouched opaque'
retries = sys.argv[sys.argv.index('--retries') + 1] if '--retries' in sys.argv else None
with Path('target/retries').open('a') as output:
    output.write(str(retries) + '\n')
names = ['owned_new'] + (['untouched'] if 'untouched' in selection else [])
if 'opaque' in selection:
    names.append('uncertain::nested::opaque')
with Path('target/executed').open('a') as output:
    output.write(','.join(names) + '\n')
if {seeded_failure} and n == 1:
    if retries == '0':
        print('        FAIL [ 0.01s] (1/1) fixture owned_new')
        print('     Summary [ 0.01s] 1 test run: 0 passed, 1 failed')
        raise SystemExit(1)
    # Emulate a project profile that retries and hides a failed invocation.
    n += 1
    p.write_text(str(n))
    print('   FLAKY 2/2 [ 0.01s] (1/1) fixture owned_new')
for name in names:
    print(f'        PASS [ 0.01s] (1/{{len(names)}}) fixture {{name}}')
print(f'     Summary [ 0.01s] {{len(names)}} tests run: {{len(names)}} passed, 0 skipped')
PY"#, seeded_failure = if seeded_failure { "True" } else { "False" }));
        let args = ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(owned_new) | test(untouched)"].map(str::to_owned);
        let result = execute_at(&root, &args, &repo, &cargo);
        if seeded_failure {
            assert!(result.is_err());
            assert_eq!(std::fs::read_to_string(repo.join("target/attempts")).unwrap(), "1");
            assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
        } else {
            result.unwrap();
            assert_eq!(std::fs::read_to_string(repo.join("target/attempts")).unwrap(), "1");
            let requested = Selection::parse(&args).unwrap();
            let expected_ran = if mixed { requested.widen() } else { requested.clone() };
            let canonical = repo.canonicalize().unwrap();
            let head = fixture_head(&repo);
            let path = selection_receipt_path(&root, &canonical, &head, &expected_ran);
            if mixed {
                assert!(!selection_receipt_path(&root, &canonical, &head, &requested).exists(),
                    "widened run must key its receipt by hash(ran), never hash(requested)");
            }
            let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(receipt["test"]["ran"], serde_json::to_value(&expected_ran).unwrap());
            assert_eq!(
                receipt["test"]["requested"],
                if mixed { serde_json::to_value(&requested).unwrap() } else { serde_json::Value::Null }
            );
            assert_eq!(receipt["test"]["stability"]["consecutive_passes"], 1);
            assert_eq!(receipt["test"]["stability"]["tests"][0]["name"], "owned_new");
            assert_eq!(receipt["test"]["count"], if mixed { 3 } else { 2 });
            assert_eq!(receipt["test"]["widened"].is_object(), mixed);
            assert_eq!(std::fs::read_to_string(repo.join("target/retries")).unwrap().lines().collect::<Vec<_>>(), vec!["0"; 1]);
            let executed = std::fs::read_to_string(repo.join("target/executed")).unwrap();
            assert_eq!(executed.lines().filter(|line| line.split(',').any(|name| name == "untouched")).count(), 1);
            let script = std::fs::read_to_string(&cargo).unwrap().replace("if False and", "if True and");
            std::fs::write(&cargo, script).unwrap();
            std::fs::write(repo.join("target/attempts"), "0").unwrap();
            let mut overlap = args.clone();
            overlap[6] = "test(owned_new) & test(owned_new)".into();
            assert!(execute_at(&root, &overlap, &repo, &cargo).is_err());
            assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
        }
    }
}

#[cfg(unix)]
#[test]
fn rust_scope_receipt_table_cas_31eb() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let root = env.home().join("project/.cas");
    for (row, known, unknown, selector) in [
        ("R1", Some("src/lib.rs"), None, "fixture"),
        ("R2", Some("tests/native.rs"), None, "fixture"),
        ("R3", None, Some("tests/uncertain.rs"), "fixture"),
        ("R4", Some("src/lib.rs"), Some("src/uncertain.rs"), "fixture"),
        ("R5", Some("src/lib.rs"), Some("tests/uncertain.rs"), "fixture"),
        ("R6", None, Some("src/uncertain.rs"), "fixture"),
        ("R7", None, Some("tests/uncertain.rs"), "fixture@0.1.0"),
    ] {
        let repo = root.join(format!("worktrees/{row}"));
        fixture_commit(&repo);
        for dir in ["src/fixtures", "tests/fixtures"] { std::fs::create_dir_all(repo.join(dir)).unwrap(); }
        let mut manifest = "[package]\nname='fixture'\nversion='0.1.0'\nautotests=false\n".to_string();
        if known == Some("tests/native.rs") { manifest.push_str("[[test]]\nname='native'\npath='tests/native.rs'\n"); }
        if unknown == Some("tests/uncertain.rs") { manifest.push_str("[[test]]\nname='uncertain'\npath='tests/uncertain.rs'\n"); }
        std::fs::write(repo.join("Cargo.toml"), manifest).unwrap();
        let prelude = if unknown == Some("src/uncertain.rs") { "mod uncertain;\n" } else { "" };
        std::fs::write(repo.join("src/lib.rs"), prelude).unwrap();
        if let Some(path) = known { std::fs::write(repo.join(path), format!("{prelude}#[test]\nfn known() {{ let before = 0; }}\n")).unwrap(); }
        if let Some(path) = unknown {
            std::fs::write(repo.join(path), "#[path = \"fixtures/a.rs\"] mod nested;\n").unwrap();
            std::fs::write(repo.join(path).parent().unwrap().join("fixtures/a.rs"), "#[test]\nfn opaque() {}\n").unwrap();
        }
        fixture_commit_as(&repo, "base");
        let base = fixture_head(&repo);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &base]).unwrap();
        if let Some(path) = known { std::fs::write(repo.join(path), format!("{prelude}#[test]\nfn known() {{}}\n")).unwrap(); }
        if let Some(path) = unknown { std::fs::write(repo.join(path), "#[path = \"fixtures/\\u{0061}.rs\"] mod nested;\n").unwrap(); }
        fixture_commit_as(&repo, "delivery");
        env.set_current_dir(&repo);
        let cargo = repo.join("target/fake-cargo");
        std::fs::create_dir_all(cargo.parent().unwrap()).unwrap();
        let known_binary = if known == Some("tests/native.rs") { "fixture::native" } else { "fixture" };
        let unknown_binary = if unknown == Some("tests/uncertain.rs") { "fixture::uncertain" } else { "fixture" };
        let unknown_name = if unknown == Some("tests/uncertain.rs") { "nested::opaque" } else { "uncertain::nested::opaque" };
        fake_cargo(&cargo, &format!(r#"python3 - "$@" <<'PY'
import sys
from pathlib import Path
args = sys.argv[1:]
with Path('target/captured-argv').open('a') as out:
    out.write(' '.join(args) + '\n')
assert args[args.index('-p') + 1] == {selector:?}
assert args[args.index('--retries') + 1] == '0'
wide = '-E' not in args
names = []
if {has_known} and (wide or 'known' in args[args.index('-E') + 1]):
    names.append(({known_binary:?}, 'known'))
if {has_unknown} and wide:
    names.append(({unknown_binary:?}, {unknown_name:?}))
with Path('target/executed').open('a') as out:
    for binary, name in names:
        out.write(name + '\n')
for index, (binary, name) in enumerate(names, 1):
    print(f'        PASS [ 0.01s] ({{index}}/{{len(names)}}) {{binary}} {{name}}')
print(f'     Summary [ 0.01s] {{len(names)}} tests run: {{len(names)}} passed, 0 skipped')
PY"#, has_known=if known.is_some() { "True" } else { "False" }, has_unknown=if unknown.is_some() { "True" } else { "False" }));
        let mut args = vec!["nextest".into(), "run".into(), "-p".into(), selector.into()];
        if known == Some("tests/native.rs") { args.extend(["--test".into(), "native".into()]); }
        else { args.push("--lib".into()); }
        args.extend(["-E".into(), "test(known)".into()]);
        execute_at(&root, &args, &repo, &cargo).unwrap();
        let head = fixture_head(&repo);
        let canonical = repo.canonicalize().unwrap();
        let requested = Selection::parse(&args).unwrap();
        let expected_ran = if unknown.is_some() { requested.widen() } else { requested.clone() };
        let path = selection_receipt_path(&root, &canonical, &head, &expected_ran);
        let record: CheckReceipt = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let receipt = record.test.unwrap();
        assert_eq!(receipt.ran.as_ref(), Some(&expected_ran), "{row}");
        assert_eq!(
            receipt.requested.as_ref(),
            unknown.map(|_| &requested),
            "{row}"
        );
        let captured = std::fs::read_to_string(repo.join("target/captured-argv")).unwrap();
        let executed_prefix = expected_ran.cargo_args().join(" ");
        assert!(
            captured.trim().starts_with(&executed_prefix),
            "{row}: captured argv `{captured}` must start with ran Selection `{executed_prefix}`"
        );
        if unknown.is_some() {
            assert!(!selection_receipt_path(&root, &canonical, &head, &requested).exists(), "{row}");
            assert!(!captured.contains("-E"), "{row}: widened argv must not pass -E: {captured}");
            let audit = passing_test_receipts(&root, &repo, &head);
            assert_eq!(audit.len(), 1, "{row}: {audit:?}");
            assert!(audit[0].contains("all-targets (crate)") && audit[0].contains("[widened from:"), "{row}: {audit:?}");
            assert!(PassingTests::new(&root, &repo, &head).filters().is_empty(), "{row}: widened receipt must not enter filters()");
        } else {
            assert_eq!(PassingTests::new(&root, &repo, &head).filters().len(), 1, "{row}");
        }
        assert_eq!(receipt.stability.is_some(), known.is_some(), "{row}");
        if let Some(proof) = receipt.stability { assert_eq!(proof.consecutive_passes, 1, "{row}"); }
        assert_eq!(receipt.widened.is_some(), unknown.is_some(), "{row}");
        if let Some(proof) = receipt.widened { assert_eq!(proof.scope, widened::Scope::Crate("fixture".into()), "{row}"); }
        let executed = std::fs::read_to_string(repo.join("target/executed")).unwrap();
        assert_eq!(executed.lines().filter(|name| *name == "known").count(), if known.is_some() { 1 } else { 0 }, "{row}");
        assert_eq!(executed.lines().filter(|name| name.ends_with("opaque")).count(), usize::from(unknown.is_some()), "{row}");
    }
}

#[cfg(unix)]
#[test]
fn widened_failure_removes_both_keys_and_guards_all_targets_cas_6803() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let root = env.home().join("project/.cas");
    let repo = root.join("worktrees/selection-6803");
    fixture_commit(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "#[test] fn real() {}\n").unwrap();
    fixture_commit_as(&repo, "base");
    let base = fixture_head(&repo);
    git(&repo, &["update-ref", "refs/remotes/origin/main", &base]).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "#[test] fn real() { let _ = 1; }\n").unwrap();
    fixture_commit_as(&repo, "ordinary change");
    env.set_current_dir(&repo);
    let head = fixture_head(&repo);
    let canonical = repo.canonicalize().unwrap();

    let cargo = repo.join("target/fake-cargo");
    std::fs::create_dir_all(cargo.parent().unwrap()).unwrap();
    fake_cargo(&cargo, r#"python3 - "$@" <<'PY'
import sys
from pathlib import Path
args = sys.argv[1:]
with Path('target/captured-argv').open('a') as out:
    out.write(' '.join(args) + '\n')
if '-E' in args:
    print('error: no tests to run')
    raise SystemExit(4)
if Path('target/fail-wide').exists():
    print('        FAIL [ 0.01s] (1/1) fixture real')
    print('     Summary [ 0.01s] 1 test run: 0 passed, 1 failed')
    raise SystemExit(1)
print('        PASS [ 0.01s] (1/1) fixture real')
print('     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped')
PY"#);

    // Negative control: --all-targets is refused when the crate is not uncertain.
    let all_targets = ["nextest", "run", "-p", "fixture", "--all-targets"].map(str::to_owned);
    assert!(execute_at(&root, &all_targets, &repo, &cargo).is_err());
    assert!(!repo.join("target/captured-argv").exists(), "refused --all-targets must not spawn Cargo");

    // Zero-selection fallback widens to AllTargets, keys by hash(ran), and removes
    // any stale receipt at hash(requested).
    let args = ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(missing)"].map(str::to_owned);
    let requested = Selection::parse(&args).unwrap();
    let widened_sel = requested.widen();
    let requested_path = selection_receipt_path(&root, &canonical, &head, &requested);
    let ran_path = selection_receipt_path(&root, &canonical, &head, &widened_sel);
    record_passing_test_for_tests(&root, &repo, &head, "fixture", "test(missing)");
    assert!(requested_path.exists());

    execute_at(&root, &args, &repo, &cargo).unwrap();
    assert!(!requested_path.exists(), "hash(requested) must be removed when run widens");
    assert!(ran_path.exists(), "hash(ran) must hold the widened receipt");
    let record: CheckReceipt = serde_json::from_slice(&std::fs::read(&ran_path).unwrap()).unwrap();
    let receipt = record.test.unwrap();
    assert_eq!(receipt.ran.as_ref(), Some(&widened_sel));
    assert_eq!(receipt.requested.as_ref(), Some(&requested));
    assert!(receipt.filter.is_empty() && receipt.harness.is_none());
    assert!(PassingTests::new(&root, &repo, &head).filters().is_empty());
    let captured = std::fs::read_to_string(repo.join("target/captured-argv")).unwrap();
    let lines: Vec<&str> = captured.lines().collect();
    assert_eq!(lines.len(), 2, "{captured}");
    assert_eq!(lines[0], requested.cargo_args().join(" "));
    assert!(lines[1].starts_with(&widened_sel.cargo_args().join(" ")) && !lines[1].contains("-E"));

    // Failed widened retry removes BOTH hash(ran) and hash(requested).
    record_passing_test_for_tests(&root, &repo, &head, "fixture", "test(missing)");
    assert!(requested_path.exists() && ran_path.exists());
    std::fs::write(repo.join("target/fail-wide"), "").unwrap();
    assert!(execute_at(&root, &args, &repo, &cargo).is_err());
    assert!(!requested_path.exists(), "failed widened run must remove hash(requested)");
    assert!(!ran_path.exists(), "failed widened run must remove hash(ran)");
    assert!(passing_test_receipts(&root, &repo, &head).is_empty());

    // End-to-end uncertain-class recovery through the real runner:
    // prescribed --all-targets clears widened scope, then prescribed --test h
    // runs filtered without re-widening and preserves the widened receipt;
    // a subsequent failure withdraws the widened receipt.
    let urepo = root.join("worktrees/uncertain-6803");
    fixture_commit(&urepo);
    std::fs::create_dir_all(urepo.join("src/fixtures")).unwrap();
    std::fs::create_dir_all(urepo.join("tests")).unwrap();
    std::fs::write(
        urepo.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\nautotests=false\n[[test]]\nname='h'\npath='tests/h.rs'\n",
    ).unwrap();
    std::fs::write(urepo.join("src/lib.rs"), "mod uncertain;\n").unwrap();
    std::fs::write(urepo.join("src/uncertain.rs"), "#[path = \"fixtures/a.rs\"] mod nested;\n").unwrap();
    std::fs::write(urepo.join("src/fixtures/a.rs"), "#[test] fn opaque() {}\n").unwrap();
    std::fs::write(urepo.join("tests/h.rs"), "#[test] fn class_case() {}\n").unwrap();
    fixture_commit_as(&urepo, "base");
    let ubase = fixture_head(&urepo);
    git(&urepo, &["update-ref", "refs/remotes/origin/main", &ubase]).unwrap();
    std::fs::write(urepo.join("src/uncertain.rs"), "#[path = \"fixtures/\\u{0061}.rs\"] mod nested;\n").unwrap();
    fixture_commit_as(&urepo, "uncertain");
    let uhead = fixture_head(&urepo);
    env.set_current_dir(&urepo);

    let scope = widened::Scope::Crate("fixture".into());
    let prescribed = widened::commands(&root, &urepo, &["src/uncertain.rs".into()], std::slice::from_ref(&scope), &Default::default());
    assert_eq!(prescribed.len(), 1);
    assert!(prescribed[0].ends_with("-- nextest run -p fixture --all-targets"), "{prescribed:?}");

    let ucargo = urepo.join("target/fake-cargo");
    std::fs::create_dir_all(ucargo.parent().unwrap()).unwrap();
    fake_cargo(&ucargo, r#"python3 - "$@" <<'PY'
import sys
from pathlib import Path
args = sys.argv[1:]
with Path('target/captured-argv').open('a') as out:
    out.write(' '.join(args) + '\n')
if Path('target/fail-class').exists():
    print('        FAIL [ 0.01s] (1/1) fixture::h class_case')
    print('     Summary [ 0.01s] 1 test run: 0 passed, 1 failed')
    raise SystemExit(1)
if '-E' not in args:
    print('        PASS [ 0.01s] (1/2) fixture uncertain::nested::opaque')
    print('        PASS [ 0.01s] (2/2) fixture::h class_case')
    print('     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped')
else:
    print('        PASS [ 0.01s] (1/1) fixture::h class_case')
    print('     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped')
PY"#);

    execute_at(&root, &all_targets, &urepo, &ucargo).unwrap();
    let after_widen = PassingTests::new(&root, &urepo, &uhead);
    assert!(widened::missing(&after_widen, std::slice::from_ref(&scope), &Default::default()).is_empty());
    assert!(after_widen.filters().is_empty(), "widened receipt must not satisfy class filters");

    let class_args = ["nextest", "run", "-p", "fixture", "--test", "h", "-E", "test(class_)"].map(str::to_owned);
    execute_at(&root, &class_args, &urepo, &ucargo).unwrap();
    let after_class = PassingTests::new(&root, &urepo, &uhead);
    assert!(widened::missing(&after_class, std::slice::from_ref(&scope), &Default::default()).is_empty(),
        "passing class run must preserve the widened crate receipt");
    assert_eq!(
        after_class.filters(),
        vec![("fixture".to_owned(), TestTarget::Test("h".into()), "test(class_)".to_owned())]
    );
    let captured = std::fs::read_to_string(urepo.join("target/captured-argv")).unwrap();
    let lines: Vec<&str> = captured.lines().collect();
    assert_eq!(lines.len(), 2, "{captured}");
    assert_eq!(lines[0], "nextest run -p fixture --retries 0");
    assert_eq!(lines[1], "nextest run -p fixture --test h -E test(class_) --retries 0");

    // A failing class run withdraws the earlier widened crate receipt too.
    std::fs::write(urepo.join("target/fail-class"), "").unwrap();
    assert!(execute_at(&root, &class_args, &urepo, &ucargo).is_err());
    let after_fail = PassingTests::new(&root, &urepo, &uhead);
    assert_eq!(widened::missing(&after_fail, std::slice::from_ref(&scope), &Default::default()), vec![scope]);
    assert!(after_fail.filters().is_empty());
}

#[cfg(unix)]
#[test]
fn term_to_worker_check_parent_cleans_cargo_descendants() {
    use std::time::{Duration, Instant};

    const NAME: &str = "workflow_app_tests::factory_worker_check::term_to_worker_check_parent_cleans_cargo_descendants";
    const FIXTURE: &str = "CAS_WORKER_TERM_PARENT_FIXTURE";
    if let Some(root) = std::env::var_os(FIXTURE) {
        let root = PathBuf::from(root);
        let repo = root.join("worktrees/cancel-worker");
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set_current_dir(&repo);
        let id = std::fs::read_to_string(root.join("run-id")).unwrap();
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(cancel)"].map(str::to_owned);
        let result = crate::factory_worker_runs::monitor(&root, &id, || {
            execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None)
        });
        assert!(result.is_err());
        std::process::exit(1);
    }

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let repo = root.join("worktrees/cancel-worker");
    fixture_commit(&repo);
    env.set_current_dir(&repo);
    fake_cargo(&root.join("cargo"), r#"exec python3 -c '
import os, pathlib, subprocess
root = pathlib.Path.cwd().parent.parent
if (root / "retry").exists():
    print("     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped", flush=True)
else:
    child = subprocess.Popen(["sleep", "120"], close_fds=False)
    marker = root / "pids.ready"
    marker.write_text(f"{os.getpid()} {child.pid} {os.getpgid(os.getppid())}")
    marker.replace(root / "pids")
    child.wait()
'"#);
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut worker = cas_types::Agent::new_with_role("cancel-id".into(), "cancel-worker".into(), cas_types::AgentRole::Worker);
    worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    worker.metadata.insert("clone_path".into(), repo.display().to_string());
    agents.register(&worker).unwrap();
    let log = root.join("run.log");
    std::fs::write(&log, "").unwrap();
    let id = crate::factory_worker_runs::register(&root, &repo, &log, chrono::Utc::now()).unwrap().unwrap();
    std::fs::write(root.join("run-id"), &id).unwrap();
    let launcher = root.join("producer");
    fake_cargo(&launcher, r#"exec "$CAS_WORKER_TERM_TEST_EXE" --exact "$CAS_WORKER_TERM_TEST_NAME" --nocapture --test-threads=1"#);
    let args = ["-p", "cas", "--lib"].map(str::to_owned);
    let mut command = detached_runner_command_with_run(&launcher, &root, &args, None, Some(&id), &[]);
    command.env(FIXTURE, &root)
        .env("CAS_WORKER_TERM_TEST_EXE", std::env::current_exe().unwrap())
        .env("CAS_WORKER_TERM_TEST_NAME", NAME)
        .env_remove("VERIFIED_TEST_LOG");
    struct Owned {
        child: std::process::Child,
        marker: PathBuf,
        cleanup_groups: bool,
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            if self.cleanup_groups && let Ok(text) = std::fs::read_to_string(&self.marker) {
                let pids: Vec<i32> = text.split_whitespace().map(|pid| pid.parse().unwrap()).collect();
                for group in [pids[0], pids[2]] { unsafe { libc::killpg(group, libc::SIGKILL); } }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    let mut owned = Owned { child: spawn_detached(command).unwrap(), marker: root.join("pids"), cleanup_groups: true };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !owned.marker.exists() && Instant::now() < deadline {
        assert!(owned.child.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    let pids: Vec<i32> = std::fs::read_to_string(&owned.marker).unwrap().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
    assert!(try_lock_lane(&root, &repo).unwrap().is_none());
    assert_eq!(crate::factory_target_cache::owner::for_retirement(&root, &repo).err().unwrap().kind(), std::io::ErrorKind::WouldBlock);
    // The returned session leader is exactly the PID execute_detached prints.
    assert_eq!(unsafe { libc::kill(owned.child.id() as i32, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = owned.child.try_wait().unwrap() { break status; }
        assert!(Instant::now() < deadline, "detached cancellation did not drain");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(1));
    assert!(!worker_group_has_live_members(pids[0]));
    assert!(!worker_group_has_live_members(pids[2]));
    owned.cleanup_groups = false;
    assert!(try_lock_lane(&root, &repo).unwrap().is_some());
    assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
    let run: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("worker-runs").join(format!("{id}.json"))).unwrap()).unwrap();
    assert!(run["finished_at"].is_string());
    assert_eq!(run["exit_code"], 1);
    std::fs::write(root.join("retry"), "").unwrap();
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(cancel)"].map(str::to_owned);
    execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn worker_test_logs_stay_in_receipt_directory_for_checkout_redirect_and_tty() {
    const NAME: &str = "workflow_app_tests::factory_worker_check::worker_test_logs_stay_in_receipt_directory_for_checkout_redirect_and_tty";
    const CHILD: &str = "CAS_WORKER_REDIRECTED_LOG_FIXTURE";
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_owned);
    if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
        execute_at(&root, &args, &std::env::current_dir().unwrap(), &root.join("cargo")).unwrap();
        return;
    }

    use std::io::IsTerminal;
    use std::os::fd::FromRawFd;

    for stdout_is_tty in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::write(repo.join(".git/info/exclude"), "/.cas.log\n").unwrap();
        fake_cargo(&root.join("cargo"), "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'");

        let mut drain = None;
        let stdout = if stdout_is_tty {
            let (mut master, mut slave) = (-1, -1);
            // SAFETY: openpty initializes two owned descriptors on success.
            assert_eq!(unsafe {
                libc::openpty(&mut master, &mut slave, std::ptr::null_mut(),
                    std::ptr::null_mut(), std::ptr::null_mut())
            }, 0, "{}", std::io::Error::last_os_error());
            let (mut master, slave) = unsafe {
                (File::from_raw_fd(master), File::from_raw_fd(slave))
            };
            assert!(slave.is_terminal());
            drain = Some(std::thread::spawn(move || {
                let _ = std::io::copy(&mut master, &mut std::io::sink());
            }));
            slave
        } else {
            File::create(repo.join(".cas.log")).unwrap()
        };
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .current_dir(&repo)
            .env(CHILD, &root)
            .env("CAS_FACTORY_BUILD_GUARD", "off")
            .env("CAS_FACTORY_DISABLE_TARGET_SEED", "1")
            .stdout(stdout)
            .output().unwrap();
        if let Some(drain) = drain {
            drain.join().unwrap();
        }
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let head = clean_head(&repo).unwrap();
        let receipt = test_receipt_path(&root, &repo, &head, &targeted_test(&args).unwrap());
        let record: CheckReceipt = serde_json::from_slice(&std::fs::read(&receipt).unwrap()).unwrap();
        let selected = record.test.unwrap().selected_log.unwrap();
        assert_eq!(selected.parent().unwrap(), receipt.parent().unwrap().join("logs"));
        assert!(selected.is_file());
    }
}

#[cfg(unix)]
#[test]
fn worker_proofs_include_fixed_guards_before_an_unrelated_filter() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    // Keep the real lease above the wrapper's log FD 3, so that log
    // descriptor cannot accidentally satisfy the inherited-lease check.
    let _reserved_fds: Vec<_> = (0..16).map(|_| std::fs::File::open("/dev/null").unwrap()).collect();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::create_dir(repo.join("scripts")).unwrap();
    std::fs::create_dir(repo.join("cas-cli")).unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = [\"cas-cli\"]\n").unwrap();
    std::fs::write(repo.join("cas-cli/Cargo.toml"), "[package]\nname = \"cas\"\n[[test]]\nname = \"integration_factory\"\npath = \"factory.rs\"\n").unwrap();
    std::fs::write(repo.join("cas-cli/factory.rs"), "// fixture\n").unwrap();
    for (name, source) in [
        ("check-test-shape.py", include_str!("../../../scripts/check-test-shape.py")),
        ("rust_test_source.py", include_str!("../../../scripts/rust_test_source.py")),
    ] {
        std::fs::write(repo.join("scripts").join(name), source).unwrap();
    }
    git(&repo, &["add", "."]).unwrap();
    git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "guard fixture"]).unwrap();
    let fake = dir.path().join("cargo");
    let guarded_cargo = |body: &str| fake_cargo(&fake, &[r#"if [ -d /proc/self/fd ]; then
    [ -e "/proc/self/fd/$CAS_TARGET_LEASE_FD" ] || exit 11
fi
[ "$CAS_TEST_WORKSPACE_ROOT" = "$PWD" ] && [ "$NEXTEST_WORKSPACE_ROOT" = "$PWD" ] || exit 14
printf '%s\n' "$*" >> target/invocations
if [ -n "${CAS_GATE_AUDIT_SELECT_OUT:-}" ]; then
    if [ -n "${CAS_TEST_SELECTION_PROBE:-}" ]; then
        "$CAS_TEST_SELECTION_PROBE" --exact gates::registry_tests::delivery_touches_audited_site >/dev/null 2>&1 || exit 12
    else
        printf 0 > "$CAS_GATE_AUDIT_SELECT_OUT"
    fi
    echo '        PASS [ 0.01s] (1/3) cas test_support::lib_test_process_env_mutation_is_isolated'
    echo '        PASS [ 0.01s] (2/3) cas gates::registry_tests::delivery_touches_audited_site'
    case "$*" in
        *"-p cas-runtime"*) [ -f target/missing ] || echo '        PASS [ 0.01s] (3/3) cas-runtime config::mod_tests::serialized_factory_fields_have_registry_entries_cas_f7b9' ;;
    esac
    echo '     Summary [ 0.01s] 3 tests run: 3 passed, 0 skipped'
    exit 0
fi
"#, body].concat());
    guarded_cargo(r#"printf '\033[32m     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\033[0m\n'"#);
    let scope = dir.path().join("scope");
    fake_scope(&scope, r#"while [ "$1" != -- ]; do shift; done
shift
exec "$@" > target/raw.log 2>&1"#);
    let args = ["nextest", "run", "-p", "cas", "--test", "integration_factory", "-E", "test(unrelated)"].map(str::to_string);
    execute_at_with_scope(&root, &args, &repo, &fake, Some(&scope), None).unwrap();
    let invocations = std::fs::read_to_string(repo.join("target/invocations")).unwrap();
    assert!(invocations.contains("test_support::lib_test_process_env_mutation_is_isolated"), "{invocations}");
    assert!(invocations.contains("serialized_factory_fields_have_registry_entries_cas_f7b9"), "{invocations}");
    assert!(invocations.lines().last().unwrap().ends_with("test(unrelated)"), "{invocations}");
    assert_eq!(invocations.lines().count(), 2);
    assert!(invocations.lines().next().unwrap().contains("delivery_touches_audited_site"), "{invocations}");
    assert!(!invocations.contains("test(gates::registry_tests)"), "probe answered 0: {invocations}");
    let head = fixture_head(&repo);
    let receipt_path = test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &targeted_test(&args).unwrap());
    let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    let selected = PathBuf::from(receipt["test"]["selected_log"].as_str().expect("runner must expose its selected-test log"));
    assert_eq!(std::fs::read(&selected).unwrap(), b"\x1b[32m     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\x1b[0m\n");
    assert!(passing_test_receipts(&root, &repo, &head)[0].contains(selected.to_str().unwrap()));
    let raw = repo.join("target/raw.log");
    assert_eq!(std::fs::read_to_string(&raw).unwrap().matches("Summary [").count(), 2);
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.init().unwrap();
    for (id, name, role) in [
        ("worker-id", "worker", cas_types::AgentRole::Worker),
        ("supervisor-id", "supervisor", cas_types::AgentRole::Supervisor),
    ] {
        agents.register(&cas_types::Agent::new_with_role(id.into(), name.into(), role)).unwrap();
    }
    let tasks = crate::store::open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let mut task = cas_types::Task::new("cas-70b8".into(), "selected log".into());
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    env.set("CAS_SESSION_ID", "supervisor-id");
    let mut evidence = serde_json::json!({"head": head, "repo": repo.canonicalize().unwrap(), "cargo_args": args, "log_path": raw, "exit_code": 0});
    let request = dir.path().join("request.json");
    std::fs::write(&request, evidence.to_string()).unwrap();
    assert!(record_supervisor_test_from_cli(&root, "cas-70b8", &request).is_err(), "combined guard evidence must remain inadmissible");
    evidence["log_path"] = serde_json::json!(&selected);
    std::fs::write(&request, evidence.to_string()).unwrap();
    record_supervisor_test_from_cli(&root, "cas-70b8", &request).unwrap();
    assert_eq!(passing_test_packages(&root, &repo, &head), vec!["cas"]);

    // Neither a claimed identity nor an authenticated worker may replace
    // a valid supervisor receipt or withdraw it with a failed retry.
    let original = std::fs::read(&receipt_path).unwrap();
    let claimed = (root.clone(), "supervisor-id");
    env.set("CAS_SESSION_ID", "worker-id");
    let worker = crate::mcp::CasCore::for_cli(root.clone());
    for caller in [&claimed as &dyn std::any::Any, &worker] {
        for exit_code in [0, 1] {
            evidence["exit_code"] = exit_code.into();
            assert!(record_supervisor_test(caller, "cas-70b8", &evidence.to_string()).is_err());
            assert_eq!(std::fs::read(&receipt_path).unwrap(), original);
        }
    }
    env.set("CAS_SESSION_ID", "supervisor-id");

    // Use actual registered gate identities in the admission fixture;
    // bracket syntax alone must never authorize prose assertions.
    std::fs::create_dir(repo.join("cas-cli/src")).unwrap();
    std::fs::create_dir(repo.join("cas-cli/tests")).unwrap();
    let declarations = ["G-59", "G-86"].map(|code| {
        let gate = crate::gates::find(code).unwrap();
        format!("// gate[{} {} integrity]: Fixture gate\n", gate.code, gate.stage)
    }).join("");
    std::fs::write(repo.join("cas-cli/src/receipt.rs"), declarations).unwrap();
    for (token, admitted) in [
        ("[G-59]", true),
        ("[G-86]", true),
        ("[G-999]", false),
        ("[delivery rejected]", false),
        ("[G-59] delivery rejected", false),
    ] {
        std::fs::write(repo.join("cas-cli/tests/receipt.rs"), format!(
            "#[test] fn receipt() {{ assert!(error.contains({token:?})); }}\n"
        )).unwrap();
        fixture_commit_as(&repo, "gate token admission");
        std::fs::remove_file(repo.join("target/invocations")).ok();
        let result = execute_at(&root, &args, &repo, &fake);
        assert_eq!(result.is_ok(), admitted, "token={token}: {result:?}");
        assert_eq!(repo.join("target/invocations").exists(), admitted);
        assert_eq!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty(), !admitted);
    }
    std::fs::remove_file(repo.join("cas-cli/tests/receipt.rs")).unwrap();
    fixture_commit_as(&repo, "remove admission probe");
    guarded_cargo(r#"echo '     Summary [ 0.01s] 0 tests run: 0 passed, 0 skipped'"#);
    assert!(execute_at(&root, &args, &repo, &fake).is_err(), "passing guards cannot hide an empty requested selection");
    assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
    guarded_cargo(r#"printf '        PASS [ 0.01s] (1/1) cas::integration_factory codex_trust::tests::spawn\n'
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
    let empty_term = "test(gates::registry_tests)";
    let mut union = args.clone();
    union[7] = ["test(codex_trust::tests::)", empty_term].join(" | ");
    let error = format!("{:#}", execute_at(&root, &union, &repo, &fake).unwrap_err());
    assert!(error.contains("EMPTY_FILTER_TERM") && error.contains(empty_term), "{error}");
    assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
    let captures = || std::fs::read_dir(selected.parent().unwrap()).unwrap()
        .map(|entry| entry.unwrap().path()).collect::<BTreeSet<_>>();
    let before_guard_failure = captures();
    fake_cargo(&fake, r#"printf '%s\n' "$*" > target/failed-guard
printf '     Summary [ 0.01s] 0 tests run: 0 passed, 0 skipped\n'"#);
    assert!(execute_at(&root, &args, &repo, &fake).is_err(), "guard execution itself must be nonzero");
    let after_guard_failure = captures();
    let new_captures = after_guard_failure.difference(&before_guard_failure).collect::<Vec<_>>();
    assert_eq!(new_captures.len(), 1, "every attempt needs a separate capture");
    assert!(std::fs::read(new_captures[0]).unwrap().is_empty(), "a refused guard must not populate selected output");
    assert_eq!(std::fs::read(&selected).unwrap(), b"\x1b[32m     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\x1b[0m\n", "failed retries must preserve earlier capture bytes");
    // pin: the failing external invocation must be the fixed guard selection.
    assert!(std::fs::read_to_string(repo.join("target/failed-guard")).unwrap().contains("test_support::"));
    env.set("CAS_TEST_SELECTION_PROBE", std::env::current_exe().unwrap());
    env.set("CAS_TEST_WORKSPACE_ROOT", dir.path());
    env.set("NEXTEST_WORKSPACE_ROOT", dir.path());
    env.set("CARGO_HOME", repo.join("target"));
    env.set("NEXTEST_PROFILE", "ci");
    env.remove("RUSTC");
    env.remove("CARGO_BUILD_RUSTC");
    let compiler = repo.join("target/compiler");
    fake_cargo(&compiler, r#"exec rustc "$@""#);
    std::fs::write(repo.join("target/config.toml"), format!("[build]\nrustc='{}'\n", compiler.display())).unwrap();
    let source_path = "crates/cas-project/src/lib.rs";
    std::fs::create_dir_all(repo.join("crates/cas-project/src")).unwrap();
    std::fs::write(repo.join("crates/cas-project/Cargo.toml"), "[package]\nname='cas-project'\nversion='0.1.0'\n").unwrap();
    let peers = "#[test] fn selected_peer() {}\n#[cfg(windows)] mod selected_cases { #[test] fn collision() {} }\n";
    std::fs::write(repo.join(source_path), peers).unwrap();
    fixture_commit_as(&repo, "project fixture");
    git(&repo, &["update-ref", "refs/remotes/origin/main", &fixture_head(&repo)]).unwrap();
    git(&repo, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]).unwrap();
    std::fs::write(repo.join(source_path), format!("{peers}\n#[test] fn selected_changed() {{}}\n\
        #[cfg(unix)] #[rstest] #[case(1)] fn selected_cases(#[case] n: usize) {{ assert_eq!(n, 1); }}\n\
        #[test] #[ignore = \"subprocess helper\"] fn selected_in_isolated_child() {{}}\n\
        #[test] fn independent() {{}}\n")).unwrap();
    let group = ["cas-hooks", "cas-project", "cas-hub"].into_iter().flat_map(|package|
        ["--and", "nextest", "run", "-p", package, "--lib", "-E", "test(selected)"]
    ).skip(1).map(str::to_owned).collect::<Vec<_>>();
    guarded_cargo(r#"name=selected
case "$4" in
    cas)
        name=gates::registry_tests::every_registered_refusal_site_emits_its_code
        [ ! -f target/no-audit ] || name=gates::registry_tests::delivery_touches_audited_site
        [ -f target/no-completion ] || printf '%s' "$PWD" > "$CAS_GATE_AUDIT_COMPLETE"
        [ ! -f target/decoy ] || printf '%s' "$PWD/.." > "$CAS_GATE_AUDIT_COMPLETE" ;;
    cas-hooks)
        [ ! -f target/edit ] || echo changed >> Cargo.toml
        [ ! -f target/config-edit ] || echo '# changed' >> "$CARGO_HOME/config.toml"
        [ ! -f target/compiler-edit ] && [ ! -f target/env-compiler-edit ] || echo '# replacement' >> "$CARGO_HOME/compiler"
        case "$*" in *"--status-level pass"*) ;; *) exit 13 ;; esac
        echo '        PASS [ 0.01s] (1/2) cas-hooks selected_one'
        echo '        PASS [ 0.01s] (2/2) cas-hooks selected_two'
        echo '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped'
        exit 0 ;;
    cas-project)
        [ ! -f target/empty ] || exit 0
        [ ! -f target/zero ] || { echo '     Summary [ 0.01s] 0 tests run: 0 passed, 0 skipped'; exit 0; }
        [ ! -f target/fail ] || exit 1
        case "$*" in
            *"test(=independent)"*) name=independent ;;
            *)
                name=selected_changed
                generated=selected_cases::case_1
                [ ! -f target/skipped ] || name=selected_peer
                [ ! -f target/suffix ] || name=selected_changed::case_1
                [ ! -f target/ambiguous ] || generated=selected_cases::collision
                echo "        PASS [ 0.01s] (1/2) cas-project $name"
                echo "        PASS [ 0.01s] (2/2) cas-project $generated"
                echo '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped'
                exit 0 ;;
        esac ;;
    cas-hub)
        [ ! -f target/write-fault ] || mkdir "$(cat target/write-fault)" || exit 15 ;;
esac
echo "        PASS [ 0.01s] $4 $name"
echo '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped'"#);
    for (path, source, registry) in [
        ("cas-cli/src/notes.rs", "pub fn notes() -> usize { 1 }\n", false),
        ("cas-cli/src/merge.rs",
         "pub fn merge(pushed_proof: bool) -> Result<(), String> { if pushed_proof { return Err(\"x\".into()); } Ok(()) }\n", true),
    ] {
        std::fs::write(repo.join(path), source).unwrap();
        fixture_commit_as(&repo, path);
        std::fs::remove_file(repo.join("target/invocations")).ok();
        execute_at(&root, &group, &repo, &fake).unwrap();
        let invocations = std::fs::read_to_string(repo.join("target/invocations")).unwrap();
        assert_eq!(invocations.lines().nth(1).unwrap().ends_with("test(gates::registry_tests)"), registry, "{path}: {invocations}");
        assert_eq!(invocations.lines().count(), 4 + usize::from(registry));
        let head = fixture_head(&repo);
        let mut logs = BTreeSet::new();
        for selection in group.split(|arg| arg == "--and") {
            let path = test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &targeted_test(selection).unwrap());
            let receipt: CheckReceipt = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let test = receipt.test.unwrap();
            assert_eq!(test.count, if selection[3] == "cas-hub" { 1 } else { 2 });
            assert!(logs.insert(test.selected_log.unwrap()));
        }
    }
    let independent = ["nextest", "run", "-p", "cas-project", "--lib", "-E", "test(=independent)"].map(str::to_owned);
    execute_at(&root, &independent, &repo, &fake).unwrap();
    std::fs::create_dir(repo.join("changelog.d")).unwrap();
    std::fs::write(repo.join("changelog.d/fixture.md"), "Fixture\n").unwrap();
    fixture_commit_as(&repo, "docs only");
    let head = fixture_head(&repo);
    let synced = PassingTests::new(&root, &repo, &head).with_target("main").portable();
    assert_eq!(synced.len(), 4);
    let required = ["selected_changed", "selected_cases", "independent"].map(|name| stability::Identity::exact(source_path, name));
    let recipient = dir.path().join("recipient");
    let imported = PassingTests::new(&recipient, &repo, &head).with_synced(&synced);
    assert!(stability::missing(&imported, &required).is_empty());
    let mut wrong = synced.clone();
    let project = wrong.iter_mut().find(|receipt| receipt.package == "cas-project" && receipt.filter == "test(selected)").unwrap();
    project.stability.as_mut().unwrap()["tests"][0]["name"] = "selected_peer".into();
    assert_eq!(PassingTests::new(&recipient, &repo, &head).with_synced(&wrong).records().len(), 3);

    let sibling = root.join("worktrees/sibling");
    git(&repo, &["worktree", "add", "-q", "--detach", sibling.to_str().unwrap(), &head]).unwrap();
    record_passing_test_for_tests(&root, &sibling, &head, "cas-hooks", "test(selected)");
    let hub = targeted_test(group.rsplit(|arg| arg == "--and").next().unwrap()).unwrap();
    let last = test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &hub);
    let check_close = |passed: bool| {
        let records = passing_test_records(&root, &repo, &head, Some("main")).0;
        assert_eq!(records.len(), if passed { 4 } else { 1 }, "{records:?}");
        assert!(records.iter().any(|(_, _, test)| test.filter == "test(=independent)"));
        let passing = PassingTests::new(&root, &repo, &head).with_target("main").with_synced(&synced);
        assert_eq!(passing.records().len(), records.len());
        assert_eq!(stability::missing(&passing, &required), if passed { vec![] } else { required[..2].to_vec() });
    };
    check_close(true);
    for (fault, expected_calls) in [
        ("zero", 4), ("fail", 4), ("empty", 4), ("missing", 1), ("no-audit", 2),
        ("no-completion", 2), ("decoy", 2), ("skipped", 5), ("suffix", 5), ("ambiguous", 5),
        ("write-fault", 5), ("compiler-edit", 3), ("env-compiler-edit", 3), ("config-edit", 3), ("edit", 3),
    ] {
        let marker = repo.join("target").join(fault);
        std::fs::write(&marker, last.to_str().unwrap()).unwrap();
        std::fs::remove_file(repo.join("target/invocations")).unwrap();
        let error = format!("{:#}", execute_at(&root, &group, &repo, &fake).expect_err(fault));
        if fault == "skipped" {
            let unproven = format!("{source_path}::selected_changed");
            assert!(error.contains("UNPROVEN_CHANGED_TEST") && error.contains(&unproven), "{error}");
        }
        let calls = std::fs::read_to_string(repo.join("target/invocations")).unwrap();
        assert_eq!(calls.lines().count(), expected_calls, "{fault}: {calls}");
        check_close(false);
        std::fs::remove_file(marker).unwrap();
        if fault == "write-fault" {
            std::fs::remove_dir(&last).unwrap();
        }
        if matches!(fault, "zero" | "fail" | "write-fault") {
            execute_at(&root, &group, &repo, &fake).unwrap();
            check_close(true);
            assert_eq!(PassingTests::new(&root, &repo, &head).portable().len(), 4, "fresh local logs win over the sibling");
        }
        if fault == "compiler-edit" {
            std::fs::remove_file(repo.join("target/config.toml")).unwrap();
            env.set("CARGO_BUILD_RUSTC", &compiler);
        }
    }
}

#[cfg(unix)]
fn path_test_child(name: &str, path: &OsStr, bin: &Path) {
    let test = format!("workflow_app_tests::factory_worker_check::{name}");
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env("PATH", path)
        .env("CAS_A9FC_PATH_CHILD", bin)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    let stdout = String::from_utf8(child.stdout).unwrap();
    // pin: Rust's external harness must prove one exact selected child passed.
    assert!(
        stdout.contains(&format!("test {test} ... ok")) && stdout.contains("1 passed; 0 failed"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn named_test_path_hides_host_tools_beside_cargo_cas_a9fc() {
    let Some(bin) = std::env::var_os("CAS_A9FC_PATH_CHILD") else {
        let bin = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        fake_cargo(&tools.path().join("cas-a9fc-downstream-tool"), "exit 0");
        for name in ["cas", "codex", "claude"] {
            fake_cargo(&bin.path().join(name), "exit 0");
        }
        fake_cargo(&bin.path().join("cas-1c4b-beside-harness-tool"), "exit 0");
        let original = std::env::var_os("PATH").unwrap();
        let path = std::env::join_paths(
            [bin.path().to_path_buf(), tools.path().to_path_buf()]
                .into_iter().chain(std::env::split_paths(&original)),
        )
        .unwrap();
        path_test_child(
            "named_test_path_hides_host_tools_beside_cargo_cas_a9fc",
            &path,
            bin.path(),
        );
        return;
    };
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let bin = PathBuf::from(bin);
    let cargo = bin.join("cargo");
    fake_cargo(
        &cargo,
        r#"for tool in cas codex claude; do
    if command -v "$tool" > /dev/null; then
        printf 'host tool leaked: %s\n' "$tool" >&2
        exit 23
    fi
    done
    command -v rustc > /dev/null || exit 24
    command -v git > /dev/null || exit 25
    command -v cas-a9fc-downstream-tool > /dev/null || exit 26
    command -v cas-1c4b-beside-harness-tool > /dev/null || exit 27
    printf '%s\n' "$PATH" > target/selected-path
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#,
    );
    let args = [
        "nextest",
        "run",
        "-p",
        "cas",
        "--lib",
        "-E",
        "test(selected)",
    ]
    .map(str::to_string);
    execute_at(&root, &args, &repo, &cargo)
        .expect("selected tests must not see tools beside host cargo");
    let selected_path = std::fs::read_to_string(repo.join("target/selected-path")).unwrap();
    assert!(
        !selected_path.contains(bin.to_str().unwrap()),
        "{selected_path}"
    );
    assert!(
        passing_test_receipts(&root, &repo, &fixture_head(&repo))[0].split(" [").next().unwrap().ends_with("test(selected) 1")
    );
}

#[cfg(unix)]
#[test]
fn real_rustup_cargo_cannot_restore_host_harness_path_cas_a9fc() {
    let Some(bin) = std::env::var_os("CAS_A9FC_PATH_CHILD") else {
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let original = std::env::var_os("PATH").unwrap_or_default();
        let Some(rustup) = std::env::split_paths(&original)
            .map(|dir| dir.join("rustup")).find(|path| executable(path)) else {
            eprintln!("SKIP real rustup control: rustup is unavailable");
            return;
        };
        let available = Command::new(&rustup).args(["which", "cargo"]).output().unwrap();
        if !available.status.success() {
            eprintln!("SKIP real rustup control: no active toolchain");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for name in ["cargo", "rustc", "rustdoc", "rustup"] {
            std::os::unix::fs::symlink(&rustup, bin.join(name)).unwrap();
        }
        for name in ["cas", "codex", "claude"] {
            fake_cargo(&bin.join(name), "exit 0");
        }
        fake_cargo(&bin.join("cargo-nextest"), r#"for tool in cas codex claude; do
    if command -v "$tool" > /dev/null; then
        printf 'rustup restored host tool: %s\n' "$tool" >&2
        exit 23
    fi
done
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
        let path = std::env::join_paths(
            std::iter::once(bin.clone()).chain(std::env::split_paths(&original)),
        ).unwrap();
        path_test_child("real_rustup_cargo_cannot_restore_host_harness_path_cas_a9fc", &path, &bin);
        return;
    };
    let bin = PathBuf::from(bin);
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CARGO_HOME", bin.parent().unwrap());
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(selected)"].map(str::to_string);
    execute_at(&root, &args, &repo, &bin.join("cargo"))
        .expect("the real rustup proxy must not restore host harness binaries");
    assert!(!passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
}

#[cfg(unix)]
#[test]
fn worker_memory_scope_runs_cargo_with_limit_and_preserves_context() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker with spaces");
    fixture_commit(&repo);
    std::fs::write(root.join("config.toml"), "[factory]\nworker_memory_high_gib = 3\n").unwrap();
    let scope = dir.path().join("scope runner");
    fake_scope(&scope, r#"printf '%s\n' "$@" > target/scope-args
while [ "$1" != -- ]; do shift; done
shift
exec "$@""#);
    let cargo = dir.path().join("cargo stand-in");
    fake_cargo(&cargo, r#"[ "$CARGO_TARGET_DIR" = "$PWD/target" ] || exit 4
[ -z "$RUSTC_WRAPPER" ] || exit 5
if [ -d /proc/self/fd ]; then
    [ -e "/proc/self/fd/$CAS_TARGET_LEASE_FD" ] || exit 6
fi
printf '%s\n' "$@" > target/cargo-args"#);
    execute_at_with_scope(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo, Some(&scope), None).unwrap();
    let scope_args = std::fs::read_to_string(repo.join("target/scope-args")).expect("build must enter a memory-limited scope");
    assert!(scope_args.contains("--user\n--scope\n"), "{scope_args}");
    assert!(scope_args.contains("MemoryHigh=3221225472\n"), "{scope_args}");
    // pin: the external build receives exactly the admitted Cargo argv.
    assert_eq!(std::fs::read_to_string(repo.join("target/cargo-args")).unwrap(), "check\n-p\ncas\n--lib\n");
    assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
}

#[cfg(unix)]
#[test]
fn scratch_root_worker_check_builds_into_relocated_target() {
    const PROBE: &str = "CAS_CFA7_TEMP_PROBE";
    if let Some(expected) = std::env::var_os(PROBE) {
        let expected = PathBuf::from(expected);
        let actual = std::env::temp_dir();
        assert!(actual.starts_with(expected.join("t")), "native temporary HOME must use short scratch: {actual:?}");
        for key in ["TMPDIR", "TMP", "TEMP"] {
            assert_eq!(std::env::var_os(key).as_deref(), Some(actual.as_os_str()), "{key}");
        }
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&actual).unwrap().permissions().mode() & 0o777, 0o700);
        let _socket = std::os::unix::net::UnixListener::bind(actual.join("native-probe.sock")).unwrap();
        for name in ["factory_ops_app_tests::agent_model::session_start_records_native_model_over_launch_default",
            #[cfg(target_os = "linux")]
            "delivery_app_tests::factory_candidate_queue::hung_build_kills_detached_children_releases_locks_and_reports_timeout"] {
            let result = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"]).env_remove(PROBE).output().unwrap();
            // pin: libtest's count proves the named subprocess really ran.
            assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{name} under {actual:?}: {result:?}");
        }
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("observed-tmp"), actual.as_os_str().as_encoded_bytes()).unwrap();
        // Replay an abandoned temporary HOME without copying a multi-GB binary.
        let temporary = tempfile::tempdir().unwrap().keep();
        assert!(temporary.starts_with(&actual));
        std::fs::write(temporary.join("temporary-home-binary"), b"fixture").unwrap();
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let project = base.join("project");
    fixture_commit(&project);
    std::fs::write(project.join(".gitignore"), ".cas/\ntarget/\n").unwrap();
    fixture_commit_as(&project, "ignore factory state");
    let root = crate::store::init_cas_dir(&project).unwrap();
    let repo = root.join("worktrees/worker");
    std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
    git(&project, &["worktree", "add", "-qb", "factory/worker", repo.to_str().unwrap()]).unwrap();
    let head = fixture_head(&repo);
    git(&project, &["remote", "add", "origin", project.to_str().unwrap()]).unwrap();
    git(&project, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
    let scratch_dir = tempfile::Builder::new().prefix("cas").tempdir_in("/tmp").unwrap();
    let scratch = scratch_dir.path().canonicalize().unwrap();
    std::fs::write(
        root.join("config.toml"),
        format!("[factory]\nscratch_root = {:?}\nartifacts_root = {:?}\n", scratch.display().to_string(), base.join("artifacts").display().to_string()),
    )
    .unwrap();
    let ambient = base.join("ambient-temp");
    std::fs::create_dir_all(&ambient).unwrap();
    for key in ["TMPDIR", "TMP", "TEMP"] { env.set(key, &ambient); }
    let expected = scratch
        .join(cas_types::factory_scratch::project_key(&root))
        .join("targets/worker");
    let cargo = dir.path().join("cargo");
    fake_cargo(&cargo, &format!(
        r#"if [ "$1" = check ]; then
    [ "$CARGO_TARGET_DIR" = {:?} ] || exit 4
    [ -f "$CARGO_TARGET_DIR/{}" ] || exit 5
    echo run >> "$CARGO_TARGET_DIR/runs"
else
    export {PROBE}={:?}
    {:?} --exact workflow_app_tests::factory_worker_check::scratch_root_worker_check_builds_into_relocated_target --nocapture || exit 6
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'
fi"#,
        expected.display().to_string(),
        crate::factory_target_cache::owner::MARKER,
        scratch.display().to_string(),
        std::env::current_exe().unwrap().display().to_string(),
    ));
    execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo).unwrap();
    assert_eq!(std::fs::read_to_string(expected.join("runs")).unwrap(), "run\n");
    assert!(!repo.join("target/debug").exists());
    assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
    execute_at(&root, &args, &repo, &cargo).unwrap();
    let worker_tmp = PathBuf::from(std::fs::read_to_string(expected.join("observed-tmp")).unwrap());
    assert!(worker_tmp.starts_with(scratch.join("t")));
    crate::store::open_task_store(&root).unwrap()
        .add(&crate::types::Task::new("cas-temp-proof".into(), "temp proof".into())).unwrap();
    execute_verifier_at(&root, "cas-temp-proof", None, &head, &args, &project, &cargo, None).unwrap();
    let review = scratch.join(cas_types::factory_scratch::project_key(&root))
        .join("verify/cas-temp-proof").join(format!("walk-{head}/repo/target/observed-tmp"));
    let review_tmp = PathBuf::from(std::fs::read_to_string(review).unwrap());
    assert!(review_tmp.starts_with(scratch.join("t")), "verifier uses managed short scratch too");
    assert_ne!(review_tmp, worker_tmp, "reviewer and worker temporaries stay isolated");
    let mut retired = crate::types::Agent::new("retired".into(), "worker".into());
    retired.metadata.insert("clone_path".into(), repo.to_str().unwrap().into());
    let marker = worker_tmp.join(".cas-owner.json");
    let owner = std::fs::read(&marker).unwrap();
    std::fs::write(&marker, b"{}").unwrap();
    assert!(crate::factory_target_cache::retirement::retire_worker_with_snapshot(&root, &retired, &[]).is_err());
    assert!(worker_tmp.exists() && expected.exists(), "foreign ownership retains both roots");
    std::fs::write(&marker, owner).unwrap();
    assert!(crate::factory_target_cache::retirement::retire_worker_with_snapshot(&root, &retired, &[]).unwrap());
    assert!(!expected.exists(), "GC reclaims retired target");
    assert!(!worker_tmp.exists(), "GC reclaims short temporary HOME");
    assert!(review_tmp.exists(), "another lane's temporaries remain intact");
    assert!(repo.join(".git").is_file(), "retirement retains worker source");
    assert_eq!(std::env::var_os("TMPDIR").unwrap(), ambient.as_os_str(), "parent environment stays unchanged");
}

#[cfg(unix)]
#[test]
fn worker_memory_scope_falls_back_without_a_user_session_or_systemd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let rejected = dir.path().join("no-user-session");
    fake_cargo(&rejected, "exit 1");
    let missing = dir.path().join("missing-systemd-run");
    let cargo = dir.path().join("cargo");
    fake_cargo(&cargo, "echo run >> target/runs");
    for (name, runner) in [("no-session", Some(rejected.as_path())), ("missing", Some(missing.as_path())), ("other-platform", None)] {
        let repo = root.join("worktrees").join(name);
        fixture_commit(&repo);
        execute_at_with_scope(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo, runner, None).unwrap();
        // pin: unavailable scopes must execute the external build once.
        assert_eq!(std::fs::read_to_string(repo.join("target/runs")).unwrap().lines().count(), 1, "fallback must execute Cargo once: {name}");
        assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some(), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn worker_memory_scope_does_not_retry_a_failed_build_unscoped() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let scope = dir.path().join("scope");
    fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
    let cargo = dir.path().join("cargo");
    fake_cargo(&cargo, "echo run >> target/runs\nexit 7");
    let error = execute_at_with_scope(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo, Some(&scope), None).unwrap_err();
    assert!(error.to_string().contains("FAIL"), "{error}");
    assert_eq!(std::fs::read_to_string(repo.join("target/runs")).unwrap().lines().count(), 1);
    assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn worker_memory_scope_keeps_targeted_test_receipts_and_lease() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let _reserved_fds: Vec<_> = (0..16).map(|_| std::fs::File::open("/dev/null").unwrap()).collect();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let scope = dir.path().join("scope");
    fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
    let cargo = dir.path().join("cargo");
    fake_cargo(&cargo, r#"[ "$1" = nextest ] || exit 3
[ -e "/proc/self/fd/$CAS_TARGET_LEASE_FD" ] || exit 4
[ -n "$CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER" ] || exit 5
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'"#);
    let args = ["nextest", "run", "-p", "cas", "-E", "test(worker)"].map(str::to_string);
    execute_at_with_scope(&root, &args, &repo, &cargo, Some(&scope), None).unwrap();
    let receipts = passing_test_receipts(&root, &repo, &fixture_head(&repo));
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0].split(" [").next().unwrap().ends_with("test(worker) 2"), "{receipts:?}");
    assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn capped_check_then_test_excludes_compiler_cache_and_keeps_target_lease_cas_4b15() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    // A Cargo stand-in observes the effective wrapper settings and the
    // real inherited lock. It can invoke a cache stand-in, but must not.
    let cache = dir.path().join("cache with spaces/sccache");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fake_cargo(&cache, "touch target/cache-was-invoked");
    env.set("CARGO_BUILD_RUSTC_WRAPPER", &cache);
    env.set("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER", &cache);
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, r#"python3 - <<'PY'
import json, os, subprocess
from pathlib import Path
repo = Path.cwd()
record, = [json.loads(p.read_text()) for p in (repo.parent.parent / 'worker-target-owners').glob('*.json')
           if json.loads(p.read_text())['worktree'] == str(repo)]
assert record['active'], 'Cargo must run under target ownership'
fds = []
for fd in os.listdir('/proc/self/fd'):
    try:
        stat = os.fstat(int(fd))
        fds.append((stat.st_dev, stat.st_ino))
    except OSError:
        pass
assert (record['lease_dev'], record['lease_ino']) in fds, 'real builders must still inherit the lease'
for key in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER'):
    wrapper = os.environ.get(key, os.environ.get('CARGO_BUILD_' + key, ''))
    if wrapper:
        subprocess.run([wrapper], check=True)
(repo / 'target/observed').write_text('owned')
PY
if [ "$1" = nextest ]; then
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'
fi"#);
    for direct in [true, false] {
        let repo = root.join(format!("worktrees/worker-{direct}"));
        fixture_commit(&repo);
        for key in ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"] {
            if direct { env.set(key, &cache); } else { env.remove(key); }
        }
        execute_at(&root, &["-p".into(), "cas".into(), "--tests".into()], &repo, &fake).unwrap();
        let test_args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
        execute_at(&root, &test_args, &repo, &fake).unwrap();
        assert!(!repo.join("target/cache-was-invoked").exists(), "capped Cargo must not invoke a compiler cache (direct={direct})");
        assert_eq!(std::fs::read_to_string(repo.join("target/observed")).unwrap(), "owned");
        assert_eq!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).len(), 1);
        assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
        assert_eq!(std::env::var_os("CARGO_BUILD_RUSTC_WRAPPER").unwrap(), cache.as_os_str(), "parent cache configuration is unchanged");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failing_sccache_env_dump_reaches_no_log_or_pane() {
    const NAME: &str = "workflow_app_tests::factory_worker_check::failing_sccache_env_dump_reaches_no_log_or_pane";
    const CHILD: &str = "CAS_WORKER_SECRET_DUMP_FIXTURE";
    let test_args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_owned);
    if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
        let repo = std::env::current_dir().unwrap();
        for args in [&["-p", "cas", "--lib"].map(str::to_owned)[..], &test_args] {
            execute_at(&root, args, &repo, &root.join("cargo")).unwrap_err();
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    // Only a slotted target builds through sccache.
    crate::factory_target_cache::owner::assign_slot(&root, &repo, None).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    // The incident: sccache fails and prints the environment it was given.
    fake_cargo(&bin.join("sccache"), "env >&2\nexit 2");
    fake_cargo(&bin.join("rustc"), "exit 0");
    // Stripping cannot reach a value the caller's environment never held, such
    // as one a test reads from a file, so the captured log also redacts.
    fake_cargo(&root.join("cargo"), r#""$RUSTC_WRAPPER" rustc
[ "$1" = nextest ] || exit 101
printf 'A_API_KEY="unstripped-1 x" ("B_SLACK_TOKEN_C", "unstripped-2") {"D_SECRET": "unstripped-3"}\n'
printf 'E_VERCEL_BYPASS=unstri'; sleep 0.3; printf 'pped-4\npostgres://owner:unstripped-5@db/app\n'
printf 'F_PASSWORD=pass unstripped-6,"unstripped-7" [unstripped-8]\n'
exit 101"#);
    let path = std::env::join_paths(std::iter::once(bin)
        .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", NAME, "--nocapture"]).current_dir(&repo)
        .env(CHILD, &root).env("PATH", path).env("PLAIN_SETTING", "kept-setting")
        .env("CAS_FACTORY_BUILD_GUARD", "off").env("CAS_FACTORY_DISABLE_TARGET_SEED", "1")
        .env_remove("CAS_FACTORY_DISABLE_SCCACHE");
    for key in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "NEON_API_KEY", "VERCEL_AUTOMATION_BYPASS_SECRET", "SLACK_PROXY_TOKEN",
        "MECHA_SLACK_TOKEN_CASSY_PROXY", "VIOLET_VERCEL_BYPASS"] {
        command.env(key, "seeded-secret");
    }
    // Neither name says secret; the values do.
    command.env("DATABASE_URL", "postgres://owner:seeded-secret@db/app")
        .env("DEPLOY_LOGIN", concat!("gh", "p_seeded-secret-0123456789"));
    let output = command.output().unwrap();
    let pane = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{pane}");
    let log = pane.lines().find_map(|line| line.strip_prefix("Selected test log: ")).unwrap();
    let log = std::fs::read_to_string(log).unwrap();
    // The check and the test each reach the failing sccache.
    assert_eq!(pane.matches("PLAIN_SETTING=kept-setting").count(), 2, "{pane}");
    assert!(log.contains("PLAIN_SETTING=kept-setting") && log.contains("E_VERCEL_BYPASS=<redacted>"), "{log}");
    for leak in ["seeded-secret", "unstripped-", "pped-4"] {
        assert!(!pane.contains(leak) && !log.contains(leak), "{leak} leaked: {pane}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn leaked_test_child_does_not_lock_the_worktree_out_cas_4ad0() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let variable = crate::factory_target_cache::owner::host_runner_env().unwrap();
    env.set(&variable, "/inherited/outer-test-runner");
    let fake = dir.path().join("fake-cargo");
    fake_cargo(
        &fake,
        &format!(
            r#"if [ "$1" != nextest ]; then
    [ -z "${{{variable}:-}}" ] || {{ echo 'check must not set a test runner' >&2; exit 3; }}
    exit 0
fi
# The "test binary": runs through the runner, must not see the lease, leaks a child.
"${{{variable}}}" python3 - <<'PY'
import json, os, subprocess
from pathlib import Path
repo = Path.cwd()
record, = [json.loads(p.read_text()) for p in (repo.parent.parent / 'worker-target-owners').glob('*.json')
           if json.loads(p.read_text())['worktree'] == str(repo)]
held = []
for fd in os.listdir('/proc/self/fd'):
    try:
        stat = os.fstat(int(fd))
    except OSError:
        continue
    if (stat.st_dev, stat.st_ino) == (record['lease_dev'], record['lease_ino']):
        held.append(fd)
assert not held, f'test binary inherited the lease on fd {{held}}'
leak = subprocess.Popen(['sleep', '30'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL, start_new_session=True)
(repo / 'target/leaked-pid').write_text(str(leak.pid))
PY
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped
'"#
        ),
    );
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &fake).unwrap();
    let test_args =
        ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
    execute_at(&root, &test_args, &repo, &fake).unwrap();
    let leaked: i32 = std::fs::read_to_string(repo.join("target/leaked-pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only probes the leaked child this test caused.
    let alive = unsafe { libc::kill(leaked, 0) } == 0;
    let free = crate::factory_target_cache::owner::for_retirement(&root, &repo);
    // SAFETY: kill only the leaked child this test caused.
    unsafe { libc::kill(leaked, libc::SIGKILL) };
    assert!(alive, "the leaked child outlives the run");
    assert!(
        free.is_ok_and(|lease| lease.is_some()),
        "a leaked test child must not hold the worktree's target lease"
    );
}

#[cfg(unix)]
#[test]
fn managed_review_test_does_not_inherit_host_runner_cas_edeb() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let variable = crate::factory_target_cache::owner::host_runner_env().unwrap();
    env.set(&variable, "/inherited/outer-test-runner");

    let dir = tempfile::tempdir().unwrap();
    // Match production admission's canonical paths, including macOS's
    // /var -> /private/var temporary-directory alias.
    let repo = dir.path().canonicalize().unwrap().join("project");
    fixture_commit(&repo);
    let head = fixture_head(&repo);
    let root = repo.join(".cas");
    crate::store::init_cas_dir(&repo).unwrap();
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&crate::types::Task::new("cas-proof".into(), "proof".into()))
        .unwrap();
    let checkout =
        crate::factory_review_scratch::create(&root, &repo, "cas-proof", None, &head).unwrap();
    let alias = dir.path().join("cas-alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    for cas_root in [&root, &alias] {
        assert!(
            crate::factory_target_cache::owner::acquire(cas_root, &checkout.path)
                .unwrap()
                .is_none(),
            "managed review checkouts do not own worker target leases: {}",
            cas_root.display()
        );
    }

    let fake = dir.path().join("fake-cargo");
    fake_cargo(
        &fake,
        &format!(
            r#"[ "$1" = nextest ] || exit 2
[ -z "${{{variable}:-}}" ] || {{ echo 'test command inherited host runner' >&2; exit 3; }}
python3 -c 'import os, sys; sys.exit(0 if not os.environ.get("{variable}") else 4)'
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#
        ),
    );
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"]
        .map(str::to_string);
    execute_at_with_scope(&root, &args, &checkout.path, &fake, None, None).unwrap();
}

#[cfg(unix)]
#[test]
fn cas_c0ec_documented_redirect_passes_clean_gate_without_compilation() {
    use cas_core::hooks::types::HookInput;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    std::fs::create_dir_all(repo.join("target")).unwrap();
    git(&repo, &["init", "-q"]).unwrap();
    std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
    std::fs::write(repo.join("source.rs"), "// committed fixture\n").unwrap();
    git(&repo, &["add", "."]).unwrap();
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    )
    .unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_FACTORY_BUILD_GUARD", "off"),
        ("CAS_HOOK_HARNESS", "claude"),
        ("CAS_CLONE_PATH", repo.to_str().unwrap()),
    ]);
    let request = HookInput {
        session_id: "worker-log-fixture".into(),
        cwd: repo.to_string_lossy().into_owned(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(
            serde_json::json!({"command": "cargo check -p cas --tests > target/worker-check.log 2>&1 &"}),
        ),
        agent_role: Some("worker".into()),
        ..Default::default()
    };
    let decision = |request: &HookInput| {
        let output = crate::hooks::handlers::handle_pre_tool_use(request, Some(&root)).unwrap();
        serde_json::to_value(output).unwrap().pointer("/hookSpecificOutput/permissionDecision").and_then(|value| value.as_str()).map(str::to_string)
    };
    assert_eq!(decision(&request).as_deref(), Some("deny"));
    for command in [
        "cas factory worker-check --cas-root \"$CAS_ROOT\" -- -p cas --tests",
        "cas factory worker-check --cas-root \"$CAS_ROOT\" -- nextest run -p cas --lib -E 'test(worker)'",
    ] {
        let mut runner = request.clone();
        runner.tool_input = Some(serde_json::json!({"command": command}));
        assert_ne!(decision(&runner).as_deref(), Some("deny"), "{command}");
    }
    let head = fixture_head(&repo);
    assert_eq!(clean_head(&repo).unwrap(), head);
    let fake = dir.path().join("fake-cargo");
    std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let args = vec!["-p".into(), "cas".into(), "--tests".into()];
    execute_at(&root, &args, &repo, &fake).unwrap();
    assert!(passing_receipt(&root, &repo, &head).is_some());
    let canonical = repo.canonicalize().unwrap();
    execute_at(&root, &["-p", "cas", "--lib"].map(str::to_string), &repo, &fake).unwrap();
    let checks = passing_receipt(&root, &repo, &head).unwrap();
    assert!(checks.contains("packages=cas target=--tests") && checks.contains("packages=cas target=--lib"), "{checks}");
    std::fs::remove_file(check_receipt_path(&root, &canonical, &head, false, None, Some((&["cas".to_owned()], "--lib")))).unwrap();
    let default_path = check_receipt_path(&root, &canonical, &head, false, None, Some((&["cas".to_owned()], "--tests")));
    let default_bytes = std::fs::read(&default_path).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&default_bytes).unwrap();
    legacy.as_object_mut().unwrap().remove("no_default_features");
    std::fs::write(&default_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(passing_receipt(&root, &repo, &head).is_some());
    std::fs::write(&default_path, &default_bytes).unwrap();
    let no_default = ["-p", "cas", "--lib", "--no-default-features"].map(str::to_string);
    fake_cargo(&fake, "printf '%s\\n' \"$@\" > target/forwarded-check; exit 0");
    for harness in ["claude", "codex"] {
        env.set("CAS_HOOK_HARNESS", harness);
        let mut request = request.clone();
        request.tool_input = Some(serde_json::json!({
            "command":"cargo check -p cas --lib --no-default-features > target/no-default.log 2>&1 &"
        }));
        assert_eq!(decision(&request).as_deref(), Some("deny"), "{harness}");
        execute_at(&root, &no_default, &repo, &fake).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("target/forwarded-check")).unwrap().lines().collect::<Vec<_>>(),
            ["check", "-p", "cas", "--lib", "--no-default-features"]);
        assert_eq!(std::fs::read(&default_path).unwrap(), default_bytes);
        let records: Vec<serde_json::Value> = std::fs::read_dir(default_path.parent().unwrap()).unwrap()
            .flatten().filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok()).collect();
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|record| record["no_default_features"] == false));
        assert!(records.iter().any(|record| record["no_default_features"] == true));
        assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 2);
        assert!(passing_test_packages(&root, &repo, &head).is_empty());
        let mut mislabeled: serde_json::Value = serde_json::from_slice(&default_bytes).unwrap();
        mislabeled["no_default_features"] = true.into();
        std::fs::write(&default_path, serde_json::to_vec(&mislabeled).unwrap()).unwrap();
        assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 1);
        std::fs::write(&default_path, &default_bytes).unwrap();
        // The exact reader used by close also accepts the explicitly
        // identified non-default proof alone, without relabelling it.
        std::fs::remove_file(&default_path).unwrap();
        assert!(passing_receipt(&root, &repo, &head).is_some());
        std::fs::write(&default_path, &default_bytes).unwrap();
    }
    for command in [
        "cargo check -p cas --tests --no-default-features",
        "cargo check -p cas --lib --no-default-features --no-default-features",
        "cargo check -p cas --lib --no-default-features --features mcp-proxy",
        "cargo check -p cas --lib --no-default-features --all-features",
        "cargo check -p cas --lib --no-default-features --workspace",
        "cargo check -p cas --lib --no-default-features --config build.jobs=64",
        "CARGO_BUILD_JOBS=64 cargo check -p cas --lib --no-default-features",
        "CAS_AGENT_ROLE=supervisor cargo check -p cas --lib --no-default-features",
    ] {
        let mut denied = request.clone();
        denied.tool_input = Some(serde_json::json!({"command":command}));
        let output = crate::hooks::handlers::handle_pre_tool_use(&denied, Some(&root)).unwrap();
        assert_eq!(serde_json::to_value(output).unwrap().pointer("/hookSpecificOutput/permissionDecision").and_then(|value| value.as_str()),
            Some("deny"), "{command}");
        assert!(!allowed_args(&command.split_whitespace().skip(2).map(str::to_string).collect::<Vec<_>>()));
    }
    // A failed no-default retry invalidates only that configuration.
    fake_cargo(&fake, "exit 1");
    assert!(execute_at(&root, &no_default, &repo, &fake).is_err());
    assert_eq!(std::fs::read(&default_path).unwrap(), default_bytes);
    assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 1);
    for path in ["untracked.rs", "source.rs"] {
        std::fs::write(repo.join(path), "// dirt\n").unwrap();
        let _ = execute_at(&root, &args, &repo, &fake)
                .unwrap_err()
                .to_string();
        if path == "untracked.rs" {
            std::fs::remove_file(repo.join(path)).unwrap();
        }
    }
}

fn passing_test_identities(
    root: &Path,
    repo: &Path,
    head: &str,
) -> Vec<(String, String, String, u64)> {
    passing_test_records(root, repo, head, None).0
        .into_iter()
        .map(|(head, package, test)| (head, package.expect("fixture records a Rust package"), test.filter, test.count))
        .collect()
}

#[cfg(unix)]
fn fake_scope(path: &Path, body: &str) {
    fake_cargo(path, &format!(
        "if [ \"$1\" = --version ]; then printf 'systemd 259\\n'; exit 0; fi\n{body}"
    ));
}

#[cfg(unix)]
#[test]
fn runner_leaves_zig_discovery_to_the_build_script() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fixture_commit(&source);
    std::fs::write(source.join(".gitignore"), ".cas/\n.context/\ntarget/\n").unwrap();
    let consumer = source.join("crates/ghostty_vt_sys/build.rs");
    std::fs::create_dir_all(consumer.parent().unwrap()).unwrap();
    std::fs::write(consumer, "// Zig consumer").unwrap();
    git(&source, &["add", "."]).unwrap();
    git(
        &source,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "consumer",
        ],
    )
    .unwrap();
    let root = source.join(".cas");
    let repo = root.join("worktrees/preview");
    std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
    git(
        &source,
        &[
            "worktree",
            "add",
            "--detach",
            repo.to_str().unwrap(),
            "HEAD",
        ],
    )
    .unwrap();
    assert!(!repo.join(".context/zig/zig").exists());
    // Preserve the tools needed by Git and the zero-test guard, including
    // Python for nextest discovery; keep Zig absent from this PATH.
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let host_path = std::env::var_os("PATH").unwrap();
    for tool in ["git", "bash", "python3", "rm", "mktemp", "tee", "sed", "grep", "awk"] {
        let path = std::env::split_paths(&host_path)
            .map(|dir| dir.join(tool))
            .find(|path| executable(path))
            .unwrap();
        std::os::unix::fs::symlink(path, bin.join(tool)).unwrap();
    }
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_FACTORY_BUILD_GUARD", "off"),
        ("ZIG", ""),
        ("PATH", bin.to_str().unwrap()),
    ]);
    let fake = dir.path().join("fake-cargo");
    fake_cargo(
        &fake,
        r#"[ -z "${ZIG:-}" ] || exit 9
printf 'called\n' >> "$PWD/target/called"
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#,
    );
    std::fs::create_dir(repo.join("target")).unwrap();
    let args = vec!["-p".into(), "cas".into(), "--lib".into()];
    execute_at(&root, &args, &repo, &fake).unwrap();
    let test_args = vec![
        "nextest".into(),
        "run".into(),
        "-p".into(),
        "cas".into(),
        "--lib".into(),
        "-E".into(),
        "test(worker)".into(),
    ];
    execute_at(&root, &test_args, &repo, &fake).unwrap();
    let head = fixture_head(&repo);
    assert!(passing_receipt(&root, &repo, &head).is_some());
    assert_eq!(
        std::fs::read_to_string(repo.join("target/called")).unwrap(),
        "called\ncalled\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn private_runner_records_ownership_before_fake_build_and_inherits_lease_cas_f96d() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("CAS_FACTORY_BUILD_GUARD", "off"), ("CAS_FACTORY_DISABLE_TARGET_SEED", "1"),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, r#"python3 - <<'PY'
import json, os
from pathlib import Path
repo = Path.cwd()
records = [json.loads(p.read_text()) for p in (repo.parent.parent / 'worker-target-owners').glob('*.json')]
record, = [r for r in records if r['worktree'] == str(repo)]
assert record['active'] and record['start'] > 0
assert [p.name for p in (repo / 'target').iterdir()] == ['.cas-worker-target-owner'], 'provenance must precede data'
inherited = []
for fd in os.listdir('/proc/self/fd'):
    try:
        stat = os.fstat(int(fd))
        inherited.append((stat.st_dev, stat.st_ino))
    except OSError:
        pass
assert (record['lease_dev'], record['lease_ino']) in inherited, 'output lease must reach real command'
(repo / 'target' / 'build-observed').write_text('lease protected')
PY"#);
    execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &fake).unwrap();
    assert_eq!(std::fs::read_to_string(repo.join("target/build-observed")).unwrap(), "lease protected");
    assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
    assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
}

#[cfg(unix)]
#[test]
fn runner_discards_legacy_shared_fingerprints_cas_a7cf() {
    use std::os::unix::fs::MetadataExt;

    let _env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let snapshot = dir.path().join("snapshot");
    std::fs::create_dir(&snapshot).unwrap();
    let source = snapshot.join("invoked.timestamp");
    std::fs::write(&source, b"another lane's freshness").unwrap();
    for profile in ["debug", "aarch64-apple-darwin/debug"] {
        let shared = repo
            .join("target")
            .join(profile)
            .join(".fingerprint/cas-types-abc");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::hard_link(&source, shared.join("invoked.timestamp")).unwrap();
        // Even records Cargo already replaced privately are suspect when
        // this unit still has a shared invocation timestamp.
        std::fs::write(shared.join("lib-cas_types"), b"possibly poisoned").unwrap();
    }
    let private = repo.join("target/debug/.fingerprint/warm-abc/lib-warm");
    std::fs::create_dir_all(private.parent().unwrap()).unwrap();
    std::fs::write(&private, b"private freshness").unwrap();
    let artifact = repo.join("target/debug/deps/libwarm.rmeta");
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::hard_link(&source, &artifact).unwrap();
    let fake = dir.path().join("fake-cargo");
    fake_cargo(
        &fake,
        r#"
[ ! -e target/debug/.fingerprint/cas-types-abc ] || exit 3
[ ! -e target/aarch64-apple-darwin/debug/.fingerprint/cas-types-abc ] || exit 4
[ -f target/debug/.fingerprint/warm-abc/lib-warm ] || exit 5
[ -f target/debug/deps/libwarm.rmeta ] || exit 6
"#,
    );
    let args = vec!["-p".into(), "cas".into(), "--lib".into()];
    execute_at(&root, &args, &repo, &fake).unwrap();
    execute_at(&root, &args, &repo, &fake).unwrap();
    assert_eq!(std::fs::read(&private).unwrap(), b"private freshness");
    assert_eq!(std::fs::read(&source).unwrap(), b"another lane's freshness");
    assert_eq!(
        std::fs::metadata(&artifact).unwrap().ino(),
        std::fs::metadata(&source).unwrap().ino()
    );
    assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
}

#[cfg(unix)]
#[test]
fn isolated_home_prefix_reaches_capped_test_child_gh1694() {
    let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    env.set("CAS_SESSION_ID", "worker-home-fixture");
    env.set("CAS_AGENT_ID", "worker-home-id");
    env.set("CAS_AGENT_NAME", "worker-home");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_SUPERVISOR_NAME", "supervisor-home");
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", &repo);
    env.set("CAS_FACTORY_SESSION", "factory-home-fixture");
    env.set("CAS_HOOK_HARNESS", "claude");
    env.set("GIT_AUTHOR_NAME", "inherited author");
    env.set("GIT_AUTHOR_EMAIL", "author@example.invalid");
    let inherited_home = std::env::var_os("HOME");
    let home = dir.path().join("isolated cargo home");
    std::fs::create_dir(&home).unwrap();
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, &format!(r#"set -e
python3 - <<'PYENV'
import os
from pathlib import Path
assert os.environ.get('HOME') == {home:?}
assert os.environ.get('CARGO_HOME') == '/fixture/cargo'
assert os.environ.get('RUSTUP_HOME') == '/fixture/rustup'
assert os.environ.get('GIT_CONFIG_GLOBAL') == '/dev/null'
assert os.environ.get('CI') == 'true'
assert not os.environ.get('GIT_AUTHOR_NAME')
assert not os.environ.get('GIT_AUTHOR_EMAIL')
identity = {{
    'CAS_SESSION_ID', 'CAS_AGENT_ID', 'CAS_AGENT_NAME', 'CAS_AGENT_ROLE',
    'CAS_SUPERVISOR_NAME', 'CAS_ROOT', 'CAS_CLONE_PATH',
}}
inherited_identity = [key for key in os.environ if key in identity or key.startswith('CAS_FACTORY_')]
assert not inherited_identity, inherited_identity
assert os.environ.get('CAS_WORKER_NEXTEST_DISCOVERY_TIMEOUT_SECS') == '120'
assert os.environ.get('CARGO_TARGET_DIR') == str(Path.cwd() / 'target')
(Path.cwd() / 'target' / 'isolated-home-observed').write_text('done')
PYENV
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'
"#, home=home.to_str().unwrap()));
    let scope = dir.path().join("scope");
    fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
    let cargo_args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
    let test_env: Vec<String> = [
        format!("HOME={}", home.display()), "CARGO_HOME=/fixture/cargo".into(), "RUSTUP_HOME=/fixture/rustup".into(),
        "GIT_CONFIG_GLOBAL=/dev/null".into(), "CI=true".into(), "-GIT_AUTHOR_NAME".into(), "GIT_AUTHOR_EMAIL=".into(),
    ].into();
    let detached = detached_runner_command_with_run(Path::new("cas"), &root, &cargo_args, None, None, &test_env);
    let detached_args = detached.get_args().collect::<Vec<_>>();
    for spec in &test_env {
        assert!(detached_args.windows(2).any(|pair| pair == [std::ffi::OsStr::new("--test-env"), std::ffi::OsStr::new(spec)]));
    }
    for scope in [None, Some(scope.as_path())] {
        execute_at_with_scope_and_environment(&root, &cargo_args, &repo, &fake, scope, None, &test_env).unwrap();
    }
    assert!(repo.join("target/isolated-home-observed").is_file());
    assert_eq!(std::env::var_os("HOME"), inherited_home);
    assert_eq!(std::env::var("CAS_SESSION_ID").unwrap(), "worker-home-fixture");
    assert_eq!(std::env::var("CAS_FACTORY_SESSION").unwrap(), "factory-home-fixture");
    assert_eq!(std::env::var("GIT_AUTHOR_NAME").unwrap(), "inherited author");
    let head = fixture_head(&repo);
    assert_eq!(passing_test_identities(&root, &repo, &head),
        [(head, "cas".into(), "test(worker)".into(), 1)]);
    let named = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
    for spec in ["CAS_SESSION_ID=other", "-CAS_SESSION_ID", "CAS_AGENT_ROLE=supervisor",
        "CARGO_BUILD_JOBS=64", "CARGO_TARGET_DIR=/tmp", "PATH=/tmp", "RUSTC=/tmp/rustc"] {
        assert!(execute_at_with_scope_and_environment(&root, &named, &repo, &fake, None, None, &[spec.into()]).is_err());
    }
    for command in [
        "CAS_SESSION_ID=other cargo nextest run -p cas --lib -E 'test(worker)'",
        "env -u CAS_SESSION_ID cargo nextest run -p cas --lib -E 'test(worker)'",
        "CARGO_TARGET_DIR=/tmp cargo nextest run -p cas --lib -E 'test(worker)'",
        "HOME=/tmp cargo nextest run -p cas --lib -E 'all()'",
        "HOME=/tmp cargo nextest run -p cas --lib --full -E 'test(worker)'",
        "HOME=/tmp cargo check -p cas --lib",
    ] {
        let request = cas_core::hooks::types::HookInput {
            cwd: repo.display().to_string(), hook_event_name: "PreToolUse".into(),
            tool_name: Some("Bash".into()), agent_role: Some("worker".into()),
            tool_input: Some(serde_json::json!({"command": command})), ..Default::default()
        };
        let output = crate::hooks::handlers::handle_pre_tool_use(&request, Some(&root)).unwrap();
        assert_eq!(serde_json::to_value(output).unwrap().pointer("/hookSpecificOutput/permissionDecision").and_then(|value| value.as_str()), Some("deny"));
    }
}

#[cfg(unix)]
#[test]
fn targeted_runner_guards_counts_dirty_trees_and_failed_retries() {
    let mut env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let fake = dir.path().join("fake-cargo");
    fake_cargo(
        &fake,
        r#"[ "$CARGO_TARGET_DIR" = "$PWD/target" ] || exit 3
[ "$1 $2 $3 $4 $5 $6" = 'nextest run -p cas --lib -E' ] || exit 4
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'"#,
    );
    let args = vec![
        "nextest".into(),
        "run".into(),
        "-p".into(),
        "cas".into(),
        "-E".into(),
        "test(worker)".into(),
    ];
    let head = fixture_head(&repo);
    // The capped runner, after the runtime has already inherited provider
    // credentials.
    let xdg = dir.path().join("private-xdg");
    std::fs::create_dir(&xdg).unwrap();
    for key in ISOLATED_TEST_CREDENTIALS { env.set(key, "fixture-provider-sentinel"); }
    env.set("XDG_CONFIG_HOME", dir.path().join("inherited-xdg"));
    env.set("CAS_SESSION_ID", "worker-env-fixture");
    env.set("CAS_CLONE_PATH", &repo);
    env.set("CAS_HOOK_HARNESS", "claude");
    let cargo_args = args.clone();
    let isolated_test_env = Some(xdg.clone());
    let detached = detached_runner_command(Path::new("cas"), &root, &cargo_args, isolated_test_env.as_deref());
    let detached_args = detached.get_args().collect::<Vec<_>>();
    assert!(detached_args.windows(2).any(|pair| pair == [std::ffi::OsStr::new("--isolated-test-env"), xdg.as_os_str()]));
    fake_cargo(&fake, &format!(r#"set -e
python3 - <<'PYENV'
import os
from pathlib import Path
for key in ['NEON_API_KEY', 'NEON_TOKEN', 'VERCEL_TOKEN', 'VERCEL_API_TOKEN']:
    assert key not in os.environ, key + ' leaked into test child'
assert os.environ.get('XDG_CONFIG_HOME') == {xdg:?}, 'private config directory lost'
assert os.environ.get('CARGO_TARGET_DIR') == str(Path.cwd() / 'target'), 'private target lost'
assert os.environ.get('CAS_WORKER_NEXTEST_DISCOVERY_TIMEOUT_SECS') == '120', 'discovery bound lost'
(Path.cwd() / 'target' / 'environment-observed').write_text('credential-free private config')
PYENV
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'
"#, xdg=xdg.to_str().unwrap()));
    let scope = dir.path().join("scope");
    fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
    for scope in [None, Some(scope.as_path())] {
        execute_at_with_scope(&root, &cargo_args, &repo, &fake, scope, isolated_test_env.as_deref()).unwrap();
    }
    assert!(repo.join("target/environment-observed").is_file(), "environment-checking child must execute");
    for key in ISOLATED_TEST_CREDENTIALS { assert!(std::env::var_os(key).is_some(), "parent {key} changed"); }
    assert_eq!(std::env::var_os("XDG_CONFIG_HOME"), Some(dir.path().join("inherited-xdg").into_os_string()));
    assert_eq!(std::env::var("CAS_SESSION_ID").as_deref(), Ok("worker-env-fixture"));
    fake_cargo(&fake, "printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\\n'");
    assert_eq!(
        passing_test_identities(&root, &repo, &head),
        [(head.clone(), "cas".into(), "test(worker)".into(), 2)]
    );
    assert!(passing_receipt(&root, &repo, &head).is_none());
    assert!(passing_test_receipts(&root, &repo, &"b".repeat(40)).is_empty());
    assert!(passing_test_receipts(&root, root.as_path(), &head).is_empty());
    let mut other = args.clone();
    other[5] = "test(other)".into();
    execute_at(&root, &other, &repo, &fake).unwrap();
    assert_eq!(passing_test_receipts(&root, &repo, &head).len(), 2);
    assert_eq!(passing_test_packages(&root, &repo, &head), ["cas"]);
    assert!(passing_test_packages(&root, &repo, &"b".repeat(40)).is_empty());
    fake_cargo(
        &fake,
        "printf '     Summary [ 0.01s] 0 tests run: 0 passed, 2 skipped\\n'",
    );
    assert!(execute_at(&root, &args, &repo, &fake).is_err());
    assert_eq!(
        passing_test_identities(&root, &repo, &head),
        [(head.clone(), "cas".into(), "test(other)".into(), 2)]
    );
    fake_cargo(&fake, "printf 'no summary\\n'");
    assert!(execute_at(&root, &args, &repo, &fake).is_err());
    fake_cargo(
        &fake,
        "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\\n'\nexit 12",
    );
    assert!(execute_at(&root, &args, &repo, &fake).is_err());
    std::fs::write(repo.join("dirty.rs"), "// dirty").unwrap();
    let _ = execute_at(&root, &args, &repo, &fake)
            .unwrap_err()
            .to_string();
    assert!(execute_at(&root, &args, dir.path(), &fake).is_err());
    std::fs::remove_file(repo.join("dirty.rs")).unwrap();
    fake_cargo(
        &fake,
        "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\\n'\nprintf dirty > changed.rs",
    );
    assert!(execute_at(&root, &args, &repo, &fake).is_err());
    assert_eq!(passing_test_receipts(&root, &repo, &head).len(), 1);
}

#[cfg(unix)]
#[test]
fn unignored_target_stays_legacy_clean_without_shared_git_mutation_cas_f96d() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off"), ("CAS_FACTORY_DISABLE_TARGET_SEED", "1")]);
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fixture_commit(&source);
    std::fs::write(source.join(".gitignore"), "").unwrap();
    git(&source, &["add", ".gitignore"]).unwrap();
    git(&source, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "unignored output"]).unwrap();
    let root = dir.path().join(".cas");
    let worker = root.join("worktrees/worker");
    git(&source, &["worktree", "add", "-q", "--detach", worker.to_str().unwrap()]).unwrap();
    let config = std::fs::read(source.join(".git/config")).unwrap();
    let exclude = std::fs::read(source.join(".git/info/exclude")).unwrap();
    assert!(crate::factory_target_cache::owner::acquire(&root, &worker).unwrap().is_none());
    assert!(!worker.join("target").exists(), "legacy fallback places no marker");
    assert!(!root.join("worker-target-owners").exists());
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &worker, &fake).unwrap();
    assert!(passing_receipt(&root, &worker, &fixture_head(&worker)).is_some());
    assert!(git(&worker, &["status", "--porcelain", "--untracked-files=all"]).unwrap().is_empty());
    assert_eq!(std::fs::read(source.join(".git/config")).unwrap(), config);
    assert_eq!(std::fs::read(source.join(".git/info/exclude")).unwrap(), exclude);
}

#[cfg(unix)]
#[test]
fn runner_checks_clean_commit_and_invalidates_failed_retry() {
    use std::os::unix::fs::PermissionsExt;
    let _env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]).unwrap();
    std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
    git(&repo, &["add", ".gitignore"]).unwrap();
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    )
    .unwrap();
    let fake = dir.path().join("fake-cargo");
    std::fs::write(&fake, "#!/bin/sh\ncase \"$*\" in 'check -p cas --tests'|'check -p cas --lib') ;; *) exit 2 ;; esac\n[ \"$CARGO_TARGET_DIR\" = \"$PWD/target\" ] || exit 3\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let args = vec!["-p".into(), "cas".into(), "--tests".into()];
    let head = fixture_head(&repo);
    for target in ["--lib", "--tests"] {
        let args = vec!["-p".into(), "cas".into(), target.into()];
        execute_at(&root, &args, &repo, &fake).unwrap();
    }
    let both = passing_receipt(&root, &repo, &head).unwrap();
    assert!(both.contains("target=--lib") && both.contains("target=--tests"), "{both}");
    std::fs::write(&fake, "#!/bin/sh\nexit 12\n").unwrap();
    assert!(
        execute_at(&root, &args, &repo, &fake)
            .unwrap_err()
            .to_string()
            .contains("check: FAIL")
    );
    // A failed --tests retry voids only its own compile proof.
    let lib = passing_receipt(&root, &repo, &head).unwrap();
    assert!(lib.contains("target=--lib") && !lib.contains("target=--tests"), "{lib}");
    std::fs::write(repo.join("dirty.rs"), "// dirty").unwrap();
    let _ = execute_at(&root, &args, &repo, &fake)
            .unwrap_err()
            .to_string();
    assert!(execute_at(&root, &args, dir.path(), &fake).is_err());
}

#[cfg(unix)]
#[test]
fn live_worker_build_folder_is_cleared_after_the_build_that_passes_its_limit() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    const OVER: u64 = crate::factory_target_cache::parked::LIVE_DEBUG_LIMIT_BYTES + 1;
    // (incremental bytes, dependency bytes, still running) -> (incremental kept, dependencies kept)
    for (incremental, deps, running, kept) in [
        (1, 1, "", (true, true)),
        (OVER, 1, "", (false, true)),
        (1, OVER, "", (false, false)),
        (OVER, OVER, ".cargo-lock", (true, true)),
        (OVER, OVER, ".cargo-build-lock", (true, true)),
        // A failed test left its child running from the folder.
        (OVER, OVER, "leftover", (false, false)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let debug = repo.join("target/debug");
        let files = [("incremental/cas-1/query.bin", incremental), ("deps/libcas-1.rlib", deps)].map(|(name, bytes)| {
            let path = debug.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::File::create(&path).unwrap().set_len(bytes).unwrap();
            path
        });
        let leftover = (running == "leftover").then(|| {
            let binary = debug.join("deps/sleep");
            std::fs::copy("/bin/sleep", &binary).unwrap();
            Command::new(binary).arg("600").spawn().unwrap()
        });
        let _cargo = running.starts_with(".cargo").then(|| {
            let lock = std::fs::File::create(debug.join(running)).unwrap();
            fs2::FileExt::lock_exclusive(&lock).unwrap();
            lock
        });
        let cargo = dir.path().join("cargo");
        fake_cargo(&cargo, "exit 0");
        execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo).unwrap();
        let left = (files[0].exists(), files[1].exists());
        if let Some(mut child) = leftover {
            let running = child.try_wait().unwrap().is_none();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(running, "the leftover process must outlive the clear");
        }
        assert_eq!(left, kept, "{incremental} {deps} {running}");
    }
}

/// B6: Rust worker-check (through `owner::acquire` and check receipt), JS/TS
/// worker-check admission, and target-cache ownership honor nondefault
/// `[worktrees] base_path` even when `.cas/worktrees` does not exist, while
/// admitting only the registered task checkout outside that configured root.
#[cfg(unix)]
#[test]
fn worker_check_honors_nondefault_worktrees_base_path() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");

    let temp = tempfile::tempdir().unwrap();
    let main_repo = temp.path().join("main-repo");
    let cas_root = crate::store::init_cas_dir(&main_repo).unwrap();
    env.set("CAS_ROOT", &cas_root);
    let alt_root = temp.path().join("alt-worktrees");
    let wt = alt_root.join("worker-a");
    let target = temp.path().join("target-repo");
    let target_store = target.join(".cas");
    let workers = target_store.join("worktrees");
    let assigned = workers.join("worker-a");
    let outside = workers.join("unrelated");
    // Deliberately do NOT create `cas_root.join("worktrees")`.
    assert!(!cas_root.join("worktrees").exists());

    std::fs::create_dir_all(target.join("src")).unwrap();
    std::fs::write(target.join("Cargo.toml"),
        "[package]\nname = 'fixture'\nversion = '0.1.0'\nedition = '2021'\n").unwrap();
    std::fs::write(target.join("Cargo.lock"),
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n").unwrap();
    std::fs::write(target.join("src/lib.rs"), "pub fn fixture() {}\n").unwrap();
    for repo in [&wt, &target] {
        std::fs::create_dir_all(repo).unwrap();
        std::fs::write(repo.join("smoke.test.ts"), "export const ok = true;\n").unwrap();
        fixture_commit(repo);
    }
    git(&target, &["branch", "-M", "main"]).unwrap();
    std::fs::create_dir_all(&workers).unwrap();
    for (path, branch) in [(&assigned, "factory/worker-a"), (&outside, "factory/unrelated")] {
        git(&target, &["worktree", "add", "-qb", branch, path.to_str().unwrap(), "main"]).unwrap();
    }
    let source_scratch = temp.path().join("source-scratch");
    let target_scratch = temp.path().join("target-scratch");
    let configure_target = |scratch: &Path| std::fs::write(target_store.join("config.toml"),
        format!("[project]\ncanonical_id = 'worker-check-target'\n[factory]\nscratch_root = {:?}\n", scratch.to_str().unwrap())).unwrap();
    configure_target(&target_scratch);
    crate::store::known_repos::ensure_host_schema().unwrap();
    crate::store::known_repos::register_repo_strict(&target).unwrap();

    let configure_source = |watermark| std::fs::write(
        cas_root.join("config.toml"),
        // The outer capped runner budgets for the Cassy build. This disposable
        // crate has no dependencies and needs only a few files of build output.
        format!("[worktrees]\nbase_path = {:?}\n[factory]\nscratch_root = {:?}\nmax_concurrent_builders = 1\ntarget_cache_high_watermark_percent = {watermark}\n",
            alt_root.to_str().unwrap(), source_scratch.to_str().unwrap()),
    )
    .unwrap();
    configure_source(95);

    let cargo = temp.path().join("fake-cargo");
    fake_cargo(&cargo, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);

    // Negative control: checkout outside configured alt_root is refused naming alt_root.
    let refused = execute_at(&cas_root, &args, &outside, &cargo)
        .unwrap_err()
        .to_string();
    assert!(refused.contains(alt_root.to_str().unwrap()), "{refused}");

    // Positive control: checkout under alt_root passes admission, clean_head,
    // host target seed, factory_target_cache::owner::acquire, and records a check receipt.
    execute_at(&cas_root, &args, &wt, &cargo)
        .expect("Rust worker-check must succeed end-to-end under nondefault worktrees.base_path");
    assert!(!cas_root.join("worktrees").exists());
    let wt_canon = wt.canonicalize().unwrap();
    let head = fixture_head(&wt_canon);
    let receipt_path = check_receipt_path(
        &cas_root,
        &wt_canon,
        &head,
        false,
        None,
        Some((&["cas".to_owned()], "--lib")),
    );
    assert!(
        receipt_path.is_file(),
        "expected check receipt at {}",
        receipt_path.display()
    );

    let mut worker = cas_types::Agent::new_with_role("worker-a-session".into(), "worker-a".into(),
        cas_types::AgentRole::Worker);
    worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    worker.metadata.insert("clone_path".into(), assigned.display().to_string());
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    agents.register(&worker).unwrap();
    env.set("CAS_SESSION_ID", &worker.id);
    let mut task = cas_types::Task::new("cas-863f4986-fixture".into(), "cross-repo check".into());
    task.assignee = Some(worker.name.clone());
    task.status = cas_types::TaskStatus::InProgress;
    let target = cas_types::WorkTarget {
        repo_selector: "project:worker-check-target".into(),
        target_branch: "main".into(),
    };
    let head = fixture_head(&assigned);
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: target,
        assignee: worker.name.clone(),
        branch: "factory/worker-a".into(),
        base_sha: head.clone(),
    });
    crate::store::open_task_store_local(&cas_root).unwrap().add(&task).unwrap();

    // Use the target cache slot already allocated by spawn and make Cargo
    // produce real output in it.
    crate::factory_target_cache::owner::assign_slot(&target_store, &assigned, Some(&task.id)).unwrap();
    let assigned = assigned.canonicalize().unwrap();
    let cache = crate::factory_scratch::worker_target_dir(&assigned);
    assert!(crate::factory_target_cache::owner::slot_key(&cache).is_some());
    let check = ["-p", "fixture", "--lib"].map(str::to_owned);
    let real_cargo = Path::new("cargo");
    let refused = execute_at(&cas_root, &check, &assigned, real_cargo).unwrap_err().to_string();
    assert!(refused.contains("requires an isolated worktree"), "{refused}");
    agents.try_claim(&task.id, &worker.id, 3600, Some("working")).unwrap();
    let refused = execute_at(&cas_root, &check, &outside, real_cargo).unwrap_err().to_string();
    assert!(refused.contains("requires an isolated worktree"), "{refused}");
    let packages = ["fixture".to_owned()];
    let receipt = |store| check_receipt_path(store, &assigned, &head, false, None, Some((&packages, "--lib")));

    let started = temp.path().join("stale-started");
    fake_cargo(&cargo, &format!("touch {:?}", started.to_str().unwrap()));
    let log = temp.path().join("queued.log");
    File::create(&log).unwrap();
    let run = crate::factory_worker_runs::register(&cas_root, &assigned, &log, chrono::Utc::now()).unwrap().unwrap();
    let slots = cas_root.join(cas_types::factory_scratch::WORKER_CHECK_SLOTS_DIR);
    let stale = std::thread::scope(|scope| {
        let slot = acquire_slot(&slots, 1).unwrap();
        let queued = scope.spawn(|| {
            let _queued = QueuedRun::enter(&cas_root, &run);
            execute_at(&cas_root, &check, &assigned, &cargo)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while crate::factory_capacity_wait::view(&cas_root, &worker.id, chrono::Utc::now()).unwrap().is_none() {
            assert!(!queued.is_finished() && std::time::Instant::now() < deadline, "second check must queue for the held slot");
            std::thread::park_timeout(std::time::Duration::from_millis(10));
        }
        let admission = lock_file(&slots.join(cas_types::factory_scratch::ADMISSION_LOCK_FILE)).unwrap();
        fs2::FileExt::lock_exclusive(&admission).unwrap();
        let epoch = agents.get_lease(&task.id).unwrap().unwrap().epoch;
        agents.release_lease(&task.id, &worker.id).unwrap();
        agents.try_claim(&task.id, &worker.id, 3600, Some("reacquired")).unwrap();
        assert_ne!(agents.get_lease(&task.id).unwrap().unwrap().epoch, epoch);
        drop(slot);
        drop(admission);
        queued.join().unwrap()
    });
    let stale_receipt = receipt(&cas_root).exists();

    // Force the source's watermark to refuse after a real filesystem probe.
    // Cover the early test preflight and the authoritative locked check.
    configure_source(1);
    let test = ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(fixture)"].map(str::to_owned);
    let disk_refusals = [&check[..], &test[..]].map(|args| {
        execute_at(&cas_root, args, &assigned, real_cargo).unwrap_err().to_string()
    });
    let disk_path = format!("filesystem of {}", cache.display());
    assert!(
        stale.is_err()
            && !started.exists() && !stale_receipt
            && disk_refusals.iter().all(|message| message.contains(&disk_path) && message.split_whitespace().any(|word| word == "1%")),
        "stale={stale:?}, started={}, receipt={stale_receipt}, expected {disk_path}, refusals={disk_refusals:?}", started.exists()
    );

    configure_source(95);
    agents.renew_lease(&task.id, &worker.id, 3601).unwrap();
    execute_at(&cas_root, &check, &assigned, real_cargo).unwrap();
    assert!(receipt(&cas_root).is_file());
    assert!(!receipt(&target_store).exists());
    // Cargo 1.100 moved check artifacts out of debug/deps.
    assert!(walkdir::WalkDir::new(&cache).into_iter().flatten().any(|entry| {
        entry.file_type().is_file()
            && entry.file_name().to_str().is_some_and(|name| name.starts_with("libfixture-") && name.ends_with(".rmeta"))
    }), "expected compiled fixture metadata in {}", cache.display());
    let scratch_dir = crate::factory_scratch::prepare_test_tmp(&cas_root, &assigned).unwrap();
    assert_ne!(crate::factory_scratch::test_tmp_dir(&target_store, &assigned), scratch_dir);
    configure_target(&source_scratch);
    assert_eq!(crate::factory_scratch::test_tmp_dir(&target_store, &assigned), scratch_dir);
    assert!(crate::factory_scratch::prepare_test_tmp(&target_store, &assigned).is_err());

    // JS/TS worker-check admission: outside is refused as non-isolated;
    // checkout under alt_root passes the isolated-checkout gate.
    let js_args = ["vitest", "smoke.test.ts"].map(str::to_string);
    let js_outside = javascript::execute(&cas_root, &js_args, &outside, &[])
        .unwrap_err()
        .to_string();
    assert!(
        js_outside.contains("isolated worktree"),
        "outside checkout must fail with IsolatedCheckoutRequired, got: {js_outside}"
    );
    if let Err(js_wt) = javascript::execute(&cas_root, &js_args, &wt, &[]) {
        let msg = js_wt.to_string();
        assert!(
            !msg.contains("isolated worktree"),
            "checkout under nondefault worktrees.base_path must pass isolated-checkout gate, got: {msg}"
        );
    }
}

// Keep the application tests in this harness for private fixtures and exact child test names.
include!("../../tests/artifacts_factory_check/worker.rs");
