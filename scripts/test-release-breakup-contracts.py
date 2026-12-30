#!/usr/bin/env python3
"""Check release contracts without Cargo. Uses scripts/ci_tiers/requirements.txt."""

import re
import shlex
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

# Import the existing workflow parser without writing to the checkout.
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent / "ci_tiers"))
import policy


ROOT = policy.ROOT
BUILD = "cas-cli/build.rs"
FACTORY_OPS_BUILD = "crates/cas-factory-ops/build.rs"
HUB_BUILD = "crates/cas-hub/build.rs"
HUB = "crates/cas-hub/src/server.rs"
TARGET = "aarch64-apple-darwin"
ARTIFACT = f"cas-{TARGET}"
ARCHIVE = f"{ARTIFACT}.tar.gz"
COMPILE_NEEDED = "steps.compile.outputs.needed == 'true'"


def read(path):
    return path.read_text(encoding="utf-8")


def rust(path):
    return re.sub(r"(?m)^\s*//[^\n]*", "", read(path))


def cargo(path):
    return tomllib.loads(read(path))


def commands(step):
    lines = step["run"].replace("\\\n", " ").splitlines()
    return [args for line in lines if (args := shlex.split(line, comments=True))]


def condition(job):
    return " ".join(policy.scalar_text(job.get("if")).split())


class ReleaseBreakupContracts(unittest.TestCase):
    def check_copies(self, file, check, *regressions):
        """Run the same checker against the checkout and each broken copy."""
        source = ROOT / file
        check(source)
        original = read(source)
        for old, new, failure in regressions:
            with self.subTest(file=file, change=old), tempfile.TemporaryDirectory() as directory:
                self.assertIn(old, original, "negative control needs a live source anchor")
                broken = Path(directory) / source.name
                broken.write_text(original.replace(old, new), encoding="utf-8")
                with self.assertRaisesRegex(AssertionError, failure):
                    check(broken)

    def match(self, pattern, value, message):
        match = re.search(pattern, value, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(match, message)
        return match

    def body(self, source, function):
        return self.match(rf"^fn {function}\s*\(\s*\)\s*\{{(.*?)^\}}", source,
                          f"missing build function {function}").group(1)

    HUB_BUILD_OUTPUTS = (
        ("generate_commander_chunks", "commander_chunks.rs", HUB),
        ("generate_commander_chunks", "commander_theme_specimen.rs", HUB),
    )
    CAS_BUILD_OUTPUTS = (
        ("generate_archive_fixture_sources", "archive_fixture_sources.rs",
         "cas-cli/tests/builtin_archive_portability_test.rs"),
    )
    FACTORY_OPS_BUILD_OUTPUTS = (
        ("generate_gate_registry", "gate_registry.rs", "crates/cas-factory-ops/src/gates/mod.rs"),
    )

    def check_build_outputs(self, path, outputs=CAS_BUILD_OUTPUTS):
        source = rust(path)
        main = self.body(source, "main")
        for generator, name, consumer in outputs:
            self.assertRegex(main, rf"(?m)^\s*{generator}\(\);", f"main must generate {name}")
            body = self.body(source, generator)
            variable = self.match(
                r'let\s+(\w+)\s*=\s*PathBuf::from\(\s*std::env::var_os\("OUT_DIR"\)',
                body, f"{name} needs Cargo's OUT_DIR",
            ).group(1)
            self.assertRegex(body, rf'(?m)^\s*fs::write\(\s*{variable}\.join\("{re.escape(name)}"\)',
                             f"missing OUT_DIR write for {name}")
            self.assertRegex(rust(ROOT / consumer),
                             rf'include!\(\s*concat!\(\s*env!\("OUT_DIR"\),\s*"/{re.escape(name)}"',
                             f"{consumer} must include {name} from OUT_DIR")

    def test_build_outputs(self):
        self.check_copies(HUB_BUILD, lambda path: self.check_build_outputs(path, self.HUB_BUILD_OUTPUTS),
                          ('fs::write(out.join("commander_chunks.rs")',
                           '// fs::write(out.join("commander_chunks.rs")', "missing OUT_DIR write"))
        self.check_copies(BUILD, self.check_build_outputs,
                          ("    generate_archive_fixture_sources();", "",
                           "main must generate archive_fixture_sources"))
        self.check_copies(FACTORY_OPS_BUILD,
                          lambda path: self.check_build_outputs(path, self.FACTORY_OPS_BUILD_OUTPUTS),
                          ("    generate_gate_registry();", "", "main must generate gate_registry"))

    def check_dist_embedding(self, path):
        server = rust(path)
        dist = ROOT / "hub-web/dist"
        includes = re.findall(r'include_bytes!\(\s*"([^"]+)"\s*\)', server)
        self.assertTrue({"index.html", "app.js", "app.css", "inter.woff2", "jetbrains-mono.woff2"}
                        <= {Path(asset).name for asset in includes}, "missing Commander entry assets")
        for asset in includes:
            resolved = ((ROOT / HUB).parent / asset).resolve()
            self.assertEqual(resolved.parent, dist, f"include_bytes must resolve in hub-web/dist: {asset}")
            self.assertTrue(resolved.is_file(), f"missing embedded asset {asset}")

    def check_dist_generator(self, path):
        generator = self.body(rust(path), "generate_commander_chunks")
        self.assertRegex(generator, r'\("\.\./\.\./hub-web/dist",\s*false\)', "release chunks must scan hub-web/dist")
        self.assertIn(r'include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), {path:?}))', generator)
        self.assertRegex(generator, r'path\s*=\s*format!\("/\{directory\}/\{name\}"\)')
        self.assertIn('include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../hub-web/dist/theme-specimen.html"))',
                      generator)
        self.assertRegex(generator, r'if specimen\.is_file\(\)\s*\{[\s\S]*?\}\s*else\s*\{\s*"None"',
                         "the theme specimen must be optional on older committed dist trees")

    def test_embedded_dist_assets(self):
        self.check_copies(HUB, self.check_dist_embedding,
                          ("../../../hub-web/dist/app.js", "../../hub-web/dist/app.js", "must resolve in hub-web/dist"))
        self.check_copies(HUB_BUILD, self.check_dist_generator,
                          ('("../../hub-web/dist", false)', '("../../hub-web/src", false)', "release chunks must scan"))

    def check_unwind_profile(self, path):
        profile = cargo(path).get("profile", {}).get("release-fast", {})
        self.assertEqual(profile.get("panic"), "unwind", 'release-fast must declare panic = "unwind"')

    def check_panic_guard(self, path):
        self.assertRegex(rust(path),
                         r'#\[cfg\(\s*all\(\s*not\(\s*test\s*\),\s*panic\s*=\s*"abort"\s*\)\s*\)\]\s*compile_error!\(',
                         "non-test panic=abort must trigger compile_error!")

    def test_panic_unwinding(self):
        self.check_copies("Cargo.toml", self.check_unwind_profile,
                          ('panic = "unwind"', "", "release-fast must declare panic"))
        self.check_copies("cas-cli/src/lib.rs", self.check_panic_guard,
                          ('not(test), panic = "abort"', 'test, panic = "abort"', "non-test panic=abort"))

    def test_runtime_safeguards_depend_on_unit_test_process(self):
        for file, functions in (
            ("gh_budget.rs", ("start", "shared_observation", "rate_limit", "remembered_core_budget",
                              "etag_path", "remember_at", "remembered", "invalidate", "now_secs")),
            ("footprint_budget.rs", ("publish",)),
            ("timings.rs", ("global_path",)),
        ):
            source = rust(ROOT / "crates/cas-runtime/src" / file)
            for function in functions:
                with self.subTest(file=file, function=function):
                    body = self.match(
                        rf"^(?P<indent>[ \t]*)(?:pub )?fn {function}\b[^{{]*\{{(.*?)^(?P=indent)\}}",
                        source, f"missing function {function}",
                    ).group(2)
                    self.assertNotRegex(body, r'feature\s*=\s*"test-support"')
                    self.assertRegex(body, r"\bif\s+crate::in_unit_test_process\(\)")

    def check_grouped_harnesses(self, path):
        manifest = cargo(path)
        self.assertIs(manifest["package"].get("autotests"), False, "cas must disable autotests")
        targets = [(target["name"], target["path"]) for target in manifest.get("test", [])
                   if target.get("harness", True)]
        for suite in ("contracts", "cli", "cloud", "factory"):
            relative = f"tests/integration/{suite}.rs"
            self.assertIn((f"integration_{suite}", relative), targets, "missing grouped harness root")
            self.assertTrue((ROOT / "cas-cli" / relative).is_file(), f"missing harness file {relative}")

    def test_grouped_harnesses(self):
        self.check_copies("cas-cli/Cargo.toml", self.check_grouped_harnesses,
                          ("autotests = false", "", "disable autotests"),
                          ('path = "tests/integration/cloud.rs"', 'path = "tests/cloud.rs"', "missing grouped harness"))

    def check_release_manifests(self, path):
        script = read(path)
        array = self.match(r"^release_manifests=\((.*?)^\)", script, "missing release_manifests")
        package_regex = self.match(r"^release_packages='([\w|-]+)'", script, "missing release_packages")
        manifests = shlex.split(array.group(1), comments=True)
        self.assertIn("cas-cli/Cargo.toml", manifests, "release_manifests must include cas")
        packages = [cargo(ROOT / manifest)["package"] for manifest in manifests]
        self.assertCountEqual([package["name"] for package in packages], package_regex.group(1).split("|"),
                              "release_manifests and release_packages differ")
        self.assertEqual(len({package["version"] for package in packages}), 1, "release manifest versions differ")

    def test_release_manifests_and_packages(self):
        self.check_copies("scripts/release.sh", self.check_release_manifests,
                          ("    crates/cas-mcp/Cargo.toml\n", "", "release_manifests and release_packages differ"),
                          ("|cas-mcp'", "'", "release_manifests and release_packages differ"))

    def step(self, job, **selector):
        steps = [step for step in job["steps"] if policy.matches(step, selector)]
        self.assertEqual(len(steps), 1, f"expected one workflow step matching {selector}")
        return steps[0]

    def download(self, job):
        matches = [step for step in job["steps"] if step.get("uses", "").startswith("actions/download-artifact@")
                   and step.get("with", {}).get("name") == ARTIFACT]
        self.assertEqual(len(matches), 1, f"expected one download of {ARTIFACT}")
        return matches[0]["with"]

    def check_release_adoption(self, path):
        jobs = policy.load(path)["jobs"]
        lookup = jobs["lookup-macos"]
        self.assertEqual(lookup["outputs"], {"found": "${{ steps.lookup.outputs.found }}",
                                              "run-id": "${{ steps.lookup.outputs.run-id }}"})
        step = self.step(lookup, id="lookup", run_contains="./scripts/find-release-prebuild.sh")
        self.assertEqual(step["env"].get("RELEASE_PREBUILD_PLATFORM"), "macos")
        fallback = jobs["build-macos"]
        self.assertEqual(fallback["needs"], "lookup-macos")
        self.assertEqual(fallback["uses"], "./.github/workflows/release-prebuild.yml")
        self.assertEqual(fallback["with"]["platform"], "macos")
        self.assertEqual(condition(fallback),
                         "needs.lookup-macos.result == 'success' && needs.lookup-macos.outputs.found != 'true'",
                         "macOS fallback must run on a successful lookup miss")
        audit = jobs["audit-macos"]
        self.assertTrue({"lookup-macos", "build-macos"} <= set(audit["needs"]))
        self.assertEqual(condition(audit),
                         "!cancelled() && needs.lookup-macos.result == 'success' "
                         "&& ((needs.lookup-macos.outputs.found == 'true' && needs.build-macos.result == 'skipped') "
                         "|| (needs.lookup-macos.outputs.found != 'true' && needs.build-macos.result == 'success'))")
        release = jobs["release"]
        self.assertIn("audit-macos", release["needs"])
        for job in (audit, release):
            self.assertEqual(self.download(job)["run-id"],
                             "${{ needs.lookup-macos.outputs.found == 'true' && needs.lookup-macos.outputs.run-id "
                             "|| github.run_id }}", "macOS download must adopt the prebuild or use the fallback run")

    def test_macos_prebuild_adoption_and_fallback(self):
        self.check_copies(".github/workflows/release.yml", self.check_release_adoption,
                          ("needs.lookup-macos.outputs.run-id || github.run_id", "github.run_id",
                           "macOS download must adopt"),
                          ("    if: needs.lookup-macos.result == 'success' && needs.lookup-macos.outputs.found != 'true'",
                           "    if: false", "macOS fallback must run"))

    def check_zig_pin(self, path):
        self.assertRegex(read(path), r'(?m)^ZIG_VERSION="0\.15\.2"$', "macOS prebuild needs Zig 0.15.2")

    def check_macos_prebuild(self, path):
        workflow = policy.load(path)
        self.assertIn("workflow_call", workflow["on"])
        self.assertEqual(workflow["env"].get("RELEASE_PROFILE"), "release-fast")
        self.assertEqual(workflow["env"].get("RELEASE_DIR"), "release-fast")
        job = workflow["jobs"]["build-macos"]
        self.assertEqual(job["runs-on"], "${{ fromJSON(needs.macos-route.outputs.runner) }}")
        self.assertEqual(job["env"].get("DEVELOPER_DIR"),
                         "${{ needs.macos-route.outputs.mode == 'self-hosted' "
                         "&& '/Applications/Xcode-26.3.0.app/Contents/Developer' "
                         "|| '/Applications/Xcode_26.3.app/Contents/Developer' }}", "macOS needs Xcode 26.3")
        self.assertEqual(job["env"].get("CARGO_PROFILE_RELEASE_FAST_LTO"), "off", "macOS release-fast must disable LTO")
        zig = self.step(job, run_contains="./scripts/bootstrap-zig.sh")
        build = self.step(job, run_contains="cargo build")
        self.assertLess(job["steps"].index(zig), job["steps"].index(build))
        self.assertEqual(build["env"].get("ZIG"), "${{ github.workspace }}/.context/zig/zig")
        invocations = [args for args in commands(build) if args[:2] == ["cargo", "build"]]
        self.assertEqual(invocations,
                         [["cargo", "build", "-p", "cas", "--profile", "$RELEASE_PROFILE", "--target", TARGET, "--locked"]],
                         "macOS must build locked cas for aarch64-apple-darwin")

        package = self.step(job, run_contains=f"tar -czvf {ARCHIVE}")
        recipe = commands(package)
        symbols = [args[2] for args in recipe if len(args) > 2 and args[:2] == ["tar", "-czf"]
                   and args[2].startswith("cas-symbols-")]
        self.assertEqual(len(symbols), 1, "expected one pre-strip symbols archive")
        symbol_archive = symbols[0]
        self.assertNotIn(TARGET, symbol_archive, "the symbols archive must omit the updater target triple")
        ordered = [
            ["cp", f"${{CARGO_TARGET_DIR:-target}}/{TARGET}/$RELEASE_DIR/cas", "package/"],
            ["tar", "-czf", symbol_archive, "-C", "package", "cas"],
            ["strip", "package/cas"],
            ["codesign", "--sign", "-", "--force", "package/cas"],
            ["codesign", "--verify", "--verbose=4", "package/cas"],
            ["cp", "LICENSE", "package/"],
            ["cd", "package"],
            ["tar", "-czvf", ARCHIVE, "cas", "LICENSE"],
            ["mv", ARCHIVE, "../"],
        ]
        self.assertEqual([args for args in recipe if args in ordered], ordered,
                         "archive pre-strip symbols, then strip, re-sign, verify and package cas with LICENSE")
        upload, = [step for step in job["steps"] if step.get("uses", "").startswith("actions/upload-artifact@")]
        self.assertEqual(upload["with"]["name"], ARTIFACT)
        self.assertCountEqual(upload["with"]["path"].splitlines(), [ARCHIVE, symbol_archive])
        for step in (zig, build, package, upload):
            self.assertEqual(step.get("if"), COMPILE_NEEDED, "macOS prebuild steps must share the compile guard")

    def check_linux_prebuild_lto(self, path):
        job = policy.load(path)["jobs"]["build"]
        self.assertEqual(job["env"].get("CARGO_PROFILE_RELEASE_FAST_LTO"), "off", "Linux release-fast must disable LTO")

    def test_linux_prebuild_disables_lto(self):
        self.check_copies(".github/workflows/release-prebuild.yml", self.check_linux_prebuild_lto,
                          ("linux-route.outputs.mode == 'self-hosted' }}\n      CARGO_PROFILE_RELEASE_FAST_LTO: \"off\"\n",
                           "linux-route.outputs.mode == 'self-hosted' }}\n", "must disable LTO"))

    def test_macos_prebuild_toolchain_and_archives(self):
        self.check_copies("scripts/bootstrap-zig.sh", self.check_zig_pin,
                          ('ZIG_VERSION="0.15.2"', 'ZIG_VERSION="0.0.0"', "needs Zig 0.15.2"))
        self.check_copies(".github/workflows/release-prebuild.yml", self.check_macos_prebuild,
                          ('      CARGO_PROFILE_RELEASE_FAST_LTO: "off"\n', "", "must disable LTO"),
                          ("/Applications/Xcode_26.3.app/", "/Applications/Xcode.app/", "needs Xcode 26.3"),
                          (f"--target {TARGET} --locked", f"--target {TARGET}", "must build locked cas"),
                          ("cas-symbols-darwin-arm64.tar.gz", f"cas-symbols-{TARGET}.tar.gz", "must omit the updater target triple"),
                          ("          codesign --verify --verbose=4 package/cas\n", "", "strip, re-sign, verify"),
                          (f"{ARCHIVE} cas LICENSE", f"{ARCHIVE} cas", "package cas with LICENSE"))

    def check_darwin_runner_docs(self, path):
        platform = self.match(r"^## Platform behavior\s+(.*?)(?=^## |\Z)", read(path), "missing platform behavior").group(1)
        platform = " ".join(platform.split())
        self.assertRegex(platform, r"On Darwin [^.]+explicit skips", "document the explicit Darwin fixture skips")
        self.assertRegex(platform, r"`test-self-hosted-rust-setup\.sh`[^.]+explicit Darwin skip",
                         "document the Darwin shared-toolchain skip")
        self.assertRegex(platform, r"GNU `date -u -d`[^.]+fall back to Python 3", "document the BSD date fallback")
        self.assertRegex(platform, r"parent-selected Bash[^.]+Homebrew Bash[^.]+system Bash 3\.2",
                         "document the Homebrew Bash fixture contract")

    def test_darwin_runner_documentation(self):
        self.check_copies("scripts/ci_tiers/README.md", self.check_darwin_runner_docs,
                          ("explicit skips", "passes", "explicit Darwin fixture skips"),
                          ("fall back to Python 3", "require GNU date", "BSD date fallback"),
                          ("Homebrew Bash", "Bash", "Homebrew Bash fixture contract"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
