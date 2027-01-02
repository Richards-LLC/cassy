use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use crate::bounded_process::Command;

use super::super::stability::Identity;
use super::discovery::{DeclaredSite, changed_lines, select_changed_tests, source_rows, source_tests};
use super::execution::{VitestReportUnavailable, execute_tests, lock_lane};
use super::report::{
    validate_declared_discovery, validate_report, validate_report_with_inherited, verify_run,
};
use super::{
    Invocation, IsolatedCheckoutRequired, NotRun, ParseError, ProcessFailed, allowed_args,
    changed_tests, execute, invocation, related_tests, runner_hint, runner_root, with_listing_cache,
};

#[test]
fn javascript_lane_records_runner_command_and_keeps_exclusivity() {
    use super::super::{LaneLockHolder, lane_lock_path};

    let cas_root = tempfile::tempdir().unwrap();
    let repo = cas_root.path().join("worktrees/worker");
    std::fs::create_dir_all(&repo).unwrap();
    let path = lane_lock_path(cas_root.path(), &repo).unwrap();

    for (args, expected) in [
        (
            &["vitest", "apps/frontend/path.spec.ts"][..],
            "vitest apps/frontend/path.spec.ts",
        ),
        (
            &["pnpm", "exec", "jest", "apps/backend/path.spec.ts", "--runInBand"][..],
            "pnpm exec jest apps/backend/path.spec.ts --runInBand",
        ),
    ] {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let lane = lock_lane(cas_root.path(), &repo, &args).unwrap();
        let holder: LaneLockHolder =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(holder.command, expected);
        assert!(lock_lane(cas_root.path(), &repo, &args).is_err());
        drop(lane);
    }
}

fn id(path: &str, name: &str) -> Identity {
    Identity::exact(path, name)
}

#[test]
fn changed_fixture_hints_keep_the_selected_tests_cas_10f0() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        super::super::git(repo.path(), &[
            &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "-c", "core.hooksPath=/dev/null"],
            args,
        ].concat()).unwrap()
    };
    let path = "reaction.test.ts";
    let source = r#"import { it, vi } from 'vitest';
import { readReaction } from './producer';
type Reaction = Awaited<ReturnType<typeof readReaction>>;
it('reaction', () => {
  const unchanged = { step: 'saved' } as never;
});
"#;
    git(&["init", "--quiet"]);
    std::fs::write(repo.path().join("producer.ts"),
        "export async function readReaction() { return { step: 'finished', progress: 1, currentDraft: 'draft-1' } as const; }").unwrap();
    std::fs::write(repo.path().join(path), source).unwrap();
    git(&["add", "producer.ts", path]);
    git(&["commit", "--quiet", "-m", "base"]);
    std::fs::write(repo.path().join(path), source.replace("});", r#"  vi.fn<typeof readReaction>().mockResolvedValue({ step: 'saved', progress: 0.5 } as never);
  const projected = { step: 'finished' } as Reaction;
  vi.fn().mockResolvedValueOnce({ step: 'finished' });
  vi.fn().mockReturnValue({ step: 'finished', progress: 1, currentDraft: 'draft-1' } satisfies Reaction);
  vi.fn<typeof readReaction>().mockResolvedValue({ step: 'finished', progress: 1, currentDraft: 'draft-1' });
  const checked: Reaction = { step: 'finished', progress: 1, currentDraft: 'draft-1' };
  const literal = { step: 'finished' } as const;
});"#)).unwrap();
    git(&["commit", "--quiet", "-am", "delivery"]);

    let mut hints = Vec::new();
    let selected = select_changed_tests(repo.path(), "HEAD^", "HEAD", &[path.into()], None, Some(&mut |file, line| {
        assert_eq!(file, path);
        hints.push(line);
    })).unwrap();
    assert_eq!(hints, [6, 7, 8]);
    assert_eq!(selected, [id(path, "reaction")]);
}


#[test]
fn node_test_files_run_selected_cases_once_cas_a4c3() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "--quiet"]);
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    let file = "e2e/serve.test.mjs";
    std::fs::create_dir_all(repo.path().join("e2e")).unwrap();
    let source = "import { describe, test } from 'node:test';\n\
            describe('server', () => {\n  test('unchanged', () => { throw new Error('ran'); });\n\
            test('changed', () => {});\n});\n";
    std::fs::write(
        repo.path().join(file),
        source.replace("=> {});", "=> { throw 0; });"),
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join(file), source).unwrap();
    git(&["commit", "--quiet", "-am", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    let args: Vec<String> = ["node", "--test", file].map(String::from).into();
    let invocation = invocation(&args).expect("node --test is a capped runner");
    let tests = changed_tests(repo.path(), &base, &head, &invocation.files, None).unwrap();
    assert_eq!(tests, [id(file, "server changed")]);
    let cas_root = tempfile::tempdir().unwrap();
    let proof = execute_tests(cas_root.path(), repo.path(), &head, invocation.runner, None, &tests, None, &[]).unwrap();
    assert_eq!(
        (proof.runner.as_str(), proof.consecutive_passes),
        ("node", 1)
    );
}

/// pulse-card cas-1bf9d (GH #2036): `(url ? describe : describe.skip)(…)`
/// lost its suite title, so the anchored name pattern filtered the changed
/// case out and the capped run reported it skipped. A conditional or an
/// alias of one keeps the title; a mixed one is refused by name.
#[test]
fn conditional_describe_keeps_its_title_in_the_capped_identity_cas_6a3c() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "--quiet"]);
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    let file = "legal.integration.test.mjs";
    let source = |body: &str, prelude: &str| format!(
        "import {{ describe, test }} from 'node:test';\nconst url = 'postgresql://127.0.0.1/db';\n{prelude}\n\
             (url ? describe : describe.skip)('legal', () => {{\n  test('keeps consent', () => {{ {body} }});\n}});\n\
             suite('aliased', () => {{\n  test('keeps consent', () => {{ {body} }});\n}});\n"
    );
    let prelude = "const suite = url ? describe : describe.skip;";
    std::fs::write(repo.path().join(file), source("throw 0;", prelude)).unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join(file), source("", prelude)).unwrap();
    git(&["commit", "--quiet", "-am", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    let tests = changed_tests(repo.path(), &base, &head, &[file.to_string()], None).unwrap();
    // GH #2223: both are environment-gated; an active gate still owes 5 passes.
    let gated = |name: &str| Identity { environment_gated: true, ..id(file, name) };
    assert_eq!(tests, [gated("aliased keeps consent"), gated("legal keeps consent")]);
    let cas_root = tempfile::tempdir().unwrap();
    // Node reports canonical paths (macOS /var -> /private/var).
    let root = repo.path().canonicalize().unwrap();
    let proof = execute_tests(cas_root.path(), &root, &head, "node", None, &tests, None, &[]).unwrap();
    assert_eq!(proof.consecutive_passes, 1);

    for wrapper in ["runIf(true)", "skipIf(false)"] {
        let (suite, case) = ("legal", "consent");
        let source = format!("describe.{wrapper}('{suite}', () => {{ test('{case}', () => {{}}); }});");
        let selected = source_tests(file, &source, &[(1, 1)]).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].path, file);
        assert_eq!(selected[0].name.split(' ').collect::<Vec<_>>(), [suite, case]);
    }
    let unknown = "const suite = true ? describe : unknown; suite('legal', () => { test('consent', () => {}); });";
    assert!(source_tests(file, unknown, &[(1, 1)]).is_err());
    let module = "cas-cli/src/builtins/skills/cas-ui-craft/scripts/visual-qa.mjs";
    let lines = |handler: &str| format!(
        "export function target(parsed, base) {{\n  const url = parsed.url === undefined ? undefined : /^(?:file|https?):\\/\\//i.test(parsed.url) ? parsed.url : pathToFileURL(resolve(base, parsed.url)).href;\n  return url;\n}}\n\
             export function capture(page) {{\n  const scripts = new Map();\n  page.on('response', response => {{\n{handler}  }});\n  return scripts;\n}}\n");
    std::fs::create_dir_all(repo.path().join(module).parent().unwrap()).unwrap();
    std::fs::write(repo.path().join(module), lines("")).unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "module base"]);
    let module_base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join(module), lines("    if (response.ok() && response.request().resourceType() === 'script') scripts.set(response.url(), response);\n")).unwrap();
    git(&["commit", "--quiet", "-am", "module head"]);
    assert_eq!(changed_tests(repo.path(), &module_base, "HEAD", &[module.to_string()], None).unwrap(), []);

    // Branches of different kinds cannot name a runtime identity.
    std::fs::write(repo.path().join(file), source("", prelude).replace("describe.skip)(", "test)(")).unwrap();
    git(&["commit", "--quiet", "-am", "mixed"]);
    let mixed = git(&["rev-parse", "HEAD"]);
    let refusal = changed_tests(repo.path(), &head, &mixed, &[file.to_string()], None).unwrap_err().to_string();
    assert!(refusal.contains("G-61"), "{refusal}");
}

/// gabber-studio cas-bc7a (GH #2223): an opt-in live eval registered as
/// `(env ? it : it.skip)` skipped by design in all 5 runs and stability
/// refused it as a failure. It is now recorded inactive, never passing;
/// a run proving no executed test, or an active failure, still refuses.
#[test]
fn environment_gated_skip_is_inactive_not_passing_gh2223() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "--quiet"]);
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    let file = "live.test.mjs";
    let source = |body: &str| format!(
        "import {{ test }} from 'node:test';\nconst gate = process.env.CAS_GH2223_UNSET_LIVE_EVAL;\n\
             const live = gate ? test : test.skip;\n\
             test('kept', () => {{ {body} }});\n\
             (gate ? test : test.skip)('live eval', () => {{ {body} }});\n\
             live('aliased live eval', () => {{ {body} }});\n"
    );
    std::fs::write(repo.path().join(file), source("throw 0;")).unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join(file), source("")).unwrap();
    git(&["commit", "--quiet", "-am", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    let gated = |name: &str| Identity { environment_gated: true, ..id(file, name) };
    let tests = changed_tests(repo.path(), &base, &head, &[file.to_string()], None).unwrap();
    assert_eq!(tests, [gated("aliased live eval"), id(file, "kept"), gated("live eval")]);

    let cas_root = tempfile::tempdir().unwrap();
    // Node reports canonical paths (macOS /var -> /private/var).
    let root = repo.path().canonicalize().unwrap();
    let proof = execute_tests(cas_root.path(), &root, &head, "node", None, &tests, None, &[]).unwrap();
    assert_eq!((proof.tests, proof.inactive), (vec![id(file, "kept")], vec![gated("aliased live eval"), gated("live eval")]));
    let passing = super::super::PassingTests::new(cas_root.path(), &root, &head);
    assert!(super::super::stability::missing(&passing, &tests).is_empty());

    // Nothing executed: refused with the environment to set, no receipt.
    let only_gated = [gated("live eval")];
    let refusal = execute_tests(cas_root.path(), &root, &head, "node", None, &only_gated, None, &[])
        .unwrap_err().to_string();
    assert!(refusal.contains("G-61"), "{refusal}");
    // An active gated test that fails is a failure, in the shape NODE_TEST_REPORTER emits for one.
    let failed = serde_json::json!({"success":false,"testResults":[{"name":file,"status":"failed",
        "assertionResults":[{"fullName":"live eval","status":"failed"}]}]});
    assert!(validate_report("node", Path::new("/project"), &failed, &only_gated, 1).is_err());
}

#[test]
fn inactive_prerequisite_skip_does_not_require_passing_evidence_gh2046() {
    let file = "legal.test.ts";
    let source = "describe('Signup legal consent', () => {\n\
            if (!databaseUrl) { test.skip('requires disposable DB', () => {}); return; }\n\
            test('stores consent', () => {});\n});";
    let selected = source_tests(file, source, &[(1, 4)]).unwrap();
    assert_eq!(selected, [id(file, "Signup legal consent stores consent")]);
    let report = serde_json::json!({"success":true,"testResults":[{"name":file,"status":"passed",
        "assertionResults":[{"fullName":"Signup legal consent stores consent","status":"passed"}]}]});
    validate_report("jest", Path::new("/project"), &report, &selected, 1).unwrap();
    let skipped = serde_json::json!({"success":true,"testResults":[{"name":file,"status":"passed",
        "assertionResults":[{"fullName":"Signup legal consent stores consent","status":"pending"}]}]});
    assert!(validate_report("jest", Path::new("/project"), &skipped, &selected, 1).is_err());
}

/// pulse-card auth.test.ts (GH #2052): `importOriginal<typeof import('#imports')>()`
/// is valid TypeScript that tree-sitter-typescript 0.23.2 cannot parse, so
/// the capped run refused the whole file. It now resolves its changed test;
/// a real parse error names its path:line:column.
#[test]
fn typescript_type_import_argument_parses_and_parse_errors_name_their_location_cas_6aa9() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "--quiet"]);
    let file = "auth.test.ts";
    // Both constructs pulse-card bisected: GH #2052 and GH #2054.
    let source = |body: &str| format!(
        "vi.mock('#imports', async importOriginal => ({{\n  ...(await importOriginal<typeof import('#imports')>()),\n}}));\n\
             describe('auth', () => {{\n  test('signs out', async () => {{ {body} await prisma.$queryRaw<CrossPostCommenter[]>`SELECT 1`; }});\n}});\n"
    );
    std::fs::write(repo.path().join(file), source("expect(1).toBe(1);")).unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    std::fs::write(repo.path().join(file), source("expect(2).toBe(2);")).unwrap();
    git(&["commit", "--quiet", "-am", "head"]);
    let tests = changed_tests(repo.path(), "HEAD~1", "HEAD", &[file.to_string()], None).unwrap();
    assert_eq!(tests, [id(file, "auth signs out")]);

    // A broken tip is refused at its location; a broken base is not.
    std::fs::write(repo.path().join(file), source("const value = ;")).unwrap();
    git(&["commit", "--quiet", "-am", "broken"]);
    let refusal = changed_tests(repo.path(), "HEAD~1", "HEAD", &[file.to_string()], None).unwrap_err();
    let located = refusal.downcast_ref::<ParseError>().expect("a located parse refusal");
    assert_eq!((located.path.as_str(), located.line), (file, 5));
    std::fs::write(repo.path().join(file), source("expect(3).toBe(3);")).unwrap();
    git(&["commit", "--quiet", "-am", "repaired"]);
    let tests = changed_tests(repo.path(), "HEAD~1", "HEAD", &[file.to_string()], None).unwrap();
    assert_eq!(tests, [id(file, "auth signs out")]);

    // GH #2054: uncertain source parsing widens to package proof without
    // erasing identified changed tests in the neighbouring test file.
    let service = "comment-analytics.service.ts";
    std::fs::write(repo.path().join(service), "export const total = ;\n").unwrap();
    std::fs::write(repo.path().join(file), source("expect(4).toBe(4);")).unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "service"]);
    let (tests, widened) = super::super::stability::requirements(repo.path(), "HEAD", "HEAD~1", &[service.to_string(), file.to_string()], None).unwrap();
    assert_eq!(tests, [id(file, "auth signs out")]);
    assert_eq!(widened, [super::super::widened::Scope::Package(String::new())]);
}

/// GH #2116, #2127: a data module, a `.d.mts` declaration and a helper under
/// `test/` or `tests/` hold no tests. The gate widened them to a `File`
/// scope whose printed `worker-check -- <runner> <file>` run finds nothing
/// and writes no report. They widen to their package, which runs their
/// consumers; a real spec stays a `File` scope.
#[test]
fn support_files_under_test_dirs_widen_to_the_package_gh2116() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "--quiet"]);
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    let support = [
        "test/scenarios/conversation-flows/flows.mjs",
        "tests/config/staging-target.d.mts",
        "tests/qa/journeys/staging-guard.ts",
    ];
    let spec = "tests/scenarios/flows.scenario.spec.ts";
    for (index, path) in support.iter().chain([&spec]).enumerate() {
        let full = repo.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, format!("export const value = {index};\n")).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    for path in support {
        std::fs::write(repo.path().join(path), "export const value = 'changed';\n").unwrap();
    }
    git(&["commit", "--quiet", "-am", "head"]);
    let paths = support.map(str::to_owned);
    let (tests, widened) = super::super::stability::requirements(repo.path(), "HEAD", "HEAD~1", &paths, None).unwrap();
    assert!(tests.is_empty());
    assert_eq!(widened, [super::super::widened::Scope::Package(String::new())]);
    assert_eq!(
        super::super::widened::scope(repo.path(), spec),
        Some(super::super::widened::Scope::File(spec.into()))
    );
}

/// GH #2146: hub-web's responsive-goals.ts helper holds no tests; its
/// assertions run through pair-link.journey.ts. The gate widened it to the
/// whole package. It now runs through the Playwright specs importing it,
/// directly or through other helpers; a helper no spec imports, or one a
/// unit test also imports, keeps its previous proof. hub-double.ts imports
/// Playwright only for types, and a Vitest test imports it: its helpers
/// keep their Vitest route (cas-87b5).
#[test]
fn playwright_helper_runs_through_its_importing_specs_gh2146() {
    use super::super::widened::{self, Scope};
    // `execute` takes the same build admission as a real capped run. Held
    // guard: admission off and HOME private, so neither this host's memory
    // pressure or live cargo builders nor ~/.cas decides the result (the
    // lane CI failure on run 45127045758 was "memory PSI exceeds 10%").
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cas = tempfile::tempdir().unwrap();
    let repo = cas.path().join("worktrees/web");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(&repo)
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "--quiet"]);
    // Two configs, as hub-web has them: the default one lists e2e/journeys and the
    // responsive one lists e2e/responsive, each its own `**/*.journey.ts`.
    let files = [
        (".gitignore", "node_modules/\n"),
        ("package.json", "{}"),
        ("playwright.config.js", "module.exports = { testDir: 'e2e/journeys', testMatch: '**/*.journey.ts' };"),
        ("playwright.responsive.config.js", "module.exports = { testDir: 'e2e/responsive', testMatch: '**/*.journey.ts' };"),
        ("vitest.config.ts", "export default {};"),
        ("e2e/journeys/world.ts", "export const world = 1;"),
        ("e2e/journeys/journey.ts", "import { test } from \"@playwright/test\";\nimport { world } from \"./world\";\nexport { test, world };"),
        ("e2e/journeys/responsive-goals.ts", "import { expect } from \"@playwright/test\";\nexport const goals = () => expect(1).toBe(1);"),
        ("e2e/journeys/extra.ts", "import { expect } from \"@playwright/test\";\nexport const extra = () => expect(1).toBe(1);"),
        ("e2e/journeys/orphan.ts", "import { expect } from \"@playwright/test\";\nexport const unused = 1;"),
        ("e2e/responsive/pair-link.journey.ts", "import { test } from '../journeys/journey';\nimport { goals } from '../journeys/responsive-goals.js';\nimport { shared } from '../../src/shared';\ntest('pairs', goals);\n"),
        ("e2e/journeys/read-history.journey.ts", "import { test } from './journey';\ntest('reads', () => {});\n"),
        ("e2e/journeys/summary.journey.ts", "import { test } from './journey';\nimport { goals } from './responsive-goals';\ntest('sums', () => { goals(); });\n"),
        ("e2e/journeys/partial.journey.ts", "import { test } from './journey';\nimport { extra } from './extra';\ntest('a', () => {});\ntest('b', () => {});\n"),
        ("src/shared.ts", "export const shared = 1;"),
        ("src/shared.test.ts", "import { test } from 'vitest';\nimport { shared } from './shared';\nimport { unused } from '../e2e/journeys/orphan';\ntest('shared', () => {});"),
        ("e2e/journeys/hub-double.ts", "import type { Page } from \"@playwright/test\";\nimport { runtime } from \"./hub-double-runtime\";\nexport const double = (page: Page) => runtime;"),
        ("e2e/journeys/hub-double-runtime.ts", "export const runtime = 1;"),
        ("preview/browser-page.test.ts", "import { double } from \"../e2e/journeys/hub-double\";\nit(\"serves\", () => double);"),
    ];
    for (path, body) in files {
        std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
        std::fs::write(repo.join(path), body).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    let (helper, extra) = ("e2e/journeys/responsive-goals.ts", "e2e/journeys/extra.ts");
    let (pair, history, summary, partial) = ("e2e/responsive/pair-link.journey.ts", "e2e/journeys/read-history.journey.ts",
        "e2e/journeys/summary.journey.ts", "e2e/journeys/partial.journey.ts");
    // The delivery changes two helpers and, in two of their consumers, one test each.
    std::fs::write(repo.join(helper), "import { expect } from \"@playwright/test\";\nexport const goals = () => expect(2).toBe(2);").unwrap();
    std::fs::write(repo.join(extra), "import { expect } from \"@playwright/test\";\nexport const extra = () => expect(2).toBe(2);").unwrap();
    std::fs::write(repo.join(summary), "import { test } from './journey';\nimport { goals } from './responsive-goals';\ntest('sums', () => { goals(); goals(); });\n").unwrap();
    std::fs::write(repo.join(partial), "import { test } from './journey';\nimport { extra } from './extra';\ntest('a', () => { extra(); });\ntest('b', () => {});\n").unwrap();
    git(&["commit", "--quiet", "-am", "head"]);
    let (tests, scopes) = super::super::stability::requirements(&repo, "HEAD", "HEAD~1", &[helper.into()], None).unwrap();
    assert!(tests.is_empty());
    assert_eq!(scopes, [Scope::Related(helper.into())]);
    assert_eq!(related_tests(&repo, helper), Some(("playwright", vec![summary.into(), pair.into()])));
    assert_eq!(related_tests(&repo, extra), Some(("playwright", vec![partial.into()])));
    assert_eq!(related_tests(&repo, "e2e/journeys/world.ts"),
        Some(("playwright", vec![partial.into(), history.into(), summary.into(), pair.into()])));
    let command = widened::commands(Path::new("/cas"), &repo, &[helper.into()], &scopes, &Default::default());
    assert_eq!(command, [format!("cas factory worker-check --cas-root /cas -- playwright {helper}")]);
    assert!(widened::valid(&widened::Proof { runner: "playwright".into(), scope: scopes[0].clone(), reason: String::new(), configs: Default::default(), inherited: 0 }));

    // Park's receipt matcher (receipt_scope.rs reads it): a helper is covered
    // only when every importing spec ran at the tip under the config that
    // owns it. The captured-shape stand-in lists a spec only under the config
    // whose testDir holds it, so ownership comes from the configs above.
    let head = String::from_utf8(Command::new("git").current_dir(&repo).args(["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
    let playwright = repo.join("node_modules/.bin/playwright");
    std::fs::create_dir_all(playwright.parent().unwrap()).unwrap();
    std::fs::write(&playwright, STAND_IN_PLAYWRIGHT).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&playwright, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let covered = |scope: &Scope| widened::missing(&super::super::PassingTests::new(cas.path(), &repo, &head), std::slice::from_ref(scope), &Default::default()).is_empty();
    // The ordinary dispatch a worker runs: `worker-check -- playwright [--config c] <path>`.
    let exec = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        execute(cas.path(), &args, &repo, &[])
    };
    assert!(!covered(&scopes[0]));
    // Consumers run one by one. An omitted one or an unrelated spec leaves the helper uncovered.
    exec(&["playwright", "--config", "playwright.responsive.config.js", pair]).unwrap();
    assert!(!covered(&scopes[0]), "summary.journey.ts has not run");
    exec(&["playwright", history]).unwrap();
    assert!(!covered(&scopes[0]), "an unrelated spec is no proof");
    // summary.journey.ts has one test and it changed: its ordinary five-pass
    // stability run executes every test of the spec, which proves the consumer.
    exec(&["playwright", summary]).unwrap();
    assert!(covered(&scopes[0]), "every importing spec ran");
    // partial.journey.ts changed one of two tests: five passes of that one
    // test prove nothing about the other, so the helper it imports waits
    // for a run of the whole spec, which the helper's own run makes.
    let extra_scope = Scope::Related(extra.into());
    exec(&["playwright", partial]).unwrap();
    assert!(!covered(&extra_scope), "a partial selection is no proof");
    exec(&["playwright", extra]).unwrap();
    assert!(covered(&extra_scope));
    // The helper's own run finds each owning config and records it.
    exec(&["playwright", helper]).unwrap();
    let passing = super::super::PassingTests::new(cas.path(), &repo, &head);
    let proof = passing.records().iter().filter_map(|(_, _, test)| test.widened.as_ref())
        .find(|proof| proof.scope == scopes[0]).unwrap();
    assert_eq!(proof.configs, BTreeMap::from([
        (pair.to_string(), "playwright.responsive.config.js".to_string()),
        (summary.to_string(), "playwright.config.js".to_string()),
    ]));
    // A report of some other spec is no proof of a required consumer: the
    // stand-in's report of read-history.journey.ts, checked as summary's.
    let scratch = tempfile::tempdir().unwrap();
    let report_file = scratch.path().join("report.json");
    let output = Command::new(&playwright).current_dir(&repo).env("PLAYWRIGHT_JSON_OUTPUT_FILE", &report_file)
        .args(["test", "--config", "playwright.config.js", "--repeat-each", "1", "--reporter=json"])
        .arg(regex::escape(&repo.join(history).to_string_lossy())).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&std::fs::read(&report_file).unwrap()).unwrap();
    let error = validate_report_with_inherited("playwright", &repo, &report, &[], 1, &BTreeSet::new(), None, &[summary]).unwrap_err();
    assert!(format!("{error:#}").contains("[G-61]"), "{error:#}");
    assert!(validate_report_with_inherited("playwright", &repo, &report, &[], 1, &BTreeSet::new(), None, &[history]).is_ok());
    assert_eq!(widened::scope(&repo, "e2e/journeys/orphan.ts"), Some(Scope::Package(String::new())));
    let runtime = "e2e/journeys/hub-double-runtime.ts";
    let scopes = [widened::scope(&repo, runtime).unwrap()];
    assert_eq!(widened::commands(Path::new("/cas"), &repo, &[runtime.into()], &scopes, &Default::default()),
        [format!("cas factory worker-check --cas-root /cas -- vitest related --run {runtime}")]);
    assert!(related_tests(&repo, "src/shared.ts").is_none());

    // A test failing identically at the base and here is inherited, never passed
    // (cas-6354956b). The replay checks out the base, so its runner is tracked.
    let commit_broken = |broken: &str| {
        std::fs::write(repo.join("broken.json"), broken).unwrap();
        git(&["add", "-f", "broken.json", "node_modules/.bin/playwright"]);
        git(&["commit", "--quiet", "-m", "broken"]);
    };
    commit_broken(r#"{"reads":"boom","b":"boom"}"#);
    commit_broken(r#"{"reads":"boom","b":"boom","sums":"new"}"#);
    exec(&["playwright", history]).unwrap();
    exec(&["playwright", partial]).unwrap();
    let error = exec(&["playwright", summary]).unwrap_err();
    assert!(format!("{error:#}").contains("delivery failure"), "{error:#}");
    let head = super::super::clean_head(&repo).unwrap();
    let local = super::super::PassingTests::new(cas.path(), &repo, &head);
    let peer = tempfile::tempdir().unwrap();
    let portable = local.portable();
    let synced = super::super::PassingTests::new(peer.path(), &repo, &head).with_synced(&portable);
    for passing in [&local, &synced] {
        let receipts = passing.receipts();
        for (spec, totals) in [(history, "0 passed tests, 1 inherited failures"), (partial, "1 passed tests, 1 inherited failures")] {
            assert!(receipts.iter().any(|receipt| receipt.starts_with(&format!("test: PASS {head}")) && receipt.contains(spec)
                && receipt.contains(totals) && receipt.contains("WEB_BASE_ATTRIBUTION")), "{spec}: {receipts:#?}");
            assert!(widened::missing(passing, &[Scope::File(spec.into())], &Default::default()).is_empty(), "{spec}");
        }
        assert_eq!(widened::missing(passing, &[Scope::File(summary.into())], &Default::default()), [Scope::File(summary.into())]);
    }
}

/// GH #2200: a workflow change and the `node:test` CI guard that reads it
/// through a helper. G-61 prescribed `playwright <workflow>.yml`, which
/// the capped runner refuses. The helper now runs through the guard tests
/// importing it; the receipt that run records is the one park reads, and a
/// failing guard records none.
#[test]
fn node_guard_helper_proof_runs_its_importing_tests_gh2200() {
    use super::super::widened::{self, Scope};
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let write = |path: &str, text: &str| {
        std::fs::create_dir_all(repo.path().join(path).parent().unwrap()).unwrap();
        std::fs::write(repo.path().join(path), text).unwrap();
    };
    let (workflow, helper) = (".github/workflows/playwright.yml", "tests/ci/workflow.mjs");
    git(&["init", "--quiet"]);
    write("package.json", "{}");
    write("playwright.config.js", "module.exports = {};");
    write(workflow, "retries: 0\n");
    write(helper, "import { readFileSync } from 'node:fs';\nconst workflow = new URL('../../.github/workflows/playwright.yml', import.meta.url);\nexport const retries = () => /retries: 0/.test(readFileSync(workflow, 'utf8'));\n");
    write("tests/ci/workflow.test.mjs", "import { test } from 'node:test';\nimport assert from 'node:assert/strict';\nimport { retries } from './workflow.mjs';\ntest('workflow never retries', () => assert.ok(retries()));\n");
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    write(workflow, "name: e2e\nretries: 0\n");
    write(helper, &format!("// Guards {workflow}.\n{}", std::fs::read_to_string(repo.path().join(helper)).unwrap()));
    git(&["commit", "--quiet", "-am", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    let paths = [workflow.to_string(), helper.to_string()];
    let (tests, scopes) = super::super::stability::requirements(repo.path(), "HEAD", "HEAD~1", &paths, None).unwrap();
    assert!(tests.is_empty());
    assert_eq!(scopes, [Scope::Related(helper.into())]);
    let prescribed = widened::commands(Path::new("/cas"), repo.path(), &paths, &scopes, &Default::default());
    assert_eq!(prescribed, [format!("cas factory worker-check --cas-root /cas -- node --test {helper}")]);
    let args: Vec<String> = ["node", "--test", helper].map(String::from).into();
    let invocation = invocation(&args).expect("the prescribed command is a capped runner");
    let cas_root = tempfile::tempdir().unwrap();
    let passing = |head: &str| widened::missing(&super::super::PassingTests::new(cas_root.path(), repo.path(), head), &scopes, &Default::default());
    assert_eq!(passing(&head), scopes);
    execute_tests(cas_root.path(), repo.path(), &head, invocation.runner, None, &[], Some((&scopes[0], helper, "uncertain")), &[]).unwrap();
    assert!(passing(&head).is_empty());
    // A guard that fails records no proof for its new tip.
    write(workflow, "retries: 2\n");
    git(&["commit", "--quiet", "-am", "retry"]);
    let failed = git(&["rev-parse", "HEAD"]);
    assert!(execute_tests(cas_root.path(), repo.path(), &failed, "node", None, &[], Some((&scopes[0], helper, "uncertain")), &[]).is_err());
    assert_eq!(passing(&failed), scopes);
}

/// GH #2329: C-37 makes a lane that changes hub-web/src commit the rebuilt
/// hub-web/dist, and park then demanded a widened Related() receipt for each
/// changed bundle, which runs no tests and can never earn one. A generated
/// bundle owes nothing; the source's own spec keeps its proof.
#[test]
fn generated_hub_web_bundles_owe_no_proof_gh2329() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "--quiet"]);
    let spec = "hub-web/src/panel.test.ts";
    // A bundle the classifier cannot read, as a minified chunk can be.
    let bundles = ["hub-web/dist/app.js", "hub-web/dist/chunk-accounts-panel-ABC123.js"];
    let write = |path: &str, body: &str| {
        let full = repo.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, body).unwrap();
    };
    write("hub-web/package.json", "{}");
    write("hub-web/vitest.config.ts", "export default {};\n");
    write(spec, "import { it } from 'vitest';\nit('renders the panel', () => {});\n");
    for bundle in bundles {
        write(bundle, "var a = ;\n");
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    write(spec, "import { it } from 'vitest';\nit('renders the panel', () => { expect(1).toBe(1); });\n");
    for bundle in bundles {
        write(bundle, "var a = ; var b = 2;\n");
    }
    git(&["commit", "--quiet", "-am", "head"]);
    let paths = [spec, bundles[0], bundles[1]].map(str::to_owned);
    let (tests, widened) = super::super::stability::requirements(repo.path(), "HEAD", "HEAD~1", &paths, None).unwrap();
    assert!(tests.iter().any(|test| test.path == spec && test.name == "renders the panel"), "{tests:?}");
    assert!(widened.iter().all(|scope| !format!("{scope:?}").contains("hub-web/dist")), "{widened:?}");
}

/// pulse-card (GH #2011): apps/backend/scripts/package.json hid
/// apps/backend/jest.config.js and its ts-jest transform.
#[test]
fn nested_package_json_runs_from_the_jest_config_root_cas_1468() {
    let repo = tempfile::tempdir().unwrap();
    let backend = repo.path().join("apps/backend");
    std::fs::create_dir_all(backend.join("scripts")).unwrap();
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    std::fs::write(backend.join("package.json"), "{}").unwrap();
    std::fs::write(backend.join("jest.config.js"), "module.exports = {};").unwrap();
    std::fs::write(backend.join("scripts/package.json"), "{}").unwrap();
    let spec = "apps/backend/scripts/merge-creator-workspaces.spec.ts";
    std::fs::write(repo.path().join(spec), "it('merges', () => {});").unwrap();

    assert_eq!(
        runner_root(repo.path(), spec, "jest").unwrap(),
        (backend.clone(), Some(backend.join("jest.config.js")))
    );
    assert_eq!(runner_hint(repo.path(), spec), Some("jest"));
    // Without a runner config, the nearest package.json stays the root.
    assert_eq!(
        runner_root(repo.path(), spec, "vitest").unwrap(),
        (backend.join("scripts"), None)
    );
}

/// GH #2058 (and #2066, #2117, #2122): an integration spec that only a
/// sibling Jest config selects ran under the default `.spec.ts` config and
/// found no tests, so no stability proof could ever be earned. GH #2196:
/// the package, not the config's `rootDir`, is the cwd its fixture reads assume.
#[test]
fn jest_spec_runs_under_the_config_that_selects_it_gh_2058() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let backend = repo.path().join("apps/backend");
    let test = backend.join("test");
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    git(&["init", "--quiet"]);
    write(&repo.path().join("package.json"), "{}");
    write(&backend.join("package.json"), "{}");
    // The default config selects `.spec.ts`; a sibling config selects the integration spec.
    write(&backend.join("jest.config.js"),
        r"module.exports = { testRegex: '.*\\.spec\\.ts$' };");
    // GH #2196: the sibling config sits in `test/` with a rootDir that is neither its
    // own directory nor the package; Jest never enters rootDir, so the spec reads its
    // migration relative to the package (the raw run's cwd).
    let sibling = test.join("jest-inbox-tools.integration.config.js");
    write(&sibling, r"module.exports = { rootDir: '../src', roots: ['<rootDir>/../test'], testRegex: '.*\\.integration\\.ts$' };");
    write(&backend.join("prisma/migrations/20261112200000_workspace_reports/migration.sql"), "SELECT 1;");
    write(&backend.join("src/index.ts"), "");
    // A stand-in Jest: lists the files its config selects under its rootDir and
    // runs a spec only when its config lists it ("No tests found" otherwise) and
    // its cwd-relative migration opens (ENOENT otherwise).
    let jest = backend.join("node_modules/.bin/jest");
    write(&jest, r#"#!/usr/bin/env node
const fs = require('fs'), path = require('path');
const a = process.argv.slice(2), at = (f) => a[a.indexOf(f) + 1];
const config = path.resolve(at('--config')), loaded = require(config), pattern = new RegExp(loaded.testRegex);
const root = path.resolve(path.dirname(config), loaded.rootDir || '.');
const walk = (dir) => fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) =>
  entry.name === 'node_modules' ? [] : entry.isDirectory() ? walk(path.join(dir, entry.name)) : [path.join(dir, entry.name)]);
const roots = (loaded.roots || ['<rootDir>']).map((dir) => path.resolve(root, dir.replace('<rootDir>', '.')));
const listed = roots.flatMap(walk).filter((file) => pattern.test(file));
if (a.includes('--listTests')) { console.log(JSON.stringify(listed)); process.exit(0); }
fs.readFileSync('prisma/migrations/20261112200000_workspace_reports/migration.sql');
const spec = a[a.indexOf('--runTestsByPath') + 1], ok = listed.includes(spec);
fs.writeFileSync(at('--outputFile'), JSON.stringify({ success: ok, testResults: ok ? [{ name: spec, status: 'passed',
  assertionResults: [{ fullName: 'pool drains', status: 'passed' }] }] : [] }));
process.exit(ok ? 0 : 1);
"#);
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&jest, std::fs::Permissions::from_mode(0o755)).unwrap();
    let spec = "apps/backend/test/inbox-analysis-pool.integration.ts";
    let source = |body: &str| format!("describe('pool', () => {{\n  it('drains', () => {{ {body} }});\n}});\n");
    write(&repo.path().join(spec), &source("throw 0;"));
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    write(&repo.path().join(spec), &source(""));
    write(&sibling, &format!("{}\n// owned by the integration suite\n", std::fs::read_to_string(&sibling).unwrap()));
    git(&["commit", "--quiet", "-am", "head"]);
    let head = git(&["rev-parse", "HEAD"]);

    // The real path: changed-test identity, the prescribed command, five capped runs, close's receipt read.
    let tests = changed_tests(repo.path(), &base, &head, &[spec.to_string()], None).unwrap();
    assert_eq!(tests, [id(spec, "pool drains")]);
    let cas_root = tempfile::tempdir().unwrap();
    let config = "apps/backend/test/jest-inbox-tools.integration.config.js";
    assert_eq!(super::super::stability::requirements(repo.path(), &head, &base, &[spec.into(), config.into()], None).unwrap(),
        (tests.clone(), Vec::new()));
    assert_eq!(super::super::widened::scope(repo.path(), config), None);
    let passing = || super::super::PassingTests::new(cas_root.path(), repo.path(), &head);
    assert_eq!(super::super::stability::missing(&passing(), &tests), tests);

    let proof = execute_tests(cas_root.path(), repo.path(), &head, "jest", None, &tests, None, &[]).unwrap();
    assert_eq!((proof.consecutive_passes, &proof.tests), (super::super::stability::REQUIRED_PASSES, &tests));
    // The prescribed rerun names that config, and running it as printed passes the same way.
    let prescribed = super::super::stability::rerun_commands(cas_root.path(), repo.path(), "HEAD", &tests);
    assert_eq!(prescribed.len(), 1);
    assert!(prescribed[0].contains(&format!("-- jest --config {config} {spec}`")), "{prescribed:?}");
    let args: Vec<String> = ["jest", "--config", config, spec].map(String::from).into();
    let invocation = invocation(&args).expect("the prescribed command is a capped runner");
    let explicit = repo.path().join(invocation.config.as_deref().unwrap());
    execute_tests(cas_root.path(), repo.path(), &head, "jest", Some(&explicit), &tests, None, &[]).unwrap();
    assert!(super::super::stability::missing(&passing(), &tests).is_empty());
    assert_eq!(passing().receipts().len(), 1);
}

/// A stand-in Playwright emitting what Playwright 1.65.1's JSON reporter
/// emits (checked against a real 1.65.1 `--list` and `--repeat-each` run
/// of a testDir-only config): one unnamed project (id and name ''),
/// rootDir is testDir and files are relative to it; `--list` keeps each
/// discovered test with empty results; a run adds one test per repetition,
/// each with one result. It lists the files under testDir that the config's
/// `**/*<suffix>` testMatch (default `.spec.ts`) and the positional pattern
/// name ("No tests found" otherwise), with each spec's own title and line; a
/// file may hold several `test('title'` lines, `--grep` keeps the matching
/// ones (it matches the title path followed by the `{ tag: [...] }` tags),
/// and the report goes to PLAYWRIGHT_JSON_OUTPUT_FILE when that is set.
const STAND_IN_PLAYWRIGHT: &str = r#"#!/usr/bin/env node
const fs = require('fs'), path = require('path');
const a = process.argv.slice(2), at = (f) => a[a.indexOf(f) + 1], listing = a.includes('--list');
const config = path.resolve(at('--config')), settings = require(config), root = path.join(path.dirname(config), settings.testDir);
const last = a[a.length - 1], pattern = last.startsWith('--') ? /(?:)/ : new RegExp(last), repeats = listing ? 1 : Number(at('--repeat-each')), grep = a.includes('--grep') ? new RegExp(at('--grep')) : null;
const testMatch = settings.testMatch ?? '**/*.@(spec|test).?(c|m)[jt]s?(x)', suffix = settings.testMatch ? testMatch.replace('**/*', '') : '.spec.ts';
const files = fs.existsSync(root) ? fs.readdirSync(root).filter((f) => f.endsWith(suffix)).map((f) => path.join(root, f)) : [];
// A `test('title', { tag: ['@a'] }, ...)` line; Playwright greps the title path, then the tags, joined by spaces.
const specsOf = (file) => fs.readFileSync(file, 'utf8').split('\n').flatMap((text, index) => {
  const found = text.match(/^test\('([^']*)'(?:, \{ tag: \[([^\]]*)\] \})?/);
  const tags = found && found[2] ? found[2].split(',').map((tag) => tag.trim().replace(/['"]/g, '')) : [];
  return found && (!grep || grep.test(['', '', path.relative(root, file), found[1], ...tags].join(' '))) ? [{ title: found[1], line: index + 1, tags }] : []; });
const listed = files.filter((file) => pattern.test(file) && specsOf(file).length), workers = 1, outputDir = path.join(path.dirname(config), 'test-results');
const metadata = listing || !listed.length ? {} : { actualWorkers: Math.min(workers, listed.length * repeats) };
const project = { outputDir, repeatEach: repeats, retries: 0, metadata, id: '', name: '', testDir: root, testIgnore: [], testMatch: [testMatch], timeout: 30000 };
const startTime = new Date().toISOString(), result = { workerIndex: 0, parallelIndex: 0, status: 'passed', duration: 1, errors: [],
  stdout: [], stderr: [], retry: 0, startTime, annotations: [], attachments: [] };
const test = { timeout: 30000, annotations: [], expectedStatus: 'passed', projectId: '', projectName: '',
  results: listing ? [] : [result], status: listing ? 'skipped' : 'expected' };
// A `broken.json` beside the config maps a failing test's title to its error message.
const brokenFile = path.join(path.dirname(config), 'broken.json'), broken = !listing && fs.existsSync(brokenFile) ? JSON.parse(fs.readFileSync(brokenFile, 'utf8')) : {};
const failing = listed.flatMap(specsOf).filter((spec) => broken[spec.title]).length * repeats;
const outcome = (title) => broken[title] ? { ...test, status: 'unexpected', results: [{ ...result, status: 'failed', errors: [{ message: broken[title] }] }] } : test;
const specCount = listed.reduce((sum, file) => sum + specsOf(file).length, 0);
// With a `.record-runs` marker beside the config, each executed test's title is appended once per repeat to `.ran`.
if (!listing && fs.existsSync(path.join(path.dirname(config), '.record-runs')))
  for (const file of listed) for (const spec of specsOf(file)) fs.appendFileSync(path.join(path.dirname(config), '.ran'), `${spec.title}\n`.repeat(repeats));
const noTests = 'Error: No tests found.\nMake sure that arguments are regular expressions matching test files.\nYou may need to escape symbols like "$" or "*" and quote the arguments.';
const report = {
  config: { argv: process.argv, configFile: config, rootDir: root, failOnFlakyTests: false, forbidOnly: false, fullyParallel: false, globalSetup: null,
    globalTeardown: null, globalTimeout: 0, grep: {}, grepInvert: null, maxFailures: 0, metadata, preserveOutput: 'always',
    filteredProjects: [{ grep: {}, grepInvert: null, outputDir, repeatEach: repeats, retries: 0, metadata, name: '', testDir: root,
      snapshotDir: root, testIgnore: [], testMatch, timeout: 30000, use: {}, dependencies: [], ignoreSnapshots: false, __projectId: '' }],
    projects: [project], quiet: false, reporter: [['json']], reportSlowTests: { max: 5, threshold: 300000 }, shard: null, tags: [],
    updateSnapshots: 'default', updateSourceMethod: 'patch', version: '1.65.1', workers, webServer: null },
  suites: listed.map((file, index) => {
    const relative = path.relative(root, file);
    return { title: relative, file: relative, column: 0, line: 0, specs: specsOf(file).map((spec, n) => ({ title: spec.title, ok: !broken[spec.title], tags: spec.tags.map((tag) => tag.slice(1)),
      tests: Array(repeats).fill(outcome(spec.title)), id: `spec-${index}-${n}`, file: relative, line: spec.line, column: 1 })) };
  }),
  errors: listed.length ? [] : [{ message: noTests, stack: noTests }],
  stats: { startTime, duration: 1, expected: listing ? 0 : specCount * repeats - failing, skipped: listing ? specCount : 0, unexpected: failing, flaky: 0 },
};
if (listing && fs.existsSync(path.join(path.dirname(config), '.count-listings'))) fs.appendFileSync(path.join(path.dirname(config), '.listings'), `${config}\n`);
// The JSON reporter writes to PLAYWRIGHT_JSON_OUTPUT_FILE when it is set and to stdout otherwise.
if (process.env.PLAYWRIGHT_JSON_OUTPUT_FILE) fs.writeFileSync(process.env.PLAYWRIGHT_JSON_OUTPUT_FILE, JSON.stringify(report));
else console.log(JSON.stringify(report));
process.exit(listed.length && !failing ? 0 : 1);
"#;

/// GH #2294: Commander journeys import `test` from their local `./journey`
/// fixture, so the spec never names `@playwright/test`; beside a Vitest
/// config the walk dropped Playwright and G-61 prescribed Vitest, which
/// cannot run them. The Playwright config that lists the spec decides.
/// GH #2331: cas-9fcc's park asked those configs about every changed
/// file, 1013 listings in 414 s; within one close each config lists once.
#[test]
fn spec_importing_a_local_fixture_is_prescribed_playwright_gh2294() {
    let repo = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = repo.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("hub-web/package.json", "{}");
    write("hub-web/vitest.config.ts", "export default {};");
    // hub-web's journeys project: testDir ./e2e/journeys, testMatch **/*.journey.ts.
    write("hub-web/playwright.config.js", "module.exports = { testDir: 'e2e/journeys', testMatch: '**/*.journey.ts' };");
    write("hub-web/playwright.responsive.config.js", "module.exports = { testDir: 'e2e/responsive', testMatch: '**/*.journey.ts' };");
    write("hub-web/e2e/responsive/wide.journey.ts", "import { test } from '@playwright/test';\ntest('wide', async () => {});\n");
    write("hub-web/.count-listings", "");
    write("hub-web/node_modules/.bin/playwright", STAND_IN_PLAYWRIGHT);
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(repo.path().join("hub-web/node_modules/.bin/playwright"), std::fs::Permissions::from_mode(0o755)).unwrap();
    write("hub-web/e2e/journeys/journey.ts", "import { test as base } from '@playwright/test';\nexport const test = base;\n");
    // cas-9fcc's four journeys, as its G-61 refusal named them.
    let journeys = ["catalog-refresh", "end-session", "opaque-auth", "reply-voice"]
        .map(|name| format!("hub-web/e2e/journeys/{name}.journey.ts"));
    for journey in &journeys {
        write(journey, "import { test, expect } from './journey';\ntest('journey', async () => {});\n");
    }
    // A plain unit test beside both configs still belongs to Vitest.
    let unit = "hub-web/src/catalog.test.ts";
    write(unit, "test('catalog', () => {});\n");

    let mut tests: Vec<Identity> = journeys.iter().map(|journey| id(journey, "journey")).collect();
    tests.push(id(unit, "catalog"));
    let listings = || std::fs::read_to_string(repo.path().join("hub-web/.listings")).unwrap_or_default().lines().count();
    let prescribed = super::super::stability::rerun_commands(Path::new("/cas"), repo.path(), "HEAD", &tests);
    assert_eq!(prescribed, [
        format!("`cas factory worker-check --cas-root /cas -- playwright {}`", journeys.join(" ")),
        format!("`cas factory worker-check --cas-root /cas -- vitest {unit}`"),
    ]);
    let uncached = listings();
    let cached = with_listing_cache(|| super::super::stability::rerun_commands(Path::new("/cas"), repo.path(), "HEAD", &tests));
    assert_eq!(cached, prescribed, "the cache changes no answer");
    assert_eq!(listings() - uncached, 2, "one listing per config, not per file ({uncached} without the cache)");
}

/// GH #2195: tests/e2e specs belong to playwright.hermetic.config.js, but
/// the capped run and its prescribed command used the default config,
/// which lists no such spec, so no stability proof could be earned.
#[test]
fn playwright_spec_runs_under_the_config_that_lists_it_gh2195() {
    const CHILD_BIN: &str = "CAS_TEST_CAPPED_PLAYWRIGHT_BIN";
    use std::os::unix::fs::PermissionsExt;

    let Some(external_bin) = std::env::var_os(CHILD_BIN).map(PathBuf::from) else {
        let external = tempfile::tempdir().unwrap();
        let bin = external.path().join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let playwright = bin.join("playwright");
        std::fs::write(&playwright, "#!/bin/sh\nexit 73\n").unwrap();
        std::fs::set_permissions(&playwright, std::fs::Permissions::from_mode(0o755)).unwrap();
        let original_path = std::env::var_os("PATH").unwrap();
        let path = std::env::join_paths(
            std::iter::once(bin.clone()).chain(std::env::split_paths(&original_path)),
        ).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "factory_worker_check::javascript::tests::playwright_spec_runs_under_the_config_that_lists_it_gh2195", "--nocapture"])
            .env(CHILD_BIN, bin)
            .env("PATH", path)
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::fs::read_to_string(playwright).unwrap(), STAND_IN_PLAYWRIGHT);
        return;
    };
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let write = |path: &str, text: &str| {
        let path = repo.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    git(&["init", "--quiet"]);
    write("package.json", "{}");
    write("playwright.config.js", "module.exports = { testDir: 'e2e' };");
    write("playwright.hermetic.config.js", "module.exports = { testDir: 'tests/e2e' };");
    write("node_modules/.bin/playwright", STAND_IN_PLAYWRIGHT);
    let local_playwright = repo.path().join("node_modules/.bin/playwright");
    std::fs::set_permissions(&local_playwright, std::fs::Permissions::from_mode(0o755)).unwrap();
    // GH #2349: Playwright greps the title followed by the tags, so a test
    // declared with the tag option is `title @tag`. One spec holds tests
    // whose titles share a prefix, tagged or not; each must run alone.
    write(".gitignore", ".ran\nnode_modules/\n");
    write(".record-runs", "");
    let spec = "tests/e2e/sign-in.spec.ts";
    let source = |body: &str| format!(
        "import {{ test }} from '@playwright/test';\n\
             test('hermetic sign in', {{ tag: ['@staging', '@smoke'] }}, async () => {{ {body} }});\n\
             test('hermetic sign in extra', async () => {{ {body} }});\n\
             test('hermetic sign in extra later', {{ tag: ['@staging'] }}, async () => {{ {body} }});\n");
    write(spec, &source("throw 0;"));
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    write(spec, &source(""));
    git(&["commit", "--quiet", "-am", "head"]);
    let head = git(&["rev-parse", "HEAD"]);

    let tests = changed_tests(repo.path(), &base, &head, &[spec.to_string()], None).unwrap();
    assert_eq!(tests, [id(spec, "hermetic sign in"), id(spec, "hermetic sign in extra"), id(spec, "hermetic sign in extra later")]);
    let cas_root = tempfile::tempdir().unwrap();
    let passing = || super::super::PassingTests::new(cas_root.path(), repo.path(), &head);
    for target in &tests {
        let _ = std::fs::remove_file(repo.path().join(".ran"));
        execute_tests(cas_root.path(), repo.path(), &head, "playwright", None, std::slice::from_ref(target), None, &[]).unwrap();
        let ran = std::fs::read_to_string(repo.path().join(".ran")).unwrap();
        assert_eq!(ran.lines().collect::<Vec<_>>(), vec![target.name.as_str(); 1], "{target:?}");
    }
    let proof = execute_tests(cas_root.path(), repo.path(), &head, "playwright", None, &tests, None, &[]).unwrap();
    assert_eq!((proof.consecutive_passes, &proof.tests), (super::super::stability::REQUIRED_PASSES, &tests));
    assert!(super::super::stability::missing(&passing(), &tests).is_empty());
    // The prescribed command names that config, and runs as printed.
    let config = "playwright.hermetic.config.js";
    let prescribed = super::super::stability::rerun_commands(cas_root.path(), repo.path(), "HEAD", &tests);
    assert_eq!(prescribed.len(), 1);
    assert!(prescribed[0].contains(&format!("-- playwright --config {config} {spec}`")), "{prescribed:?}");
    let args: Vec<String> = ["playwright", "--config", config, spec].map(String::from).into();
    let explicit = repo.path().join(invocation(&args).unwrap().config.unwrap());
    execute_tests(cas_root.path(), repo.path(), &head, "playwright", Some(&explicit), &tests, None, &[]).unwrap();
    // An explicit caller config stays authoritative: the default lists no
    // test, and a zero-test run is no proof.
    let default = repo.path().join("playwright.config.js");
    assert!(execute_tests(cas_root.path(), repo.path(), &head, "playwright", Some(&default), &tests, None, &[]).is_err());

    std::fs::rename(local_playwright, external_bin.join("playwright")).unwrap();
    let proof = execute_tests(cas_root.path(), repo.path(), &head, "playwright", Some(&explicit), &tests, None, &[]).unwrap();
    assert_eq!(proof.tests, tests);
}

/// A config-free global test resolves its runner from package metadata;
/// with no evidence the refusal offers each valid form, never a shell
/// metacharacter alternative.
#[test]
fn config_free_test_runner_comes_from_package_evidence_cas_1468() {
    let repo = tempfile::tempdir().unwrap();
    for (package, manifest) in [
        ("web", r#"{"devDependencies":{"vitest":"3"}}"#),
        ("api", r#"{"scripts":{"test":"jest --ci"}}"#),
        ("bare", "{}"),
    ] {
        std::fs::create_dir_all(repo.path().join(package)).unwrap();
        std::fs::write(repo.path().join(package).join("package.json"), manifest).unwrap();
        std::fs::write(
            repo.path().join(package).join("a.test.ts"),
            "test('a', () => {});",
        )
        .unwrap();
    }
    std::fs::create_dir_all(repo.path().join("bin/node_modules/.bin")).unwrap();
    std::fs::write(repo.path().join("bin/node_modules/.bin/vitest"), "").unwrap();
    std::fs::write(repo.path().join("bin/a.test.ts"), "test('a', () => {});").unwrap();

    assert_eq!(runner_hint(repo.path(), "web/a.test.ts"), Some("vitest"));
    assert_eq!(runner_hint(repo.path(), "api/a.test.ts"), Some("jest"));
    // GH #2055 (cas-6aa9): a node:test file in a Jest package uses Node's runner.
    std::fs::write(
        repo.path().join("api/app-boot.test.cjs"),
        "const { test } = require('node:test');\ntest('boots', () => {});\n",
    )
    .unwrap();
    assert_eq!(runner_hint(repo.path(), "api/app-boot.test.cjs"), Some("node --test"));
    std::fs::write(repo.path().join("api/browser.test.mjs"),
        "import { test } from 'node:test';\nimport { chromium } from '@playwright/test';\ntest('opens', async () => { await chromium.launch(); });\n").unwrap();
    assert_eq!(runner_hint(repo.path(), "api/browser.test.mjs"), Some("node --test"));
    assert_eq!(invocation(&["node".into(), "--test".into(), "api/app-boot.test.cjs".into()]).map(|invocation| invocation.runner), Some("node"));
    assert_eq!(runner_hint(repo.path(), "bin/a.test.ts"), Some("vitest"));
    assert_eq!(runner_hint(repo.path(), "bare/a.test.ts"), None);

    let commands = super::super::stability::rerun_commands(Path::new("/cas"), repo.path(), "HEAD", &[id("bare/a.test.ts", "a")],
    );
    let argv: Vec<_> = commands
        .concat()
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    assert_eq!(
        argv,
        ["jest", "vitest", "playwright"].map(|runner| format!(
            "cas factory worker-check --cas-root /cas -- {runner} bare/a.test.ts"
        ))
    );
}

#[test]
fn javascript_discovery_selects_changed_functions_and_rejects_dynamic_names() {
    let source = "\ndescribe('group', () => {\n  test('unchanged', () => {\n    expect(1).toBe(1);\n  });\n  test('changed', () => {\n    expect(2).toBe(2);\n  });\n});\n";
    assert_eq!(
        source_tests("a.test.ts", source, &[(7, 7)]).unwrap(),
        [id("a.test.ts", &["group", "changed"].join(" "))]
    );
    assert_eq!(
        source_tests("a.test.ts", source, &[(2, 2)]).unwrap(),
        [
            id("a.test.ts", &["group", "unchanged"].join(" ")),
            id("a.test.ts", &["group", "changed"].join(" "))
        ]
    );
    for source in [
        "test(title, () => {});",
        "test('case_id', callback);",
        "describe('suite_id', declareTests);",
    ] {
        assert!(
            source_tests("a.test.ts", source, &[(1, 1)]).is_err(),
            "{source}"
        );
    }
    // GH #1977/#1978: an `.each` table registers one runtime test per row.
    let rows = "describe.each(['x'])('suite %s', () => {\n  it.each([1, 2])('row %i', () => {});\n});";
    let template = Identity { parameterized: true, ..id("a.test.ts", "suite %s row %i") };
    assert_eq!(source_tests("a.test.ts", rows, &[(2, 2)]).unwrap(), [template.clone()]);
    let runtime = [id("a.test.ts", "suite x row 2"), id("a.test.ts", "suite x other 2")];
    assert_eq!(runtime.map(|row| template.selects(&row)), [true, false]);
    // GH #2093: escaped quotes in a static literal are still a static title.
    let escaped = "it('reads each post\\'s \\\"depth\\\" from its creator\\'s capture', () => {});";
    assert_eq!(
        source_tests("a.test.ts", escaped, &[(1, 1)]).unwrap(),
        [id("a.test.ts", "reads each post's \"depth\" from its creator's capture")]
    );
    let unicode = "it('a\\u0041', () => {});";
    assert!(source_tests("a.test.ts", unicode, &[(1, 1)]).is_err());
    // GH #2112: a parameterized describe around a static test title selects
    // that test under every runtime suite name; the test title stays literal.
    let looped = "for (const [mode, api] of rows) test.describe(api, () => {\n  test('p100%_ok', () => {});\n});\ntest.describe(`ssr_${mode}_run`, () => {\n  test('defers_ok', () => {});\n});";
    let wildcard = |name: &str| Identity { parameterized: true, ..id("a.test.ts", name) };
    let (dynamic, interpolated) = (wildcard("%s p100%_ok"), wildcard("ssr_%s_run defers_ok"));
    assert_eq!(source_tests("a.test.ts", looped, &[(2, 2)]).unwrap(), [dynamic.clone()]);
    assert_eq!(source_tests("a.test.ts", looped, &[(5, 5)]).unwrap(), [interpolated]);
    assert_eq!(
        [("a.test.ts", "api_hangs p100%_ok"), ("a.test.ts", "p100%_ok_x")]
            .map(|(path, name)| dynamic.selects(&id(path, name))),
        [true, false]
    );
    // GH #1973: a TypeScript generic over an import type parses.
    let generic = "vi.mock('vue-i18n', async importOriginal => ({\n  ...(await importOriginal<typeof import('vue-i18n')>()),\n}));\nit('a', () => { expect(1).toBe(1); });";
    assert_eq!(source_tests("a.test.ts", generic, &[(1, 4)]).unwrap(), [id("a.test.ts", "a")]);
    assert_eq!(
        changed_lines("@@ -7 +7,0 @@\n-x\n@@ -10 +9,2 @@\n+y\n+z").unwrap(),
        [(8, 7), (9, 10)]
    );
    assert!(!allowed_args(&["vitest".into(), "--retry=3".into()]));
    assert!(!allowed_args(&["jest".into(), "../a.test.js".into()]));
    // GH #1985, #1992, #1973, #1978, #1998: the shapes worker discipline and
    // package scripts use, plus a package-local jest config.
    let parse = |command: &str| {
        invocation(&command.split(' ').map(String::from).collect::<Vec<_>>())
    };
    let file = || vec!["src/a.spec.ts".to_string()];
    for (command, runner, config) in [
        ("npx vitest run src/a.spec.ts", "vitest", None),
        ("pnpm exec vitest run src/a.spec.ts", "vitest", None),
        ("npx jest src/a.spec.ts --runInBand", "jest", None),
        ("npx jest -t name src/a.spec.ts", "jest", None),
        ("pnpm exec jest --config jest.conversations.config.js --runInBand src/a.spec.ts", "jest", Some("jest.conversations.config.js")),
        ("yarn playwright test -c e2e/playwright.config.ts src/a.spec.ts", "playwright", Some("e2e/playwright.config.ts")),
    ] {
        assert_eq!(
            parse(command),
            Some(Invocation { runner, config: config.map(String::from), files: file() }),
            "{command}"
        );
    }
    for command in ["vitest run --retry 2 src/a.spec.ts", "jest --config ../x.js src/a.spec.ts"] {
        assert_eq!(parse(command), None, "{command}");
    }
    // Exact command shapes supplied in the G-61 reports. Caller filters
    // cannot narrow the capped run's own source-derived selection.
    for (issue, command) in [
        (2058, "jest apps/backend/test/inbox-analysis-pool.integration.ts --config apps/backend/test/jest-inbox-tools.integration.config.js"),
        (2059, "jest apps/backend/test/workspace-reports.integration.ts --config test/jest-workspace-reports.integration.config.js"),
        (2064, "jest apps/backend/test/inbox-tools.integration.ts --config apps/backend/test/jest-inbox-tools.integration.config.js --runInBand --testNamePattern=positive-filter"),
        (2064, "jest apps/backend/test/inbox-analysis-pool.integration.ts --config apps/backend/test/jest-inbox-tools.integration.config.js -t positive-filter"),
        (2066, "pnpm exec jest apps/backend/test/sales-opportunity.integration.ts --config test/jest-sales-opportunity.integration.config.js --runInBand"),
    ] {
        assert!(parse(command).is_some(), "GH #{issue}: {command}");
    }
    let aliased = "import { test as check } from 'vitest'; check('case_id', () => {});";
    assert_eq!(
        source_tests("a.test.ts", aliased, &[(1, 1)]).unwrap(),
        [id("a.test.ts", "case_id")]
    );
    for source in [
        "test('x', {retry: 2}, () => {});",
        "jest.retryTimes(2); test('x', () => {});",
    ] {
        assert!(source_tests("a.test.ts", source, &[(1, 1)]).is_err());
    }
    let scoped_retry =
        "test('selected', () => {});\ntest('unchanged', { retry: 2 }, () => {});";
    assert_eq!(
        source_tests("a.test.ts", scoped_retry, &[(1, 1)]).unwrap(),
        [id("a.test.ts", "selected")]
    );

    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "--quiet"]);
    let original =
        "\ntest('case_1', () => expect(1).toBe(1)); test('case_2', () => expect(2).toBe(2));\n";
    std::fs::write(repo.path().join("a.test.ts"), original).unwrap();
    git(&["add", "a.test.ts"]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(
        repo.path().join("a.test.ts"),
        original.replace("expect(2)", "expect(3)"),
    )
    .unwrap();
    git(&["add", "a.test.ts"]);
    git(&["commit", "--quiet", "-m", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    assert_eq!(
        changed_tests(repo.path(), &base, &head, &["a.test.ts".into()], None).unwrap(),
        [id("a.test.ts", "case_2")]
    );
    std::fs::write(repo.path().join("a.test.ts"), "declareTests();").unwrap();
    git(&["add", "a.test.ts"]);
    git(&["commit", "--quiet", "-m", "factory"]);
    assert!(
        changed_tests(
            repo.path(),
            &head,
            &git(&["rev-parse", "HEAD"]),
            &["a.test.ts".into()],
            None
        )
        .is_err()
    );
    let cas_root = tempfile::tempdir().unwrap();
    let error = execute(
        cas_root.path(),
        &["vitest".into(), "a.test.ts".into()],
        repo.path(),
        &[],
    )
    .unwrap_err();
    assert!(error.is::<IsolatedCheckoutRequired>());
}

#[test]
fn shared_paste_callback_selects_declared_expanded_cases_cas_13c9() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let path = "paste-content.journey.ts";
    let source = r#"import { test, expect } from '@playwright/test';
for (const [width, height, colorScheme] of [[1440, 800, 'light'], [1440, 800, 'dark'], [390, 844, 'light'], [390, 844, 'dark']] as const) {
  test.describe(`composer paste ${width} ${colorScheme}`, () => {
    const run: Parameters<typeof test>[2] = async () => {
      expect(1 + 1).toBe(2);
    };
    if (width === 1440 && colorScheme === 'light') {
      // cas-stability-identities: ["composer paste 1440 light HUB-J24 paste content into the composer"]
      test('HUB-J24 paste content into the composer', run);
    } else {
      // cas-stability-identities: ["composer paste 1440 dark HUB-J24 paste content 1440 dark", "composer paste 390 light HUB-J24 paste content 390 light", "composer paste 390 dark HUB-J24 paste content 390 dark"]
      test(`HUB-J24 paste content ${width} ${colorScheme}`, { tag: '@part' }, run);
    }
  });
}
test('unrelated', () => { throw new Error('must remain unselected'); });
"#;
    git(&["init", "--quiet"]);
    std::fs::write(repo.path().join(path), source).unwrap();
    git(&["add", path]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(
        repo.path().join(path),
        source.replace("expect(1 + 1).toBe(2)", "expect(1 + 2).toBe(3)"),
    )
    .unwrap();
    git(&["add", path]);
    git(&["commit", "--quiet", "-m", "shared body changed"]);
    let head = git(&["rev-parse", "HEAD"]);
    let expected = [
        id(
            path,
            "composer paste 1440 dark HUB-J24 paste content 1440 dark",
        ),
        id(
            path,
            "composer paste 1440 light HUB-J24 paste content into the composer",
        ),
        id(
            path,
            "composer paste 390 dark HUB-J24 paste content 390 dark",
        ),
        id(
            path,
            "composer paste 390 light HUB-J24 paste content 390 light",
        ),
    ];
    assert_eq!(
        changed_tests(repo.path(), &base, &head, &[path.into()], None).unwrap(),
        expected
    );
    for invalid in [
        source.replace("const run:", "let run:"),
        source.replace("}, run);", "}, missing);"),
        source.replace(
            "async () => {\n      expect(1 + 1).toBe(2);\n    }",
            "importedCallback",
        ),
        source.replace(
            "[\"composer paste 1440 light HUB-J24 paste content into the composer\"]",
            "[\"duplicate_id\", \"duplicate_id\"]",
        ),
        source.replace(
            "[\"composer paste 1440 light HUB-J24 paste content into the composer\"]",
            "[]",
        ),
    ] {
        assert!(source_tests(path, &invalid, &[(1, usize::MAX)]).is_err());
    }
    let shadowed = "const run = async () => {};\ntest.describe('suite', (run) => {\n// cas-stability-identities: [\"suite case_1\"]\ntest('case_1', run);\n});";
    assert!(source_tests(path, shadowed, &[(1, usize::MAX)]).is_err());
    let duplicate_sites = "const run = async () => {};\n// cas-stability-identities: [\"case_1\"]\ntest('case_1', run);\n// cas-stability-identities: [\"case_1\"]\ntest('case_2', run);";
    assert!(source_tests(path, duplicate_sites, &[(1, usize::MAX)]).is_err());
    for changed in [
        source.replace("1440, 800", "1280, 800"),
        source.replace("width === 1440", "width === 1280"),
    ] {
        std::fs::write(repo.path().join(path), changed).unwrap();
        git(&["add", path]);
        git(&["commit", "--quiet", "-m", "control header changed"]);
        assert_eq!(
            changed_tests(
                repo.path(),
                &base,
                &git(&["rev-parse", "HEAD"]),
                &[path.into()],
                None
            )
            .unwrap(),
            expected
        );
    }
}

#[test]
fn declared_playwright_discovery_requires_exact_registration_expansions_cas_13c9() {
    let path = "hub-web/e2e/paste.journey.ts";
    let sites = [DeclaredSite {
        line: 8,
        column: 5,
        names: vec!["suite case_1".into(), "suite case_2".into()],
    }];
    let spec = |name: &str| {
        json!({"title":name,"file":"paste.journey.ts","line":8,"column":5,
        "tests":[{"projectId":"journeys","results":[]}]})
    };
    let report = json!({"config":{"rootDir":"/project/hub-web/e2e"},"errors":[],"suites":[
        {"title":"paste.journey.ts","column":0,"specs":[],"suites":[
            {"title":"suite","column":1,"specs":[spec("case_1"),spec("case_2")],"suites":[]}]}]});
    validate_declared_discovery(Path::new("/project"), &report, path, &sites).unwrap();
    for variant in 0..6 {
        let mut invalid = report.clone();
        let specs = invalid["suites"][0]["suites"][0]["specs"]
            .as_array_mut()
            .unwrap();
        match variant {
            0 => {
                specs.pop();
            }
            1 => {
                specs.push(spec("case_extra"));
            }
            2 => {
                specs[0]["line"] = json!(9);
            }
            3 => {
                specs[0]["column"] = json!(6);
            }
            4 => {
                specs.push(specs[0].clone());
            }
            5 => {
                let mut misplaced = specs[0].clone();
                misplaced["line"] = json!(9);
                specs.push(misplaced);
            }
            _ => unreachable!(),
        }
        assert!(
            validate_declared_discovery(Path::new("/project"), &invalid, path, &sites).is_err(),
            "variant {variant}"
        );
    }
    let mut second_project = report.clone();
    for spec in second_project["suites"][0]["suites"][0]["specs"]
        .as_array_mut()
        .unwrap()
    {
        spec["tests"]
            .as_array_mut()
            .unwrap()
            .push(json!({"projectId":"second","results":[]}));
    }
    validate_declared_discovery(Path::new("/project"), &second_project, path, &sites).unwrap();
    second_project["suites"][0]["suites"][0]["specs"][0]["tests"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(
        validate_declared_discovery(Path::new("/project"), &second_project, path, &sites)
            .is_err()
    );
}

/// GH #2221: a spec generating tests from a JSON catalogue owes whole-spec
/// proof when the catalogue alone changes, when its import switches to
/// another existing catalogue, or when both spec and catalogue change.
#[test]
fn changed_json_catalogue_refuses_static_selection_of_its_spec() {
    use super::super::{stability, widened::Scope};
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let spec = "src/__scenarios__/acceptance.spec.ts";
    let catalogue = "src/__scenarios__/scenarios.json";
    let write = |path: &str, body: &str| {
        std::fs::create_dir_all(repo.path().join(path).parent().unwrap()).unwrap();
        std::fs::write(repo.path().join(path), body).unwrap();
    };
    let source = |data: &str, metadata: &str| format!("import cases from './{data}';\n\
            it('the baseline lists only real scenario tests', () => {{ {metadata} }});\n\
            for (const [channel, listed] of cases) {{ const test = listed ? it.failing : it; test(channel, async () => {{}}); }}\n");
    let commit = |message: &str| {
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", message]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "--quiet", "-b", "main"]);
    write(catalogue, "[[\"sms\", false]]");
    write("src/__scenarios__/legacy.json", "[[\"fax\", true]]");
    write(spec, &source("scenarios.json", ""));
    let labels = "src/__scenarios__/labels.spec.ts";
    write(labels, "import locale from './scenarios.json';\nconst t = (key: string) => {\n  let value: any = locale;\n\
            for (const part of key.split('.')) value = value?.[part];\n  return String(value ?? key);\n};\n\
            describe('workbench', () => {\n  beforeEach(() => { vi.stubGlobal('useI18n', () => ({ t })); });\n  it('names the first channel', () => {});\n});\n");
    write("src/__scenarios__/copy.spec.ts", "it('locks the subject', () => {\n  const en = require('./scenarios.json') as Record<string, string>;\n  expect(en.subject).toBe('x');\n});\n");
    write("src/__scenarios__/settings.test.ts", "import en from './scenarios.json';\n\
            const render = () => mount(View, { global: { plugins: [createI18n({ legacy: false, locale: 'en', messages: { en } })] } });\n\
            it('renders', () => { render(); });\n");
    let constructed = "src/__scenarios__/i18n.test.ts";
    write(constructed, "import en from './scenarios.json';\nconst i18n = createI18n({ legacy: false, locale: 'en', messages: { en } });\n\
            it('renders', () => { mount(View, { global: { plugins: [i18n] } }); });\n");
    let titled = "src/__scenarios__/handoff.spec.ts";
    write(titled, "import en from './scenarios.json';\nfor (const plan of [{ id: 'solo', cta: en[0][0] }] as const) {\n\
            test(`signed out, \"${plan.cta}\" asks`, async () => {});\n}\n");
    let script = "docs/evidence/scripts/report.cjs";
    let derived = "src/__scenarios__/derived.spec.ts";
    write(derived, "import cases from './scenarios.json';\nconst rows = cases.filter(([, listed]) => !listed);\n\
            const check = (channel) => it(`sends ${channel}`, () => {});\nfor (const [channel] of rows) check(channel);\n");
    let external = "src/__scenarios__/external.spec.ts";
    write(external, "import rows from './scenarios.json';\nimport { registerCases } from './register';\nregisterCases(rows);\n");
    let base = commit("base");

    write(catalogue, "[[\"sms\", false], [\"email\", true]]");
    write("docs/evidence/scripts/dump.json", "[]");
    write(script, "const dump = require('./dump.json');\nconst { match } = require('./match.cjs');\nconsole.log(match(dump));\n");
    let catalogue_only = commit("catalogue only");
    let required = stability::requirements(repo.path(), &catalogue_only, &base, &[catalogue.into(), script.into(), "docs/evidence/scripts/dump.json".into()], None).unwrap();
    assert_eq!(required, (Vec::new(), [spec, derived, external, titled, constructed].map(|path| Scope::File(path.into())).into_iter().collect::<BTreeSet<_>>().into_iter().collect()));
    write(labels, "const t = (key: string) => key;\ndescribe('workbench', () => {\n\
            beforeEach(() => { vi.stubGlobal('useI18n', () => ({ t })); });\n  it('names the first channel', () => { t('x'); });\n});\n");
    let dropped = commit("drop the read-only import");
    assert_eq!(changed_tests(repo.path(), &catalogue_only, &dropped, &[labels.into()], None).unwrap(),
        [id(labels, "workbench names the first channel")]);

    write(spec, &source("legacy.json", "expect(1).toBe(1);"));
    let switched = commit("switch catalogue");
    assert!(changed_tests(repo.path(), &catalogue_only, &switched, &[spec.into()], None).is_err());

    write(catalogue, "[[\"sms\", true]]");
    write(spec, &source("scenarios.json", "expect(2).toBe(2);"));
    let both = commit("harness and catalogue");
    assert!(changed_tests(repo.path(), &base, &both, &[spec.into()], None).is_err());
    assert_eq!(super::super::widened::scope(repo.path(), spec), Some(Scope::File(spec.into())));

    let locale = "src/__scenarios__/en.json";
    let billing = "src/__scenarios__/billing.spec.ts";
    let dynamic = "src/__scenarios__/dynamic.spec.ts";
    let unresolved = "src/__scenarios__/unresolved.spec.ts";
    let mutating = "src/__scenarios__/mutating.spec.ts";
    let billing_source = "import en from './en.json';\nit(en.billing['cta'], () => {});\nit('static billing case', () => { oldCheck(); });\n";
    write(billing, billing_source);
    write(dynamic, "import en from './en.json';\nit(en.billing[plan], () => {});\n");
    write(unresolved, "import en from './en.json';\nimport { registerCases } from './register';\nregisterCases(en);\n");
    write(mutating, "import en from './en.json';\nen.billing.cta = 'Stub';\nit(en.billing.cta, () => {});\n");
    write(locale, r#"{"billing":{"cta":"Subscribe"}}"#);
    let locale_base = commit("locale consumers");
    let added_key = r#"{"billing":{"cta":"Subscribe"},"settings":{"saving":"Saving"}}"#;
    write(locale, added_key);
    let additive = commit("add an independent saving label");
    write(locale, r#"{"billing":{"cta":"Choose a plan"},"settings":{"saving":"Saving"}}"#);
    let renamed = commit("change the billing registration title");
    write(locale, added_key);
    write(billing, &billing_source.replace("oldCheck()", "newCheck()"));
    let mixed = commit("restore the billing title and edit a static case");
    write(locale, "{");
    let malformed = commit("malformed catalogue");
    std::fs::remove_file(repo.path().join(locale)).unwrap();
    let missing = commit("missing catalogue");

    let landed_ranges = [(locale_base.clone(), mixed.clone())];
    for (base, head, ranges, requires_billing) in [
        (additive.as_str(), &renamed, None, true),
        (&locale_base, &additive, None, false),
        (&locale_base, &mixed, None, false),
        (&mixed, &mixed, Some(landed_ranges.as_slice()), false),
        (&locale_base, &malformed, None, true),
        (&locale_base, &missing, None, true),
        ("missing-proof-base", &additive, None, true),
    ] {
        let (tests, widened) = stability::requirements(repo.path(), head, base, &[locale.into()], ranges).unwrap();
        assert!(tests.is_empty());
        let mut expected = [dynamic, unresolved, mutating].map(|path| Scope::File(path.into())).into_iter().collect::<BTreeSet<_>>();
        if requires_billing { expected.insert(Scope::File(billing.into())); }
        assert_eq!(widened.into_iter().collect::<BTreeSet<_>>(), expected, "{base}..{head}");
    }
    assert_eq!(changed_tests(repo.path(), &locale_base, &mixed, &[billing.into()], None).unwrap(),
        [id(billing, "static billing case")]);
}

/// GH #1977, #2000, #1971: park asks only for tests the task's own
/// commits changed in the delivered tree.
#[test]
fn park_requires_only_tests_the_delivery_changed_at_its_tip() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let spec = "a.spec.ts";
    let commit = |source: &str, message: &str| {
        std::fs::write(repo.path().join(spec), source).unwrap();
        git(&["add", spec]);
        git(&["commit", "--quiet", "-m", message]);
        git(&["rev-parse", "HEAD"])
    };
    let file = |table: &str, own: &str, foreign: &str| format!(
        "it.each([{table}])('row %s', () => {{}});\nit('own', () => {{ {own} }});\nit('foreign', () => {{ {foreign} }});\n"
    );
    git(&["init", "--quiet", "-b", "main"]);
    let base = commit(&file("1", "", ""), "base");
    git(&["checkout", "--quiet", "-b", "lane"]);
    // #1977: an edited table row, then restored, is not in the net delivery.
    let edited = commit(&file("1, 2", "", ""), "cas-1 edit row");
    // #1971: another author's commit on the lane changes its own test.
    let foreign = commit(&file("1, 2", "", "foreign();"), "foreign PR work");
    // #2000: the target edits its table; the lane merges the target.
    git(&["checkout", "--quiet", "main"]);
    commit(&file("3", "", ""), "target edits its table");
    git(&["checkout", "--quiet", "lane"]);
    // The table conflicts; the merge resolves to the target's row.
    let _ = Command::new("git")
        .current_dir(repo.path())
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
        .args(["merge", "--quiet", "--no-ff", "--no-commit", "main"])
        .output()
        .unwrap();
    std::fs::write(repo.path().join(spec), file("3", "", "foreign();")).unwrap();
    git(&["add", spec]);
    git(&["commit", "--quiet", "-m", "merge main"]);
    let merge = git(&["rev-parse", "HEAD"]);
    let head = commit(&file("3", "own();", "foreign();"), "cas-1 own test");
    let ranges = [(base, edited), (merge, head.clone())];
    let required = crate::factory_worker_check::stability::required(
        repo.path(), &head, "main", &[spec.into()], Some(&ranges),
    )
    .unwrap();
    assert_eq!(required, [id(spec, "own")], "foreign commit {foreign}");
}

#[test]
fn javascript_reports_require_every_selected_test_and_reject_failure_or_extra_execution() {
    let repo = Path::new("/project");
    let selected = [id("a.test.js", "group changed")];
    for runner in ["vitest", "jest"] {
        let passing = json!({"success":true,"testResults":[{"name":"/project/a.test.js","status":"passed", "assertionResults":[
            {"fullName":"group changed","status":"passed"}, {"fullName":"unchanged","status":"pending"}]}]});
        validate_report(runner, repo, &passing, &selected, 1).unwrap();
        for status in ["failed", "pending", "skipped"] {
            let mut failed = passing.clone();
            failed["testResults"][0]["assertionResults"][0]["status"] = json!(status);
            assert!(validate_report(runner, repo, &failed, &selected, 1).is_err());
        }
        let mut extra = passing.clone();
        extra["testResults"][0]["assertionResults"][1]["status"] = json!("passed");
        assert!(validate_report(runner, repo, &extra, &selected, 1).is_err());
        assert!(validate_report(runner, repo, &passing, &selected, 5).is_err());
        let mut retried = passing.clone();
        retried["testResults"][0]["assertionResults"][0]["invocations"] = json!(2);
        assert!(validate_report(runner, repo, &retried, &selected, 1).is_err());
        // GH #1978: a template is proved when every row it selects passes.
        let template = [Identity { parameterized: true, ..id("a.test.js", "row %s") }];
        let rows = json!({"success":true,"testResults":[{"name":"/project/a.test.js","status":"passed", "assertionResults":[
            {"fullName":"row a","status":"passed"}, {"fullName":"row b","status":"passed"}]}]});
        validate_report(runner, repo, &rows, &template, 1).unwrap();
        let indexed = [Identity { parameterized: true, ..id("a.test.js", "row $#") }];
        let mut index_rows = rows.clone();
        index_rows["testResults"][0]["assertionResults"] = json!([
            {"fullName":"row 0","status":"passed"}, {"fullName":"row 1","status":"passed"}]);
        validate_report(runner, repo, &index_rows, &indexed, 1).unwrap();
        // GH #2138: two passing rows with one static title prove it and count as two.
        let mut shared = rows.clone();
        shared["testResults"][0]["assertionResults"] = json!([
            {"fullName":"group changed","status":"passed"}, {"fullName":"group changed","status":"passed"}]);
        assert_eq!(validate_report(runner, repo, &shared, &selected, 1).unwrap().0, 2);
        // GH #2225, #2252: `$field` rows that expand to one title prove the template.
        let field = [Identity { parameterized: true, ..id("a.test.js", "case $name") }];
        let mut field_rows = rows.clone();
        field_rows["testResults"][0]["assertionResults"] = json!([
            {"fullName":"case alpha","status":"passed"}, {"fullName":"case alpha","status":"passed"}]);
        assert_eq!(validate_report(runner, repo, &field_rows, &field, 1).unwrap().0, 2);
        let mut failed_row = rows.clone();
        failed_row["testResults"][0]["assertionResults"][1]["status"] = json!("failed");
        assert!(validate_report(runner, repo, &failed_row, &template, 1).is_err());
    }
}

/// GH #2216, #2258, #2138: `%s`, `$property` and static `it.each` titles
/// own every expanded row, including rows Vitest names identically. The
/// rows are Vitest 4.0.18's JSON report for this source.
#[test]
fn vitest_table_templates_own_every_expanded_row_cas_c1df() {
    let source = "describe('creator', () => {\n  it.each([{ compact: false }, { compact: true }])('menu (compact=$compact)', () => {});\n  it.each([['Funnel Drop', 'a'], ['Funnel Drop', 'b'], ['AIDA', 'c']])('hands post chat %s to the writer', () => {});\n  it.each([{ n: 1 }, { n: 2 }])('keeps input intact', () => {});\n});";
    let templates = source_tests("a.test.ts", source, &[(1, 5)]).unwrap();
    assert_eq!(templates.len(), 3);
    let rows = ["menu (compact=false)", "menu (compact=true)", "hands post chat Funnel Drop to the writer",
        "hands post chat Funnel Drop to the writer", "hands post chat AIDA to the writer", "keeps input intact", "keeps input intact"]
        .map(|name| json!({"fullName": format!("creator {name}"), "status": "passed"}));
    let report = json!({"success": true, "testResults": [{"name": "/project/a.test.ts", "status": "passed", "assertionResults": rows}]});
    validate_report("vitest", Path::new("/project"), &report, &templates, 1).unwrap();
    // A failing duplicate row, or a template with no row, cannot be accepted.
    let mut failed = report.clone();
    failed["testResults"][0]["assertionResults"][3]["status"] = json!("failed");
    assert!(validate_report("vitest", Path::new("/project"), &failed, &templates, 1).is_err());
    let mut missing = report.clone();
    missing["testResults"][0]["assertionResults"].as_array_mut().unwrap().truncate(5);
    assert!(validate_report("vitest", Path::new("/project"), &missing, &templates, 1).is_err());
    // The source tables name the rows each template expands to, whatever any
    // run reports: Vitest 4.0.18's own names for this source.
    let expected = source_rows("a.test.ts", source).unwrap();
    let derived: BTreeMap<_, _> = expected.values().flatten().map(|(name, rows)| (name.as_str(), *rows)).collect();
    assert_eq!(derived, BTreeMap::from([
        ("creator hands post chat AIDA to the writer", 1), ("creator hands post chat Funnel Drop to the writer", 2),
        ("creator keeps input intact", 2), ("creator menu (compact=false)", 1), ("creator menu (compact=true)", 1),
    ]));
    let repo = Path::new("/project");
    let iterate = |report: &Value, bad: Option<(usize, &Value)>| verify_run("vitest", repo, &templates, &expected, false, |iteration| {
        Ok((Ok(()), bad.filter(|(at, _)| *at == iteration).map_or(report, |(_, bad)| bad).clone()))
    });
    iterate(&report, None).expect("complete selection is accepted");
    let mut one_duplicate = report.clone();
    one_duplicate["testResults"][0]["assertionResults"].as_array_mut().unwrap().remove(6);
    assert_eq!(one_duplicate["testResults"][0]["assertionResults"].as_array().unwrap().len(), 6);
    assert!(verify_run("vitest", repo, &templates, &expected, false, |_| Ok((Ok(()), one_duplicate.clone()))).is_err());
    for lost in 0..1 {
        assert!(iterate(&report, Some((lost, &one_duplicate))).is_err(), "iteration {lost} lost one duplicate row");
    }
    // The same number of rows, one of them the wrong one: the second
    // "keeps input intact" ran as a second "menu (compact=true)".
    let mut swapped = report.clone();
    swapped["testResults"][0]["assertionResults"][6]["fullName"] = json!("creator menu (compact=true)");
    assert_eq!(swapped["testResults"][0]["assertionResults"].as_array().unwrap().len(), 7);
    assert!(iterate(&report, Some((0, &swapped))).is_err());
    // A table the source cannot expand (a variable) is refused rather than
    // trusted to what a run happened to report; the same report is accepted
    // when no expectation is demanded.
    let variable = "const table = [1, 2];\nit.each(table)('row %i', () => {});";
    let variable_templates = source_tests("a.test.ts", variable, &[(2, 2)]).unwrap();
    let variable_report = json!({"success": true, "testResults": [{"name": "/project/a.test.ts", "status": "passed",
        "assertionResults": [{"fullName": "row 1", "status": "passed"}, {"fullName": "row 2", "status": "passed"}]}]});
    let variable_expected = source_rows("a.test.ts", variable).unwrap();
    assert!(variable_expected.is_empty());
    validate_report("vitest", repo, &variable_report, &variable_templates, 1).unwrap();
    assert!(verify_run("vitest", repo, &variable_templates, &variable_expected, false, |_| Ok((Ok(()), variable_report.clone()))).is_err());
    let mut whole = variable_report.clone();
    whole["testResults"][0]["assertionResults"].as_array_mut().unwrap()
        .extend([json!({"fullName": "unchanged", "status": "passed"}), json!({"fullName": "parked", "status": "skipped"})]);
    let result = verify_run("vitest", repo, &variable_templates, &variable_expected, true,
        |_| Ok((Ok(()), whole.clone()))).unwrap();
    assert_eq!(result.0, 3);
}

/// The names derived from a source table are the ones Vitest 4.0.18 printed
/// for this exact source (probed with `vitest run --reporter=json`); a table
/// or title whose rendering is not known derives nothing.
#[test]
fn derived_table_names_match_vitest_4_0_18_cas_c1df() {
    let source = r#"describe('p', () => {
  it.each([{ compact: false }, { compact: true }])('prop bool $compact', () => {});
  it.each([{ s: 'x' }, { s: '' }])('prop str $s', () => {});
  it.each([{ n: 1 }, { n: -2 }, { n: 1.5 }, { n: 0 }])('prop num $n', () => {});
  it.each([{ v: null }, { v: undefined }])('prop nullish $v', () => {});
  it.each([{ a: 1, b: 'q' }, { a: 2, b: 'r' }])('two $a and $b and $a', () => {});
  it.each([{ a: 1 }])('missing $zzz here', () => {});
  it.each([['Funnel Drop', 'a'], ['AIDA', 'c']])('pct %s then %s', () => {});
  it.each([['x'], ['y']])('pct one %s', () => {});
  it.each(['p', 'q'])('flat %s', () => {});
  it.each([[true, null, undefined]])('lit %s %s %s', () => {});
  it.each([['a', 'b']])('extra %s', () => {});
  it.each([['a']])('short %s %s', () => {});
  it.each([['a'], ['b']])('index %# %$ %s', () => {});
  it.each([{ n: 1 }, { n: 2 }])('static title', () => {});
  it.each(['p', 'q'] as const)('const flat %s', () => {});
  it.each([{ s: 'x', on: true }] satisfies Row[])('const prop $s $on', () => {});
  it.each(['en', 'es'] as const)(
    'keeps the draft destination and follow-up without exposing the internal ID in %s',
    () => {});
});"#;
    let derived: BTreeMap<String, usize> = source_rows("a.test.ts", source).unwrap().into_values().flatten().collect();
    let printed = ["p prop bool false", "p prop bool true", "p prop str 'x'", "p prop str ''", "p prop num 1", "p prop num -2",
        "p prop num 1.5", "p prop num +0", "p prop nullish null", "p prop nullish undefined", "p two 1 and 'q' and 1",
        "p two 2 and 'r' and 2", "p missing undefined here", "p pct Funnel Drop then a", "p pct AIDA then c", "p pct one x",
        "p pct one y", "p flat p", "p flat q", "p lit true null undefined", "p extra a", "p short a undefined", "p index 0 1 a",
        "p index 1 2 b", "p static title", "p static title", "p const flat p", "p const flat q", "p const prop 'x' true",
        "p keeps the draft destination and follow-up without exposing the internal ID in en",
        "p keeps the draft destination and follow-up without exposing the internal ID in es"];
    let mut expected = BTreeMap::new();
    for name in printed { *expected.entry(name.to_string()).or_default() += 1; }
    assert_eq!(derived, expected);
    for (fragment, title) in [
        ("[1, 2]", "int %d and %i"), ("[['a']]", "percent %% and %s"), ("[{ a: 1 }]", "mixed %s and $a"),
        ("[{ s: \"it's\" }]", "quoted $s"), ("[{ s: 'long string value that is well over the forty character threshold' }]", "long $s"),
        ("[[{ k: 1 }]]", "object %s"), ("[[[1, 2]]]", "array %s"), ("[{ a: { b: 1 } }]", "nested $a.b"),
        ("[390, 1440].flatMap(width =>\n      (['idea', 'revision', 'audit_fixes'] as const).map(flow => ({ width, flow }))\n    )",
            "keeps the $flow draft preview above progress without a leave control at $width, then opens Content"),
        ("[\n    { rapid: false, firstSaved: true, lastSaved: true },\n    { rapid: true, firstSaved: false, lastSaved: true }\n  ]",
            "swaps hook slots before saving and reconciles ordered choices: %j"),
        ("[\n      [{ status: 'refused', reason: 'protected_zaprite_source' }, true],\n      [{ status: 'skipped' }, false]\n    ]",
            "maps API outcome %j to an informational protection notice (%s)"),
    ] {
        let unknown = format!("it.each({fragment})('{title}', () => {{}});");
        assert!(source_rows("a.test.ts", &unknown).unwrap().is_empty(), "{title}: rendering is not known exactly");
    }
}

/// GH #2246, #2166: Jest printed `Tests: 2957 passed` while the widened
/// receipt said 2955: tests sharing a name in one file collapsed into one
/// identity. The count is the passing results the runner reported.
#[test]
fn widened_jest_count_is_the_runners_passing_results_gh2246() {
    let report = json!({"success":true,"testResults":[
        {"name":"/project/a.test.js","status":"passed","assertionResults":[
            {"fullName":"pool drains","status":"passed"}, {"fullName":"pool drains","status":"passed"}]},
        // Jest 30 reports a suite holding a pending test as "focused".
        {"name":"/project/b.test.js","status":"focused","assertionResults":[
            {"fullName":"resets","status":"passed"}, {"fullName":"needs db","status":"pending"}]}]});
    assert_eq!(validate_report("jest", Path::new("/project"), &report, &[], 1).unwrap().0, 3);
}

#[test]
fn playwright_report_requires_five_clean_attempts_without_retry() {
    let selected = [id("a.spec.ts", "group changed")];
    let attempt = json!({"expectedStatus":"passed","results":[{"status":"passed","retry":0}]});
    let mut report = json!({"errors":[],"suites":[{"title":"a.spec.ts","column":0,"specs":[],"suites":[
        {"title":"group","column":1,"specs":[{"file":"a.spec.ts","title":"changed","tests":vec![attempt; 5]}],"suites":[]}]}]});
    validate_report("playwright", Path::new("/project"), &report, &selected, 5).unwrap();
    report["suites"][0]["suites"][0]["specs"][0]["tests"][2]["results"][0]["status"] =
        json!("failed");
    assert!(
        validate_report("playwright", Path::new("/project"), &report, &selected, 5).is_err()
    );
    report["suites"][0]["suites"][0]["specs"][0]["tests"][2]["results"][0] =
        json!({"status":"passed","retry":1});
    assert!(
        validate_report("playwright", Path::new("/project"), &report, &selected, 5).is_err()
    );
}

/// GH #2207, replaying Playwright 1.65.1's report for the canonical
/// pattern: `journeys` depends on a `setup` project. The CLI repeat count
/// reaches only the selected project, so setup runs once per run.
#[test]
fn playwright_setup_dependency_runs_once_beside_five_journey_repeats_gh2207() {
    let repo = Path::new("/project");
    let pass = json!({"projectId":"setup","expectedStatus":"passed","results":[{"status":"passed","retry":0}]});
    let journey = json!({"projectId":"journeys","expectedStatus":"passed","results":[{"status":"passed","retry":0}]});
    let mut report = json!({"config":{"rootDir":"/project/tests","projects":[
        {"id":"setup","name":"setup","repeatEach":1}, {"id":"journeys","name":"journeys","repeatEach":5}]},
        "errors":[],"suites":[
        {"title":"journeys/auth.setup.ts","file":"journeys/auth.setup.ts","column":0,"line":0,"specs":[
            {"file":"journeys/auth.setup.ts","title":"seeded session for super-admin","tests":[pass.clone()]},
            {"file":"journeys/auth.setup.ts","title":"seeded session for owner","tests":[pass]}]},
        {"title":"token-login.spec.ts","file":"token-login.spec.ts","column":0,"line":0,"specs":[
            {"file":"token-login.spec.ts","title":"token login lands","tests":vec![journey; 5]}]}]});
    let changed = [id("tests/token-login.spec.ts", "token login lands")];
    assert_eq!(validate_report("playwright", repo, &report, &changed, 5).unwrap().0, 1);
    // A changed setup test still owes its own five runs, not one as a dependency.
    let setup = [id("tests/journeys/auth.setup.ts", "seeded session for owner")];
    assert!(validate_report("playwright", repo, &report, &setup, 5).is_err());
    // A failing dependency still fails the run; its dependents never ran.
    report["suites"][0]["specs"][1]["tests"][0]["results"][0]["status"] = json!("failed");
    for test in report["suites"][1]["specs"][0]["tests"].as_array_mut().unwrap() {
        test["results"] = json!([]);
    }
    assert!(validate_report("playwright", repo, &report, &changed, 5).is_err());
    let once = |project: &str| json!({"projectId":project,"expectedStatus":"passed","results":[{"status":"passed","retry":0}]});
    let mut related = json!({"config":{"rootDir":"/project/tests","projects":[
        {"id":"setup","name":"setup","repeatEach":1}, {"id":"journeys","name":"journeys","repeatEach":1}]},
        "errors":[],"suites":[
        {"title":"journeys/auth.setup.ts","file":"journeys/auth.setup.ts","column":0,"line":0,"specs":[
            {"file":"journeys/auth.setup.ts","title":"seeded session for owner","tests":[once("setup")]}]},
        {"title":"token-login.spec.ts","file":"token-login.spec.ts","column":0,"line":0,"specs":[
            {"file":"token-login.spec.ts","title":"token login lands","tests":[once("journeys")]}]}]});
    let spec = ["tests/token-login.spec.ts"];
    assert_eq!(validate_report_with_inherited("playwright", repo, &related, &[], 1, &BTreeSet::new(), None, &spec).unwrap().0, 1);
    related["suites"][0]["specs"][0]["tests"][0]["projectId"] = json!("journeys");
    assert!(validate_report_with_inherited("playwright", repo, &related, &[], 1, &BTreeSet::new(), None, &spec).is_err());
}

#[test]
fn deletion_beside_legacy_callbacks_only_classifies_surviving_edits_cas_31eb() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(repo.path())
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    let path = "whole-picture.journey.ts";
    let kept = "for (const width of [390, 1280]) {\n  test.describe(`surface ${width}`, () => {\n    const callback = async () => {\n      work();\n    };\n    test(`kept ${width}`, callback);\n  });\n}\n";
    std::fs::write(repo.path().join(path), format!("test('removed', () => {{}});\n\n{kept}")).unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join(path), kept).unwrap();
    git(&["commit", "-qam", "delete unrelated inline test"]);
    let deleted = git(&["rev-parse", "HEAD"]);
    assert!(changed_tests(repo.path(), &base, &deleted, &[path.into()], None).unwrap().is_empty());
    std::fs::write(repo.path().join(path), kept.replace("work();", "changed();")).unwrap();
    git(&["commit", "-qam", "edit callback"]);
    assert!(changed_tests(repo.path(), &deleted, "HEAD", &[path.into()], None).is_err());
}

#[test]
fn multiline_type_import_keeps_changed_test_locations_cas_31eb() {
    let source = "vi.mock('m', async load => ({ ...(await load<typeof import(\n  'm'\n)>()) }));\ntest('before', () => {});\ntest('after', () => { work(); });\n";
    assert_eq!(source_tests("a.test.ts", source, &[(5, 5)]).unwrap(), [id("a.test.ts", "after")]);
}

#[test]
fn javascript_selected_test_runs_once_and_preserves_failure() {
    let tests = [id("a.test.js", "seeded")];
    for fail_at in [None, Some(0)] {
        let mut invocations = 0;
        let result = verify_run("vitest", Path::new("/project"), &tests, &BTreeMap::new(), false, |index| {
            invocations += 1;
            let pass = Some(index) != fail_at;
            Ok((
                if pass { Ok(()) } else { Err("exit status: 1".into()) },
                json!({"success":pass,"testResults":[{"name":"/project/a.test.js", "status":if pass {"passed"} else {"failed"},
                "assertionResults":[{"fullName":"seeded","status":if pass {"passed"} else {"failed"}}]}]}),
            ))
        });
        assert_eq!(result.is_ok(), fail_at.is_none());
        assert_eq!(invocations, 1);
    }
    let passing = json!({"success":true,"testResults":[{"name":"/project/a.test.js","status":"passed",
        "assertionResults":[{"fullName":"seeded","status":"passed"}]}]});
    let error = verify_run("vitest", Path::new("/project"), &tests, &BTreeMap::new(), false,
        |_| Ok((Err("exit status: 1".into()), passing.clone()))).unwrap_err();
    assert!(error.downcast_ref::<ProcessFailed>().is_some_and(|failed| failed.report_passed && failed.iteration == 1), "{error:#}");
    let mut skipped = passing.clone();
    skipped["testResults"][0]["assertionResults"][0]["status"] = json!("skipped");
    let error = validate_report("vitest", Path::new("/project"), &skipped, &tests, 1).unwrap_err();
    assert!(error.downcast_ref::<NotRun>().is_some(), "{error:#}");
    skipped["testResults"][0]["assertionResults"][0]["status"] = json!("failed");
    assert!(validate_report("vitest", Path::new("/project"), &skipped, &tests, 1).unwrap_err().downcast_ref::<NotRun>().is_none());
}

#[cfg(unix)]
#[test]
fn vitest_package_fallback_separates_report_from_process_cas_02a7e() {
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let checkout = tempfile::tempdir().unwrap();
    let repo = checkout.path().canonicalize().unwrap();
    let cas_root = tempfile::tempdir().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    std::fs::write(cas_root.path().join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts.path().display().to_string())).unwrap();
    let route = "route.ts";
    let report = json!({"success":true,"numFailedTests":0,"testResults":[{
        "name":repo.join("package.test.ts"),"status":"passed","assertionResults":[
            {"fullName":"passes","status":"passed"},{"fullName":"optional","status":"pending"}]
    }]});
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(&repo)
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "--quiet"]);
    for (path, content) in [(".gitignore", "node_modules/\n"), ("package.json", "{}"),
        (route, "export const route = 1;"), ("package.test.ts", "test('passes', () => {});"),
        ("report.json", &report.to_string())] {
        std::fs::write(repo.join(path), content).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "package fixture"]);
    let head = git(&["rev-parse", "HEAD"]);
    let bin = repo.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let vitest = bin.join("vitest");
    std::fs::write(&vitest, r#"#!/bin/sh
previous=
for arg in "$@"; do [ "$previous" = --outputFile ] && report=$arg; previous=$arg; done
if [ "$1" = related ]; then
    printf '{"success":false,"testResults":[]}\n' > "$report"
    exit 1
fi
case "$(cat node_modules/.bin/outcome)" in
    success) cp report.json "$report" ;;
    nonzero) cp report.json "$report"; exit 23 ;;
    absent) exit 23 ;;
    malformed) printf '{' > "$report"; exit 23 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&vitest, std::fs::Permissions::from_mode(0o755)).unwrap();
    let scope = super::super::widened::Scope::Related(route.into());
    for mode in ["success", "nonzero", "absent", "malformed"] {
        std::fs::write(bin.join("outcome"), mode).unwrap();
        let result = execute_tests(cas_root.path(), &repo, &head, "vitest", None, &[], Some((&scope, route, "fixture")), &[]);
        let receipts = super::super::PassingTests::new(cas_root.path(), &repo, &head).portable();
        if mode == "success" {
            result.unwrap();
            assert_eq!(receipts.len(), 1);
            assert_eq!(receipts[0].count, 1);
            continue;
        }
        let error = result.unwrap_err();
        assert!(receipts.is_empty());
        if mode == "nonzero" {
            let mut kept = walkdir::WalkDir::new(artifacts.path()).into_iter().filter_map(Result::ok)
                .filter(|entry| entry.file_name() == "report-0.json");
            let path = kept.next().unwrap().into_path();
            assert!(kept.next().is_none());
            let retained: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(retained, report);
        } else {
            let unavailable = error.downcast_ref::<VitestReportUnavailable>().unwrap();
            assert_eq!(unavailable.status.code(), Some(23));
            assert_eq!(unavailable.path, route);
        }
    }
}

/// GH #2172/cas-7b09: producer exit must leave readable traces or assertion
/// reports, without retaining credentials from a JSON failure payload.
#[cfg(unix)]
#[test]
fn failed_javascript_reports_outlive_worker_check_cas_7b09() {
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for runner in ["playwright", "vitest"] {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git").current_dir(repo.path())
                .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
                .args(args).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&["init", "--quiet"]);
        std::fs::write(repo.path().join(".gitignore"), "node_modules/\nsource-report.txt\ne2e/.results/\n").unwrap();
        std::fs::write(repo.path().join("package.json"), "{}").unwrap();
        std::fs::write(repo.path().join("limits.ts"), "export const limit = 1;\n").unwrap();
        let file = if runner == "playwright" { "e2e/retry fails.spec.ts" } else { "e2e/retry.spec.ts" };
        std::fs::create_dir_all(repo.path().join("e2e")).unwrap();
        std::fs::write(repo.path().join(file), "test('fails', async () => { expect(1).toBe(2); });\n").unwrap();
        // A deterministic failure that writes a trace, as Playwright does.
        let bin = repo.path().join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let secret = "fixture-credential-7b09";
        let payload = json!({"success":false,"testResults":[{
            "name":repo.path().join(file),"status":"failed","assertionResults":[{
                "fullName":"fails","status":"failed",
                "failureMessages":["AssertionError: expected 1 to be 2\n at retry.spec.ts:1:32"],
                "apiKey":secret
            }]
        }]});
        // Playwright 1.66.1's report of a timeout: the first error has no location.
        let payload = if runner == "vitest" { payload } else { json!({"config":{"rootDir":repo.path().join("e2e")},"errors":[],"suites":[{
            "title":"retry fails.spec.ts","file":"retry fails.spec.ts","line":0,"column":0,"specs":[{
                "title":"fails","file":"retry fails.spec.ts","line":1,"column":1,"tests":[{
                    "expectedStatus":"passed","projectId":"chromium","projectName":"chromium","status":"unexpected","results":[{
                        "status":"timedOut","retry":0,"errors":[{"message":format!("timeout token={secret}")},
                            {"message":secret,"location":{"file":repo.path().join(file),"line":1,"column":43}}],
                        "attachments":[{"name":"trace","path":"OUT/retry-fails-chromium/trace.zip"},
                            {"name":"error-context","path":"OUT/retry-fails-chromium/missing.md"}]
                    }]
                }]
            }]
        }]}) };
        std::fs::write(repo.path().join("failure.json"), payload.to_string()).unwrap();
        let script = if runner == "playwright" {
            let stale = repo.path().join("e2e/.results/journeys");
            std::fs::create_dir_all(&stale).unwrap();
            std::fs::write(stale.join("receipt-owner.json"), b"desktop-light").unwrap();
            "#!/bin/sh\nout=; prev=\nfor arg in \"$@\"; do [ \"$prev\" = --output ] && out=$arg; prev=$arg; done\n\
                receipts=${JOURNEY_RECEIPTS:-${JOURNEY_OUTPUT:-e2e/.results}/journeys}\n\
                mkdir -p \"$receipts\" && (set -C; printf journeys > \"$receipts/receipt-owner.json\")\n\
                mkdir -p \"$out/retry-fails-chromium\" && printf trace > \"$out/retry-fails-chromium/trace.zip\"\n\
                echo token=fixture-credential-7b09 >&2\n[ -e no-report ] && exit 1\n\
                sed \"s|OUT|$out|g\" failure.json > \"$PLAYWRIGHT_JSON_OUTPUT_FILE\"\nexit 1\n"
        } else {
            "#!/bin/sh\nreport=; prev=\nfor arg in \"$@\"; do [ \"$prev\" = --outputFile ] && report=$arg; prev=$arg; done\n\
                cp failure.json \"$report\"\nprintf '%s\\n' \"$report\" > source-report.txt\nexit 1\n"
        };
        std::fs::write(bin.join(runner), script).unwrap();
        std::fs::set_permissions(bin.join(runner), std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "failing spec"]);
        let head = git(&["rev-parse", "HEAD"]);
        let cas_root = tempfile::tempdir().unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        std::fs::write(cas_root.path().join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts.path().display().to_string())).unwrap();

        let error = execute_tests(cas_root.path(), repo.path(), &head, runner, None, &[id(file, "fails")], None, &[])
            .unwrap_err();
        let message = format!("{error:#}");
        // One durable copy under the artifacts root, named by the failure.
        let kept: Vec<PathBuf> = walkdir::WalkDir::new(artifacts.path()).into_iter().filter_map(Result::ok)
            .filter(|entry| entry.file_name() == "report-0.json").map(|entry| entry.path().parent().unwrap().to_path_buf())
            .collect();
        assert_eq!(kept.len(), 1, "{message}");
        assert!(message.contains(&kept[0].display().to_string()), "{message}");
        if runner == "playwright" {
            assert_eq!(std::fs::read(kept[0].join("playwright-output/0/retry-fails-chromium/trace.zip")).unwrap(), b"trace");
            assert_eq!(std::fs::read(kept[0].join("playwright-output/0/journeys/receipt-owner.json")).unwrap(), b"journeys");
            assert_eq!(std::fs::read(repo.path().join("e2e/.results/journeys/receipt-owner.json")).unwrap(), b"desktop-light");
            let (kept, root) = (kept[0].display(), cas_root.path());
            let replay = |file: &str| format!("Replay from the repository root, changes committed: \
                cas factory worker-check --cas-root {} -- playwright {file}", root.display());
            let spec = "'e2e/retry fails.spec.ts'";
            // A source no spec imports runs its whole package; the failure names the spec to replay.
            let package = super::super::widened::Scope::Package(String::new());
            let run_package = || format!("{:#}", execute_tests(root, repo.path(), &head, runner, None, &[],
                Some((&package, "limits.ts", "fixture")), &[]).unwrap_err());
            let message_from_source = run_package();
            assert!(message_from_source.ends_with(&replay(spec)), "{message_from_source}");
            assert_eq!(message, format!("playwright stability failed: {file} :: fails\n\
                Failed: [chromium] {file}:1:1, error at {file}:1:43\n\
                Trace: {kept}/playwright-output/0/retry-fails-chromium/trace.zip\n\
                Full report: {kept}/report-0.json\n{}", replay(spec)));
            // A setup failure writes no report and no trace: its raw output stays in the log it names.
            std::fs::write(repo.path().join("no-report"), "").unwrap();
            let message = format!("{:#}", execute_tests(root, repo.path(), &head, runner, None, &[id(file, "fails")], None, &[]).unwrap_err());
            let log = message.lines().find_map(|line| line.strip_prefix("Run log: ")).expect(&message);
            assert!(std::fs::read_to_string(log).unwrap().contains(secret));
            assert!(message.contains("No trace or error context was recorded.") && message.ends_with(&replay(spec)), "{message}");
            assert!(!message.contains(secret) && !message.contains("Full report"), "{message}");
            let message = run_package();
            assert!(message.ends_with(&replay("limits.ts")), "no report names a spec: {message}");
        } else {
            let temporary = std::fs::read_to_string(repo.path().join("source-report.txt")).unwrap();
            assert!(!Path::new(temporary.trim()).exists());
            let retained = std::fs::read_to_string(kept[0].join("report-0.json")).unwrap();
            let report: Value = serde_json::from_str(&retained).unwrap();
            // Preserve the runner-supplied diagnostic protocol payload exactly.
            assert_eq!(report["testResults"][0]["assertionResults"][0]["failureMessages"],
                payload["testResults"][0]["assertionResults"][0]["failureMessages"]);
            assert!(!retained.contains(secret));
        }
    }
}

/// GH #2304: a passing capped journey run printed its stability PASS and then
/// deleted the frames and traces it wrote, so no QA ledger could cite them.
/// cas-c00b4764: each launch clears its `--output`, so a second spec erased the first's.
#[cfg(unix)]
#[test]
fn passing_playwright_captures_outlive_worker_check_gh2304() {
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let write = |path: &str, text: &str| {
        let path = repo.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    git(&["init", "--quiet"]);
    write("package.json", "{}");
    write("playwright.config.js", "module.exports = { testDir: 'e2e' };");
    let specs = ["first.spec.ts", "second.spec.ts"];
    for spec in specs {
        write(&format!("e2e/{spec}"), "import { test } from '@playwright/test';\n// cas-stability-identities: [\"captures\"]\ntest('captures', async () => {});\n");
    }
    // The passing stand-in clears `--output`, as each Playwright launch does, then writes
    // a trace and a frame naming its spec (the last argument) there, as a journey project does.
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = scratch.path().join("stand-in.js");
    std::fs::write(&stand_in, STAND_IN_PLAYWRIGHT).unwrap();
    let bin = repo.path().join("node_modules/.bin/playwright");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, format!(
        "#!/bin/sh\nout=; prev=\nfor arg in \"$@\"; do [ \"$prev\" = --output ] && out=$arg; prev=$arg; done\n\
             [ -e node_modules/second-crashes ] && case \"$*\" in *--list*second*) echo second crashed >&2; exit 1 ;; esac\n\
             [ -n \"$out\" ] && rm -rf \"$out\" && mkdir -p \"$out/captures-chromium\" && printf %s \"$prev\" > \"$out/captures-chromium/frame.png\" && printf trace > \"$out/captures-chromium/trace.zip\"\n\
             exec node {} \"$@\"\n", stand_in.display())).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    write(".gitignore", "node_modules/\n");
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "journey"]);
    let head = git(&["rev-parse", "HEAD"]);
    let cas_root = tempfile::tempdir().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    std::fs::write(cas_root.path().join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts.path().display().to_string())).unwrap();

    execute_tests(cas_root.path(), repo.path(), &head, "playwright", None, &specs.map(|spec| id(&format!("e2e/{spec}"), "captures")), None, &[]).unwrap();
    let kept: Vec<PathBuf> = walkdir::WalkDir::new(artifacts.path()).into_iter().filter_map(Result::ok)
        .filter(|entry| entry.file_name() == "report-0.json").map(|entry| entry.path().parent().unwrap().to_path_buf()).collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    for (index, spec) in specs.iter().enumerate() {
        let report: Value = serde_json::from_slice(&std::fs::read(kept[0].join(format!("report-{index}.json"))).unwrap()).unwrap();
        assert_eq!(report["suites"][0]["file"], *spec);
        let captures = kept[0].join(format!("playwright-output/{index}/captures-chromium"));
        let frame = std::fs::read_to_string(captures.join("frame.png")).unwrap();
        assert!(frame.ends_with(&regex::escape(spec)), "{frame}");
        assert_eq!(std::fs::read(captures.join("trace.zip")).unwrap(), b"trace");
    }
    // Contained: nothing leaked into the checkout.
    assert_eq!(git(&["status", "--porcelain"]), "");

    // A discovery that dies before writing its report must not present the previous spec's as its own.
    write("node_modules/second-crashes", "");
    let message = format!("{:#}", execute_tests(cas_root.path(), repo.path(), &head, "playwright", None, &specs.map(|spec| id(&format!("e2e/{spec}"), "captures")), None, &[]).unwrap_err());
    assert!(message.starts_with("Playwright native discovery failed for e2e/second.spec.ts"), "{message}");
    assert!(!message.contains("Full report"), "{message}");
    let log = message.lines().find_map(|line| line.strip_prefix("Run log: ")).expect(&message);
    assert_eq!(std::fs::read_to_string(log).unwrap(), "second crashed\n");
}

#[test]
fn park_discovery_uses_delivered_identities_for_historical_ranges() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let path = "hub-web/e2e/journeys/fleet-ops.journey.ts";
    let inline = r#"import { test, expect } from '@playwright/test';
for (const width of [390, 1280]) {
  test.describe(`fleet failure ${width}`, () => {
    test(`case ${width}`, async () => { expect(1).toBe(1); });
  });
}
"#;
    git(&["init", "--quiet", "-b", "main"]);
    std::fs::create_dir_all(repo.path().join("hub-web/e2e/journeys")).unwrap();
    std::fs::write(repo.path().join(path), inline).unwrap();
    git(&["add", path]);
    git(&["commit", "--quiet", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    let historical = inline.replace("expect(1).toBe(1)", "expect(1).toBe(2)");
    std::fs::write(repo.path().join(path), historical).unwrap();
    git(&["commit", "--quiet", "-am", "changed inline test"]);
    let historical_head = git(&["rev-parse", "HEAD"]);
    let shared = r#"import { test, expect } from '@playwright/test';
for (const width of [390, 1280]) {
  test.describe(`fleet failure ${width}`, () => {
    const run = async () => { expect(1).toBe(2); };
    // cas-stability-identities: ["fleet failure 390 case 390", "fleet failure 1280 case 1280"]
    test(`case ${width}`, run);
  });
}
"#;
    std::fs::write(repo.path().join(path), shared).unwrap();
    git(&["commit", "--quiet", "-am", "share callback and declare identities"]);
    let head = git(&["rev-parse", "HEAD"]);
    let paths = [path.to_string()];
    // A real park records the delivery range up to the parked tip; a
    // range that stops short of head is not a state park produces. The
    // historical commit stays inside the range, so its edit is owned.
    let _ = historical_head;
    let ranges = [(base.clone(), head.clone())];
    let required = crate::factory_worker_check::stability::required(
        repo.path(), &head, "main", &paths, Some(&ranges),
    )
    .unwrap();
    assert_eq!(
        required,
        [
            id(path, "fleet failure 1280 case 1280"),
            id(path, "fleet failure 390 case 390"),
        ]
    );

    let missing_identity = shared.replace(
        "    // cas-stability-identities: [\"fleet failure 390 case 390\", \"fleet failure 1280 case 1280\"]\n",
        "",
    );
    std::fs::write(repo.path().join(path), missing_identity).unwrap();
    git(&["commit", "--quiet", "-am", "remove declared identities"]);
    let missing_head = git(&["rev-parse", "HEAD"]);
    assert!(
        crate::factory_worker_check::stability::required(
            repo.path(), &missing_head, "main", &paths, Some(&[(base, missing_head.clone())]),
        )
        .is_err(),
        "park must continue to refuse shared callbacks without declared identities"
    );
}
