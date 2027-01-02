#!/usr/bin/env python3
"""Real Git/archive/executable regressions for the rule-175 completion gate."""
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent


def run(*args, cwd=None, env=None):
    return subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, check=True).stdout.strip()


def executable(path, text):
    path.write_text(text)
    path.chmod(0o755)
    return path


class Fixture:
    def __init__(self, root):
        self.root = root
        self.worktree = root / "worktree"
        self.worktree.mkdir()
        self.receipts = root / "receipts"
        self.receipts.mkdir()
        self.remote = root / "remote.git"
        run("git", "init", "--bare", str(self.remote))
        self.git("init", "-b", "main")
        self.git("config", "user.name", "Release fixture")
        self.git("config", "user.email", "fixture@example.test")
        self.git("remote", "add", "origin", str(self.remote))
        (self.worktree / "cas-cli").mkdir()
        (self.worktree / "cas-cli/Cargo.toml").write_text('[package]\nversion = "1.0.0"\n')
        self.commit("previous release")
        self.git("tag", "v1.0.0")
        (self.worktree / "first-change").write_text("user-facing change one")
        self.first = self.commit("session change one")
        (self.worktree / "second-change").write_text("user-facing change two")
        (self.worktree / "cas-cli/Cargo.toml").write_text('[package]\nversion = "1.0.1"\n')
        self.landed = self.commit("session change two and version bump")
        self.git("tag", "v1.0.1")
        self.git("push", "origin", "main", "--tags")
        self.binary = executable(root / "host-cas", f'#!/bin/sh\necho "cas 1.0.1 ({self.landed[:7]} 2099-01-01)"\n')
        self.prefix = "MACOS" if platform.system() == "Darwin" else "LINUX"
        triple = "aarch64-apple-darwin" if self.prefix == "MACOS" else "x86_64-unknown-linux-gnu"
        self.archive = root / f"cas-{triple}.tar.gz"
        self.write_archive(self.binary.read_bytes())
        sha = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.publication = {"TAG": "v1.0.1", "PUBLISHED_AT": "2099-01-01T00:00:00Z",
                            "LINUX_ASSET": "cas-x86_64-unknown-linux-gnu.tar.gz", "LINUX_SHA256": "b" * 64,
                            "MACOS_ASSET": "cas-aarch64-apple-darwin.tar.gz", "MACOS_SHA256": "b" * 64}
        self.publication[f"{self.prefix}_SHA256"] = sha
        self.live = {"isDraft": False, "publishedAt": self.publication["PUBLISHED_AT"],
                     "assets": [{"name": self.publication[f"{p}_ASSET"],
                                 "digest": "sha256:" + self.publication[f"{p}_SHA256"]}
                                for p in (self.prefix, "MACOS" if self.prefix == "LINUX" else "LINUX")]}
        self.workflow = {"headSha": self.landed, "headBranch": "v1.0.1",
                         "status": "completed", "conclusion": "success"}
        # Every workflow that succeeded on main at the landed SHA, as v5.13.0 had.
        self.runs = [{"databaseId": number, "url": f"https://github.test/actions/runs/{number}",
                      "workflowName": name, "event": "push", "headBranch": "main",
                      "headSha": self.landed, "status": "completed", "conclusion": "success"}
                     for number, name in enumerate(("CI", "Release Prebuild", "Release"), 1)]
        self.host = {"status": "PASS", "version": "1.0.1", "cas_version": "1.0.1",
                     "hub_running": True, "hub_version": "1.0.1", "refresh_binary_version": "1.0.1"}
        self.gh = executable(root / "gh", '''#!/usr/bin/env python3
import json, os, pathlib, shutil, subprocess, sys
root = pathlib.Path(__file__).parent
if sys.argv[1:3] == ['release', 'view']:
    print((root / 'live.json').read_text())
elif sys.argv[1:3] == ['run', 'list']:
    option = lambda name: sys.argv[sys.argv.index(name) + 1]
    names = {'release.yml': 'Release'}
    print(json.dumps([{key: run[key] for key in option('--json').split(',')}
                      for run in json.loads((root / 'runs.json').read_text())
                      if run['workflowName'] == names[option('--workflow')]
                      and run['headSha'] == option('--commit')]))
elif sys.argv[1:3] == ['release', 'download']:
    shutil.copyfile(root / sys.argv[sys.argv.index('--pattern') + 1],
                    pathlib.Path(sys.argv[sys.argv.index('--dir') + 1]) / sys.argv[sys.argv.index('--pattern') + 1])
    if os.environ.get('FAKE_GH_ADVANCE_MAIN'):
        worktree = root / 'worktree'
        (worktree / 'during-install').write_text('late main merge')
        for args in (['add', '.'], ['commit', '-m', 'merge during install'], ['push', 'origin', 'main']):
            subprocess.run(['git', '-C', str(worktree), *args], check=True, capture_output=True)
else:
    raise SystemExit(65)
''')
        # The gate reads the local signing identity under HOME; never use the operator's.
        self.home = root / "home"
        self.home.mkdir()
        self.env = dict(os.environ, HOME=str(self.home), CAS_RELEASE_TRAIN_GH=str(self.gh), CAS_RELEASE_TRAIN_CAS=str(self.binary))
        self.save()

    def git(self, *args):
        return run("git", "-C", str(self.worktree), *args)

    def commit(self, message):
        self.git("add", ".")
        self.git("commit", "-m", message)
        return self.git("rev-parse", "HEAD")

    def write_archive(self, data, symlink=False):
        with tarfile.open(self.archive, "w:gz") as archive:
            member = tarfile.TarInfo("cas")
            member.mode = 0o755
            if symlink:
                member.type = tarfile.SYMTYPE
                member.linkname = "/bin/true"
                archive.addfile(member)
            else:
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))

    def save(self):
        (self.receipts / "landed-main.sha").write_text(self.landed + "\n")
        (self.receipts / "release-workflow.json").write_text(json.dumps(self.workflow))
        (self.receipts / "release-published.receipt").write_text(
            "".join(f"{key}={value}\n" for key, value in self.publication.items()))
        (self.receipts / "host-update.json").write_text(json.dumps(self.host))
        (self.root / "live.json").write_text(json.dumps(self.live))
        (self.root / "runs.json").write_text(json.dumps(self.runs))

    def publish_build(self, build):
        """Publish and install a binary that reports `build`."""
        self.publish(self.binary.read_bytes().replace(self.landed[:7].encode(), build.encode()))

    def publish(self, data):
        self.binary.write_bytes(data)
        self.write_archive(data)
        sha = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.publication[f"{self.prefix}_SHA256"] = sha
        self.live["assets"][0]["digest"] = "sha256:" + sha
        self.save()

    def signing_identity(self, home, cleanup):
        """A disposable identity made the way update/macos_signing.rs makes the real one."""
        state = home / ".cas/macos-signing"
        state.mkdir(parents=True)
        keychain = state / "cassy.keychain-db"
        (state / "cert.cnf").write_text(
            "[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=Cassy Local Code Signing\n"
            "[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\n"
            "extendedKeyUsage=critical,codeSigning\n")
        openssl, security = "/usr/bin/openssl", "/usr/bin/security"
        run(openssl, "req", "-batch", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-keyout", "key.pem",
            "-out", "cert.pem", "-days", "2", "-config", "cert.cnf", cwd=state)
        run(openssl, "pkcs12", "-export", "-inkey", "key.pem", "-in", "cert.pem", "-out", "identity.p12",
            "-passout", "pass:fixture", cwd=state)
        created = subprocess.run([security, "create-keychain", "-p", "fixture", str(keychain)],
                                 capture_output=True, text=True)
        if created.returncode:
            raise unittest.SkipTest("this session cannot create a disposable keychain: " + created.stderr.strip())
        # Deleting it also takes it out of the user's keychain search list.
        cleanup(run, security, "delete-keychain", str(keychain))
        run(security, "unlock-keychain", "-p", "fixture", str(keychain))
        run(security, "import", "identity.p12", "-k", str(keychain), "-P", "fixture", "-T", "/usr/bin/codesign",
            cwd=state)
        run(security, "set-key-partition-list", "-S", "apple-tool:,apple:,codesign:", "-s", "-k", "fixture",
            str(keychain))
        fingerprint = run(openssl, "x509", "-in", "cert.pem", "-noout", "-fingerprint", "-sha1", cwd=state)
        return keychain, fingerprint.split("=")[1].replace(":", "")

    def sign(self, data, identity):
        """The bytes the updater installs after re-signing `data`."""
        keychain, certificate = identity
        staged = self.root / "staged"
        staged.write_bytes(data)
        run("/usr/bin/codesign", "--force", "--sign", certificate, "--identifier", "dev.cassy.cas",
            "--timestamp=none", "--keychain", str(keychain), "--requirements",
            f'=designated => identifier "dev.cassy.cas" and certificate leaf = H"{certificate}"', str(staged))
        return staged.read_bytes()

    def compile(self, extra=""):
        source = self.root / "cas.c"
        source.write_text(f'#include <stdio.h>\nint main(void) {{ puts("cas 1.0.1 ({self.landed[:7]} 2099-01-01)");'
                          f' {extra} return 0; }}\n')
        run("/usr/bin/cc", "-o", str(self.root / "compiled"), str(source))
        return (self.root / "compiled").read_bytes()

    def gate(self):
        return subprocess.run([sys.executable, str(ROOT / "release-completion.py"), "1.0.1",
                               str(self.receipts), str(self.worktree)], env=self.env,
                              capture_output=True, text=True)


class CompletionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="release-rule-175-")
        self.addCleanup(self.temporary.cleanup)
        self.f = Fixture(Path(self.temporary.name))

    def assert_blocked(self, reason=""):
        result = self.f.gate()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        evidence = json.loads((self.f.receipts / "delivery-completion.json").read_text())
        self.assertEqual(evidence["status"], "FAIL")
        self.assertTrue(evidence["blocker"])
        self.assertIn(reason, evidence["blocker"])

    def test_declared_epic_advanced_after_merge_requires_delivery_or_deferral(self):
        f = self.f
        base = f.git("rev-parse", "HEAD")
        f.git("checkout", "-b", "epic/included")
        (f.worktree / "first.rs").write_text("first delivery\n")
        first = f.commit("first epic delivery")
        f.git("checkout", "-b", "release-source", base)
        f.git("merge", "--no-ff", "epic/included", "-m", "declare constituent epic")
        f.git("checkout", "epic/included")
        (f.worktree / "late.rs").write_text("late delivery\n")
        late = f.commit("late epic delivery")
        f.git("push", "origin", "epic/included")
        f.git("checkout", "-b", "epic/unrelated", base)
        (f.worktree / "unrelated.rs").write_text("not in this release\n")
        unrelated = f.commit("unrelated active epic")
        f.git("checkout", "release-source")
        (f.worktree / "main-late.rs").write_text("main delivery after freeze\n")
        main_late = f.commit("main delivery included in candidate")
        f.git("checkout", "main")
        f.git("merge", "--no-ff", "release-source", "-m", "queue lands candidate after freeze")
        f.git("tag", "v1.1.0")
        f.git("checkout", "release-source")
        store = f.root / "task-store"
        store.mkdir()
        with sqlite3.connect(store / "cas.db") as db:
            db.execute("CREATE TABLE tasks (id TEXT, task_type TEXT, deliverables TEXT, execution_note TEXT, status TEXT)")
            db.execute("CREATE TABLE dependencies (from_id TEXT, to_id TEXT, dep_type TEXT)")
            for task, anchor, branch in [("cas-a111", first, "epic/included"),
                    ("cas-a222", late, "epic/included"),
                    ("cas-a333", unrelated, "epic/unrelated"),
                    ("cas-a444", main_late, "main")]:
                db.execute("INSERT INTO tasks VALUES (?, 'task', ?, NULL, 'closed')", (task, json.dumps({
                    "work_target": {"target_branch": branch},
                    "factory_branch_anchor": anchor,
                    "factory_branch_start": {"base_sha": base},
                })))
        inputs = {"epic_refs": ["origin/epic/included"], "deferred_tasks": {}}
        report = f.root / "inputs.json"
        def audit(*extra):
            return subprocess.run([sys.executable, str(ROOT / "release_changelog.py"),
                "verify-deliveries", "main", *extra], cwd=f.worktree,
                env={**f.env, "CAS_ROOT": str(store),
                     "CAS_RELEASE_CONTEXT_JSON": json.dumps({"train_id": "cas-a000", "release_inputs": inputs})},
                capture_output=True, text=True)
        refused = audit()
        self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
        self.assertIn("cas-a222", refused.stderr)
        self.assertIn(late, refused.stderr)
        inputs["deferred_tasks"] = {"cas-a222": " "}
        self.assertNotEqual(audit().returncode, 0, "a deferral requires a reason")
        inputs["deferred_tasks"] = {"cas-a222": "Intentionally ships in the next cut"}
        deferred = audit("--report", str(report))
        self.assertEqual(deferred.returncode, 0, deferred.stderr)
        self.assertEqual(json.loads(report.read_text())["included_task_ids"], ["cas-a111", "cas-a444"])
        f.git("merge", "--no-ff", "epic/included", "-m", "include late delivery")
        inputs["deferred_tasks"] = {}
        with sqlite3.connect(store / "cas.db") as db:
            db.execute("INSERT INTO tasks VALUES ('cas-e3041', 'task', '{}', 'no-code', 'awaiting_merge')")
            db.execute("INSERT INTO tasks VALUES ('cas-e3042', 'task', '{}', 'no-code', 'closed')")
            db.executemany("INSERT INTO dependencies VALUES (?, 'cas-a000', 'parent-child')",
                           [("cas-e3041",), ("cas-e3042",)])
        draft = f.root / "draft.md"
        draft.write_text("<!-- CAS_RELEASE_INPUTS\n" + json.dumps({"epic_refs": inputs["epic_refs"]}) + "\n-->\n")
        included = audit("--notes", str(draft), "--report", str(report))
        self.assertEqual(included.returncode, 0, included.stderr)
        self.assertEqual(json.loads(included.stdout.split("=", 1)[1]), ["cas-a111", "cas-a222", "cas-a444", "cas-e3041"])
        self.assertNotIn("no_code_members", json.loads(report.read_text()))

    def test_unlanded_claim_refuses_until_the_release_retires_it_with_a_reason(self):
        # Replays cas-1a8e: fe7d2d9a1a landed the fragment without a task
        # suffix; ae5dd5b9 "(cas-1a8e)" built on it and never merged.
        f = self.f
        base = f.git("rev-parse", "HEAD")
        (f.worktree / "changelog.d").mkdir()
        (f.worktree / "wake.rs").write_text("landed wake fix\n")
        (f.worktree / "changelog.d/cas-b111.md").write_text("### Fixed\n\n- **Wake** — landed.\n")
        f.commit("classify wakes and add their fragment")
        f.git("checkout", "-b", "repair")
        (f.worktree / "wake.rs").write_text("landed wake fix\nrepair\n")
        repair = f.commit("fix: repair attempt (cas-b111)")
        f.git("checkout", "main")
        draft = f.root / "draft.md"

        def audit(retired):
            draft.write_text("<!-- CAS_RELEASE_INPUTS " + json.dumps({"retired_commits": retired}) + " -->\n")
            return subprocess.run([sys.executable, str(ROOT / "release_changelog.py"), "verify-deliveries", base,
                                   "--notes", str(draft)], cwd=f.worktree,
                                  env={**f.env, "CAS_ROOT": str(f.root / "no-store")}, capture_output=True, text=True)
        refused = audit({})
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertIn("cas-b111", refused.stderr)
        self.assertIn(repair, refused.stderr)
        self.assertNotEqual(audit({repair: " "}).returncode, 0, "retiring a commit requires a reason")
        retired = audit({repair: "matches the landed fix apart from a comment"})
        self.assertEqual(retired.returncode, 0, retired.stderr)
        self.assertIn("cas-b111", json.loads(retired.stdout.split("=", 1)[1]))

    def test_complete_contains_both_session_changes_and_clean_installed_build(self):
        result = self.f.gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        evidence = json.loads((self.f.receipts / "delivery-completion.json").read_text())
        self.assertIn(self.f.first, evidence["covered_commits"])
        self.assertIn(self.f.landed, evidence["covered_commits"])
        self.assertEqual(evidence["binary_sha256"], hashlib.sha256(self.f.binary.read_bytes()).hexdigest())
        self.assertIsNone(evidence["announcement_embargo"])

    def test_main_triggered_release_with_equal_tree_prebuild_passes(self):
        # v5.13.0: Release run 50897290162 ran on main at merge 938411cc98 and
        # adopted the Linux archive built at PR tip 346cc91, which has its tree.
        f = self.f
        f.workflow["headBranch"] = "main"
        f.publish_build(f.git("commit-tree", f"{f.landed}^{{tree}}", "-p", f.first, "-m", "release PR tip")[:7])
        result = f.gate()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_main_receipt_must_be_the_release_run_of_the_landed_head(self):
        f = self.f
        release = f.runs[2]
        not_release = "not a successful Release run"
        missing = "missing successful publication workflow"
        bare = {key: release[key] for key in ("headSha", "headBranch", "status", "conclusion")}
        for name, receipt, runs, reason in (
                ("CI run", f.runs[0], f.runs, not_release),
                ("no Release run", bare, f.runs[:2], not_release),
                ("Release run failed", bare, [{**release, "conclusion": "failure"}], not_release),
                ("another head", {**release, "headSha": f.first}, f.runs, missing),
                ("another branch", {**release, "headBranch": "feature"}, f.runs, missing)):
            with self.subTest(name):
                f.workflow, f.runs = receipt, runs
                f.save()
                self.assert_blocked(reason)

    def test_audited_completion_without_runtime_release_fails(self):
        (self.f.receipts / "release-published.receipt").unlink()
        self.assert_blocked()

    def test_explicit_announcement_embargo_does_not_require_posted_receipts(self):
        self.f.env["CAS_RELEASE_TRAIN_ANNOUNCEMENT_EMBARGO"] = "operator: no Slack until Friday"
        result = self.f.gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("no Slack", json.loads((self.f.receipts / "delivery-completion.json").read_text())["announcement_embargo"])

    def test_embargo_never_waives_publication(self):
        self.f.env["CAS_RELEASE_TRAIN_ANNOUNCEMENT_EMBARGO"] = "operator embargo"
        self.f.live["isDraft"] = True
        self.f.save()
        self.assert_blocked()

    def test_new_main_merge_missing_from_release_fails_even_after_pass(self):
        self.assertEqual(self.f.gate().returncode, 0)
        (self.f.worktree / "third-change").write_text("late session change")
        self.f.commit("another merged change")
        self.f.git("push", "origin", "main")
        self.assert_blocked()

    def test_main_advancing_during_install_cannot_complete_from_old_snapshot(self):
        self.f.env["FAKE_GH_ADVANCE_MAIN"] = "1"
        self.assert_blocked()

    def test_malformed_workflow_replaces_an_earlier_pass_with_failure(self):
        self.assertEqual(self.f.gate().returncode, 0)
        self.f.workflow = []
        self.f.save()
        self.assert_blocked()

    def test_wrong_tag_tree_fails(self):
        self.f.git("tag", "-f", "v1.0.1", self.f.first)
        self.f.git("push", "--force", "origin", "refs/tags/v1.0.1")
        self.assert_blocked()

    def test_tagged_tree_not_landed_on_main_cannot_complete(self):
        self.f.git("push", "--force", "origin", f"{self.f.first}:refs/heads/main")
        self.assert_blocked()

    def test_clean_install_has_no_operator_home_repository_or_release_environment(self):
        data = (f'''#!/bin/sh
[ "$1" = --version ] || exit 64
[ -z "${{CAS_RELEASE_TRAIN_CAS:-}}" ] || exit 65
[ ! -e "$HOME/.cas" ] || exit 66
[ ! -e first-change ] || exit 67
[ "$HOME/.local/bin/cas" = "$0" ] || exit 68
echo "cas 1.0.1 ({self.f.landed[:7]} 2099-01-01)"
''').encode()
        self.f.binary.write_bytes(data)
        self.f.write_archive(data)
        self.f.publication[f"{self.f.prefix}_SHA256"] = hashlib.sha256(self.f.archive.read_bytes()).hexdigest()
        self.f.live["assets"][0]["digest"] = "sha256:" + self.f.publication[f"{self.f.prefix}_SHA256"]
        self.f.save()
        result = self.f.gate()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_same_version_stale_archive_build_fails(self):
        self.f.publish_build(self.f.first[:7])
        self.assert_blocked("version/build differs")

    def test_dirty_build_fails(self):
        self.f.publish_build(self.f.landed[:7] + "-dirty")
        self.assert_blocked("version/build differs")

    def test_host_binary_replaced_after_convergence_fails(self):
        self.f.binary.write_text("#!/bin/sh\necho old-host\n")
        self.assert_blocked()

    @unittest.skipUnless(platform.system() == "Darwin", "the updater re-signs only on macOS")
    def test_only_the_updaters_own_resigning_may_change_the_host_binary(self):
        # v5.50.0 on Prowl: the updater re-signed the host and the gate refused it.
        f = self.f
        published = f.compile()
        f.publish(published)
        expected = f.signing_identity(f.home, self.addCleanup)
        signed = f.sign(published, expected)
        self.assertNotEqual(signed, published)

        f.binary.write_bytes(signed)
        result = f.gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        evidence = json.loads((f.receipts / "delivery-completion.json").read_text())
        self.assertEqual(evidence["host_signing_certificate_sha1"], expected[1])
        self.assertEqual(evidence["binary_sha256"], hashlib.sha256(published).hexdigest())
        self.assertEqual(evidence["host_binary_sha256"], hashlib.sha256(signed).hexdigest())

        unsigned = "lacks the expected local signature"
        tampered = signed.replace(b"2099-01-01", b"2098-01-01")
        self.assertNotEqual(tampered, signed)
        for name, host, reason in (
                ("other code, expected signature", f.sign(f.compile('puts("extra");'), expected), "different code"),
                ("same-named other certificate",
                 f.sign(published, f.signing_identity(f.root / "other-home", self.addCleanup)), unsigned),
                ("bytes changed after signing", tampered, unsigned),
                ("bytes appended after signing", signed + b"x", unsigned)):
            with self.subTest(name):
                f.binary.write_bytes(host)
                self.assert_blocked(reason)

    def test_archive_bytes_must_match_published_digest(self):
        self.f.archive.write_bytes(b"wrong downloaded bytes")
        self.assert_blocked("archive digest differs")

    def test_live_published_assets_must_match_saved_receipt(self):
        self.f.live["assets"][0]["digest"] = "sha256:" + "c" * 64
        self.f.save()
        self.assert_blocked()

    def test_missing_update_proof_fails(self):
        self.f.host["status"] = "FAIL"
        self.f.save()
        self.assert_blocked()

    def test_workflow_of_another_tree_fails(self):
        self.f.workflow["headSha"] = self.f.first
        self.f.save()
        self.assert_blocked()

    def test_duplicate_publication_fields_cannot_shadow_identity(self):
        with (self.f.receipts / "release-published.receipt").open("a") as receipt:
            receipt.write("TAG=v1.0.0\n")
        self.assert_blocked()

    def test_version_bump_is_mandatory(self):
        self.f.git("tag", "v1.0.2", self.f.first)
        self.assert_blocked()

    def test_unavailable_previous_release_fails(self):
        self.f.git("tag", "-d", "v1.0.0")
        self.f.git("push", "origin", ":refs/tags/v1.0.0")
        self.assert_blocked()

    def test_archive_symlink_is_not_an_install(self):
        self.f.write_archive(b"", symlink=True)
        self.f.publication[f"{self.f.prefix}_SHA256"] = hashlib.sha256(self.f.archive.read_bytes()).hexdigest()
        self.f.live["assets"][0]["digest"] = "sha256:" + self.f.publication[f"{self.f.prefix}_SHA256"]
        self.f.save()
        self.assert_blocked()


if __name__ == "__main__":
    unittest.main()
