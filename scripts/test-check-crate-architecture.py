#!/usr/bin/env python3
"""Exercise the crate architecture checker against the repo and disposable workspaces."""

from pathlib import Path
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
        self.write(POLICY_PATH, policy)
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


if __name__ == "__main__":
    unittest.main()
