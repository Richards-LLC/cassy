#!/usr/bin/env python3
"""Exercise impact selection against real Git fixtures; never invokes Cargo."""
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("impact", HERE / "ci-test-impact.py")
impact = importlib.util.module_from_spec(spec)
spec.loader.exec_module(impact)


class ImpactTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.put(".gitignore", "history.json\noutput/\nfake-cargo\n")
        self.put("Cargo.toml", '[workspace]\nmembers=["cas-cli", "crates/shared", "crates/consumer"]\n')
        self.put("cas-cli/Cargo.toml", '[package]\nname="cas"\nversion="0.1.0"\n[dependencies]\nshared={path="../crates/shared"}\n')
        self.put("crates/shared/Cargo.toml", '[package]\nname="shared"\nversion="0.1.0"\n')
        self.put("crates/consumer/Cargo.toml", '[package]\nname="consumer"\nversion="0.1.0"\n[dependencies]\nshared={path="../shared"}\n')
        self.put("cas-cli/src/lib.rs", 'pub mod alpha; pub mod beta; pub mod gamma;\n')
        self.put("cas-cli/src/alpha.rs", 'pub fn value() {}\n')
        self.put("cas-cli/src/beta.rs", 'use crate::alpha::value;\n')
        self.put("cas-cli/src/gamma.rs", 'pub fn other() {}\n')
        self.put("cas-cli/tests/alpha_test.rs", 'use cas::alpha::value;\n')
        self.put("cas-cli/tests/beta_test.rs", 'use cas::beta::value;\n')
        self.put("cas-cli/tests/gamma_test.rs", 'use cas::gamma::other;\n')
        self.put("cas-cli/tests/opaque_test.rs", 'use std::process::Command;\n')
        self.put("cas-cli/tests/builtin_archive_portability_test.rs", '// archive\n')
        self.put("crates/shared/src/lib.rs", '// shared\n')
        self.put("scripts/run-verified-tests.sh", (HERE / "run-verified-tests.sh").read_text(), executable=True)
        self.git("init", "-q")
        self.git("config", "user.email", "test@example.com")
        self.git("config", "user.name", "Test")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.history = self.root / "history.json"

    def put(self, path, text, executable=False):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        if executable:
            target.chmod(0o755)

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "fixture")

    def select(self, path="cas-cli/src/alpha.rs"):
        with (self.root / path).open("a") as handle:
            handle.write('// changed\n')
        self.commit()
        return impact.plan(self.root, self.base, "", self.history)

    def add_runtime_member(self):
        manifest = self.root / "Cargo.toml"
        self.put("Cargo.toml", manifest.read_text().replace('"crates/consumer"]', '"crates/consumer", "crates/cas-runtime"]'))
        self.put("crates/cas-runtime/Cargo.toml", '[package]\nname="cas-runtime"\nversion="0.1.0"\n')
        self.put("crates/cas-runtime/src/lib.rs", '// runtime\n')

    def test_module_consumers_and_opaque_entry_points_are_retained(self):
        plan = self.select()
        command = plan["commands"][0]
        self.assertEqual(command["package"], "cas")
        self.assertIn("--lib", command["args"])
        self.assertIn("alpha_test", command["stems"])
        self.assertIn("beta_test", command["stems"])
        self.assertIn("opaque_test", command["stems"])
        self.assertNotIn("gamma_test", command["stems"])

    def test_receipt_preserves_each_stem_selection_reason(self):
        plan = self.select()
        log = self.root / "output/tests.log"
        log.parent.mkdir()
        log.write_text("Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n")
        destination = self.root / "output/receipt.json"
        impact.record(plan, [log], 0, 0.01, destination, "scoped")
        command = json.loads(destination.read_text())["plan"]["commands"][0]
        self.assertEqual(
            {stem: command["reason"][stem] for stem in ("alpha_test", "beta_test")},
            {"alpha_test": "owner", "beta_test": "import-consumer"})
        self.assertNotIn("gamma_test", command["reason"])

    def test_binary_source_selects_subprocess_helpers_beyond_linked_imports(self):
        # cas-778c: the CLI can change even when the suite imports only an
        # unrelated library module. Follow helpers, not a list of suite names.
        self.put("cas-cli/tests/gamma_test.rs", '''use cas::gamma::other;
#[path = "support/runner.rs"] mod runner;
#[test] fn cli_contract() { runner::run(); }
''')
        self.put("cas-cli/tests/support/runner.rs", '''mod nested;
pub fn run() { nested::launch(); }
''')
        self.put("cas-cli/tests/support/nested.rs", 'pub fn launch() { assert_cmd::cargo::cargo_bin("cas"); }\n')
        self.put("cas-cli/tests/beta_test.rs", 'use cas::gamma::other; fn cli_contract() { command().assert(); }\n')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        plan = self.select()
        command = plan["commands"][0]
        self.assertTrue({"beta_test", "gamma_test"} <= set(command["stems"]))
        self.assertTrue({"beta_test", "gamma_test", "opaque_test"} <= set(plan["subprocess_stems"]))
        self.assertNotIn("alpha_test", plan["subprocess_stems"])
        # The expansion belongs only to binary-source changes.
        self.base = self.git("rev-parse", "HEAD")
        command = self.select("cas-cli/tests/alpha_test.rs")["commands"][0]
        self.assertEqual(command["stems"], ["alpha_test", "builtin_archive_portability_test"])

    def test_merge_commit_selects_source_already_present_in_first_parent(self):
        self.put("cas-cli/src/lib.rs", 'pub mod alpha; pub mod beta; pub mod gamma; pub mod cli;\n')
        self.put("cas-cli/src/cli/mod.rs", "pub mod update;\n")
        self.put("cas-cli/src/cli/update.rs", "pub fn refresh() {}\n")
        self.commit()
        merge_base = self.git("rev-parse", "HEAD")

        self.git("checkout", "-qb", "first-parent", merge_base)
        self.put("cas-cli/src/cli/update.rs", "pub fn refresh() { /* merged update */ }\n")
        self.commit()
        first_parent = self.git("rev-parse", "HEAD")

        self.git("checkout", "-qb", "second-parent", merge_base)
        self.put("cas-cli/src/gamma.rs", "pub fn other() { /* sibling change */ }\n")
        self.commit()
        self.git("checkout", "-q", "first-parent")
        self.git("merge", "--no-edit", "second-parent")

        plan = impact.plan(self.root, first_parent, "", self.history)
        self.assertEqual(plan["mode"], "scoped")
        self.assertIn("cas-cli/src/cli/update.rs", plan["paths"])
        expression = plan["commands"][0]["args"][-1]
        self.assertIn("test(cli::)", expression)

    def test_reverse_crate_dependencies_widen_to_all_consumers(self):
        self.add_runtime_member()
        manifest = self.root / "Cargo.toml"
        self.put("Cargo.toml", manifest.read_text() + '''
[workspace.dependencies]
runtime_core={package="cas-runtime",path="crates/cas-runtime"}
''')
        self.put("crates/shared/Cargo.toml", (self.root / "crates/shared/Cargo.toml").read_text() + '''
[build-dependencies]
runtime_core.workspace=true
''')
        self.put("cas-cli/Cargo.toml", (self.root / "cas-cli/Cargo.toml").read_text().split("[dependencies]")[0] + '''
[target.'cfg(unix)'.dev-dependencies]
consumer_for_tests={package="consumer",path="../crates/consumer"}
''')
        self.commit()
        self.assertEqual(impact.plan(self.root, self.base, "", None)["mode"], "workspace")
        self.base = self.git("rev-parse", "HEAD")

        packages = ["cas", "cas-runtime", "consumer", "shared"]
        commands = [{"package": "*", "packages": packages,
                     "args": [arg for package in packages for arg in ("-p", package)], "stems": None}]
        plan = self.select("crates/cas-runtime/src/lib.rs")
        self.assertEqual(plan["commands"], commands)
        split = impact.lane_split(self.root, plan)
        self.assertEqual(split["build"], commands[0]["args"])
        self.assertEqual(split["local"], ["scripts/run-scoped-tests.sh -p cas-runtime --tests"])
        self.assertEqual([row["args"] for row in split["worker"]], [["-p", "cas-runtime", "--tests"]])

        # A local test edit must not narrow a package that also consumes the
        # changed crate. An unedited CLI suite can exercise that dependency.
        plan = self.select("cas-cli/tests/alpha_test.rs")
        split = impact.lane_split(self.root, plan)
        self.assertEqual(plan["mode"], "scoped")
        self.assertEqual(plan["commands"], commands)
        self.assertIn("package(cas) or ", split["selected"])

    def test_cross_crate_rename_and_source_deletions_widen_affected_packages(self):
        self.add_runtime_member()
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        original = "cas-cli/src/alpha.rs"
        moved = "crates/cas-runtime/src/extracted.rs"
        (self.root / original).rename(self.root / moved)
        self.commit()
        selection = impact.plan(self.root, self.base, "", None)
        self.assertEqual(selection["mode"], "scoped")
        self.assertEqual(set(selection["paths"]), {original, moved})
        self.assertEqual(selection["commands"], [{"package": "*", "packages": ["cas", "cas-runtime"],
                                                 "args": ["-p", "cas", "-p", "cas-runtime"], "stems": None}])

        for path, package in [(moved, "cas-runtime"), ("cas-cli/src/beta.rs", "cas")]:
            with self.subTest(path=path):
                self.base = self.git("rev-parse", "HEAD")
                (self.root / path).unlink()
                self.commit()
                selection = impact.plan(self.root, self.base, "", None)
                self.assertEqual(selection["mode"], "scoped")
                self.assertEqual(selection["paths"], [path])
                self.assertEqual(selection["commands"], [{"package": package, "args": ["-p", package], "stems": None}])

    def test_test_only_edit_selects_suite_and_archive_guard(self):
        command = self.select("cas-cli/tests/alpha_test.rs")["commands"][0]
        self.assertEqual(command["stems"], ["alpha_test", "builtin_archive_portability_test"])
        self.assertNotIn("--lib", command["args"])

    # cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
    def test_builtin_agent_doc_edit_selects_the_agent_contract_without_an_import_edge(self):
        # The byte budget lives in a contract test that reads the doc, not a
        # Rust import, so only the embedded-asset rule can select it in a lane.
        self.put("cas-cli/tests/agent_definition_contract_test.rs", 'use cas::gamma::other;\n')
        self.put("cas-cli/src/builtins/agents/task-verifier.md", "verifier\n")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        doc = self.select("cas-cli/src/builtins/agents/task-verifier.md")["commands"][0]
        self.assertIn("agent_definition_contract_test", doc["stems"])
        self.assertEqual(doc["reason"]["agent_definition_contract_test"], "widened:embedded-contract")
        self.base = self.git("rev-parse", "HEAD")
        self.assertNotIn("agent_definition_contract_test", self.select("cas-cli/src/alpha.rs")["commands"][0]["stems"])

    def test_library_owned_test_edit_selects_its_module_in_both_lanes(self):
        self.put("cas-cli/src/alpha.rs", "#[cfg(test)] mod tests;\n")
        for directive in ('include!("../../tests/artifacts_factory_check/worker.rs");',
                          '#[path = "../../tests/artifacts_factory_check/worker.rs"] mod worker;'):
            with self.subTest(directive=directive):
                path = "cas-cli/tests/artifacts_factory_check/worker.rs"
                self.put("cas-cli/src/alpha/tests.rs", directive)
                self.put(path, "#[test] fn worker_check() {}\n")
                self.commit()
                self.base = self.git("rev-parse", "HEAD")
                selection = self.select(path)
                split = impact.lane_split(self.root, selection)
                self.assertIn("--lib", split["build"])
                self.assertIn("test(alpha::)", split["selected"])
                self.assertIn("test(/^alpha::/)", split["own"])
                self.assertNotIn("gamma_test", selection["commands"][0]["stems"])

    def test_shared_test_input_retains_every_integration_suite(self):
        self.put("cas-cli/tests/common/input.json", '{}\n')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        command = self.select("cas-cli/tests/common/input.json")["commands"][0]
        self.assertEqual(set(command["stems"]), {"alpha_test", "beta_test", "gamma_test", "opaque_test", "builtin_archive_portability_test"})

    def test_path_attribute_case_file_is_owned_by_its_including_suite(self):
        # cas-2f1c: distributed_factory_test.rs includes
        # distributed_factory_test_cases/two_machine.rs; the case directory
        # does not share the suite stem, yet only that suite compiles it.
        self.put("cas-cli/tests/alpha_test.rs", 'use cas::alpha::value;\n#[path = "alpha_test_cases/two_machine.rs"]\nmod two_machine;\n')
        self.put("cas-cli/tests/alpha_test_cases/two_machine.rs", '#[test] fn runs() {}\n')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        selection = self.select("cas-cli/tests/alpha_test_cases/two_machine.rs")
        self.assertEqual(selection["commands"][0]["reason"], {"alpha_test": "changed-test", "builtin_archive_portability_test": "widened:archive-contract"})
        self.assertEqual(impact.lane_split(self.root, selection)["own"], "(package(cas) and (binary(alpha_test)))")

    def test_root_reexport_import_is_opaque_even_with_qualified_import(self):
        self.put("cas-cli/tests/gamma_test.rs", 'use cas::gamma::other; use cas::root_function;\n')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.assertIn("gamma_test", self.select()["commands"][0]["stems"])

    def test_missing_diff_base_runs_workspace(self):
        self.assertEqual(impact.plan(self.root, "missing-base", "", None)["mode"], "workspace")

    def test_lane_keeps_registry_audits_in_own_selection_for_production_rust(self):
        audit = '(package(cas) and binary(cas) and test(gates::registry_tests::))'
        for path in ('cas-cli/src/alpha.rs', 'crates/shared/src/handlers/handlers_tests/basic.rs', 'unknown.rs'):
            with self.subTest(path=path):
                self.put(path, 'fn changed(role: Role) { if role == Worker { anyhow::bail!("denied"); } }\n')
                self.commit()
                split = impact.lane_split(self.root, impact.plan(self.root, self.base, '', None))
                self.assertIn(audit, split['own'])
                self.assertIn(audit, split['selected'])
                lib = ['nextest', 'run', '-p', 'cas', '--lib', '-E']
                worker = [row['args'] for row in split['worker']]
                if path == 'cas-cli/src/alpha.rs':
                    self.assertEqual(worker, [lib + ['test(alpha::) | test(gates::registry_tests::)']])
                    self.assertEqual(split['ci_only'], [])
                elif path == 'unknown.rs':
                    self.assertIn(lib + ['test(gates::registry_tests::)'], worker)
                else:
                    self.assertEqual(worker, [['-p', 'shared', '--tests']])
                    self.assertEqual(split['ci_only'], ['package(shared)', audit])
                self.assertTrue('--workspace' in split['build'] or any(
                    split['build'][i:i+2] == ['-p', 'cas'] for i in range(len(split['build']))))
                self.base = self.git('rev-parse', 'HEAD')
        # A test-fixture edit cannot introduce a production refusal; avoid a
        # new lib-test build for an otherwise integration-only lane.
        split = impact.lane_split(self.root, self.select('cas-cli/tests/alpha_test.rs'))
        self.assertNotIn(audit, split['own'])

    def test_feature_gated_member_uses_cli_feature_outside_the_capped_worker(self):
        for path, feature in [('cas-cli', 'default=["mcp-proxy"]\nmcp-proxy=["shared/mcp-proxy"]'),
                              ('crates/shared', 'mcp-proxy=[]')]:
            manifest = self.root / path / 'Cargo.toml'
            self.put(manifest, manifest.read_text() + '\n[features]\n' + feature + '\n')
        self.put('crates/shared/src/lib.rs', 'mod service; mod coordination;\n')
        gate = '#[cfg(feature = "mcp-proxy")]\n'
        self.put('crates/shared/src/service/mod.rs', gate + 'mod external_verification;\n')
        self.put('crates/shared/src/coordination.rs', gate + 'pub mod stakeholder_contacts;\n')
        children = ['service/external_verification.rs', 'coordination/stakeholder_contacts.rs']
        for child in children:
            self.put('crates/shared/src/' + child, '')
        self.commit()
        for child in children:
            with self.subTest(child=child):
                self.base = self.git('rev-parse', 'HEAD')
                split = impact.lane_split(self.root, self.select('crates/shared/src/' + child))
                self.assertEqual(split['local'], ['scripts/run-scoped-tests.sh -p shared --tests --features mcp-proxy'])
                self.assertEqual(split['worker'], [])
                self.assertIn('mcp-proxy', split['limitations'][0])
                self.assertIn('cas', split['build'])
                self.assertIn('package(shared)', split['lane'])

    def test_zero_base_uses_trusted_fallback(self):
        self.select()
        self.assertEqual(impact.plan(self.root, "0" * 40, self.base, None)["mode"], "scoped")

    # cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
    def test_non_code_roots_skip_rust_but_unknown_code_stays_conservative(self):
        self.put("cas-cli/tests/alpha_test.rs", 'const REGISTRY: &str = include_str!("../../docs/qa/journeys.yaml");\n')
        self.put("crates/shared/src/lib.rs", '''const GUIDE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"), r"/../../docs/", "embedded.md",
));
const FIXTURE: &[u8] = include_bytes!("../../../cas-cli/tests/embedded-fixture.bin");
// const DECOY: &str = include_str!("../../../docs/policy.yaml");
''')
        self.put("crates/shared/build.rs", '''fn main() {
    println!("cargo::rerun-if-changed=../../docs/design/cli");
    println!("cargo::rerun-if-changed=../../scripts/runtime-config.json");
}
''')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        for path in [".claude/settings.json", ".codex/config.toml", ".grok/config.json", "docs/policy.yaml", "changelog.d/entry.md"]:
            with self.subTest(path=path):
                self.put(path, "fixture\n")
                self.commit()
                selection = impact.plan(self.root, self.base, "", None)
                self.assertEqual((selection["mode"], selection["commands"]), ("scoped", []))
                self.base = self.git("rev-parse", "HEAD")
        split = impact.lane_split(self.root, selection)
        state = self.root / "output/non-rust.json"
        impact.write(state, {"plan": selection, "split": split})
        from argparse import Namespace
        with patch.object(impact.subprocess, "check_output", side_effect=AssertionError("Cargo must not run")), \
                patch.object(impact.subprocess, "run", side_effect=AssertionError("Cargo must not run")):
            self.assertEqual(impact.lane(self.root, Namespace(out=str(state), phase="build", archive="lane.tar.zst", github_output="")), 0)
        self.assertEqual((split["build"], split["lane"]), ([], None))
        for path, packages in [
            ("docs/qa/journeys.yaml", ["cas"]),
            ("docs/embedded.md", ["cas", "consumer", "shared"]),
            ("docs/design/cli/init-demo.capture.txt", ["cas", "consumer", "shared"]),
            ("scripts/runtime-config.json", ["cas", "consumer", "shared"]),
            ("cas-cli/tests/embedded-fixture.bin", ["cas", "consumer", "shared"]),
        ]:
            with self.subTest(path=path):
                self.put(path, "fixture\n")
                self.commit()
                selection = impact.plan(self.root, self.base, "", None)
                split = impact.lane_split(self.root, selection)
                self.assertEqual(selection["mode"], "scoped")
                self.assertEqual(split["build"], [arg for package in packages for arg in ("-p", package)])
                self.assertTrue(all(f"package({package})" in split["lane"] for package in packages))
                self.base = self.git("rev-parse", "HEAD")
        for path in ["unknown.rs", "Cargo.lock", ".config/nextest.toml", ".cargo/config.toml", "vendor/fixture.rs"]:
            with self.subTest(path=path):
                self.put(path, "fixture\n")
                self.commit()
                self.assertEqual(impact.plan(self.root, self.base, "", None)["mode"], "workspace")
                self.base = self.git("rev-parse", "HEAD")

    def test_release_cut_selects_no_suite_but_a_dependency_change_runs_it_whole_cas_9b47(self):
        """A release diff: member versions in the manifests and lock,
        the rebuilt Commander bundle and the changelog."""
        lock = '[[package]]\nname = "cas"\nversion = "0.1.0"\n\n[[package]]\nname = "dep"\nversion = "1.0.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n'
        self.put("Cargo.lock", lock)
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        for path in ["cas-cli/Cargo.toml", "crates/shared/Cargo.toml"]:
            self.put(path, (self.root / path).read_text().replace('version="0.1.0"', 'version="0.2.0"'))
        self.put("Cargo.lock", lock.replace('version = "0.1.0"', 'version = "0.2.0"'))
        self.put("hub-web/dist/app.js", "bundle\n")
        self.put("CHANGELOG.md", "# 0.2.0\n")
        self.commit()
        from argparse import Namespace
        (self.root / "output").mkdir()
        output = self.root / "output/suite.txt"
        args = Namespace(base_sha=self.base, zero_base_ref="", history=None, archive="suite.tar.zst", github_output=str(output))
        # Neither case may reach Cargo: an archive call to the missing CARGO raises.
        quiet = {"GITHUB_STEP_SUMMARY": "", "CARGO": str(self.root / "no-cargo")}
        with patch.dict(os.environ, quiet):
            self.assertEqual(impact.suite(self.root, args), 0)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        self.assertEqual((values["scope"], values["shards"]), ("selected", "[]"))
        # A registry dependency version is a build input: the whole suite runs.
        self.put("Cargo.lock", lock.replace('version = "0.1.0"', 'version = "0.2.0"').replace('version = "1.0.0"', 'version = "1.0.1"'))
        self.commit()
        output.unlink()
        with patch.dict(os.environ, quiet):
            self.assertEqual(impact.suite(self.root, args), 0)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        self.assertEqual((values["scope"], values["shards"]), ("full", "[1, 2, 3, 4, 5, 6]"))

    # cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
    def test_script_paths_select_only_referencing_rust_contracts(self):
        self.put("scripts/tool.py", "fixture\n")
        self.put(".github/workflows/tool.yml", "fixture\n")
        self.put("cas-cli/src/alpha.rs", 'const SCRIPT: &str = include_str!("../../scripts/tool.py");\nfn contents(_: fn()) { let _ = SCRIPT; }\n#[test] fn reads_script() { contents(|| {}); }\n#[test] fn unrelated_unit() {}\n')
        self.put("cas-cli/tests/alpha_test.rs", '''
#[test] fn reads_workflow() { std::fs::read_to_string(".github/workflows/tool.yml"); }
#[tokio::test]
// cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
async fn annotated_script_reader() { std::fs::read_to_string("scripts/tool.py"); }
#[tokio::test(flavor = "multi_thread")]
/* outer comment /* #[test] fn decoy() {} */ still a comment */
#[serial]
/* fn and { } here are not tokens */
async fn block_annotated_script_reader() { std::fs::read_to_string("scripts/tool.py"); }
#[test] fn unrelated_integration() {}
''')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.put("scripts/tool.py", "changed\n")
        self.put(".github/workflows/tool.yml", "changed\n")
        self.commit()
        selection = impact.plan(self.root, self.base, "", None)
        self.assertEqual(selection["mode"], "scoped")
        split = impact.lane_split(self.root, selection)
        self.assertIn("reads_script", split["own"])
        self.assertIn("reads_workflow", split["own"])
        self.assertIn("annotated_script_reader", split["own"])
        self.assertIn("block_annotated_script_reader", split["own"])
        self.assertEqual([row["args"][3:] for row in split["worker"]], [
            ["cas", "--lib", "-E", "test(reads_script)"],
            ["cas", "--test", "alpha_test", "-E", "test(annotated_script_reader) | test(block_annotated_script_reader) | test(reads_workflow)"]])
        self.assertNotIn("decoy", split["selected"])
        self.assertNotIn("unrelated", split["selected"])
        self.assertNotIn("all()", split["selected"])

    def test_journey_spec_selects_no_rust_unless_rust_changed_cas_a658(self):
        # Lane run 44953789169: a journey-spec-only diff ran the whole Rust ring.
        spec = "hub-web/e2e/journeys/supervisor-commands.journey.ts"
        self.put(spec, "fixture\n")
        self.put("cas-cli/src/alpha.rs", "#[test] fn alpha_unit() {}\n")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.put(spec, "changed\n")
        self.commit()
        selection = impact.plan(self.root, self.base, "", None)
        self.assertEqual((selection["mode"], selection["commands"]), ("scoped", []))
        self.put("cas-cli/src/alpha.rs", "#[test] fn alpha_unit() { let _ = 1; }\n")
        self.commit()
        selection = impact.plan(self.root, self.base, "", None)
        self.assertEqual(selection["mode"], "scoped")
        self.assertEqual([command["package"] for command in selection["commands"]], ["cas"])

    def test_bad_history_widens_scope(self):
        self.history.write_text('{broken')
        self.assertEqual(self.select()["mode"], "workspace")

    def test_recorded_failure_only_adds_scope(self):
        self.history.write_text(json.dumps({"failures": [{"package": "cas", "binary": "gamma_test", "test": "x"}], "uncertain": False}))
        self.assertIn("gamma_test", self.select()["commands"][0]["stems"])

    def test_grouped_inventory_uses_stem_module_filters(self):
        helper = '#!/usr/bin/env python3\nimport sys\nif "--check" in sys.argv: sys.exit(0)\nprint("integration_contracts|integration_contracts\\nalpha_test|integration_contracts\\nbeta_test|integration_contracts\\ngamma_test|integration_cli\\nopaque_test|integration_factory\\nbuiltin_archive_portability_test|builtin_archive_portability_test")\n'
        self.put("scripts/cas-test-targets.py", helper)
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        command = self.select("cas-cli/tests/alpha_test.rs")["commands"][0]
        expression = command["args"][command["args"].index("-E") + 1]
        self.assertIn("binary(integration_contracts) and test(alpha_test::)", expression)
        self.assertNotIn("gamma_test::", expression)
        self.assertNotIn("integration_contracts", command["stems"])

    def install_directory_main_inventory(self):
        self.put("scripts/cas-test-targets.py", (HERE / "cas-test-targets.py").read_text())
        manifest = (self.root / "cas-cli/Cargo.toml").read_text()
        manifest = manifest.replace("[dependencies]", "autotests=false\n[dependencies]")
        manifest += '''
[[test]]
name="integration_contracts"
path="tests/integration/contracts.rs"
[[test]]
name="builtin_archive_portability_test"
path="tests/builtin_archive_portability_test.rs"
'''
        self.put("cas-cli/Cargo.toml", manifest)
        self.put("cas-cli/tests/integration/contracts.rs", "\n".join(
            f'#[path="../{stem}.rs"] mod {stem};'
            for stem in ["alpha_test", "beta_test", "gamma_test", "opaque_test", "warning_hygiene_test"]
        ) + '\n#[path="../hooks_test/main.rs"] mod hooks_test;\n')
        self.put("cas-cli/tests/warning_hygiene_test.rs", 'use cas::test_paths::workspace_root;\n')
        self.put("cas-cli/tests/hooks_test/main.rs", 'mod requests;\n')
        self.put("cas-cli/tests/hooks_test/requests.rs", 'use cas::alpha::value;\n')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")

    def test_server_edits_run_the_grouped_startup_contract(self):
        paths = ["cas-cli/src/cli/hub.rs", "cas-cli/src/bridge/server/mod.rs"]
        for path in paths:
            self.put(path, "fn serve() {}\n")
        self.install_directory_main_inventory()
        for path in paths:
            plan = self.select(path)
            self.assertEqual(plan["paths"], [path])
            self.assertEqual([c["package"] for c in plan["commands"]], ["cas"])
            self.assertIn("binary(integration_contracts) and test(warning_hygiene_test::)",
                          impact.lane_split(self.root, plan)["lane"])
            self.base = self.git("rev-parse", "HEAD")

    def test_directory_main_hooks_inventory(self):
        self.install_directory_main_inventory()
        mapping = impact.inventory(self.root, impact.workspace(self.root)[0]["cas"][1])
        self.assertEqual(mapping["hooks_test"], "integration_contracts")
        self.assertNotIn("integration_contracts", mapping)

    def test_hooks_directory_change_selects_grouped_suite(self):
        self.install_directory_main_inventory()
        plan = self.select("cas-cli/tests/hooks_test/requests.rs")
        self.assertEqual(plan["mode"], "scoped")
        self.assertEqual(plan["paths"], ["cas-cli/tests/hooks_test/requests.rs"])
        command = plan["commands"][0]
        self.assertEqual(command["stems"], ["builtin_archive_portability_test", "hooks_test"])
        self.assertIn("integration_contracts", command["targets"])
        self.assertIn("binary(integration_contracts) and test(hooks_test::)", command["args"][-1])
        self.assertNotIn("--lib", command["args"])

    def test_unwired_directory_main_inventory_runs_workspace(self):
        self.install_directory_main_inventory()
        self.put("cas-cli/tests/unmapped_test/main.rs", '// unwired suite\n')
        self.commit()
        plan = impact.plan(self.root, self.base, "", None)
        self.assertEqual(plan["mode"], "workspace")
        self.assertEqual(plan["commands"][0]["args"], ["--workspace"])

    def test_malformed_inventory_runs_workspace(self):
        self.put("scripts/cas-test-targets.py", 'import sys\nif "--check" not in sys.argv: print("malformed")\n')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.assertEqual(self.select("cas-cli/tests/alpha_test.rs")["mode"], "workspace")

    def test_full_failure_outside_plan_is_a_recall_miss(self):
        plan = self.select()
        log = self.root / "run.log"
        log.write_text('FAIL [ 0.01s] cas::gamma_test missing\nSummary [ 1.0s] 4 tests run: 3 passed, 1 failed\n')
        receipt = impact.record(plan, [log], 1, 1.0, self.root / "receipt.json", "full")
        self.assertEqual(receipt["selected_test_count"], 4)
        self.assertEqual(len(receipt["post_merge_missed"]), 1)
        self.assertEqual(receipt["recall"], 0)

    # cas-38ac: nextest 0.9.100+ prints a progress counter after the duration.
    # These lines are copied from CI run 38488688135's run-0.log.
    NEXTEST_FAIL = (
        "\x1b[31;1m        FAIL\x1b[0m [   0.136s] ( 3528/11850) \x1b[35;1mcas\x1b[0m "
        "\x1b[36mmcp::daemon::presence_tests\x1b[0m\x1b[36m::\x1b[0m"
        "\x1b[34;1mcas_f707_eager_registration_path_pushes_to_the_cloud\x1b[0m\n"
        "\x1b[31;1m     Summary\x1b[0m [ 306.322s] \x1b[1m11850\x1b[0m tests run: "
        "\x1b[1m11849\x1b[0m \x1b[32;1mpassed\x1b[0m, \x1b[1m1\x1b[0m \x1b[31;1mfailed\x1b[0m\n"
    )
    NEXTEST_FAILURE = {"package": "cas", "binary": "cas",
                       "test": "mcp::daemon::presence_tests::cas_f707_eager_registration_path_pushes_to_the_cloud"}

    def test_failure_line_with_progress_counter_is_recorded_not_uncertain(self):
        log = self.root / "run.log"
        log.write_text(self.NEXTEST_FAIL)
        receipt = impact.record(self.select(), [log], 100, 1.0, self.root / "receipt.json", "scoped")
        self.assertEqual(receipt["failures"], [self.NEXTEST_FAILURE])
        self.assertFalse(receipt["uncertain"])

    def test_history_reparses_the_log_of_a_receipt_the_old_parser_left_uncertain(self):
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, "w") as zipped:
            zipped.writestr("receipt.json", json.dumps({"failures": [], "uncertain": True}))
            zipped.writestr("run-0.log", self.NEXTEST_FAIL)
        payloads = [json.dumps({"artifacts": [{"name": "ci-test-impact-fixture", "id": 7, "expired": False}]}).encode(), archive.getvalue()]
        class Opener:
            def open(self, request, timeout):
                return io.BytesIO(payloads.pop(0))
        with patch.dict(os.environ, {"GITHUB_REPOSITORY": "fixture/repo", "GH_TOKEN": "fixture-token"}), \
                patch.object(impact.urllib.request, "build_opener", lambda handler: Opener()):
            impact.collect_history(self.history)
        self.assertEqual(json.loads(self.history.read_text()), {"failures": [self.NEXTEST_FAILURE], "uncertain": False})
        # A failed cas lib unit test reruns exactly, instead of widening to the workspace.
        command = self.select("cas-cli/tests/alpha_test.rs")["commands"][0]
        self.assertIn("--lib", command["args"])
        self.assertIn("test(=" + self.NEXTEST_FAILURE["test"] + ")", command["args"][-1])
        self.assertIn("alpha_test", command["stems"])

    def test_success_without_failures_does_not_claim_perfect_recall(self):
        plan = self.select()
        log = self.root / "run.log"
        log.write_text('Summary [ 1.0s] 4 tests run: 4 passed\n')
        receipt = impact.record(plan, [log], 0, 1.0, self.root / "receipt.json", "full")
        self.assertIsNone(receipt["recall"])

    def test_history_api_failure_widens_future_selection(self):
        with patch.dict(os.environ, {}, clear=True):
            impact.collect_history(self.history)
        self.assertEqual(self.select()["mode"], "workspace")

    def test_history_download_adds_failure_and_strips_cross_host_auth(self):
        failure = {"package": "cas", "binary": "gamma_test", "test": "example"}
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, "w") as zipped:
            zipped.writestr("receipt.json", json.dumps({"failures": [failure], "uncertain": False}))
        payloads = [json.dumps({"artifacts": [{"name": "ci-test-impact-fixture", "id": 123, "expired": False}]}).encode(), archive.getvalue()]
        class Opener:
            def open(self, request, timeout):
                if "artifacts/123/zip" not in request.full_url:
                    assert request.get_header("Authorization") == "Bearer fixture-token"
                return io.BytesIO(payloads.pop(0))
        handlers = []
        def build_opener(handler):
            handlers.append(handler)
            return Opener()
        with patch.dict(os.environ, {"GITHUB_REPOSITORY": "fixture/repo", "GH_TOKEN": "fixture-token"}), patch.object(impact.urllib.request, "build_opener", build_opener):
            impact.collect_history(self.history)
        self.assertEqual(json.loads(self.history.read_text())["failures"], [failure])
        request = urllib.request.Request("https://api.github.com/path", headers={"Authorization": "Bearer fixture-token"})
        redirected = handlers[0].redirect_request(request, None, 302, "", {}, "https://storage.example/receipt")
        self.assertIsNone(redirected.get_header("Authorization"))
        self.assertIn("gamma_test", self.select()["commands"][0]["stems"])

    def test_opaque_source_import_widens_to_its_consumer_module(self):
        self.put("cas-cli/src/gamma.rs", "use crate::root_function;\n")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        command = self.select()["commands"][0]
        self.assertIn("gamma_test", command["stems"])
        self.assertIn("test(gamma::)", command["args"][-1])

    def test_receipt_summary_reports_median_and_observed_recall(self):
        logs = []
        for index, (role, elapsed, failures, misses) in enumerate([
            ("scoped", 2.0, [], []), ("scoped", 4.0, [], []),
            ("full", 8.0, [{"test": "a"}, {"test": "b"}], [{"test": "b"}]),
        ]):
            path = self.root / f"summary-input-{index}.json"
            path.write_text(json.dumps({"role": role, "elapsed_seconds": elapsed, "failures": failures, "post_merge_missed": misses}))
            logs.extend(["--log", str(path)])
        output = self.root / "summary.json"
        subprocess.check_call([str(HERE / "ci-test-impact.py"), "summarize", *logs, "--out", str(output)])
        summary = json.loads(output.read_text())
        self.assertEqual(summary["scoped"]["median_seconds"], 3)
        self.assertEqual(summary["full"]["recall"], 0.5)
        self.assertIsNone(summary["scoped"]["recall"])

    def test_real_runner_records_count_time_and_failed_no_test_run(self):
        self.select("cas-cli/tests/alpha_test.rs")
        fake = self.root / "fake-cargo"
        fake.write_text('#!/bin/sh\necho "Summary [ 0.01s] 2 tests run: 2 passed"\n')
        fake.chmod(0o755)
        env = dict(os.environ, CARGO=str(fake))
        destination = self.root / "output/receipt.json"
        command = [str(HERE / "ci-test-impact.py"), "run", "--base-sha", self.base, "--history", str(self.history), "--out", str(destination)]
        result = subprocess.run(command, cwd=self.root, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        receipt = json.loads(destination.read_text())
        self.assertEqual(receipt["selected_test_count"], 2)
        self.assertGreater(receipt["elapsed_seconds"], 0)
        fake.write_text('#!/bin/sh\ncase "$*" in *-E*) echo "Summary [ 0.01s] 0 tests run: 0 passed" ;; *) echo "Summary [ 0.01s] 2 tests run: 2 passed" ;; esac\n')
        result = subprocess.run(command, cwd=self.root, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIsNone(json.loads(destination.read_text())["plan"]["commands"][0]["stems"])
        fake.write_text('#!/bin/sh\necho "Summary [ 0.01s] 0 tests run: 0 passed"\n')
        result = subprocess.run(command, cwd=self.root, env=env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(json.loads(destination.read_text())["uncertain"])

    def test_lane_python_children_preserve_watched_build_inputs(self):
        # The registry parity test imports rust_test_source through this real
        # command. build.rs watches scripts/, including any new bytecode cache.
        for name in ('check-test-shape.py', 'rust_test_source.py'):
            self.put('scripts/' + name, (HERE / name).read_text())
        fake = self.root / 'fake-cargo'
        self.put('fake-cargo', '#!' + sys.executable + '\n'
                 'import subprocess, sys\n'
                 'subprocess.run([sys.executable, "scripts/check-test-shape.py", '
                 '"--print-gate-codes"], check=True)\n'
                 'print("Summary [ 0.01s] 1 test run: 1 passed")\n', executable=True)
        watched = self.root / 'scripts'
        def inputs():
            return {str(path.relative_to(watched)): path.stat().st_mtime_ns
                    for path in watched.rglob('*')}
        before = inputs()
        with patch.dict(os.environ, {'CARGO': str(fake)}), \
                patch.object(impact, 'proof_configuration', return_value=None):
            os.environ.pop('PYTHONDONTWRITEBYTECODE', None)
            os.environ.pop('PYTHONPYCACHEPREFIX', None)
            result = impact.lane_run(
                self.root, {'head': self.base, 'mode': 'scoped'},
                ['-p', 'cas', '--lib'], 'test(gates::registry_tests::)', [],
                self.root / 'output/own-receipt.json', 'lane-own')
        self.assertEqual(result, (0, False))
        self.assertEqual(inputs(), before)

    def test_lane_shards_run_own_tests_and_ring_from_one_archive(self):
        """cas-08c8 shape: a module edit breaks a consumer suite outside it.
        cas-260e: one build archives the selection; each shard runs its
        partition of own tests plus the ring from that archive."""
        self.select("cas-cli/src/alpha.rs")
        fake = self.root / "fake-cargo"
        calls = self.root / "output/cargo.calls"
        fake.write_text('#!/bin/sh\nmkdir -p "$(dirname "$CALLS")"; printf "%s\\n" "$*" >> "$CALLS"\n'
                        'case "$*" in *" list "*|"nextest list"*) echo \'{"rust-suites":{"cas":{"testcases":{"alpha::t":{"ignored":false,"filter-match":{"status":"matches"}}}}}}\' ;;\n'
                        '*binary_id*) case "$PWD" in *lane-impact-base*) printf base > "$SHARED_ARTIFACT"; fails="$BASE_FAILS" ;; *) fails="$HEAD_FAILS" ;; esac;'
                        ' if [ -n "$fails" ]; then echo "        FAIL [   0.01s] cas::beta_test beta_test::breaks"; exit 100; fi; echo "        PASS [   0.01s] cas::beta_test beta_test::breaks" ;;\n'
                        '*"binary(beta_test)"*) if [ -n "$DETERMINISTIC" ]; then '
                        ' if [ "$(cat "$SHARED_ARTIFACT")" != head ]; then echo "        PASS [   0.01s] cas::beta_test beta_test::breaks"; echo "Summary [ 0.01s] 1 test run: 1 passed"; exit 0; fi;'
                        ' case "$*" in *"--archive-file suite.tar.zst"*"--partition count:1/1"*) ;; *) exit 42 ;; esac; fi;'
                        ' if [ -n "$HEAD_EMPTY" ]; then echo "Summary [ 0.01s] 0 tests run: 0 passed"; exit 0; fi;'
                        ' if [ -z "$DETERMINISTIC" ] && [ -f "$SHARED_ARTIFACT.replayed" ]; then '
                        ' if [ -n "$HEAD_FAILS" ]; then echo "        FAIL [   0.01s] cas::beta_test beta_test::breaks"; echo "Summary [ 0.01s] 1 test run: 0 passed, 1 failed"; exit 100; fi;'
                        ' echo "        PASS [   0.01s] cas::beta_test beta_test::breaks"; echo "Summary [ 0.01s] 1 test run: 1 passed"; exit 0; fi;'
                        ' touch "$SHARED_ARTIFACT.replayed"; echo "        FAIL [   0.01s] cas::beta_test beta_test::breaks"; if [ -n "$RING_TIMEOUT" ]; then echo "     TIMEOUT [  60.00s] cas::beta_test beta_test::hangs"; echo "Summary [ 60.01s] 2 tests run: 0 passed, 1 failed, 1 timed out"; exit 100; fi;'
                        ' if [ -n "$RING_UNPARSED" ]; then echo "Summary [ 0.01s] 2 tests run: 0 passed, 2 failed"; exit 100; fi; echo "Summary [ 0.01s] 1 test run: 0 passed, 1 failed"; echo "        FAIL [   0.01s] cas::beta_test beta_test::breaks"; exit 100 ;;\n'
                        '*) echo "Summary [ 0.01s] 1 test run: 1 passed" ;; esac\n')
        fake.chmod(0o755)
        shared = self.root / "output/shared-artifact"
        shared.parent.mkdir(parents=True, exist_ok=True)
        shared.write_text("head")
        env = dict(os.environ, CARGO=str(fake), CALLS=str(calls), SHARED_ARTIFACT=str(shared))
        state, outputs = self.root / "output/lane.json", self.root / "output/github"
        def phase(name, *extra):
            command = [str(HERE / "ci-test-impact.py"), "lane", "--phase", name, "--base-sha", self.base, "--history", str(self.history),
                       "--out", str(state), "--github-output", str(outputs), *extra]
            return subprocess.run(command, cwd=self.root, env=env, capture_output=True, text=True)
        self.assertEqual(phase("plan").returncode, 0)
        self.assertEqual(phase("build", "--archive", "suite.tar.zst").returncode, 0)
        values = dict(line.split("=", 1) for line in outputs.read_text().splitlines())
        self.assertEqual((values["mode"], values["shards"], values["shard-total"]), ("scoped", "[1]", "1"))
        builds = [line for line in calls.read_text().splitlines() if line.startswith(("nextest run", "nextest archive"))]
        self.assertEqual(len(builds), 1, "one compile, no test run")
        self.assertRegex(builds[0], r"^nextest archive .*--archive-file suite\.tar\.zst$")
        self.assertEqual(phase("shard", "--archive", "suite.tar.zst", "--shard", "1/1").returncode, 0)
        values = dict(line.split("=", 1) for line in outputs.read_text().splitlines())
        self.assertEqual(values["failed"], "true", "a parsed failure waits for base attribution")
        ring_run = calls.read_text().splitlines()[-1]
        self.assertIn("--archive-file suite.tar.zst", ring_run)
        split = json.loads(state.read_text())["split"]
        self.assertIn("test(/^alpha::/)", split["own"])
        self.assertIn("binary(beta_test)", split["selected"])
        # Today's own tests plus the ring that excluded them: one run selects both.
        self.assertIn(f"-E ({split['own']}) or ({split['selected']}) --partition count:1/1 ", ring_run)
        # cas-c53a1: base builds overwrite the shared target dependency. A
        # subsequent head build can reuse that newer artifact, hiding a
        # deterministic delivery failure. Replay the original archive/filter/
        # partition before any base build; do not replace it with failed names.
        env["DETERMINISTIC"] = "1"
        self.assertNotEqual(phase("attribute").returncode, 0)
        attribution = json.loads(state.with_name("shard-attribution.json").read_text())
        self.assertEqual([f["test"] for f in attribution["caused"]], ["beta_test::breaks"])
        runs = calls.read_text().splitlines()
        replay_runs = [line for line in runs[runs.index(ring_run) + 1:] if "nextest run" in line]
        self.assertEqual(replay_runs[0], ring_run)
        del env["DETERMINISTIC"]
        # cas-ae6ae: nextest printed the FAIL twice (inline and under Summary),
        # yet one run is one observation. Passing on the head rerun and at base
        # is unattributed; failing again at the head is caused. Both stay red.
        self.assertNotEqual(phase("attribute").returncode, 0, "a one-off failure stays red")
        attribution = json.loads(state.with_name("shard-attribution.json").read_text())
        self.assertEqual(([f["test"] for f in attribution["caused"]], [f["test"] for f in attribution["unattributed"]]),
                         ([], ["beta_test::breaks"]))
        env["HEAD_FAILS"] = "1"
        self.assertNotEqual(phase("attribute").returncode, 0, "fails again here, passes at base: caused")
        attribution = json.loads(state.with_name("shard-attribution.json").read_text())
        self.assertEqual([f["test"] for f in attribution["caused"]], ["beta_test::breaks"])
        del env["HEAD_FAILS"]
        env["HEAD_EMPTY"] = "1"
        self.assertNotEqual(phase("attribute").returncode, 0)
        attribution = json.loads(state.with_name("shard-attribution.json").read_text())
        self.assertEqual((attribution["status"], attribution["unattributed"]), ("unresolved", []))
        del env["HEAD_EMPTY"]
        env["BASE_FAILS"] = "1"
        self.assertEqual(phase("attribute").returncode, 0, "fails at the base too: inherited")
        # Verifier repro: an inherited FAIL beside a new TIMEOUT stays red.
        env["RING_TIMEOUT"] = "1"
        Path(str(shared) + ".replayed").unlink(missing_ok=True)
        self.assertEqual(phase("shard", "--archive", "suite.tar.zst", "--shard", "1/1").returncode, 0)
        self.assertNotEqual(phase("attribute").returncode, 0, "the new timeout is not inherited")
        unattributed = json.loads(state.with_name("shard-attribution.json").read_text())["unattributed"]
        self.assertEqual([f["test"] for f in unattributed], ["beta_test::hangs"], "the new timeout passed the head rerun")
        del env["RING_TIMEOUT"]
        env["RING_UNPARSED"] = "1"
        Path(str(shared) + ".replayed").unlink(missing_ok=True)
        self.assertNotEqual(phase("shard", "--archive", "suite.tar.zst", "--shard", "1/1").returncode, 0,
                            "an unsuccessful outcome with no parsed test line stays red")
        del env["RING_UNPARSED"], env["BASE_FAILS"]
        self.put("Cargo.lock", "# shared build input\n")
        self.select("Cargo.lock")
        self.assertEqual(phase("plan").returncode, 0)
        # cas-3a12: a whole-workspace ring would rerun the full suite in a slim
        # lane; it is left to the train's full set, and the shards run own only.
        self.assertEqual(phase("build", "--archive", "suite.tar.zst").returncode, 0)
        saved = json.loads(state.read_text())
        self.assertEqual((saved["plan"]["mode"], saved["split"]["lane"]), ("workspace", f"({saved['split']['own']})"))

    # cas-rule: rule-176 scope: "(2) Each check runs once per change, at the cheapest point that catches its defect. Running the same check in more places is a defect."
    def test_lane_attribution_reuses_only_exact_base_configuration_and_test_proof(self):
        failure = self.NEXTEST_FAILURE
        config = {"platform": "linux-x86_64", "rustc": "1.99.0", "profile": "test"}
        destination = self.root / "output/attribution.json"
        for mismatch in [None, "replayed", "head", "configuration", "missing-config", "package", "binary", "test", "uncertain", "expired"]:
            with self.subTest(mismatch=mismatch):
                receipt = {"head": self.base, "configuration": config,
                           "failures": [failure], "uncertain": False}
                if mismatch == "head":
                    receipt["head"] = "0" * 40
                elif mismatch == "configuration":
                    receipt["configuration"] = dict(config, rustc="other")
                elif mismatch == "missing-config":
                    del receipt["configuration"]
                elif mismatch in {"package", "binary", "test"}:
                    receipt["failures"] = [dict(failure, **{mismatch: "other"})]
                elif mismatch == "uncertain":
                    receipt["uncertain"] = True
                archive = io.BytesIO()
                with zipfile.ZipFile(archive, "w") as zipped:
                    zipped.writestr("base-receipt.json" if mismatch == "replayed" else "ring-receipt.json", json.dumps(receipt))
                payloads = [json.dumps({"workflow_runs": [{"id": 11, "head_sha": self.base,
                    "head_repository": {"full_name": "fixture/repo"}, "path": ".github/workflows/lane.yml"}]}).encode(),
                    json.dumps({"artifacts": [{"id": 7, "name": "lane-impact-11-ring-1", "expired": mismatch == "expired"}]}).encode()]
                recent = {"artifacts": []}
                if mismatch == "replayed":
                    payloads = [json.dumps({"workflow_runs": []}).encode()]
                    recent = {"artifacts": [{"id": 7, "name": "lane-impact-12-ring-1", "expired": False,
                        "workflow_run": {"id": 12, "repository_id": 1, "head_repository_id": 1}}]}
                payloads.append(json.dumps(recent).encode())
                if mismatch != "expired":
                    payloads.append(archive.getvalue())
                class Opener:
                    def open(self, request, timeout):
                        return io.BytesIO(payloads.pop(0))
                with patch.dict(os.environ, {"GITHUB_REPOSITORY": "fixture/repo", "GH_TOKEN": "fixture-token"}), \
                        patch.object(impact.urllib.request, "build_opener", lambda handler: Opener()):
                    proof = impact.base_failure_proof(self.base, config, [failure])
                self.assertEqual([row["failure"] for row in proof], [failure] if mismatch in (None, "replayed") else [])
                if mismatch in (None, "replayed"):
                    with patch.object(impact, "base_failure_proof", return_value=proof), \
                            patch.object(impact.subprocess, "run", side_effect=AssertionError("base rebuilt")):
                        self.assertEqual(impact.lane_attribute(self.root, self.base, [failure, failure], destination, config), 0)
                    result = json.loads(destination.read_text())
                    self.assertEqual((result["inherited"], result["caused"], result["unresolved"]), ([failure], [], []))
                    self.assertEqual(result["reused"][0]["artifact_id"], 7)
                    self.assertEqual(result["timings"]["build_seconds"], 0)
                    carried = json.loads(destination.with_name("base-receipt.json").read_text())
                    self.assertEqual((carried["head"], carried["failures"]), (self.base, [failure]))

    # cas-rule: rule-176 scope: "(3) Remove steps before adding them. A new check must fit an existing stage budget or replace something."
    def test_lane_attribution_timeout_keeps_early_receipt_and_fails_closed(self):
        failure = self.NEXTEST_FAILURE
        destination = self.root / "output/attribution.json"
        def expired(*args, **kwargs):
            self.assertEqual(json.loads(destination.read_text())["unresolved"], [failure])
            raise subprocess.TimeoutExpired(args[0], 1)
        for invocation in [None, ["nextest", "run", "-p", "cas", "--lib"]]:
            with self.subTest(invocation=invocation), \
                    patch.object(impact, "base_failure_proof", return_value=[]), \
                    patch.object(impact.subprocess, "Popen", side_effect=expired) as launch, \
                    patch.object(impact.subprocess, "run"):
                self.assertNotEqual(impact.lane_attribute(self.root, self.base, [failure], destination, {}, invocation=invocation), 0)
                self.assertEqual(launch.call_count, int(invocation is not None))
            receipt = json.loads(destination.read_text())
            self.assertEqual((receipt["inherited"], receipt["caused"], receipt["unresolved"]), ([], [], [failure]))
            self.assertEqual(receipt["status"], "unresolved")

    # cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
    def test_lane_attributes_merged_target_breakage_at_latest_contained_target(self):
        self.put("cas-cli/src/alpha.rs", "pub fn value() {}\n#[test] fn broken() { crate::gamma::other(); }\n")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.git("checkout", "-qb", "delivery")
        self.select("cas-cli/src/alpha.rs")
        state = self.root / "output/lane.json"
        ref = "refs/cas/delivery-base/lane"
        self.git("update-ref", ref, self.base)
        # The executable boundary selects the alpha unit test from the actual
        # own/base filters, then evaluates its dependency in that checkout.
        fake = self.root / "fake-cargo"
        self.put("fake-cargo", '#!/bin/sh\n'
                 '[ "$2" != --version ] || { echo "cargo-nextest fixture"; exit 0; }\n'
                 'expression=; previous=\nfor arg in "$@"; do\n'
                 ' [ "$previous" != -E ] || expression="$arg"; previous="$arg"\ndone\n'
                 'matches=false\ncase "$expression" in\n'
                 ' *"and not"*) ;; *"test(/^alpha::/)"*|*"test(=alpha::broken)"*) matches=true ;; esac\n'
                 'if [ "$2" = list ]; then\n'
                 ' status=mismatch; [ "$matches" != true ] || status=matches\n'
                 ' printf \'{"rust-suites":{"cas":{"testcases":{"alpha::broken":{"ignored":false,"filter-match":{"status":"%s"}}}}}}\\n\' "$status"; exit 0\nfi\n'
                 '[ "$matches" = true ] || { echo "Summary [ 0.01s] 0 tests run: 0 passed"; exit 0; }\n'
                 'if grep -Fq "panic!()" cas-cli/src/gamma.rs; then\n'
                 ' echo "        FAIL [ 0.01s] cas alpha::broken"\n'
                 ' echo "Summary [ 0.01s] 1 test run: 0 passed, 1 failed"; exit 100\nfi\n'
                 'echo "Summary [ 0.01s] 1 test run: 1 passed"\n', executable=True)
        env = dict(os.environ, CARGO=str(fake), GITHUB_REPOSITORY="", GH_TOKEN="", GITHUB_TOKEN="")
        def plan_with(target, record=ref, zero=""):
            command = [str(HERE / "ci-test-impact.py"), "lane", "--phase", "plan", "--base-sha", target, "--history", str(self.history), "--out", str(state), "--recorded-base-ref", record, "--zero-base-ref", zero]
            self.assertEqual(subprocess.run(command, cwd=self.root, env=env, capture_output=True).returncode, 0)
            return json.loads(state.read_text())
        before = plan_with(self.base)
        self.git("checkout", "-qb", "train", self.base)
        self.put("cas-cli/src/gamma.rs", "pub fn other() { panic!(); }\n")
        self.put(".claude/settings.json", "{}\n")
        self.commit()
        target = self.git("rev-parse", "HEAD")
        self.git("checkout", "-q", "delivery")
        self.git("merge", "--no-edit", "train")
        after = plan_with(target)
        self.assertEqual(after["plan"]["paths"], ["cas-cli/src/alpha.rs"])
        self.assertEqual(after["plan"]["commands"], before["plan"]["commands"])
        self.assertEqual(after["plan"]["base"], target)
        shard = subprocess.run([str(HERE / "ci-test-impact.py"), "lane", "--phase", "shard", "--archive", "suite.tar.zst",
            "--out", str(state)], cwd=self.root, env=env, capture_output=True, text=True)
        self.assertEqual(shard.returncode, 0, shard.stdout + shard.stderr)
        receipt = json.loads(state.with_name("shard-receipt.json").read_text())
        failure = {"package": "cas", "binary": "cas", "test": "alpha::broken"}
        self.assertEqual(receipt["failures"], [failure])
        self.assertEqual(receipt["configuration"], after["plan"]["configuration"])
        top = self.git("rev-parse", "--show-toplevel")
        self.assertEqual(receipt["invocation"], ["nextest", "run", "--archive-file", "suite.tar.zst",
            "--workspace-remap", top, "--extract-to", f"{top}/target/lane-extract", "--extract-overwrite",
            "-E", after["split"]["lane"],
            "--partition", "count:1/1", "--no-fail-fast"])
        attributed = subprocess.run([str(HERE / "ci-test-impact.py"), "lane", "--phase", "attribute",
            "--out", str(state)], cwd=self.root, env=env, capture_output=True, text=True)
        attribution = json.loads(state.with_name("shard-attribution.json").read_text())
        self.assertEqual((attribution["status"], attribution["inherited"], attribution["caused"]),
                         ("inherited", [failure], []))
        self.assertEqual(attributed.returncode, 0, attributed.stdout + attributed.stderr)
        self.assertEqual(after["plan"]["attribution_base"], target)
        self.assertEqual(attribution["base"], target)
        # A later train commit not merged into this lane cannot be its base.
        self.git("checkout", "-q", "train")
        self.put("not-yet-merged", "newer train work\n")
        self.commit()
        advanced_target = self.git("rev-parse", "HEAD")
        self.git("checkout", "-q", "delivery")
        self.assertEqual(plan_with(advanced_target)["plan"]["attribution_base"], target)
        # A valid record still supplies a fallback if the target is unavailable.
        self.assertEqual(plan_with("missing-target")["plan"]["attribution_base"], self.base)
        # cas-0e97 (lane run 43919298591): first push, so BASE_SHA is empty and
        # no start base is recorded. Attribute at the resolved target merge-base.
        first_push = plan_with("", record="refs/cas/delivery-base/missing", zero=target)
        self.assertEqual(first_push["plan"]["attribution_base"], target)
        # Nothing resolves: own failures stay red without handing git an empty ref.
        failure = self.NEXTEST_FAILURE
        destination = state.with_name("own-attribution.json")
        with patch.object(impact.subprocess, "check_call", side_effect=AssertionError("git ran with an empty ref")), \
                patch.object(impact.subprocess, "run", side_effect=AssertionError("git ran with an empty ref")):
            self.assertEqual(impact.lane_attribute(self.root, "", [failure], destination, {}, "fixture"), 1)
        unresolved = json.loads(destination.read_text())
        self.assertEqual((unresolved["status"], unresolved["unresolved"]), ("unresolved", [failure]))

    def test_web_results_maps_symlinked_root_spec_paths_into_the_checkout(self):
        # cas-6c9e: macOS /var -> private/var. Playwright's rootDir keeps the
        # symlinked spelling while spec files are relative to the real path.
        (self.root / "private/var/checkout/hub-web/e2e").mkdir(parents=True)
        (self.root / "var").symlink_to("private/var")
        checkout = self.root / "var/checkout"
        spec_file = self.root.resolve() / "private/var/checkout/hub-web/e2e/a.journey.ts"
        spec_file.touch()
        root_dir = checkout / "hub-web/e2e"
        report = {"config": {"rootDir": str(root_dir)}, "suites": [{"title": "a.journey.ts", "specs": [{
            "file": os.path.relpath(spec_file, root_dir), "title": "works", "tests": [{
                "expectedStatus": "passed", "projectId": "journeys",
                "results": [{"status": "failed", "errors": [{"message": "boom"}]}]}]}]}]}
        [row] = impact.web_results(checkout, report)
        self.assertEqual(row["binary"], "hub-web/e2e/a.journey.ts")

    def test_web_replays_isolate_receipt_owners_and_compare_real_failures(self):
        self.put("web/playwright", "")
        self.put("output/stale/receipt-owner.json", "desktop-light")
        stale = self.root / "output/stale/receipt-owner.json"
        receipt_roots = set()

        def report(output, message):
            return {"config": {"projects": [{"id": "journeys", "outputDir": str(output)}]},
                    "suites": [{"title": "a.journey.ts", "specs": [{"file": "a.journey.ts", "title": "works",
                        "tests": [{"expectedStatus": "passed", "projectId": "journeys", "results": [
                            {"status": "failed", "errors": [{"message": message}]}]}]}]}]}

        def run(args, _phase, _log, env, cwd):
            output = Path(args[args.index("--output") + 1])
            receipts = Path(env.get("JOURNEY_RECEIPTS", Path(env.get("JOURNEY_OUTPUT", cwd / "results")) / "journeys"))
            receipt_roots.add(receipts)
            owner = receipts / "receipt-owner.json"
            message = f"snapshot mismatch: {output}/frame.png"
            try:
                receipts.mkdir(parents=True, exist_ok=True)
                with owner.open("x") as handle:
                    handle.write("journeys")
            except FileExistsError:
                if owner.read_text() != "journeys":
                    message = "receipt collision"
            Path(env["PLAYWRIGHT_JSON_OUTPUT_FILE"]).write_text(json.dumps(report(output, message)))
            return 1

        initial = self.root / "output/initial"
        [failure] = impact.web_results(self.root, report(initial, f"snapshot mismatch: {initial}/frame.png"))
        destination = self.root / "output/attribution.json"
        settings = {"package": "web", "executable": "web/playwright"}
        with patch.dict(os.environ, {"JOURNEY_RECEIPTS": str(stale.parent)}):
            for phase in ("base", "head"):
                result = impact.replay_web(self.root, [failure], settings, destination, phase, run)
                self.assertEqual(result, {impact.failure_key(failure)})
        self.assertEqual(len(receipt_roots), 2)
        self.assertEqual(stale.read_text(), "desktop-light")


if __name__ == "__main__":
    unittest.main()
