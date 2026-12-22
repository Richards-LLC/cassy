#!/usr/bin/env python3
"""Behaviour of the CAS_AGENT_ROLE lint: each read shape fails, writes and scrubs pass."""

import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "agent_role_reads", Path(__file__).with_name("check-agent-role-reads.py"))
LINT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LINT)


class AgentRoleReads(unittest.TestCase):
    def test_reads_are_refused_and_writes_and_scrubs_pass(self):
        for refused, text in [
            (True, 'std::env::var("CAS_AGENT_ROLE").ok()'),
            (True, 'std::env::var_os(\n    "CAS_AGENT_ROLE",\n)'),
            (True, 'crate::env_overlay::var("CAS_AGENT_ROLE")'),
            (True, 'worker_value("CAS_AGENT_ROLE")'),
            (True, 'const ROLE: &str = "CAS_AGENT_ROLE";'),
            (False, 'command.env("CAS_AGENT_ROLE", "merge-candidate")'),
            (False, 'command.env_remove("CAS_AGENT_ROLE")'),
            (False, '("CAS_AGENT_ROLE".to_string(), role.to_string())'),
            (False, 'const NAMES: &[&str] = &["CAS_AGENT_ROLE", "CAS_FACTORY_MODE"];'),
        ]:
            with self.subTest(text=text):
                self.assertEqual(bool(LINT.lint(text)), refused)


if __name__ == "__main__":
    unittest.main()
