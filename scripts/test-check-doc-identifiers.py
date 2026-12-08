#!/usr/bin/env python3
"""Behaviour of the doc-identifier lint: what it refuses, what it accepts, and what it skips."""

import copy
import importlib.util
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("doc_identifiers", ROOT / "scripts/check-doc-identifiers.py")
LINT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LINT)

RUST = '''// "`cas ghost-comment`" lives in a comment
fn injected() { let _ = "`cas ghost-literal`"; }
#[cfg(test)]
mod tests {
    const FIXTURE: &str = "`cas ghost-test-only`";
}
fn later() { let _ = "see `cas ghost-after-tests`"; }
fn hint() { let _ = "Use 'cas ghost-quoted <id>' to retry, not 'cas doctor'."; }
'''


class DocIdentifiers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.live = LINT.Repo(ROOT)

    def scan(self, files, **config):
        """Offenders from linting `files` (name -> text) against the live surfaces."""
        with tempfile.TemporaryDirectory() as scratch:
            repo = copy.copy(self.live)
            repo.root = Path(scratch)
            repo.files = set(files)
            for name, text in files.items():
                (repo.root / name).write_text(text)
            base = {"docs": ["*.md"], "shipped": [], "shipped_roots": ["cas-cli"], "rust": ["*.rs"]}
            return LINT.scan(repo, base | config)

    def test_a_doc_naming_unreal_things_fails_every_class(self):
        doc = ("Run `cas nosuchcmd`, then `coordination action=nosuch_action target=x`.\n"
               "Set `factory.no_such_key`. Gate `G-999` refuses `cas-cli/src/nope.rs`.\n")
        found = {(klass, identifier.split(":")[0]) for _, _, klass, identifier, _ in self.scan({"fixture.md": doc})}
        self.assertEqual(found, {
            ("command", "cas nosuchcmd"),
            ("tool", "coordination action=nosuch_action"),
            ("config", "factory.no_such_key"),
            ("gate", "G-999"),
            ("path", "cas-cli/src/nope.rs"),
        })

    def test_names_that_exist_pass(self):
        doc = (f"Run `cas doctor`, call `coordination action=whoami`, set `{min(self.live.config_keys)}`.\n"
               f"Gate `{min(self.live.gates)}` refuses; read `scripts/check-doc-identifiers.py`.\n")
        self.assertEqual(self.scan({"fixture.md": doc}), [])

    def test_injected_strings_skip_comments_and_test_modules_and_keep_lines(self):
        found = [(line, identifier) for _, line, _, identifier, _ in self.scan({"inject.rs": RUST})]
        self.assertEqual(found, [(2, "cas ghost-literal"), (7, "cas ghost-after-tests"), (8, "cas ghost-quoted")])

    def test_an_allow_entry_hides_one_claim_and_expires_when_the_claim_goes(self):
        doc = "Run `cas nosuchcmd`.\n"
        allow = [{"class": "command", "identifier": "cas nosuchcmd", "origin": "fixture.md", "reason": "x"}]
        self.assertEqual(self.scan({"fixture.md": doc}, allow=allow), [])
        expired = [(klass, identifier) for _, _, klass, identifier, _ in self.scan({"fixture.md": "Nothing.\n"}, allow=allow)]
        self.assertEqual(expired, [("allow", "command cas nosuchcmd")])


if __name__ == "__main__":
    unittest.main()
