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

    def test_production_rust_keeps_the_registry_audits(self):
        audit = '(package(cas) and binary(cas) and test(gates::registry_tests::))'
        for path in ('cas-cli/src/alpha.rs', 'crates/shared/src/handlers/handlers_tests/basic.rs', 'unknown.rs'):
            with self.subTest(path=path):
                self.put(path, 'fn changed(role: Role) { if role == Worker { anyhow::bail!("denied"); } }\n')
                self.commit()
                split = impact.lane_split(self.root, impact.plan(self.root, self.base, '', None))
                self.assertIn(audit, split['own'])
                self.assertIn(audit, split['selected'])
                self.assertIn('test(gates::registry_tests::)', split['worker'][0]['args'][-1])
                self.assertTrue('--workspace' in split['build'] or any(
                    split['build'][i:i+2] == ['-p', 'cas'] for i in range(len(split['build']))))
                self.base = self.git('rev-parse', 'HEAD')
        # A test-fixture edit cannot introduce a production refusal; avoid a
        # new lib-test build for an otherwise integration-only suite.
        split = impact.lane_split(self.root, self.select('cas-cli/tests/alpha_test.rs'))
        self.assertNotIn(audit, split['own'])

    def test_worker_command_runs_the_unit_suite_of_each_changed_crate(self):
        # Landing run 51037295471: a cas-mcp-server unit test failed that the
        # worker had been told to compile and leave to lane CI, which ran none.
        for path, feature in [('cas-cli', 'default=["mcp-proxy"]\nmcp-proxy=["shared/mcp-proxy"]'),
                              ('crates/shared', 'mcp-proxy=[]')]:
            manifest = self.root / path / 'Cargo.toml'
            self.put(manifest, manifest.read_text() + '\n[features]\n' + feature + '\n')
        test = '#[test] fn checks() {}\n'
        self.put('crates/shared/src/lib.rs', """
#[cfg(any(test, feature = "test-support"))] mod service;
#[cfg(feature = "mcp-proxy")] mod proxy;
#[path = "renamed.rs"] mod moved;
mod untested;
#[cfg(test)] mod tests { #[test] fn inline() {} }
#[tokio::test(flavor = "multi_thread")] async fn at_root() {}
""")
        self.put('crates/shared/src/service/mod.rs', 'mod deep;\n')
        self.put('crates/shared/src/service/deep.rs', test)
        self.put('crates/shared/src/proxy.rs', test)
        self.put('crates/shared/src/renamed.rs', test)
        # The runner refuses a filter that matches nothing, so this must not be named.
        self.put('crates/shared/src/untested.rs', 'fn tested_elsewhere() {}\n')
        self.put('crates/shared/tests/wire.rs', '#[test] fn encodes() {}\n#[test] #[ignore] fn live() {}\n')
        self.put('cas-cli/src/lib.rs', 'mod alpha; mod beta; mod ui; mod mcp_app_tests;\n')
        for module in ('alpha', 'beta', 'ui', 'mcp_app_tests'):
            self.put(f'cas-cli/src/{module}.rs', test)
        self.put('cas-cli/tests/builtin_archive_portability_test.rs', '#[test] fn archive() {}\n')
        self.put('docs/guide.md', 'guide\n')
        self.commit()
        self.base = self.git('rev-parse', 'HEAD')
        def printed(path):
            self.select(path)
            result = subprocess.run([str(HERE / 'ci-test-impact.py'), 'lane', '--base-sha', self.base, '--out', str(self.root / 'output/lane.json')],
                                    cwd=self.root, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.base = self.git('rev-parse', 'HEAD')
            return result.stdout
        # cas-86727184: one command shares the guards and the build across every selection.
        run = 'cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p '
        audits = run + "cas --lib -E 'test(cli::tests::) | test(gates::registry_tests::)' --and nextest run -p "
        archive = "cas --test builtin_archive_portability_test -E 'test(archive)'"
        text = printed('crates/shared/src/untested.rs')
        self.assertIn(audits + "shared --lib -E 'test(at_root) | test(moved::) | test(proxy::) | test(service::) | test(tests::)'\n", text)
        self.assertEqual(text.count('worker-check'), 1)
        self.assertNotIn(archive, text)
        self.assertNotIn('Not run: shared tests behind mcp-proxy', text)
        self.assertIn("shared --lib -E 'test(proxy::)'", printed('crates/shared/src/proxy.rs'))
        self.assertIn('The landing run is the first full suite', text)
        # A module with tests of its own bounds its crate's run.
        self.assertIn(audits + "shared --lib -E 'test(deep::)'\n", printed('crates/shared/src/service/deep.rs'))
        self.assertIn(run + "cas --lib -E 'test(cli::tests::)' --and nextest run -p shared --test wire -E 'test(encodes)'\n",
                      printed('crates/shared/tests/wire.rs'))
        # A changed cas module runs its own tests; the library root runs them all but app and ui.
        self.assertIn(run + "cas --lib -E 'test(alpha::) | test(cli::tests::) | test(gates::registry_tests::)'\n",
                      printed('cas-cli/src/alpha.rs'))
        self.assertIn('test(ui::)', printed('cas-cli/src/ui.rs'))
        text = printed('cas-cli/src/lib.rs')
        self.assertIn("cas --lib -E 'test(alpha::) | test(beta::) | test(cli::tests::) | test(gates::registry_tests::)' --and nextest run -p " + archive, text)
        self.assertIn(archive, printed('cas-cli/tests/alpha_test.rs'))
        self.assertNotIn(archive, printed('docs/guide.md'))

    def test_grouped_dependencies_and_host_cfg(self):
        for section, optional in (("dependencies", True), ("target.'cfg(windows)'.dependencies", False)):
            self.put("cas-cli/Cargo.toml", f"""[package]
name="cas"
[features]
default={('["dep:shared"]' if optional else '[]')}
[{section}]
shared={{path="../crates/shared",optional={str(optional).lower()},features=["extra"]}}
""")
            self.put("crates/shared/Cargo.toml", '[package]\nname="shared"\n[features]\nextra=[]\n')
            self.put("crates/shared/src/lib.rs", """
mod regular { #[test] fn ordinary() {} }
#[cfg(feature="extra")] mod feature_only;
#[cfg(not(feature="extra"))] mod inverse { #[test] fn inverse_case() {} }
""")
            path = "crates/shared/src/feature_only.rs"
            self.put(path, '#[cfg(target_os="macos")] #[test] fn apple() {}\n#[cfg(not(target_os="linux"))] #[test] fn other() {}\n')
            for host in ("darwin", "linux"):
                with patch.object(sys, "platform", host):
                    split = impact.lane_split(self.root, dict(paths=[path], mode="scoped", commands=[]))
                    whole = impact.lane_split(self.root, dict(paths=["crates/shared/src/lib.rs"], mode="scoped", commands=[]))
                    self.assertIn("test(inverse::)", whole["batch"])
                    self.assertEqual("test(feature_only::)" in whole["batch"], host == "darwin")
                    self.assertEqual("test(feature_only::)" in split["batch"], host == "darwin", (host, section, split))

    def test_worker_command_runs_the_cas_suite_that_tests_another_crate_cas_ca385c0e(self):
        # Landing runs 51078570717 and 51088157812: a cas-cloud and a cas-mcp-server
        # delivery each broke a cas integration test the printed set left out.
        crates = ('cas-cloud', 'cas-project', 'cas-mcp-server', 'cas-workflow', 'cas-notices', 'cas-observe', 'cas-recovery', 'cas-repo-facts', 'cas-landing', 'cas-review-facts', 'cas-sessions')
        self.put('Cargo.toml', '[workspace]\nmembers=["cas-cli", ' + ', '.join(f'"crates/{name}"' for name in crates) + ']\n')
        self.put('cas-cli/Cargo.toml', '[package]\nname="cas"\nversion="0.1.0"\n')
        for name in crates:
            self.put(f'crates/{name}/Cargo.toml', f'[package]\nname="{name}"\nversion="0.1.0"\n')
            self.put(f'crates/{name}/src/lib.rs', '// crate\n')
        for suite in ('integration_cloud', 'integration_factory'):
            self.put(f'cas-cli/tests/{suite}.rs', '#[test] fn first() {}\n#[test] fn second() {}\n')
        self.put('crates/cas-project/src/cloud/config.rs', '// cloud\n')
        self.commit()
        for path, expected in [('crates/cas-cloud/src/lib.rs', ['integration_cloud']),
                               ('crates/cas-project/src/cloud/config.rs', ['integration_cloud']),
                               ('crates/cas-project/src/lib.rs', []),
                               ('crates/cas-mcp-server/src/lib.rs', ['integration_factory']),
                               ('crates/cas-workflow/src/lib.rs', ['integration_factory']),
                               ('crates/cas-notices/src/lib.rs', ['integration_factory']),
                               ('crates/cas-observe/src/lib.rs', ['integration_factory']),
                               ('crates/cas-recovery/src/lib.rs', ['integration_factory']),
                               ('crates/cas-repo-facts/src/lib.rs', ['integration_factory']),
                               ('crates/cas-landing/src/lib.rs', ['integration_factory']),
                               ('crates/cas-review-facts/src/lib.rs', ['integration_factory']),
                               ('crates/cas-sessions/src/lib.rs', ['integration_factory'])]:
            with self.subTest(path=path):
                self.base = self.git('rev-parse', 'HEAD')
                worker = impact.lane_split(self.root, self.select(path))['worker']
                self.assertEqual([row['args'][4:] for row in worker if row['args'][4] == '--test' and 'integration_' in row['args'][5]],
                                 [['--test', suite, '-E', 'test(first) | test(second)'] for suite in expected])
        # cas-86727184: a module-bounded change runs the suites and tests named for
        # the module, not the whole harness. Guide's MCP edit ran quiet_factory_soak_test.
        self.put('crates/cas-mcp-server/src/lib.rs', 'mod tools;\n')
        self.put('crates/cas-mcp-server/src/tools/mod.rs', 'mod service;\n#[test] fn dispatches() {}\n')
        self.put('crates/cas-mcp-server/src/tools/service/guide_ops.rs', '// guide\n')
        self.put('crates/cas-mcp-server/src/tools/service/mod.rs', 'mod server_handler;\n')
        self.put('crates/cas-mcp-server/src/tools/service/server_handler.rs', 'mod tests;\n')
        edited = 'crates/cas-mcp-server/src/tools/service/server_handler/tests.rs'
        self.put(edited, '#[test] fn handles_requests() {}\n')
        self.put('cas-cli/tests/service_tools_test.rs', '#[test] fn dispatch() {}\n')
        self.put('crates/cas-mcp-server/src/tools/core/workflow/verification_tools.rs', '// verification\n')
        self.put('cas-cli/tests/verification_test.rs', '#[test] fn closes() {}\n')
        self.put('cas-cli/tests/quiet_factory_soak_test.rs', '#[test] fn idle() {}\n')
        self.put('cas-cli/tests/mcp_protocol_test.rs',
                 '#[test] fn guide_entry_is_read_over_mcp() {}\n#[test] fn lists_tools() {}\n#[test] #[ignore] fn guide_live() {}\n')
        self.commit()
        for path, expected in [
                ('crates/cas-mcp-server/src/tools/service/guide_ops.rs', {'mcp_protocol_test': 'test(guide_entry_is_read_over_mcp)', 'service_tools_test': 'test(dispatch)'}),
                # f8ecf2dcba needed verification_test.
                ('crates/cas-mcp-server/src/tools/core/workflow/verification_tools.rs', {'verification_test': 'test(closes)'}),
                ('cas-cli/tests/quiet_factory_soak_test.rs', {'quiet_factory_soak_test': 'test(idle)'})]:
            with self.subTest(path=path):
                self.base = self.git('rev-parse', 'HEAD')
                split = impact.lane_split(self.root, self.select(path))
                self.assertEqual({row['args'][5]: row['args'][-1] for row in split['worker'] if row['args'][3:5] == ['cas', '--test']}, expected)
                # A named owner replaces the sweep of the 1,339 tests under tools::.
                self.assertNotIn('cas-mcp-server', [row['args'][3] for row in split['worker']])
                self.assertEqual(split['batch'].count(' --and ') + 1, len(split['worker']))

        self.base = self.git('rev-parse', 'HEAD')
        plan = self.select(edited)
        split = impact.lane_split(self.root, plan)
        self.assertIn("test(server_handler::)", split["batch"])
        self.assertIn("test(dispatch)", split["batch"])
        self.assertEqual(split["batch_packages"], ["cas", "cas-mcp-server", "cas-runtime"])
        with patch.object(impact, 'inventory', side_effect=ValueError("unavailable")):
            fallback = impact.lane_split(self.root, impact.plan(self.root, self.base, "", self.history))
            self.assertIn("cas-mcp-server --lib -E 'test(tools::)'", fallback["batch"])
            self.assertIn("integration_factory", fallback["batch"])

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
            ["cas", "--lib", "-E", "test(cli::tests::) | test(reads_script)"],
            ["cas", "--test", "alpha_test", "-E", "test(annotated_script_reader) | test(block_annotated_script_reader) | test(reads_workflow)"]])
        self.assertNotIn("decoy", split["selected"])
        self.assertNotIn("unrelated", split["selected"])
        self.assertNotIn("all()", split["selected"])

    def test_worker_names_cross_crate_readers_even_with_a_shared_policy_change(self):
        skill = "cas-cli/src/builtins/skills/model-selection.md"
        moved = "crates/shared/src/old_tests.rs"
        self.put(skill, "original rubric")
        self.put(moved, "// evidence")
        self.put("crates/consumer/src/lib.rs", '''
#[cfg(test)]
mod builtins {
    #[test]
    fn reads_rubric() {
        let _ = include_str!("../../../cas-cli/src/builtins/skills/model-selection.md");
    }
    #[test]
    fn unrelated_builtin() {}
}
#[cfg(test)]
mod parity {
    macro_rules! sources {
        ($($path:literal),+) => {
            &[$(($path, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../", $path)))),+]
        };
    }
    const SOURCES: &[(&str, &str)] = sources!("crates/shared/src/old_tests.rs");
    fn has_evidence() -> bool { !SOURCES.is_empty() }
    #[test]
    fn checks_evidence() { assert!(has_evidence()); }
    #[test]
    fn unrelated_parity() { let _ = "crates/shared/src/old_tests.rs"; }
}
''')
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.put(skill, "changed rubric")
        (self.root / moved).rename(self.root / "crates/shared/src/new_tests.rs")
        self.put("Cargo.lock", "")
        self.commit()
        selection = impact.plan(self.root, self.base, "", None, delivery=True)
        self.assertEqual(selection["mode"], "workspace")
        split = impact.lane_split(self.root, selection)
        self.assertEqual([row["args"][3:] for row in split["worker"] if row["args"][3] == "consumer"],
                         [["consumer", "--lib", "-E", "test(checks_evidence) | test(reads_rubric)"]])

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
            split = impact.lane_split(self.root, plan)
            self.assertIn("binary(integration_contracts) and test(warning_hygiene_test::)", split["lane"])
            self.assertIn("--test integration_contracts -E 'test(warning_hygiene_test::)'", split["batch"])
            self.base = self.git("rev-parse", "HEAD")

    def test_manifest_owns_root_and_leaf_without_inventory(self):
        self.install_directory_main_inventory()
        self.put("cas-cli/tests/alpha_test.rs", "#[test] fn original() {}")
        self.put("cas-cli/tests/beta_test.rs", "#[test] fn sibling() {}")
        for path in ("cas-cli/tests/integration/contracts.rs", "cas-cli/tests/alpha_test.rs"):
            plan = dict(paths=[path], mode="scoped", commands=[])
            if "integration/" in path:
                self.assertIn("test(alpha_test::)", impact.lane_split(self.root, plan)["batch"])
            with patch.object(impact, "inventory", side_effect=ValueError("unavailable")):
                self.assertIn("test(alpha_test::)", impact.lane_split(self.root, plan)["batch"])

        self.put("cas-cli/tests/warning_hygiene_test.rs", 'const DAEMON: &str = "crates/shared/src/daemon";')
        for path in ("crates/shared/src/daemon.rs", "crates/shared/src/daemon/process.rs"):
            split = impact.lane_split(self.root, dict(paths=[path], mode="scoped", commands=[]))
            self.assertIn("test(warning_hygiene_test::)", split["batch"])

        self.put("cas-cli/tests/warning_hygiene_test.rs",
                 'fn source() { root.join("crates/shared").join("src").join("daemon.rs"); }')
        split = impact.lane_split(self.root, dict(paths=["crates/shared/src/daemon.rs"], mode="scoped", commands=[]))
        self.assertIn("test(warning_hygiene_test::)", split["batch"])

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

    # cas-rule: rule-176 scope: "(3) Remove steps before adding them. A new check must fit an existing stage budget or replace something."
    def test_web_attribution_timeout_keeps_early_receipt_and_fails_closed(self):
        failure = {"package": "playwright", "binary": "a.journey.ts", "test": "works", "project": "journeys", "signature": "x"}
        destination = self.root / "output/attribution.json"
        def expired(*args, **kwargs):
            self.assertEqual(json.loads(destination.read_text())["unresolved"], [failure])
            raise subprocess.TimeoutExpired(args[0], 1)
        with patch.object(impact.subprocess, "check_call", side_effect=expired):
            self.assertNotEqual(impact.web_attribute(self.root, self.base, [failure], destination, {}), 0)
        receipt = json.loads(destination.read_text())
        self.assertEqual((receipt["status"], receipt["inherited"], receipt["caused"], receipt["unresolved"]),
                         ("unresolved", [], [], [failure]))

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
