#!/usr/bin/env python3
"""Behaviour of the assignee-matching lint: each comparison shape fails, the rule passes."""

import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "assignee_matching", Path(__file__).with_name("check-assignee-matching.py"))
LINT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LINT)


class AssigneeMatching(unittest.TestCase):
    def test_every_direct_comparison_shape_is_refused(self):
        for text in [
            "task.assignee.as_deref() == Some(worker)",
            "task.assignee.as_deref() != Some(worker.name.as_str())",
            "agents.iter().find(|agent| agent.id == assignee)",
            "assignee.eq_ignore_ascii_case(&agent.name)",
            "agent.name.eq_ignore_ascii_case(assignee)",
            "task\n    .assignee\n    .as_deref()\n    .is_some_and(|who| who == agent.id || who == agent.name)",
            "task.assignee.as_deref().is_none_or(|a| a != worker.name)",
            "[Some(agent.name.as_str())].contains(&task.assignee.as_deref())",
            "task.assignee.as_ref().is_some_and(|who| held.contains(who))",
            "if let Some(owner) = task.assignee.as_deref() && owner == worker.name { x() }",
            "let Some(owner) = task.assignee.as_deref() else { return };\nagents.iter().find(|a| a.name == owner)",
            "let owner = task.assignee.as_deref()?;\nlet token = owner.trim();\nids.iter().any(|id| id.eq_ignore_ascii_case(token))",
            "let owner = task.and_then(|t| t.assignee.as_deref()).or_else(|| source);\nagent.id == owner",
            "match task.assignee.as_deref() { Some(who) if who == worker.name => 1, _ => 0 }",
            "matches!(task.assignee.as_deref(), Some(who) if who == worker.name)",
            "task.assignee.as_deref().unwrap_or_default() == worker.name",
            'task.assignee.as_deref().unwrap_or("") == worker.name',
            "has_live_agent_named(&agents, assignee)",
            "if let Some(ref who) = task.assignee { by_worker.insert(who.clone(), task.id.clone()); }",
        ]:
            with self.subTest(text=text):
                self.assertTrue(LINT.lint(text))

    def test_the_rule_and_comparisons_of_two_assignees_pass(self):
        for text in [
            "cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)",
            "task.assignee != prior.assignee",
            "task.assignee.as_deref() == Some(start.assignee.as_str())",
            "task.assignee.as_deref().is_none_or(|assignee| assignee == start.assignee)",
            "task.assignee == None",
            'key == "assignee"',
            "if let Some(owner) = task.assignee.as_deref() { x(owner) }\nowner == worker.name",
        ]:
            with self.subTest(text=text):
                self.assertEqual(LINT.lint(text), [])


if __name__ == "__main__":
    unittest.main()
