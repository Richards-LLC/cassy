#!/usr/bin/env python3
"""Deterministic test-shape lint; no compiler or third-party packages.

Scan Rust tests for constant/literal equality pins and non-fixture Rust source reads, and
test files in any language for exact prose snapshots or source/workflow text
needles. Prose pins cannot be waived by comments. Vendor code is excluded. Integration tests under cas-cli/tests and
crates/*/tests must resolve Cargo binaries at runtime rather than through
env!("CARGO_BIN_EXE_<name>"); this archive-portability rule cannot be exempted.
Text-pin checks cover changed test files, so legacy pins do not block unrelated
work. With --changed-since, only added or modified lines are checked for text
pins. Whole-file moves, tests split into child modules and retained test
functions keep their unchanged text. Without --changed-since, changed test
files are scanned in full.
--changed-since uses
merge-base(ref, HEAD), including working changes, excluding files imported only
by a released-trunk sync merge or restored exactly to a recorded task target.
"""
import argparse
import ast
from collections import Counter
from html import escape
from functools import cache
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
from rust_test_source import tokens, pairs


@cache
def declaration_sources():
    """Share the production-source boundary used by machine-ID declarations."""
    repo = Path(__file__).resolve().parent.parent
    sources = []
    for root in ('cas-cli/src', 'crates', 'scripts'):
        for directory, children, files in os.walk(repo / root):
            children[:] = [name for name in children
                           if name not in {'target', 'node_modules', 'tests', 'fixtures', 'gates'}]
            for name in files:
                if (Path(name).suffix not in {'.rs', '.sh', '.py', '.registry'}
                        or name.endswith('_tests.rs') or name == 'tests.rs'):
                    continue
                try:
                    source = (Path(directory) / name).read_text()
                except (OSError, UnicodeError):
                    continue
                sources.append((Path(directory) / name, source))
    return tuple(sources)


@cache
def registered_gate_codes():
    """Read the declarations that generate gates::REGISTRY in cas-cli/build.rs."""
    codes = set()
    delivery_stages = {'park', 'close-after-merge', 'epic-close', 'merge-admission', 'train-merge'}
    declaration = re.compile(
        r'^[ \t]*(?:///|//!|//|#|<!--|\*)[ \t]*gate\[([GHWNC]-[0-9]{2,3})'
        r'[ \t]+([a-z-]+)(?:[ \t]+(integrity|as-of))?[ \t]*\]:([^\n]*)$', re.MULTILINE)
    for _, source in declaration_sources():
        for code, stage, policy, title in declaration.findall(source):
            if (bool(policy) == (stage in delivery_stages)
                    and title.strip().removesuffix('-->').removesuffix('*/').strip()):
                codes.add(code)
    return frozenset(codes)


@cache
def declared_rule_ids():
    """Read namespaced IDs assigned to production Rust rule/rule_id fields.

    Accept declared IDs, not arbitrary spellings under a trusted prefix.
    Comments, string examples and test-only declarations cannot grant IDs.
    """
    ids = set()
    for path, source in declaration_sources():
        if path.suffix != '.rs' or not re.search(r'\brule(?:_id)?\s*:', source):
            continue
        try:
            ts = tokens(source)
            test_ranges = rust_test_ranges(ts, pairs(ts))
        except ValueError:
            continue
        for i, token in enumerate(ts[:-2]):
            if (token.string or token.value not in ('rule', 'rule_id')
                    or ts[i + 1].value != ':' or not ts[i + 2].string
                    or any(left <= token.start < right for left, right in test_ranges)):
                continue
            value = ts[i + 2].value.strip('"')
            if re.fullmatch(r'[a-z][\w-]*(?:\.[a-z][\w-]*)+', value):
                ids.add(value)
    return frozenset(ids)


def human_message_literal(value):
    """Recognize structured machine data without consulting English vocabulary.

    Rule markers and gate-row records are structured identifiers, even when
    their wire spelling includes spaces. No English vocabulary is consulted.
    """
    if not isinstance(value, str) or not value.strip():
        return False
    gate = re.fullmatch(r'\[([GHWNC]-[0-9]{2,3})\]', value)
    if gate and gate[1] in registered_gate_codes():
        return False
    rule = re.fullmatch(r'\[([a-z][\w-]*(?:\.[a-z][\w-]*)+)\]', value)
    if rule and rule[1] in declared_rule_ids():
        return False
    static = re.sub(r'\$?\{[^{}]*\}', '', value)
    if not any(char.isalpha() for char in static):
        return False  # Controls and interpolation-only payloads do not prescribe words.
    machine = (re.fullmatch(r'\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z', value)
               or re.fullmatch(r'[a-z][\w-]*:[A-Za-z0-9_.-]+', value)
               or re.fullmatch(r'[\w./\\-]+:\d+(?::\d+)?', value)
               or re.fullmatch(r'[A-Za-z_][\w.-]*=[A-Za-z0-9_.-]+', value)
               or re.fullmatch(r'HTTP [1-5]\d{2}', value)
               or re.fullmatch(r'\.[\w.-]+', value)
               or re.fullmatch(r'\[rule:\s*[\w.-]+\]', value)
               or re.fullmatch(r'(?:PASS|FAIL|SKIP) [\w.-]+', value)
               or re.fullmatch(r'[0-9]+|[A-Z][A-Z0-9_]+:?|[A-Za-z0-9]+(?:[_.-][A-Za-z0-9]+)+', value)
               or re.fullmatch(r'\$[A-Z][A-Z0-9_]*|[0-9a-fA-F]{7,40}', value)
               or (not re.search(r'\s', value) and ('/' in value or value.startswith('--'))))
    return not machine


def python_literal_value(node):
    if isinstance(node, ast.Constant):
        return node.value
    if isinstance(node, ast.JoinedStr):
        return ''.join(part.value for part in node.values if isinstance(part, ast.Constant) and isinstance(part.value, str))
    return None


def machine_id_receiver(expression):
    # Exact typed projections are machine data; do not guess commands from prose.
    # DOM `data-*` attributes (`el.dataset.retrievalState`) carry machine
    # state for scripts and selectors; they are never rendered copy. The
    # whole `expect(...)` subject must be one member/call chain ending in the
    # projection: `||`, `??`, a ternary, `+`, a template or a wrapping call
    # around it fails closed.
    return (re.search(r'\.(?:code|error_code|rule_id)(?:\(\))?(?=\s*(?:,|\)|$))', expression) is not None
            or re.search(r'\bexpect(?:\.soft)?\(\s*[A-Za-z_$][\w$]*(?:\([^()]*\))?(?:\.[A-Za-z_$][\w$]*(?:\([^()]*\))?)*?'
                         r'\.dataset\.[A-Za-z_$][\w$]*\s*\)\s*(?:\.not)?\.to\w+\(\s*$', expression) is not None
            or re.fullmatch(r'\s*(?:assert_(?:eq|ne)!\(\s*)?'
                            r'[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*\.(?:command|redirect_command)(?:\(\))?'
                            r'\s*,?\s*', expression) is not None)


def python_bindings(scope):
    """Literal strings a name can hold in `scope`, with their lines: simple
    assignments and loops over literal tuples or lists, including
    tuple-unpacking loop targets."""
    bound = {}
    def bind(target, value):
        if isinstance(target, ast.Name):
            literal = python_literal_value(value)
            if isinstance(literal, str):
                bound.setdefault(target.id, []).append((literal, value.lineno))
        elif isinstance(target, ast.Tuple) and isinstance(value, ast.Tuple) and len(target.elts) == len(value.elts):
            for item, element in zip(target.elts, value.elts):
                bind(item, element)
    for node in ast.walk(scope):
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            bind(node.targets[0], node.value)
        elif isinstance(node, (ast.For, ast.comprehension)) and isinstance(node.iter, (ast.Tuple, ast.List)):
            for element in node.iter.elts:
                bind(node.target, element)
    return bound


def python_escaped_payloads(tree):
    """Positive substring checks of an exact encoded, supplied local fixture.

    A single immutable literal must reach a fixture field before the assertion.
    Neither escaped prose alone nor the same name in another scope qualifies.
    """
    def local_nodes(node):
        yield node
        for child in ast.iter_child_nodes(node):
            if not isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)):
                yield from local_nodes(child)

    for scope in [tree, *(n for n in ast.walk(tree) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)))]:
        nodes = list(local_nodes(scope))
        writes = {}
        for node in nodes:
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
                writes[node.id] = writes.get(node.id, 0) + 1
        bindings = {}
        supplied = {}
        for node in nodes:
            if not isinstance(node, ast.Assign) or len(node.targets) != 1:
                continue
            target = node.targets[0]
            if (isinstance(target, ast.Name) and writes[target.id] == 1
                    and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str)):
                bindings[target.id] = (node.value.value, node.lineno)
            elif isinstance(target, (ast.Subscript, ast.Attribute)) and isinstance(node.value, ast.Name):
                supplied.setdefault(node.value.id, []).append(node.lineno)
        for node in nodes:
            if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and node.func.attr == 'assertIn' and len(node.args) >= 2
                    and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str)):
                continue
            literal = node.args[0]
            for name, (raw, line) in bindings.items():
                if not any(line < used < node.lineno for used in supplied.get(name, [])):
                    continue
                encoded = escape(raw)
                markdown = re.sub(r'([\\`*_{}\[\]()#+.!|~-])', r'\\\1', encoded)
                if literal.value != raw and literal.value in (encoded, markdown):
                    yield literal
                    break


def rust_bindings(ts, ps, begin, end):
    """Literal strings a local can hold between token indexes `begin` and `end`:
    `let name = "..."` and `for name in [..]`, including `(a, b)` patterns.
    Each value carries the token index of its literal."""
    bound = {}
    def literal_of(index):
        item = ts[index]
        if not item.string or item.value.startswith(("'", "b'")):
            return None
        try:
            return ast.literal_eval(item.value) if item.value.startswith('"') else None
        except (ValueError, SyntaxError):
            return None
    def pattern_names(index):
        if ts[index].value == '(' and index in ps:
            return [t.value for t in ts[index + 1:ps[index]] if not t.string and re.fullmatch(r'[A-Za-z_]\w*', t.value)], ps[index] + 1
        if re.fullmatch(r'[A-Za-z_]\w*', ts[index].value):
            return [ts[index].value], index + 1
        return [], index + 1
    i = begin
    while i < end:
        word = ts[i].value
        if not ts[i].string and word == 'let':
            j = i + 1
            if ts[j].value == 'mut':
                j += 1
            name = ts[j].value
            k = j + 1
            while k < end and ts[k].value not in ('=', ';'):
                k += 1
            if k + 2 < len(ts) and ts[k].value == '=' and ts[k + 2].value == ';':
                value = literal_of(k + 1)
                if value is not None:
                    bound.setdefault(name, []).append((value, k + 1))
        elif not ts[i].string and word == 'for':
            names, j = pattern_names(i + 1)
            if names and j < end and ts[j].value == 'in':
                j += 1
                while j < end and ts[j].value == '&':
                    j += 1
                if ts[j].value == '[' and j in ps:
                    k = j + 1
                    while k < ps[j]:
                        if ts[k].value == '(' and k in ps:
                            elements = [x for x in range(k + 1, ps[k]) if ts[x].value != ',']
                            if len(elements) == len(names):
                                for name, element in zip(names, elements):
                                    value = literal_of(element)
                                    if value is not None:
                                        bound.setdefault(name, []).append((value, element))
                            k = ps[k] + 1
                            continue
                        if len(names) == 1 and literal_of(k) is not None:
                            bound.setdefault(names[0], []).append((literal_of(k), k))
                        k += 1
        i += 1
    return bound


def rust_function_body(ts, ps, position):
    for owner in range(position - 1, -1, -1):
        if ts[owner].string or ts[owner].value != 'fn':
            continue
        brace = next((b for b in range(owner, position)
                      if not ts[b].string and ts[b].value in ('{', ';')), None)
        if brace is not None and ts[brace].value == '{' and ps.get(brace, -1) > position:
            return brace
    return None


def rust_cli_payload_preserved(ts, ps, assertion, literal, end, value):
    """Exact immutable CLI argv -> parsed flag field, including let-else routing.

    Unknown calls, mutable bindings and non-field assertions fail closed. A
    matching string elsewhere in the function never grants an exemption.
    """
    body = rust_function_body(ts, ps, assertion)
    if body is None:
        return False
    other = (ts[literal + 1:ps[assertion + 2]] if literal == assertion + 3 else ts[assertion + 3:literal])
    other = [t for t in other if t.start < end]
    while other and other[0].value in (',', '&'):
        other = other[1:]
    while other and other[-1].value == ',':
        other = other[:-1]
    if len(other) != 3 or other[1].value != '.' or any(t.string for t in other):
        return False
    receiver, field = other[0].value, other[2].value
    bound = {}
    for i in range(body + 1, assertion):
        if ts[i].string or ts[i].value != 'let':
            continue
        if any(ts[start].value == '{' and start < i < close < assertion for start, close in ps.items()):
            continue  # A completed inner block cannot export its local bindings.
        eq = i + 1
        while eq < assertion and ts[eq].value not in ('=', ';'):
            eq = ps.get(eq, eq) + 1
        if eq >= assertion or ts[eq].value != '=':
            continue
        finish = eq + 1
        while finish < assertion and ts[finish].value not in (';', 'else'):
            finish = ps.get(finish, finish) + 1
        names = [ts[k].value for k in range(i + 1, eq)
                 if not ts[k].string and re.fullmatch(r'[A-Za-z_]\w*', ts[k].value)
                 and ts[k].value not in ('mut', 'ref') and ts[k - 1].value != '::'
                 and ts[k + 1].value not in ('::', '(')]
        rhs = ts[eq + 1:finish]
        payload = None
        projection = ''.join(t.value for t in rhs)
        if not any(t.string for t in rhs) and re.fullmatch(r'[A-Za-z_]\w*(?:\.command)?', projection):
            payload = bound.get(rhs[0].value)
        method = next((k for k in range(eq + 1, finish)
                       if ts[k].value in ('try_parse_from', 'parse_from') and not ts[k].string), None)
        if method is not None and re.fullmatch(r'(?:[A-Za-z_]\w*::)+', ''.join(t.value for t in ts[eq + 1:method])):
            call = method + 1
            array = call + 1
            if array < finish and ts[array].value == '&':
                array += 1
            if (call in ps and array in ps and ts[array].value == '['
                    and ps[array] + 1 == ps[call]):
                suffix = ts[ps[call] + 1:finish]
                suffix_shape = ''.join(t.value if not t.string else 'STRING' for t in suffix)
                values = [t for t in ts[array + 1:ps[array]] if t.value != ',']
                if (suffix_shape in ('', '.unwrap()', '.expect(STRING)')
                        and all(t.string and t.value.startswith('"') for t in values)):
                    try:
                        argv = [ast.literal_eval(t.value) for t in values]
                    except (ValueError, SyntaxError):
                        argv = []
                    payload = {flag[2:].replace('-', '_'): item for flag, item in zip(argv, argv[1:])
                               if flag.startswith('--') and not item.startswith('--')}
        for name in names:
            bound.pop(name, None)
            if payload is not None and not any(ts[k].value in ('mut', 'ref', ':') for k in range(i + 1, eq)):
                bound[name] = payload
    return bound.get(receiver, {}).get(field) == value


def rust_caller_data(ts, ps, body, name):
    """Whether local `name` is used outside assertions in the body at `body`,
    so it is input the test supplies, not an expected phrase."""
    asserted, patterns = set(), set()
    for i in range(body + 1, ps[body]):
        if (not ts[i].string and ts[i].value in ('assert', 'assert_eq', 'assert_ne')
                and ts[i + 1].value == '!' and i + 2 in ps):
            asserted.update(range(i, ps[i + 2] + 1))
        if not ts[i].string and ts[i].value == 'for':
            # Only a loop pattern (`for x in`, `for (a, b) in`), never `impl T for U`.
            j = ps[i + 1] + 1 if ts[i + 1].value == '(' and i + 1 in ps else i + 2
            if j < ps[body] and ts[j].value == 'in':
                patterns.update(range(i + 1, j))
    return any(not ts[k].string and ts[k].value == name and k not in asserted and k not in patterns
               and ts[k - 1].value not in ('let', 'mut')
               for k in range(body + 1, ps[body]))


JS_LITERAL = r'(?:"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|`(?:\\.|[^`\\$])*`)'


def javascript_bindings(source):
    """Literal strings a JS/TS name can hold: `const name = "..."` and
    `for (const name of [..])` over literal arrays, with each literal's offset."""
    bound = {}
    def text(literal):
        return re.sub(r'\\(.)', r'\1', literal[1:-1])
    for match in re.finditer(r'\b(?:const|let|var)\s+(\w+)\s*=\s*(' + JS_LITERAL + r')\s*[;\n]', source):
        bound.setdefault(match[1], []).append((text(match[2]), match.start(2)))
    for match in re.finditer(r'\bfor\s*\(\s*(?:const|let|var)\s+(\w+)\s+of\s+\[([^\]]*)\]\s*\)', source):
        for literal in re.finditer(JS_LITERAL, match[2]):
            bound.setdefault(match[1], []).append((text(literal[0]), match.start(2) + literal.start()))
    return bound


def rust_test_ranges(ts, ps):
    """Reuse the prose check's test-only boundary when reading declarations."""
    ranges = []
    for begin, end in ps.items():
        if ts[begin].value == '{' and 'cfg(test)' in ''.join(t.value for t in ts[max(0, begin - 15):begin]):
            ranges.append((ts[begin].start, ts[end].end))
    for index, item in enumerate(ts):
        if item.string or item.value != 'fn':
            continue
        previous = index - 1
        while previous >= 0 and ts[previous].value not in ('}', ';', '{'):
            previous -= 1
        attributes = ''.join(t.value for t in ts[previous + 1:index])
        if not ('#[test]' in attributes or re.search(r'::test(?:\([^\]]*\))?\]', attributes) or 'cfg(test)' in attributes):
            continue
        body = next((j for j in range(index + 1, len(ts)) if not ts[j].string and ts[j].value in ('{', ';')), None)
        if body is not None and ts[body].value == '{':
            ranges.append((ts[body].start, ts[ps[body]].end))
    return ranges


def message_assertions(source, path, changed_lines=None):
    """Reject prose operands on error channels, never diagnostic arguments."""
    if changed_lines is not None:
        lines = source.splitlines()
        if not any(0 < line <= len(lines) and re.search(r'[\"\'`]', lines[line - 1]) for line in changed_lines):
            return []
    hits = []
    channels = r'(?:\b|_)(?:error|err|exc|exception|stderr|stdout|refusal|detail|remediation|warning|reason)(?:\b|_)|\.(?:message|rejects)\b|\.(?:unwrap_err|expect_err)\('
    if Path(path).suffix in ('.py', '.pyi'):
        try:
            tree = ast.parse(source)
        except SyntaxError:
            return []
        escaped_payloads = set(python_escaped_payloads(tree))
        scopes = {}
        for scope in [tree, *(n for n in ast.walk(tree) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)))]:
            bindings = python_bindings(scope)
            for child in ast.walk(scope):
                scopes[child] = bindings
        asserted = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Assert) or (
                    isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and node.func.attr.startswith('assert')):
                asserted.update(id(child) for child in ast.walk(node))
        supplied = {(id(scopes.get(node)), node.id) for node in ast.walk(tree)
                    if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) and id(node) not in asserted}
        def substring_values(literal):
            """A substring operand's literal value(s): its own, or what a bound name
            holds unless the test also passes that name in (payload preservation)."""
            if literal in escaped_payloads:
                return []
            if isinstance(literal, ast.Name):
                if (id(scopes.get(literal)), literal.id) in supplied:
                    return []
                return scopes.get(literal, {}).get(literal.id, [])
            return [(python_literal_value(literal), literal.lineno)]
        for node in ast.walk(tree):
            if isinstance(node, ast.Assert) and isinstance(node.test, ast.Compare):
                operands = [node.test.left, *node.test.comparators]
                substring = any(isinstance(op, (ast.In, ast.NotIn)) for op in node.test.ops)
                for literal in operands:
                    candidates = (substring_values(literal) if substring and literal is node.test.left
                                  else [(python_literal_value(literal), literal.lineno)])
                    for value, line in candidates:
                        if not human_message_literal(value):
                            continue
                        actual = ' '.join(ast.get_source_segment(source, item) or '' for item in operands if item is not literal)
                        if re.search(channels, actual) and not machine_id_receiver(actual) and (
                                changed_lines is None or line in changed_lines or literal.lineno in changed_lines):
                            hits.append((line, 'TEST_ASSERTION_PROSE'))
            if not isinstance(node, ast.Call) or not isinstance(node.func, ast.Attribute):
                continue
            name = node.func.attr
            if name == 'assertRaisesRegex' and len(node.args) >= 2:
                literal = node.args[1]
                receiver = 'error'
            elif name in ('assertIn', 'assertNotIn', 'assertRegex', 'assertNotRegex', 'assertEqual') and len(node.args) >= 2:
                literal, actual = (node.args[0], node.args[1]) if name in ('assertIn', 'assertNotIn') else (node.args[1], node.args[0])
                if name == 'assertEqual' and isinstance(node.args[0], ast.Constant):
                    literal, actual = node.args[0], node.args[1]
                receiver = ast.get_source_segment(source, actual) or ''
            else:
                continue
            candidates = (substring_values(literal) if name != 'assertEqual'
                          else [(python_literal_value(literal), literal.lineno)])
            for value, line in candidates:
                if isinstance(value, str) and 'Regex' in name:
                    grammar = re.sub(r'\\.|\[(?:\\.|[^\]])*\]|\{\d+(?:,\d*)?\}', '', value)
                    if not re.search(r'[A-Za-z]', grammar):
                        continue  # Shape/encoding checks do not prescribe words.
                if (human_message_literal(value)
                        and re.search(channels, receiver) and not machine_id_receiver(receiver)
                        and (changed_lines is None or line in changed_lines or literal.lineno in changed_lines)):
                    hits.append((line, 'TEST_ASSERTION_PROSE'))
        return sorted(set(hits))
    if Path(path).suffix == '.rs':
        ts = tokens(source)
        ps = pairs(ts)
        test_file = is_test_file(path)
        test_ranges = [] if test_file else rust_test_ranges(ts, ps)
        for i, token in enumerate(ts[:-2]):
            if token.string or token.value not in ('assert', 'assert_eq', 'assert_ne') or ts[i + 1].value != '!' or i + 2 not in ps:
                continue
            if not test_file and not any(left <= token.start < right for left, right in test_ranges):
                continue
            close = ps[i + 2]
            end = ts[close].start
            diagnostic = next(iter(rust_assertion_diagnostics(source[token.start:ts[close].end])), None)
            if diagnostic:
                end = token.start + diagnostic[0]
            expression = source[token.start:end]
            if not re.search(channels, re.sub(r'"(?:\\.|[^"\\])*"', '""', expression)):
                continue
            for literal_index, literal in enumerate(ts[i + 3:close], start=i + 3):
                if not literal.string or literal.start >= end:
                    continue
                prefix = source[token.start:literal.start]
                substring = re.search(r'\.(?:contains|starts_with|ends_with)\(\s*(?:&?format!\(\s*)?$', prefix)
                depth = sum(1 if t.value in ('(', '[', '{') else -1 if t.value in (')', ']', '}') else 0
                            for t in ts[i + 2:literal_index] if not t.string)
                scalar = token.value in ('assert_eq', 'assert_ne') and depth == 1
                if machine_id_receiver(prefix) or (not substring and not scalar):
                    continue
                value = literal.value
                # Character operands are protocol/format controls, not prose.
                if source[literal.start:literal.end].startswith(("'", "b'")):
                    continue
                if value.startswith(('"', 'b"')):
                    try:
                        value = ast.literal_eval(value)
                    except (ValueError, SyntaxError):
                        pass
                line = source.count('\n', 0, literal.start) + 1
                if human_message_literal(value) and (changed_lines is None or line in changed_lines):
                    if (scalar and token.value == 'assert_eq'
                            and rust_cli_payload_preserved(ts, ps, i, literal_index, end, value)):
                        continue
                    hits.append((line, 'TEST_ASSERTION_PROSE'))
            # A substring operand naming a local resolves to the literals it holds.
            for operand in range(i + 3, close):
                item = ts[operand]
                if item.string or item.start >= end or not re.fullmatch(r'[A-Za-z_]\w*', item.value):
                    continue
                prefix = source[token.start:item.start]
                if machine_id_receiver(prefix) or not re.search(r'\.(?:contains|starts_with|ends_with)\(\s*&?\s*$', prefix):
                    continue
                body = rust_function_body(ts, ps, i)
                if body is None:
                    continue
                if rust_caller_data(ts, ps, body, item.value):
                    continue  # The test passes it in; asserting it back is payload preservation.
                use_line = source.count('\n', 0, item.start) + 1
                for value, index in rust_bindings(ts, ps, body + 1, i).get(item.value, []):
                    line = source.count('\n', 0, ts[index].start) + 1
                    if human_message_literal(value) and (changed_lines is None or line in changed_lines or use_line in changed_lines):
                        hits.append((line, 'TEST_ASSERTION_PROSE'))
        return sorted(set(hits))
    if not is_test_file(path):
        return []
    def assertion_context(start):
        node_calls = list(re.finditer(r'\bassert\.(?:ok|equal|strictEqual|deepEqual|deepStrictEqual|match|throws|rejects)\(', source[:start]))
        beginning = max(source.rfind('expect(', 0, start), node_calls[-1].start() if node_calls else -1)
        if beginning < source.rfind(';', 0, start) or beginning < 0:
            return None
        return source[beginning:start]
    def message_operand(context):
        return not machine_id_receiver(context) and bool(
            re.search(r'\.toThrow(?:Error)?\(\s*(?:new\s+[\w.]+\(\s*)?$', context)
            or (re.match(r'assert\.(?:throws|rejects)\(', context)
                and context.count('(') - context.count(')') == 1 and re.search(r',\s*$', context))
            or (re.search(channels, context) and re.match(r'assert\.(?:ok|equal|strictEqual|deepEqual|deepStrictEqual|match)\(', context)
                and re.search(r'(?:,|\.includes\()\s*$', context))
            or (re.search(r'\.to(?:MatchObject|Equal|StrictEqual)\(', context)
                and re.search(r'\b(?:message|reason|remediation|warning)\s*:\s*$', context))
            or (re.search(r'\bexpect\(', context) and re.search(channels, context)
                and re.search(r'\.to(?:Be|Equal|StrictEqual|Contain|Match)\(\s*$', context)))
    # A substring operand naming a local resolves to the literals it holds.
    for name, values in javascript_bindings(source).items():
        occurrences = len(re.findall(r'(?<![\w.$])' + re.escape(name) + r'(?![\w$])', source))
        uses = re.findall(r'(?:\.includes|\.toContain|\.toMatch|\.toThrow)\(\s*' + re.escape(name) + r'\s*\)', source)
        if occurrences > len(uses) + 1:
            continue  # The test passes it in; asserting it back is payload preservation.
        for use in re.finditer(r'(?:\.includes|\.toContain|\.toMatch|\.toThrow)\(\s*(' + re.escape(name) + r')\s*\)', source):
            context = assertion_context(use.start(1))
            if context is None or not message_operand(context):
                continue
            use_line = source.count('\n', 0, use.start(1)) + 1
            for value, offset in values:
                line = source.count('\n', 0, offset) + 1
                if human_message_literal(value) and (changed_lines is None or line in changed_lines or use_line in changed_lines):
                    hits.append((line, 'TEST_ASSERTION_PROSE'))
    for start, end, value in text_literals(source, path):
        line = source.count('\n', 0, start) + 1
        if source[start:start + 1] == '/':
            literal_parts = re.sub(r'\\.|\[(?:\\.|[^\]])*\]|\{\d+(?:,\d*)?\}', '', value)
            if not re.search(r'[A-Za-z]', literal_parts):
                continue
            value = value.removeprefix('^').removesuffix('$')
        if not human_message_literal(value) or (changed_lines is not None and line not in changed_lines):
            continue
        context = assertion_context(start)
        if context is not None and message_operand(context):
            # A stdout marker must end at the argument boundary after whitespace.
            if (source[start] in "'\"`" and re.fullmatch(r'[A-Za-z0-9_.:-]+', value)
                    and re.match(r'\s*[,)]', source[end:])
                    and re.fullmatch(r'assert\.(?:equal|strictEqual)\(\s*\w+\.stdout(?:\.trim\(\))?\s*,\s*', context)):
                continue
            hits.append((line, 'TEST_ASSERTION_PROSE'))
    return sorted(set(hits))


def is_test_file(path):
    """Recognize conventional test directories and filenames across languages."""
    parts = Path(path).as_posix().lower().split('/')
    name = parts[-1]
    source_suffixes = {
        '.rs', '.py', '.pyi', '.js', '.jsx', '.ts', '.tsx', '.mjs', '.cjs',
        '.sh', '.bash', '.go', '.rb', '.java', '.kt', '.kts', '.cs', '.php',
        '.swift', '.c', '.cc', '.cpp', '.h', '.hpp', '.lua', '.sql', '.pl',
        '.r', '.ex', '.exs', '.scala', '.clj', '.vue', '.svelte', '.yaml',
        '.yml', '.toml',
    }
    suffix = Path(name).suffix
    return (
        any(part in ('test', 'tests', '__tests__', 'spec', 'specs', 'e2e') for part in parts[:-1])
        or name.startswith(('test_', 'test-'))
        or (suffix in source_suffixes and re.search(r'(?:[._-])(test|tests|spec|specs|journey)(?:[._-]|$)', name) is not None)
    )


def text_literals(source, path):
    """Yield quoted strings while skipping line and block comments."""
    suffix = Path(path).suffix.lower()
    if suffix == '.rs':
        comments = []
        for token in tokens(source, comments):
            if token.string:
                literal = source[token.start:token.end]
                raw = re.match(r'(?:b|c)?r(#{0,255})"', literal)
                if raw:
                    body = literal[raw.end():-(1 + len(raw[1]))]
                else:
                    quote = literal.find('"')
                    if quote < 0:
                        quote = literal.find("'")
                    body = literal[quote + 1:-1] if quote >= 0 else token.value
                yield token.start, token.end, body
        return
    hash_comments = suffix in {'.py', '.pyi', '.sh', '.bash', '.rb', '.pl', '.r', '.yaml', '.yml', '.toml', '.ini'}
    javascript = suffix in {'.js', '.jsx', '.ts', '.tsx', '.mjs', '.cjs'}
    i = 0
    while i < len(source):
        if source.startswith('//', i) or (hash_comments and source[i] == '#'):
            newline = source.find('\n', i)
            i = len(source) if newline < 0 else newline + 1
            continue
        if source.startswith('/*', i):
            close = source.find('*/', i + 2)
            i = len(source) if close < 0 else close + 2
            continue
        if javascript and source[i] == '/' and source[:i].rstrip()[-1:] in ('(', ',', '=', '[', ':'):
            start = i
            i += 1
            body_start = i
            character_class = False
            while i < len(source) and source[i] != '\n':
                if source[i] == '\\':
                    i += 2
                    continue
                if source[i] == '[':
                    character_class = True
                elif source[i] == ']':
                    character_class = False
                elif source[i] == '/' and not character_class:
                    body = source[body_start:i]
                    i += 1
                    while i < len(source) and source[i].isalpha():
                        i += 1
                    yield start, i, body
                    break
                i += 1
            continue
        quote = source[i]
        if quote not in ('"', "'", '`'):
            i += 1
            continue
        width = 3 if quote != '`' and source.startswith(quote * 3, i) else 1
        start = i
        body_start = i + width
        i = body_start
        while i < len(source):
            if source[i] == '\\':
                i += 2
            elif source.startswith(quote * width, i):
                body = source[body_start:i]
                yield start, i + width, body
                i += width
                break
            else:
                if width == 1 and quote != '`' and source[i] == '\n':
                    break
                i += 1
        else:
            continue


def is_exact_text_pin(body, context):
    """Recognize long exact prose and short needles into source-like inputs."""
    machine_body = re.sub(r'\{[A-Za-z_]\w*\}', 'value', body)
    if '{' not in machine_body and not human_message_literal(machine_body):
        return False  # Share the structured machine-data policy with message assertions.
    words = re.findall(r"[A-Za-z0-9_'-]+", body)
    prose = len(body.strip()) >= 55 and len(words) >= 8 and (
        '\n' in body or re.search(r'[.!?](?:\s|$)', body) is not None
    )
    assertion = re.search(
        r'\b(?:assert\w*|expect|toBe|toEqual|toContain|toMatch|toHaveText|'
        r'toMatchSnapshot|snapshot|should)\b|(?:===|==)', context, re.I,
    ) is not None
    source_input = re.search(
        r'\b(?:read_text|readFile|read_to_string|include_str)\b|'
        r'(?<![\w.])(?:source|prompt|workflow|skill|template|contract|markdown|yaml|toml)(?:[_A-Za-z0-9]*)\b', context, re.I,
    ) is not None
    search = re.search(
        r'\b(?:contains|includes|indexOf|find|assertIn|assertRegex|toContain|'
        r'toMatch|toEqual|toBe|assert\w*)\b|(?:===|==)', context, re.I,
    ) is not None
    return (prose and assertion) or (len(body.strip()) >= 12 and len(words) >= 2 and source_input and search)


def rust_assertion_diagnostics(source):
    """Yield formatting-argument spans, leaving assertion operands in scope."""
    ts = tokens(source)
    ps = pairs(ts)
    for i, token in enumerate(ts):
        if token.string or token.value not in (
            'assert', 'assert_eq', 'assert_ne',
            'debug_assert', 'debug_assert_eq', 'debug_assert_ne',
        ):
            continue
        if i + 2 not in ps or ts[i + 1].value != '!':
            continue
        close = ps[i + 2]
        operands = 1 if token.value in ('assert', 'debug_assert') else 2
        j = i + 3
        arg_start, angles = j, 0
        while j < close:
            if not ts[j].string:
                # Type arguments can contain commas outside (), [] and {}.
                if ts[j].value == '<' and (angles or j == arg_start or ts[j - 1].value == '::'):
                    angles += 1
                elif ts[j].value == '>' and angles and ts[j - 1].value != '-':
                    angles -= 1
                elif ts[j].value == ',' and not angles:
                    operands -= 1
                    arg_start = j + 1
                    if operands == 0:
                        yield ts[j].end, ts[close].start
                        break
            if j in ps:
                j = ps[j]
            j += 1


def rust_runtime_inputs(source):
    """Git argv, expect diagnostics and unambiguous bare stability constructors.

    No helper-name resolution: lexical lookup cannot prove macro/import bindings.
    Only whole Identity::exact values with atomic inputs grant literal exemptions.
    """
    ts = tokens(source)
    ps = pairs(ts)

    equality_macros = {'assert_eq', 'assert_ne', 'debug_assert_eq', 'debug_assert_ne'}
    canonical_imports, conflicting_identity = 0, False
    for i, token in enumerate(ts):
        if token.string:
            continue
        if token.value == 'use':
            end = next((j for j in range(i + 1, len(ts)) if ts[j].value == ';'), len(ts))
            names = [t.value for t in ts[i + 1:end]]
            conflicting_identity |= '*' in names
            if 'Identity' in names:
                trusted = ''.join(names) == 'crate::factory_worker_check::stability::Identity'
                canonical_imports += trusted
                conflicting_identity |= not trusted
        if token.value == 'Identity' and i:
            conflicting_identity |= (ts[i - 1].value in (
                'struct', 'enum', 'type', 'trait', 'mod', 'fn', 'union', 'const',
                'static', 'let', 'mut', 'ref', 'as', '|')
                or i + 1 < len(ts) and ts[i + 1].value in (':', 'in', '@', '|'))
        if token.value == 'let':
            end = next((j for j in range(i + 1, len(ts)) if ts[j].value in ('=', ';')), len(ts))
            conflicting_identity |= any(not t.string and t.value == 'Identity' for t in ts[i + 1:end])
        # Scan declaration generics as tokens, never resolve names or scopes.
        if token.value in ('fn', 'struct', 'enum', 'trait', 'type', 'union', 'impl'):
            opening = i + (1 if token.value == 'impl' else 2)
            if opening < len(ts) and ts[opening].value == '<':
                depth, j = 1, opening + 1
                while j < len(ts) and depth:
                    current = ts[j]
                    if not current.string:
                        if (depth == 1 and current.value == 'Identity'
                                and ts[j - 1].value in ('<', ',', 'const')):
                            conflicting_identity = True
                        depth += (current.value == '<') - (current.value == '>')
                    j += 1
        if token.value == 'mod' and i + 1 < len(ts) and ts[i + 1].value == 'stability':
            conflicting_identity = True
        # An unknown macro can create a binding anywhere in the file.
        if (i + 2 in ps and ts[i + 1].value == '!'
                and re.fullmatch(r'[A-Za-z_]\w*', token.value)
                and token.value not in equality_macros):
            conflicting_identity = True

    def arguments(left, right):
        start = j = left
        while j < right:
            if not ts[j].string and ts[j].value == ',':
                yield start, j
                start = j + 1
            j = ps.get(j, j) + 1
        if start < right:
            yield start, right

    constructors = {}
    for i, token in enumerate(ts[:-1]):
        if token.string or ts[i + 1].value != '(' or i + 1 not in ps:
            continue
        close = ps[i + 1]
        if token.value == 'git' or (token.value == 'expect' and i > 0 and ts[i - 1].value == '.'):
            yield ts[i + 1].end, ts[close].start
            continue
        if canonical_imports != 1 or conflicting_identity:
            continue
        if not (i >= 2 and ts[i - 2].value == 'Identity' and ts[i - 1].value == '::'
                and token.value == 'exact' and (i == 2 or ts[i - 3].value not in ('.', '::'))):
            continue
        args = list(arguments(i + 2, close))
        if len(args) != 2 or any(right != left + 1 or not (
                ts[left].string or re.fullmatch(r'[A-Za-z_]\w*', ts[left].value))
                for left, right in args):
            continue
        constructors[i - 2] = (close + 1, [
            (ts[left].start, ts[left].end) for left, _ in args if ts[left].string])

    def identity_operand(left, right):
        """Whole values/collections only; no fields, indexing or rendering."""
        if left >= right:
            return None
        if ts[left].value == '&':
            return identity_operand(left + 1, right)
        if left in constructors and constructors[left][0] == right:
            return constructors[left][1]
        if ts[left].value in ('(', '[') and ps.get(left) == right - 1:
            spans = []
            for begin, end in arguments(left + 1, right - 1):
                nested = identity_operand(begin, end)
                if nested is None:
                    return None
                spans.extend(nested)
            return spans
        if right == left + 1 and re.fullmatch(r'[A-Za-z_]\w*', ts[left].value) and not ts[left].string:
            return []
        return None

    for i, token in enumerate(ts[:-2]):
        if (token.string or token.value not in equality_macros
                or ts[i + 1].value != '!' or i + 2 not in ps):
            continue
        for left, right in list(arguments(i + 3, ps[i + 2]))[:2]:
            yield from identity_operand(left, right) or []


def rust_literal_loop_bodies(source):
    """(name, start, end) for each `for NAME in ["lit", ..] { body }`: a scenario
    selector holding literal data, valid only inside its own body (GH #2102).
    A body that rebinds NAME in a `let` pattern or closure pipes is skipped."""
    ts = tokens(source)
    ps = pairs(ts)
    spans = []
    for i, token in enumerate(ts):
        if token.string or not re.fullmatch(r'[A-Za-z_]\w*', token.value):
            continue
        if not (i and ts[i - 1].value == 'for' and not ts[i - 1].string and i + 3 < len(ts)
                and ts[i + 1].value == 'in' and ts[i + 2].value == '[' and i + 2 in ps):
            continue
        close = ps[i + 2]
        items = ts[i + 3:close]
        if items and items[-1].value == ',' and not items[-1].string:
            items = items[:-1]
        if not (len(items) % 2 == 1 and all(t.string for t in items[0::2])
                and all(t.value == ',' and not t.string for t in items[1::2])):
            continue
        if close + 1 >= len(ts) or ts[close + 1].value != '{' or close + 1 not in ps:
            continue
        begin, end = close + 1, ps[close + 1]
        rebound, pattern, pipes, j = False, False, False, begin + 1
        while j < end:
            t = ts[j]
            if not t.string and t.value == 'let':
                pattern = True
            elif not t.string and t.value in ('=', ';'):
                pattern = False
            elif not t.string and t.value == '|':
                if j + 1 < end and ts[j + 1].value == '|' and ts[j + 1].start == t.end:
                    j += 1  # `||` is an operator or an empty closure.
                else:
                    pipes = not pipes
            elif not t.string and t.value == token.value and (pattern or pipes):
                rebound = True
            j += 1
        if not rebound:
            spans.append((token.value, ts[begin].start, ts[end].end))
    return spans


def js_assertion_diagnostics(source, path):
    """expect(actual, diagnostic) asserts its first argument only."""
    masked = list(source)
    for start, end, _ in text_literals(source, path):
        masked[start:end] = ' ' * (end - start)
    code = ''.join(masked)
    for match in re.finditer(r'\bexpect(?:\.(?:soft|poll))?\s*\(', code):
        stack = ['(']
        comma = None
        for index in range(match.end(), len(code)):
            char = code[index]
            if char in '([{':
                stack.append(char)
            elif char in ')]}':
                if not stack or stack[-1] != {')': '(', ']': '[', '}': '{'}[char]:
                    break
                stack.pop()
                if not stack:
                    if comma is not None:
                        yield comma + 1, index
                    break
            elif char == ',' and len(stack) == 1 and comma is None:
                comma = index


def python_runtime_inputs(source):
    """File paths, encoded fixtures and recorded argv comparisons are machine data."""
    try:
        tree = ast.parse(source)
    except SyntaxError:
        return
    lines = source.splitlines(keepends=True)
    starts = [0]
    for line in lines:
        starts.append(starts[-1] + len(line))

    def offset(line, byte_column):
        # AST columns count UTF-8 bytes; text_literals uses character offsets.
        return starts[line - 1] + len(lines[line - 1].encode('utf-8')[:byte_column].decode('utf-8'))

    for node in python_escaped_payloads(tree):
        yield offset(node.lineno, node.col_offset), offset(node.end_lineno, node.end_col_offset)
    def file_read(node):
        return (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and node.func.attr == 'read_text' and not node.args and not node.keywords)

    def shell_split(node):
        return (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and isinstance(node.func.value, ast.Name) and node.func.value.id == 'shlex'
                and node.func.attr == 'split' and len(node.args) == 1 and not node.keywords)

    def recorded_argv(node, many=False):
        if not many:
            return shell_split(node) and file_read(node.args[0])
        if not isinstance(node, ast.ListComp) or len(node.generators) != 1:
            return False
        loop = node.generators[0]
        return (isinstance(loop.target, ast.Name) and not loop.ifs and not loop.is_async
                and shell_split(node.elt) and isinstance(node.elt.args[0], ast.Name)
                and node.elt.args[0].id == loop.target.id
                and isinstance(loop.iter, ast.Call) and isinstance(loop.iter.func, ast.Attribute)
                and loop.iter.func.attr == 'splitlines' and not loop.iter.args and not loop.iter.keywords
                and file_read(loop.iter.func.value))

    parents = {child: node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    bindings = {}

    def function_of(node):
        while node in parents:
            node = parents[node]
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                return node
            if isinstance(node, (ast.ClassDef, ast.Lambda)):
                return None
        return None

    def recorded_operand(node, many):
        if not isinstance(node, ast.Name):
            return recorded_argv(node, many)
        function = function_of(node)
        if function is None:
            return False
        if function not in bindings:
            writes = {}
            for item in ast.walk(function):
                if function_of(item) is not function:
                    continue
                names, assignment = [], None
                if isinstance(item, ast.Name) and isinstance(item.ctx, (ast.Store, ast.Del)):
                    names = [item.id]
                    parent = parents[item]
                    if isinstance(parent, ast.Assign) and len(parent.targets) == 1 and parent.targets[0] is item:
                        assignment = parent
                elif isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                    names = [item.name]
                elif isinstance(item, (ast.Import, ast.ImportFrom)):
                    names = [alias.asname or alias.name.split('.')[0] for alias in item.names]
                elif isinstance(item, ast.ExceptHandler) and item.name:
                    names = [item.name]
                for name in names:
                    write = assignment or item
                    writes.setdefault(name, []).append(((write.end_lineno, write.end_col_offset), assignment))
            bindings[function] = writes
        preceding = [write for write in bindings[function].get(node.id, [])
                     if write[0] < (node.lineno, node.col_offset)]
        assignment = max(preceding, key=lambda write: write[0], default=(None, None))[1]
        return (assignment is not None
                and recorded_argv(assignment.value, many))

    for node in ast.walk(tree):
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and node.func.attr in ('read_text', 'read_bytes')):
            for value in ast.walk(node.func.value):
                if isinstance(value, ast.Constant) and isinstance(value.value, str):
                    yield offset(value.lineno, value.col_offset), offset(value.end_lineno, value.end_col_offset)
        operands, many = [], False
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and len(node.args) >= 2:
            if node.func.attr == 'assertEqual':
                operands = [node.args[:2], node.args[:2][::-1]]
            elif node.func.attr in ('assertIn', 'assertNotIn'):
                operands, many = [node.args[:2]], True
        elif isinstance(node, ast.Assert) and isinstance(node.test, ast.Compare) and len(node.test.ops) == 1:
            expected, actual = node.test.left, node.test.comparators[0]
            if isinstance(node.test.ops[0], ast.Eq):
                operands = [(expected, actual), (actual, expected)]
            elif isinstance(node.test.ops[0], (ast.In, ast.NotIn)):
                operands, many = [(expected, actual)], True
        for expected, actual in operands:
            if (isinstance(expected, ast.List) and expected.elts
                    and all(isinstance(item, ast.Constant) and isinstance(item.value, str) for item in expected.elts)
                    and recorded_operand(actual, many)):
                for item in expected.elts:
                    yield offset(item.lineno, item.col_offset), offset(item.end_lineno, item.end_col_offset)


def lint_text_pins(source, path, ranges=None, changed_lines=None):
    """Find brittle prose pins in a conventional test file, independent of language."""
    if not is_test_file(path) and not ranges:
        return []
    hits = []
    literals = list(text_literals(source, path))
    diagnostics = (list(rust_assertion_diagnostics(source)) if Path(path).suffix == '.rs'
                   else list(js_assertion_diagnostics(source, path)) if Path(path).suffix in ('.js', '.jsx', '.ts', '.tsx', '.mjs', '.cjs') else [])
    inputs = list(rust_runtime_inputs(source)) if Path(path).suffix == '.rs' else []
    loop_bodies = rust_literal_loop_bodies(source) if Path(path).suffix == '.rs' else []
    if Path(path).suffix in ('.py', '.pyi'):
        inputs = list(python_runtime_inputs(source))
    for start, end, body in literals:
        if any(left <= start < right for left, right in diagnostics):
            continue
        if ranges and not any(left <= start < right for left, right in ranges):
            continue
        if any(left <= start < right for left, right in inputs):
            continue
        start_line = source.count('\n', 0, start) + 1
        end_line = source.count('\n', 0, end) + 1
        changed_literal_lines = (
            sorted(line for line in changed_lines if start_line <= line <= end_line)
            if changed_lines is not None else []
        )
        if changed_lines is not None and not changed_literal_lines:
            continue
        line_start = source.rfind('\n', 0, start) + 1
        line_end = source.find('\n', end)
        if line_end < 0:
            line_end = len(source)
        context_chars = list(source[line_start:line_end])
        for literal_start, literal_end, _ in literals:
            if literal_start >= line_end or literal_end <= line_start:
                continue
            left = max(literal_start, line_start) - line_start
            right = min(literal_end, line_end) - line_start
            context_chars[left:right] = ' ' * (right - left)
        context = ''.join(context_chars)
        for name in {n for n, left, right in loop_bodies if left <= start < right}:
            context = re.sub(r'(?<![\w.])' + re.escape(name) + r'(?!\w)', lambda m: ' ' * len(m[0]), context)
        if is_exact_text_pin(body, context):
            hits.append((changed_literal_lines[0] if changed_literal_lines else start_line, 'exact-text pin'))
    return sorted(set(hits))


def pinned(source, start):
    before = source[:start].splitlines()
    # Current partial line can carry the comment; otherwise walk only the
    # adjacent comment/attribute block, never another statement's reason.
    for line in reversed(before):
        line = line.strip()
        if line.startswith('//') and re.search(r'//\s*pin:\s*\S', line):
            return True
        if line and not line.startswith(('//', '#[')):
            break
    return False


def fixture_source_rewrite(ts, ps, read, end):
    """Recognize a read consumed only by the next same-path fixture rewrite.

    Keep this narrow: an immutable read binding, format! input, and no later
    use of the source value. Comparisons, aliases and other consumers still lint.
    """
    start = read - 1
    while start >= 0 and (ts[start].string or ts[start].value not in (';', '{', '}')):
        start -= 1
    head = ts[start + 1:read]
    if (len(head) < 5 or [t.value for t in head[:1]] != ['let']
            or head[2].value != '='
            or [t.value for t in head[3:]] not in (['fs', '::'], ['std', '::', 'fs', '::'])):
        return False
    name = head[1].value
    close = ps[read + 1]
    tail = [t.value for t in ts[close + 1:close + 6]]
    if tail != ['.', 'unwrap', '(', ')', ';']:
        return False
    write = close + 6
    if [t.value for t in ts[write:write + 2]] == ['std', '::']:
        write += 2
    if [t.value for t in ts[write:write + 4]] != ['fs', '::', 'write', '('] or write + 3 not in ps:
        return False
    opening = write + 3
    stop = ps[opening]
    comma = opening + 1
    while comma < stop and ts[comma].value != ',':
        comma = ps.get(comma, comma) + 1
    def path_arg(items):
        return [(t.value, t.string) for t in items if t.value != '&']
    if path_arg(ts[read + 2:close]) != path_arg(ts[opening + 1:comma]):
        return False
    data = ts[comma + 1:stop]
    if (len(data) < 5 or [t.value for t in data[:3]] != ['format', '!', '(']
            or not data[3].string or data[-1].value != ')'):
        return False
    # Accept the incident's named capture and its positional equivalent, but
    # never hide an assertion/comparison nested in a write expression.
    capture = re.compile(r'(?<!\{)\{' + re.escape(name) + r'(?:[}:])')
    args = [t.value for t in data[4:-1]]
    if not (not args and capture.search(data[3].value) or args in ([',', name], [',', '&', name])):
        return False
    return not any((not t.string and t.value == name)
                   or (t.string and capture.search(t.value)) for t in ts[stop + 1:end])


def lint(source, path, check_text_pins=True, changed_text_lines=None):
    comments = []
    ts = tokens(source, comments)
    pin_lines = {source.count("\n", 0, a) + 1 for a, b in comments if re.match(r"//\s*pin:\s*\S", source[a:b])}
    ps = pairs(ts)
    closing = {b: a for a, b in ps.items()}
    integration = '/tests/' in '/' + path or path.startswith('tests/')
    scopes = []
    for i, t in enumerate(ts):
        if t.value != 'fn' or t.string:
            continue
        body = next((j for j in range(i + 1, len(ts)) if not ts[j].string and ts[j].value in ('{', ';')), None)
        if body is None or ts[body].value != '{':
            continue
        # Attribute block since previous item, plus containing cfg(test) scope.
        prev = i - 1
        while prev >= 0 and ts[prev].value not in ('}', ';', '{'):
            prev -= 1
        attrs = ''.join(x.value for x in ts[prev + 1:i])
        ancestors = [a for a, b in ps.items() if ts[a].value == '{' and a < i < b]
        test_module = any('cfg(test)' in ''.join(x.value for x in ts[max(0, a - 15):a]) for a in ancestors)
        if integration or test_module or re.search(r'(?:^|::)test\]', attrs) or '#[test]' in attrs or 'cfg(test)' in attrs:
            scopes.append((i, body, ps[body]))
    # Test-only constants may embed source outside a function. Process them
    # after functions so a function-specific reason remains authoritative.
    if integration:
        scopes.append((-1, -1, len(ts)))
    else:
        scopes.extend((-1, a, b) for a, b in ps.items() if ts[a].value == '{'
                      and 'cfg(test)' in ''.join(x.value for x in ts[max(0, a-15):a]))
    hits = []
    # Check the whole integration source, including constants and helpers.
    # Comments and string examples are already excluded by the Rust tokenizer.
    # A pin cannot repair a producer path on another archive runner.
    # Every workspace crate's integration tests run from the same archive, so
    # the rule covers crates/*/tests and every Cargo binary, not only `cas`.
    if path.startswith('cas-cli/tests/') or re.match(r'crates/[^/]+/tests/', path):
        for i, t in enumerate(ts):
            binary = (re.fullmatch(r'"?CARGO_BIN_EXE_([\w-]+)"?', ts[i + 3].value)
                      if i + 3 < len(ts) and ts[i + 3].string else None)
            if (not t.string and t.value == 'env' and binary
                    and ts[i + 1].value == '!'
                    and ts[i + 2].value in ('(', '[', '{')):
                kind = 'archive-unsafe Cargo binary path'
                if binary[1] != 'cas':
                    kind += f' ({binary[1]})'
                hits.append((source.count('\n', 0, t.start) + 1, kind))
    seen = set()
    for fn, begin, end in scopes:
        function_pin = fn >= 0 and pinned(source, ts[fn - 1].start if fn > 0 and ts[fn - 1].value == "async" else ts[fn].start)
        for i in range(begin + 1, end):
            t = ts[i]
            if t.string:
                continue
            kind = None
            if t.value == 'assert_eq' and [x.value for x in ts[i+1:i+3]] == ['!', '(']:
                close = ps[i + 2]
                args, arg, j = [], [], i + 3
                while j < close:
                    if ts[j].value == ',' and not ts[j].string:
                        args.append(arg)
                        arg = []
                    elif j in ps:
                        arg.extend(ts[j:ps[j]+1])
                        j = ps[j]
                    else:
                        arg.append(ts[j])
                    j += 1
                args.append(arg)
                def const(a):
                    return bool(a) and re.fullmatch(r'(?:[A-Za-z_]\w*::)*[A-Z_][A-Z_0-9]*', ''.join(x.value for x in a)) is not None and not any(x.string for x in a)
                def literal(a):
                    return (len(a) == 1 and (a[0].string or re.fullmatch(r'[0-9][\w.]*|true|false', a[0].value) is not None)) or (len(a) == 2 and a[0].value == '-' and re.fullmatch(r'[0-9][\w.]*', a[1].value) is not None) or re.fullmatch(r'(?:std::time::)?Duration::from_(?:secs|millis|micros|nanos)\([0-9_]+\)', ''.join(x.value for x in a)) is not None
                if len(args) >= 2 and ((const(args[0]) and literal(args[1])) or (literal(args[0]) and const(args[1]))):
                    kind = 'constant-literal equality'
            if t.value == 'include_str' and [x.value for x in ts[i+1:i+3]] == ['!', '(']:
                if any(x.string and '.rs' in x.value for x in ts[i+3:ps[i+2]]):
                    kind = 'Rust source as text'
            if t.value in ('read_to_string',) and i + 1 in ps:
                args = ts[i+2:ps[i+1]]
                # Resolve simple local path bindings, rather than flag every
                # unrelated read in a function which happens to create a .rs.
                # Only the argument's root bindings carry a path: method and
                # field names (`repo.path().join(..)`) are not bindings, and
                # a binding resolves in the innermost enclosing test function.
                names = {x.value for k, x in enumerate(args)
                         if not x.string and re.fullmatch(r'[A-Za-z_]\w*', x.value)
                         and (k == 0 or args[k - 1].value not in ('.', '::'))
                         and (k + 1 == len(args) or args[k + 1].value not in ('(', '!', '::'))}
                direct = any(x.string and '.rs' in x.value for x in args)
                innermost = max(left for _, left, right in scopes if left < i < right)
                for name in names:
                    for j in range(innermost, i):
                        if ts[j].value == 'let' and j+1 < i and ts[j+1].value == name:
                            stop = next((k for k in range(j+2, i) if ts[k].value == ';' and not ts[k].string), i)
                            direct |= any(x.string and '.rs' in x.value for x in ts[j:stop])
                scope_end = min(right for _, left, right in scopes if left < i < right)
                if direct and not fixture_source_rewrite(ts, ps, i, scope_end):
                    kind = 'Rust source as text'
            if kind and i not in seen:
                seen.add(i)
                # Pin on a let/qualified expression applies to that statement.
                start = i
                while start > begin + 1:
                    previous = start - 1
                    # A semicolon in an array type is not a statement boundary.
                    if not ts[previous].string and ts[previous].value in (')', ']') and previous in closing:
                        start = closing[previous]
                    elif not ts[previous].string and ts[previous].value in (';', '{', '}'):
                        break
                    else:
                        start -= 1
                if not function_pin and not pinned(source, ts[start].start) and not pinned(source, t.start) and source.count("\n", 0, t.start) + 1 not in pin_lines:
                    line = source.count('\n', 0, t.start) + 1
                    hits.append((line, kind))
    text_ranges = []
    if integration:
        text_ranges.append((0, len(source)))
    else:
        for fn, begin, end in scopes:
            first = fn if fn >= 0 else begin
            if first < 0:
                text_ranges.append((0, len(source)))
            elif end < len(ts):
                text_ranges.append((ts[first].start, ts[end].end))
    if check_text_pins:
        hits.extend(lint_text_pins(source, path, text_ranges, changed_text_lines))
    return sorted(hits)


def released_trunk():
    """Match task attribution: prefer origin's default trunk, then local-only trunk."""
    remote = subprocess.run(['git', 'symbolic-ref', '--quiet', 'refs/remotes/origin/HEAD'],
                            capture_output=True, text=True)
    prefix = 'refs/remotes/origin/'
    branches = ([remote.stdout.strip()[len(prefix):]]
                if remote.returncode == 0 and remote.stdout.strip().startswith(prefix)
                else ['main', 'master'])
    for branch in branches:
        for ref in [f'refs/remotes/origin/{branch}', f'refs/heads/{branch}']:
            if subprocess.run(['git', 'show-ref', '--verify', '--quiet', ref]).returncode == 0:
                return ref
    return None


def task_changed_paths(base):
    """Keep task edits on either side of syncs, including tracked working edits."""
    trunk = released_trunk()
    if trunk and subprocess.run(['git', 'merge-base', '--is-ancestor', 'HEAD', trunk]).returncode == 0:
        # Released trunk CI must check the whole diff, not waive its own merges.
        trunk = None
    history = subprocess.check_output(
        ['git', 'rev-list', '--first-parent', '--parents', f'{base}..HEAD'], text=True,
    )
    paths = set()
    for row in history.splitlines():
        commit, first, *side = row.split()
        if trunk and side and all(subprocess.run(
            ['git', 'merge-base', '--is-ancestor', parent, trunk],
        ).returncode == 0 for parent in side):
            # Like cas-985f, the released side parents vouch for the sync,
            # including its resolutions. An unrecognized merge stays checked.
            continue
        # Both names of a renamed file: the rename may later shrink below
        # Git's similarity threshold and read as a deletion plus an addition.
        paths.update(subprocess.check_output(
            ['git', 'diff', '--name-only', '--no-renames', '--diff-filter=ACDMR', '-z', first, commit], text=True,
        ).split('\0'))
    paths.update(subprocess.check_output(
        ['git', 'diff', '--name-only', '--diff-filter=ACDMR', '-z', 'HEAD'], text=True,
    ).split('\0'))
    return paths


def task_target_delta(base, paths):
    """Do not attribute checkpoint repairs of the pinned task target to the task.

    Missing/ambiguous bindings retain every check. Only a recorded start base
    preceding the comparison base can vouch for byte-identical restorations.
    The ordinary push range and introduced-line checks remain unchanged.
    """
    try:
        branch = subprocess.check_output(
            ['git', 'symbolic-ref', '--quiet', '--short', 'HEAD'], text=True,
            stderr=subprocess.DEVNULL).strip()
        if not branch.startswith('factory/'):
            return paths
        common = subprocess.check_output(
            ['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'], text=True).strip()
        root = Path(os.environ.get('CAS_ROOT') or Path(common).parent / '.cas').expanduser().resolve()
        starts = set()
        with sqlite3.connect((root / 'cas.db').as_uri() + '?mode=ro', uri=True) as db:
            for (raw,) in db.execute("SELECT deliverables FROM tasks WHERE status='in_progress'"):
                start = (json.loads(raw or '{}').get('factory_branch_start') or {})
                if start.get('branch') == branch:
                    starts.add(start.get('base_sha'))
        if len(starts) != 1:
            return paths
        start = starts.pop()
        if (not isinstance(start, str) or not re.fullmatch(r'[0-9a-f]{40,64}', start)
                or subprocess.run(['git', 'merge-base', '--is-ancestor', start, base],
                                  stderr=subprocess.DEVNULL).returncode != 0):
            return paths
        delta = subprocess.check_output(
            ['git', 'diff', '--name-only', '--no-renames', '-z', start], text=True).split('\0')
        return paths.intersection(delta)
    except (OSError, ValueError, TypeError, AttributeError, sqlite3.Error, subprocess.CalledProcessError):
        return paths


def rust_module_functions(source, test_file):
    """Find module-level tests and test helpers by unambiguous file-wide name."""
    ts = tokens(source)
    ps = pairs(ts)
    functions = {}

    def visit(begin, end, in_tests):
        i = first = begin
        while i < end:
            token = ts[i]
            if (not token.string and token.value in ('fn', 'mod') and i + 2 < end
                    and not ts[i + 1].string and re.fullmatch(r'[A-Za-z_]\w*', ts[i + 1].value)
                    and not ts[i + 2].string):
                attrs = ''.join(t.value for t in ts[first:i] if not t.string)
                body = i + 2
                if token.value == 'mod' and ts[body].value == '{':
                    visit(body + 1, ps[body], in_tests or '#[cfg(test)]' in attrs)
                    i = body
                elif token.value == 'fn' and ts[body].value in ('(', '<'):
                    while body < end and (ts[body].string or ts[body].value not in ('{', ';')):
                        body = ps.get(body, body) + 1
                    if body < end and ts[body].value == '{':
                        name = ts[i + 1].value
                        function = None
                        if name not in functions and (
                                in_tests or re.search(r'#\[(?:\w+::)*test(?:\([^\]]*\))?\]', attrs)):
                            last = ps[body]
                            start, stop = ts[first].start, ts[last].end
                            first_line = source.count('\n', 0, start) + 1
                            shared_lines = set()
                            if first and '\n' not in source[ts[first - 1].end:start]:
                                shared_lines.add(first_line)
                            if last + 1 < len(ts) and '\n' not in source[stop:ts[last + 1].start]:
                                shared_lines.add(first_line + source.count('\n', start, stop))
                            function = source[start:stop], first_line, shared_lines
                        functions[name] = function
                        i = body
            i = ps.get(i, i) + 1
            if not ts[i - 1].string and ts[i - 1].value in ('}', ';'):
                first = i

    visit(0, len(ts), test_file)
    return functions


def rust_function_chunks(source, first_line):
    """Compare whole assertions, including multiline operands and diagnostics."""
    ts = tokens(source)
    ps = pairs(ts)
    assertions = {}
    for i, token in enumerate(ts[:-2]):
        if (token.value in ('assert', 'assert_eq', 'assert_ne',
                            'debug_assert', 'debug_assert_eq', 'debug_assert_ne')
                and ts[i + 1].value == '!' and i + 2 in ps):
            start = i
            while start and ts[start - 1].value == '::':
                start -= 1
                if not start or not re.fullmatch(r'[A-Za-z_]\w*', ts[start - 1].value):
                    break
                start -= 1
            end = ps[i + 2]
            if end + 1 < len(ts) and ts[end + 1].value == ';':
                end += 1
            assertions[start] = end

    start = 0
    line = first_line
    while start < len(ts):
        is_assertion = start in assertions
        end = assertions.get(start, start)
        if not is_assertion:
            while (end + 1 < len(ts) and end + 1 not in assertions
                   and '\n' not in source[ts[end].start:ts[end + 1].start]):
                end += 1
        # Raw string values omit delimiters and can equal an identifier.
        chunk = tuple((t.string, source[t.start:t.end]) for t in ts[start:end + 1])
        yield chunk, range(line, line + source.count('\n', ts[start].start, ts[end].end) + 1), is_assertion
        if end + 1 < len(ts):
            line += source.count('\n', ts[start].start, ts[end + 1].start)
        start = end + 1


def declared_origins(path, originals):
    """Changed files an added Rust file names in backticks in its leading `//!` lines.

    Each answer is the base-side path, so a file renamed since the base is
    found by either of its names.
    """
    renamed = {current: original for original, current in originals.items() if current}
    origins = []
    try:
        lines = Path(path).read_text().splitlines()
    except (OSError, UnicodeDecodeError):
        return origins
    for line in lines:
        if not line.startswith('//!'):
            break
        for named in re.findall(r'`([^`\s]+\.rs)`', line):
            origin = renamed.get(named, named if named in originals else None)
            if origin is not None and origin not in origins:
                origins.append(origin)
    return origins


def scope_split_test_lines(base, added, originals, changed_lines):
    """Spend each original test once, in place or within its Rust module family."""
    @cache
    def module_functions(path, ref=None):
        try:
            source = (subprocess.check_output(['git', 'show', f'{ref}:{path}'], text=True)
                      if ref else Path(path).read_text())
            return rust_module_functions(source, Path(path).name == 'tests.rs' or is_test_file(path))
        except (OSError, ValueError, subprocess.CalledProcessError):
            return None

    def credit(path, original, function):
        changed = changed_lines[path]
        body, first_line, shared_lines = function
        if changed.isdisjoint(range(first_line, first_line + body.count('\n') + 1)):
            return
        remaining = Counter(chunk for chunk, _, _ in rust_function_chunks(*original[:2]))
        matched, unmatched = set(), set(shared_lines)
        changed_assertions = set()
        # Account for occurrences Git already left out of scope before
        # crediting added lines. An inserted duplicate cannot borrow theirs.
        chunks = sorted(rust_function_chunks(body, first_line),
                        key=lambda chunk: not changed.isdisjoint(chunk[1]))
        for chunk, lines, is_assertion in chunks:
            if remaining[chunk]:
                matched.update(lines)
                remaining[chunk] -= 1
            else:
                unmatched.update(lines)
                # Prose checks inspect literal lines. A changed receiver on
                # another line still makes the whole assertion a changed one.
                if is_assertion and not changed.isdisjoint(lines):
                    changed_assertions.update(lines)
        changed.difference_update(matched - unmatched)
        changed.update(changed_assertions)

    spent = set()
    for parent, path in originals.items():
        if parent != path or not parent.endswith('.rs') or not changed_lines[path]:
            continue
        previous = module_functions(parent, base) or {}
        for name, function in (module_functions(path) or {}).items():
            if function is not None and (original := previous.get(name)) is not None:
                spent.add((parent, name))
                credit(path, original, function)

    for path in sorted(added):
        child = Path(path)
        if child.suffix != '.rs':
            continue
        family = []
        for directory in child.parents:
            family.extend((str(directory.parent / (directory.name + '.rs')), str(directory / 'mod.rs')))
        parents = [parent for parent in family if parent in originals]
        declared = declared_origins(path, originals)
        if not parents and not declared:
            continue
        for name, function in (module_functions(path) or {}).items():
            if function is None:
                continue
            sources = [(parent, test) for parent in parents
                       if (test := (module_functions(parent, base) or {}).get(name)) is not None]
            if not sources:
                # A test relocated to another module tree keeps its text only
                # when the new file names the file it left.
                sources = [(parent, test) for parent in declared
                           if (test := (module_functions(parent, base) or {}).get(name)) is not None]
            if len(sources) != 1:
                continue
            parent, original = sources[0]
            current = module_functions(originals[parent]) if originals[parent] else {}
            if current is None or name in current or (parent, name) in spent:
                continue
            spent.add((parent, name))
            credit(path, original, function)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--changed-since')
    parser.add_argument('--messages-only', action='store_true')
    parser.add_argument('--print-gate-codes', action='store_true')
    args = parser.parse_args()
    if args.print_gate_codes:
        print('\n'.join(sorted(registered_gate_codes())))
        return 0
    try:
        if args.changed_since:
            base = subprocess.check_output(['git', 'merge-base', args.changed_since, 'HEAD'], text=True).strip()
            owned = task_target_delta(base, task_changed_paths(base))
            status = iter(subprocess.check_output(
                ['git', 'diff', '--name-status', '-M', '--diff-filter=ACDMR', '-z', base], text=True,
            ).rstrip('\0').split('\0'))
            text_pin_paths, added = set(), set()
            moved_from, originals = {}, {}
            for kind in filter(None, status):
                old = next(status)
                path = next(status) if kind[0] in ('R', 'C') else old
                if path not in owned:
                    continue
                if kind == 'D':
                    originals[old] = None
                    continue
                text_pin_paths.add(path)
                if kind == 'A':
                    added.add(path)
                elif kind[0] == 'R':
                    moved_from[path] = old
                    originals[old] = path
                elif kind == 'M':
                    originals[path] = path
            paths = text_pin_paths
            changed_text_lines = {}
            for path in text_pin_paths:
                diff = subprocess.check_output(
                    ['git', 'diff', '-M', '--unified=0', '--no-ext-diff', '--no-color', base, '--',
                     *([moved_from[path]] if path in moved_from else []), path],
                    text=True,
                )
                lines = set()
                for diff_line in diff.splitlines():
                    hunk = re.match(r'^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@', diff_line)
                    if hunk:
                        first = int(hunk.group(1))
                        count = int(hunk.group(2) or '1')
                        lines.update(range(first, first + count))
                changed_text_lines[path] = lines
            scope_split_test_lines(base, added, originals, changed_text_lines)
        else:
            paths = subprocess.check_output(['git', 'ls-files', '-z', '--', '*.rs'], text=True).split('\0')
            parents = subprocess.check_output(['git', 'rev-list', '--parents', '-n', '1', 'HEAD'], text=True).split()
            if len(parents) > 1:
                changed = subprocess.check_output(
                    ['git', 'diff', '--name-only', '--diff-filter=ACMR', '-z', 'HEAD^'], text=True,
                ).split('\0')
            else:
                changed = subprocess.check_output(['git', 'ls-files', '-z'], text=True).split('\0')
            text_pin_paths = set(changed)
            changed_text_lines = None
            paths = [*paths, *changed]
        hits = []
        for path in sorted(set(paths)):
            if (not path or path.startswith('vendor/')
                    or (not path.endswith('.rs') and not is_test_file(path))
                    or not Path(path).is_file()):
                continue
            try:
                source = Path(path).read_text()
            except UnicodeDecodeError:
                continue
            if path.endswith('.rs'):
                file_hits = [] if args.messages_only else lint(source, path, path in text_pin_paths,
                                 changed_text_lines.get(path) if changed_text_lines is not None else None)
            else:
                file_hits = [] if args.messages_only else lint_text_pins(
                    source, path,
                    changed_lines=changed_text_lines.get(path) if changed_text_lines is not None else None,
                )
            file_hits.extend(message_assertions(source, path,
                changed_text_lines.get(path) if changed_text_lines is not None else None))
            for line, kind in file_hits:
                if kind == 'archive-unsafe Cargo binary path':
                    remedy = 'use cas::test_paths::cas_binary() for archive runners'
                elif kind.startswith('archive-unsafe Cargo binary path ('):
                    name = kind[kind.index('(') + 1:-1]
                    remedy = (f'resolve it at runtime: std::env::var_os("NEXTEST_BIN_EXE_{name}"), '
                              f'falling back to option_env!("CARGO_BIN_EXE_{name}")')
                elif kind == 'TEST_ASSERTION_PROSE':
                    remedy = 'assert behavior, an error code or a rule ID; pin comments do not waive prose checks'
                elif kind == 'exact-text pin':
                    remedy = 'assert behavior or machine data; prose pins cannot be waived by comments'
                else:
                    remedy = 'add // pin: <reason> or replace with a behavior test'
                hits.append(f'{path}:{line}: {kind}; {remedy}')
        print('\n'.join(hits) if hits else 'test-shape: PASS (no unpinned hits)')
        # The park refusal quotes FIX lines; an archive-unsafe path has no pin.
        for hit in hits:
            print('FIX: ' + hit)
        return bool(hits)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f'test-shape: ERROR: {error}')
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
