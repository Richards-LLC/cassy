#!/usr/bin/env python3
"""Exercise the crate architecture checker against the repo and disposable workspaces."""

from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
CHECKER = ROOT / "scripts/check-crate-architecture.py"
POLICY_PATH = Path("scripts/crate-architecture-policy.toml")


class CrateArchitectureTests(unittest.TestCase):
    def write(self, path, text):
        destination = self.fixture_root / path
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(text, encoding="utf-8")

    def fixture(self, policy=None):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.fixture_root = Path(directory.name)
        subprocess.run(["git", "init", "--quiet", self.fixture_root], check=True)
        if policy is None:
            policy = (ROOT / POLICY_PATH).read_text(encoding="utf-8")
        policy = re.sub(r"(?ms)^\[review-paths\]\n.*?(?=^\[)", "", policy)
        self.write(POLICY_PATH, re.sub(r"(?m)^cas-cli-functions = \d+", "cas-cli-functions = 0", policy))
        self.write("Cargo.toml", '[workspace]\nmembers = ["cas-cli", "crates/*"]\n')
        self.write("cas-cli/Cargo.toml", '[package]\nname = "cas"\n')

    def check(self, root):
        return subprocess.run(
            [sys.executable, CHECKER, "--root", root], capture_output=True, text=True,
            check=False,
        )

    def require_violations(self, expected):
        result = self.check(self.fixture_root)
        self.assertEqual(result.returncode, 1, result.stderr)
        diagnostics = result.stderr.splitlines()
        self.assertEqual(len(diagnostics), len(expected), result.stderr)
        for prefix in expected:
            self.assertTrue(any(line.startswith(prefix) for line in diagnostics), result.stderr)
        return result.stderr

    def test_repository_baseline_passes(self):
        result = self.check(ROOT)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_rejects_a_new_flat_file(self):
        self.fixture()
        self.write("cas-cli/src/lib.rs", "")
        self.write("cas-cli/src/cli/new_module.rs", "")
        self.write("cas-cli/src/new_module.rs", "")
        self.require_violations(["cas-cli/src/new_module.rs: [flat-file-freeze]"])

    def test_rejects_forbidden_dependency_directions_under_cargo_aliases(self):
        self.fixture()
        self.write("Cargo.toml", """\
[workspace]
members = ["cas-cli", "crates/*"]

[workspace.dependencies]
server_api = { package = "cas-mcp-server", path = "crates/cas-mcp-server" }
shared_types = { package = "cas-types", path = "crates/cas-types" }
shared_runtime = { package = "cas-runtime", path = "foundation/runtime" }
""")
        self.write("crates/cas-factory-runtime/Cargo.toml", """\
[package]
name = "cas-factory-runtime"

[target.'cfg(unix)'.dependencies]
server_api.workspace = true
shared_types.workspace = true
shared_runtime.workspace = true

[target.'cfg(windows)'.build-dependencies]
web = { package = "cas-hub", path = "../cas-hub" }

[dev-dependencies]
exe = { package = "cas", path = "../../cas-cli" }
hooks = { package = "cas-hooks", path = "../cas-hooks" }
""")
        self.write("cas-cli/Cargo.toml", """\
[package]
name = "cas"

[dependencies]
cas-hooks = { path = "../crates/cas-hooks" }
""")
        for package in ("cas-mcp-server", "cas-hub", "cas-hooks", "cas-types", "cas-workflow"):
            self.write(f"crates/{package}/Cargo.toml", f'[package]\nname = "{package}"\n')
        self.write("foundation/runtime/Cargo.toml", """\
[package]
name = "cas-runtime"

[dependencies]
business = { package = "cas-workflow", path = "../../crates/cas-workflow" }
""")
        transport = "crates/cas-factory-runtime/Cargo.toml: [dependency-direction] cas-factory-runtime"
        diagnostics = self.require_violations([
            f"{transport} -> cas-mcp-server",
            f"{transport} -> cas-hub",
            f"{transport} -> cas ",
            f"{transport} -> cas-hooks",
            "foundation/runtime/Cargo.toml: [dependency-direction] cas-runtime -> cas-workflow",
        ])
        self.assertIn("target.'cfg(unix)'.dependencies, dependency 'server_api'", diagnostics)
        self.assertIn("target.'cfg(windows)'.build-dependencies, dependency 'web'", diagnostics)
        self.assertIn("dev-dependencies, dependency 'exe'", diagnostics)
        self.assertIn("Only cas may depend on cas-hooks", diagnostics)

    def test_rejects_oversized_new_files_and_growth_of_grandfathered_files(self):
        legacy = "cas-cli/src/cli/legacy.rs"
        policy = (ROOT / POLICY_PATH).read_text(encoding="utf-8")
        section = "[rust-source.legacy-line-ceilings]"
        self.fixture(policy.replace(section, f'{section}\n"{legacy}" = 3001', 1))
        lines_at_limit = "// line\n" * 3000
        self.write("cas-cli/src/cli/at_limit.rs", lines_at_limit)
        self.write("cas-cli/src/cli/too_large.rs", lines_at_limit + "// final line")
        self.write(legacy, lines_at_limit + "// legacy line\n// growth\n")
        self.require_violations([
            f"{legacy}: [rust-file-size] 3002 lines exceeds its 3001-line ceiling.",
            "cas-cli/src/cli/too_large.rs: [rust-file-size] 3001 lines exceeds its 3000-line ceiling.",
        ])

    def test_rejects_version_reads_outside_the_allowed_packages(self):
        legacy = "crates/cas-runtime/src/legacy.rs"
        policy = (ROOT / POLICY_PATH).read_text(encoding="utf-8")
        self.fixture(policy + f'\n[rust-source.legacy-version-sites."{legacy}"]\nmax_occurrences = 1\n')
        version = 'const VERSION: &str = env!("CARGO_PKG_VERSION");\n'
        for package in ("cas-runtime", "cas-types"):
            self.write(f"crates/{package}/Cargo.toml", f'[package]\nname = "{package}"\n')
        self.write("cas-cli/src/lib.rs", version)
        self.write("crates/cas-types/src/lib.rs", version)
        self.write(legacy, version + version.replace("VERSION:", "OTHER_VERSION:"))
        self.write("crates/cas-runtime/src/lib.rs", '''\
/// The package used to call env!("CARGO_PKG_VERSION").
const EXAMPLE: &str = r#"env!("CARGO_PKG_VERSION")"#;
const BAD: &str = env /* comment */ ! (
    r#"CARGO_PKG_VERSION"#,
);
''')
        self.require_violations([
            f"{legacy}:2: [package-version]",
            "crates/cas-runtime/src/lib.rs:3: [package-version]",
        ])

    def test_rejects_cfg_test_reads_in_library_crates(self):
        self.fixture()
        source = '// cfg!(test)\nconst ROOM: u64 = if cfg!(test) { 120 } else { 1 };\n#[cfg(test)]\nmod tests {}\n'
        self.write("crates/cas-project/Cargo.toml", '[package]\nname = "cas-project"\n')
        self.write("crates/cas-project/src/lib.rs", source)
        self.write("cas-cli/src/lib.rs", source)
        self.require_violations(["crates/cas-project/src/lib.rs:2: [library-cfg-test]"])

    def test_counts_the_functions_cas_cli_fills_in_and_names_the_growth(self):
        self.fixture()
        self.write("crates/cas-workflow/Cargo.toml", '[package]\nname = "cas-workflow"\n')
        self.write("crates/cas-workflow/src/lib.rs", """\
pub trait Landing { fn land(&self); fn retry(&self) {} }
pub trait Evidence { fn read(&self); }
pub struct Clock { pub now: fn() -> u64, pub zone: String }
pub struct Local;
impl Evidence for Local { fn read(&self) {} }
""")
        product = """\
use cas_workflow::{Clock, Evidence, Landing as Lands};
#[cfg(test)]
mod fakes;
mod live;
struct Host;
trait Own { fn own(&self); }
impl Own for Host { fn own(&self) {} }
impl Lands for Host { fn land(&self) {} }
#[cfg(any(test, feature = "test-support"))]
impl Evidence for Host { fn read(&self) {} }
fn clock() -> Clock { match () { _ => Clock { now: || 0, zone: String::new() } } }
"""
        self.write("cas-cli/src/lib.rs", product)
        self.write("cas-cli/src/live/mod.rs",
                   "struct Evidence;\n#[cfg(not(test))]\nimpl cas_workflow::Evidence for Evidence { fn read(&self) {} }\n")
        self.write("cas-cli/src/fakes/mod.rs", "impl cas_workflow::Landing for () { fn retry(&self) {} }\n")
        self.assertRegex(self.set_callback_limit(4), r"\bcas-cli-functions = 3\b")
        self.assertEqual(self.set_callback_limit(3), "")

        self.write("cas-cli/src/lib.rs", product.replace(
            "fn land(&self) {} }", "fn land(&self) {} fn retry(&self) {} }"))
        workflow = self.fixture_root / "crates/cas-workflow/src"
        (workflow / "lib.rs").rename(workflow / "moved.rs")
        growth = self.check(self.fixture_root).stderr
        self.assertRegex(growth, r"\b4\b.*\b3\b.*Landing \(crates/cas-workflow/src/moved\.rs\).*\bretry\b")
        self.assertNotRegex(growth, r"\bland\b")
        self.assertNotIn("Evidence", growth)

    def test_the_callback_rule_never_hides_the_other_rules(self):
        self.fixture()
        self.write("cas-cli/src/extra.rs", "")
        self.write("cas-cli/src/lib.rs", "fn broken( {")
        flat = "cas-cli/src/extra.rs: [flat-file-freeze]"
        self.require_violations([flat, f"{POLICY_PATH}: [cas-cli-callbacks]"])
        policy = (self.fixture_root / POLICY_PATH).read_text(encoding="utf-8")
        self.write(POLICY_PATH, re.sub(r"(?m)^\[callbacks\]\ncas-cli-functions = 0\n", "", policy))
        self.require_violations([flat])

    def test_rejects_a_review_path_that_no_longer_exists(self):
        lists = [f'{{ file = "gates.rs", constant = "{name}", match = "{match}" }}'
                 for name, match in (("MODULES", "module"), ("ROOTS", "prefix"), ("GONE", "module"))]
        self.fixture((ROOT / POLICY_PATH).read_text(encoding="utf-8"))
        policy = (self.fixture_root / POLICY_PATH).read_text(encoding="utf-8")
        self.write(POLICY_PATH, f'{policy}\n[review-paths]\nlists = [{", ".join(lists)}]\nhistorical = ["src/old"]\n')
        self.write("gates.rs", """\
const MODULES: &[(&str, &str)] = &[("src/host.rs", "guard"), ("src/hooks/", "guard"), ("src/old", "guard")];
const ROOTS: &[&str] = &["src/qa_"];
""")
        for path in ("src/host/mod.rs", "src/hooks.rs", "src/qa_pass.rs"):
            self.write(path, "")
        gone = "gates.rs: [review-paths] GONE is missing"
        self.require_violations([gone])
        source = self.fixture_root / "src"
        (source / "host").rename(source / "hosting")
        (source / "qa_pass.rs").rename(source / "pass.rs")
        self.require_violations([
            gone,
            "gates.rs: [review-paths] MODULES names src/host.rs,",
            "gates.rs: [review-paths] ROOTS names src/qa_,",
        ])

    def test_rejects_a_dropped_section_unless_the_head_predates_its_rule(self):
        self.fixture()
        self.assertEqual(self.check(self.fixture_root).returncode, 0)
        self.write("scripts/check-crate-architecture.py", CHECKER.read_text(encoding="utf-8"))
        lost = f"{POLICY_PATH}: [review-paths] has no lists"
        self.require_violations([lost])
        with (self.fixture_root / POLICY_PATH).open("a", encoding="utf-8") as policy:
            policy.write("\n[review-paths]\nlists = []\n")
        self.require_violations([lost])

    def set_callback_limit(self, limit):
        policy = (self.fixture_root / POLICY_PATH).read_text(encoding="utf-8")
        self.write(POLICY_PATH, re.sub(r"(?m)^cas-cli-functions = \d+", f"cas-cli-functions = {limit}", policy))
        for command in (["add", "-A"], ["-c", "user.name=t", "-c", "user.email=t@example.com",
                                        "-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "limit"]):
            subprocess.run(["git", "-C", self.fixture_root, *command], check=True)
        return self.check(self.fixture_root).stderr


if __name__ == "__main__":
    unittest.main()
