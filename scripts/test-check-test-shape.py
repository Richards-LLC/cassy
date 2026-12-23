#!/usr/bin/env python3
import importlib.util
import ast
from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest
import shutil

spec = importlib.util.spec_from_file_location('shape', Path(__file__).with_name('check-test-shape.py'))
shape = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shape)


class Shapes(unittest.TestCase):
    def test_declared_rule_ids_are_machine_data_cas_fd48(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / 'scripts'
            scripts.mkdir()
            for name in ('check-test-shape.py', 'rust_test_source.py'):
                shutil.copyfile(Path(__file__).with_name(name), scripts / name)
            source = root / 'cas-cli/src'
            source.mkdir(parents=True)
            gate_marker = 'gate'
            (source / 'rules.rs').write_text(f'// {gate_marker}[H-29 pre-tool]: Workspace boundary\n' + '''
fn shell() -> Rule { Rule { rule: "shell.unterminated" } }
fn other() -> Rule { Rule { rule_id: "fixture.changed" } }
// Rule { rule: "comment.fake" }
const EXAMPLE: &str = r#"Rule { rule: "quoted.fake" }"#;
#[cfg(test)] mod tests {
    fn fixture() -> Rule { Rule { rule: "test.fake" } }
}
''')
            target = source / 'rules_tests.rs'
            target.write_text('')
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q', '-b', 'main')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            git('add', '.')
            git('commit', '-qm', 'declared rule fixture')
            base = git('rev-parse', 'HEAD')
            for marker, expected in [
                ('[shell.unterminated]', 0), ('[fixture.changed]', 0), ('[H-29]', 0),
                ('[shell.undeclared]', 1), ('[comment.fake]', 1), ('[quoted.fake]', 1),
                ('[test.fake]', 1), ('[please close the shell]', 1),
            ]:
                with self.subTest(marker=marker):
                    target.write_text('#[test] fn check() { assert!(reason.contains(' + repr(marker).replace("'", '"') + ')); }')
                    result = subprocess.run(
                        ['python3', str(scripts / 'check-test-shape.py'),
                         '--messages-only', '--changed-since', base],
                        cwd=root, capture_output=True, text=True,
                    )
                    self.assertEqual(result.returncode, expected, result.stdout + result.stderr)

    def test_human_message_assertions_use_behavior_or_machine_ids(self):
        cases = [
            ('test_example.py', 'with self.assertRaisesRegex(ValueError, "please try later"): run()', True),
            ('test_example.py', r'with self.assertRaisesRegex(ValueError, r"^\S+$"): run()', False),
            ('test_example.py', 'self.assertIn("permission was denied", result.stderr)', True),
            ('test_example.py', 'self.assertIn("titled category and area format", result.stdout)', True),
            ('src/example.rs', '#[test] fn check() { assert!(result.stdout.contains("please try later")); }', True),
            ('test_example.py', 'self.assertEqual("permission was denied", error.message)', True),
            ('test_example.py', 'assert "permission was denied" in str(exc)', True),
            ('test_example.py', 'assert str(error) == "permission was denied"', True),
            ('test_example.py', 'assert f"please retry {name} later" in str(exc)', True),
            ('test_example.py', 'self.assertIn(f"please retry {name} later", result.stderr)', True),
            ('test_example.py', 'assert error.code == "scope_denied"', False),
            ('test_example.py', 'assert error.code == "forbidden"', False),
            ('test_example.py', 'self.assertEqual(error.code, "forbidden")', False),
            ('src/example.rs', '#[test] fn check() { assert_eq!(error.code(), "forbidden"); }', False),
            ('src/example.rs', '#[test] fn check() { assert_eq!(error.redirect_command(), "cas cloud project set"); }', False),
            ('src/example.rs', '#[test] fn check() { assert_eq!(format!("Use {} to configure this project.", error.command()), "Use cas cloud project set to configure this project."); }', True),
            ('src/example.rs', '#[test] fn check() { assert_eq!(error.message(), "Use cas cloud project set to configure this project."); }', True),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("2026-05-01T00:00:00Z")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("entry:e1")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("database.md:42")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("protected=4")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("project=acme")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("HTTP 503")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains(".claude-alt")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(error.message.contains("SKILL.md")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(reason.contains("$UNKNOWN_ROOT")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(error.message.contains("4dd898a71")); }', False),
            ('example.test.ts', 'expect(error.code).toBe("forbidden");', False),
            ('test_example.py', 'self.assertIn("[rule: scope_denied]", result.stderr)', False),
            ('test_example.py', 'self.assertIn("FAIL test-shape", result.stdout)', False),
            # cas-0223: release_freeze.rs:1038 pinned only its machine code and delimiter.
            ('src/example.rs', '#[test] fn check() { assert!(error.message.starts_with("TRAIN_OWNER_TRANSFER_REQUIRED:")); }', False),
            ('src/example.rs', '#[test] fn check() { assert!(error.message.starts_with("TRAIN_OWNER_TRANSFER_REQUIRED: the train owner moved")); }', True),
            ('test_example.py', 'self.assertEqual(saved_payload, "hello from the operator")', False),
            ('src/example.rs', '#[test] fn check() { assert!(error.contains("please try later")); }', True),
            ('src/example.rs', 'fn validate(error: &str) { assert!(error.contains("required input phrase")); }', False),
            ('src/example.rs', '#[cfg(test)] mod tests { fn helper(error: &str) { assert!(error.contains("please try later")); } }', True),
            ('src/example.rs', '#[test] fn check() {\n// pin: an old copy preference\nassert!(error.contains("please try later")); }', True),
            ('src/example.rs', '#[test] fn check() { assert_eq!(error.code(), "scope_denied"); }', False),
            ('src/example.rs', r"#[test] fn check() { assert!(!error.contains('\x1b')); }", False),
            ('src/example.rs', r"#[test] fn check() { assert!(!error.contains(b'\n')); }", False),
            ('src/example.rs', '#[test] fn check() { assert_eq!(output.stdout, b"caller payload bytes"); }', False),
            ('src/example.rs', '#[test] fn check() { assert_eq!(receipt, Receipt { warning: Some("caller-provided diagnostic".into()) }); }', False),
            ('src/example.rs', '#[test] fn check() { let fixture = "caller diagnostic"; assert_eq!(error.message, fixture); }', False),
            ('src/example.rs', r'#[test] fn check() { assert!(stderr.contains(&format!("{FIXTURE}\n{SECOND}\n"))); }', False),
            ('src/example.rs', '#[test] fn check() { assert_eq!("please try later", error.message); }', True),
            ('src/example.rs', '#[test] fn check() { assert!(result.unwrap_err().to_string().contains("please try later")); }', True),
            ('src/example.rs', '#[test] fn check() { assert_eq!(get_error().message, "please try later"); }', True),
            ('src/example.rs', '#[test] fn check() { assert!(result.is_err(), "expected an authorization refusal"); }', False),
            ('example.test.ts', 'expect(run()).toThrow("please try later");', True),
            ('example.test.ts', 'expect(run()).toThrow(new Error("please try later"));', True),
            ('example.test.ts', 'expect(error).toMatchObject({\nmessage: "please try later"\n});', True),
            ('example.test.ts', 'expect(error.message).toBe("forbidden");', True),
            ('example.journey.ts', 'expect(error.message).toBe("forbidden");', True),
            ('src/example_tests.rs', 'fn helper(error: &str) { assert!(error.contains("please try later")); }', True),
            ('example.test.ts', 'expect(error.message).toMatch(/permission was denied/);', True),
            ('example.test.ts', 'expect(error.message).toMatch(/\\S/);', False),
            ('example.test.mjs', 'assert.equal(error.message, "please try later");', True),
            ('example.test.mjs', 'assert.throws(run, /please try later/);', True),
            ('example.test.ts', 'expect(error.code).toBe("scope_denied");', False),
            # GH #1679: a data-* attribute is machine state; rendered text is not.
            ('work-picture.test.ts', 'expect(detail(1).dataset.retrievalState).toBe("offline");', False),
            ('work-picture.test.ts', 'expect(detail(1).textContent).toBe("offline");', True),
            # cff5836b review: the subject is exactly one dataset projection.
            ('work-picture.test.ts', 'expect(detail(1).textContent || detail(1).dataset.retrievalState).toBe("offline");', True),
            ('work-picture.test.ts', 'expect(detail(1).textContent ?? detail(1).dataset.retrievalState).toBe("offline");', True),
            ('work-picture.test.ts', 'expect(ok ? detail(1).textContent : detail(1).dataset.retrievalState).toBe("offline");', True),
            ('work-picture.test.ts', 'expect(detail(1).textContent + detail(1).dataset.retrievalState).toBe("offline");', True),
            ('work-picture.test.ts', 'expect(detail(1).textContent && detail(1).dataset.retrievalState).toBe("offline");', True),
            ('src/example.rs', '#[test] fn check() { for phrase in ["please try later", "run it again"] { assert!(error.contains(phrase)); } }', True),
            ('test_example.py', 'def test_x():\n    for phrase in ("please try later",):\n        self.assertIn(phrase, result.stderr)', True),
            ('example.test.ts', 'for (const phrase of ["please try later"]) { expect(error.message).toContain(phrase); }', True),
        ]
        for path, source, rejected in cases:
            with self.subTest(path=path, source=source):
                self.assertEqual(bool(shape.message_assertions(source, path)), rejected)

    def test_dependency_selection_fixture_markers_cas_5bb6(self):
        source = '''test('selection', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'module-'));
  await copyFile(join(repoRoot, 'scripts/visual-qa.mjs'), join(dir, 'visual-qa.mjs'));
  for (const [name, marker] of [['node_modules/playwright', 'local'], ['selected', 'explicit']]) {
    const pkg = join(dir, name);
    await writeFile(join(pkg, 'index.js'), `export const marker = ${JSON.stringify(marker)};`);
  }
  const child = spawnSync(process.execPath, ['--input-type=module', '-e', `import { resolvePlaywright } from ${JSON.stringify(pathToFileURL(join(dir, 'visual-qa.mjs')).href)}; console.log((await resolvePlaywright()).playwright.marker);`], {
    encoding: 'utf8', env: { ...process.env, PLAYWRIGHT_MODULE: join(dir, 'selected') },
  });
  assert.equal(child.stdout.trim(), 'explicit');
});'''
        prose = source.replace('explicit', 'Please try later')
        cases = [
            (source, False),
            (source.replace('assert.equal', 'assert.strictEqual'), False),
            (source.replace("child.stdout.trim(), 'explicit'", "'explicit', child.stdout.trim()"), False),
            (source.replace('explicit', 'fixture.v1:selected-package'), False),
            (source.replace('explicit', 'explicit!'), True),
            ("assert.equal(child.stdout.trim(), 'explicit');", False),
            (source.replace("'explicit');", "'explicit' /* marker */);"), True),
            (source.replace("'explicit');", "'explicit', diagnostic);"), False),
            (source.replace("'explicit');", "'Please' + ' try later');"), True),
            (source.replace("'explicit');", "'Please'.concat(' try later'));"), True),
            (source.replace("'explicit');", "'Please' /* marker */ + ' try later');"), True),
            (source.replace("'explicit');", "'Please' /* first */ + ' try later' /* last */);"), True),
            (source.replace("'explicit');", "'Please' /* first */ .concat(' try later') /* last */);"), True),
            (source.replace("'explicit');", "'explicit' // marker\n);"), True),
            (source.replace('marker', 'identity').replace('explicit', 'selected package'), True),
            (prose, True),
            (prose.replace('  assert.equal', '  child.stdout = runProduct().message;\n  assert.equal'), True),
            (prose.replace('  const child', "  await writeFile(join(dir, 'selected', 'index.js'), productModuleSource);\n  const child"), True),
            (prose.replace('marker', 'message').replace(
                "import { resolvePlaywright } from ${JSON.stringify(pathToFileURL(join(dir, 'visual-qa.mjs')).href)}; console.log((await resolvePlaywright()).playwright.message);",
                "import { product } from './product.mjs'; console.log(product.message);"), True),
            (source.replace('child.stdout.trim()', 'child.stderr.trim()'), True),
            (source.replace("assert.equal(child.stdout.trim(), 'explicit')", "assert.ok(child.stdout.includes('explicit'))"), True),
        ]
        for code, rejected in cases:
            lines = {i for i, line in enumerate(code.splitlines(), 1) if 'assert.' in line}
            for changed in [None, lines]:
                with self.subTest(code=code, changed=changed):
                    hits = (shape.message_assertions(code, 'selection.test.mjs', changed)
                            + shape.lint_text_pins(code, 'selection.test.mjs', changed_lines=changed))
                    self.assertEqual(bool(hits), rejected, hits)

    def test_cli_parser_payload_round_trip_cas_5442(self):
        source = '''#[test]
fn cli_round_trip() {
    let parsed = crate::cli::Cli::try_parse_from([
        "cas", "artifact", "revoke", "art-fixture", "--reason", "Harmless fixture cleanup",
    ]).unwrap();
    let Some(crate::cli::Commands::Artifact(ArtifactCommands::Revoke(args))) = parsed.command else {
        panic!("unrouted command");
    };
    ASSERTION
}
'''
        for assertion, rejected in [
            ('assert_eq!(args.reason, "Harmless fixture cleanup");', False),
            ('assert_eq!("Harmless fixture cleanup", args.reason);', False),
            ('assert_eq!(args.reason, "Generated refusal wording");', True),
            ('assert_eq!(generated.reason, "Harmless fixture cleanup");', True),
            ('assert_eq!(args.warning, "Harmless fixture cleanup");', True),
            ('assert_ne!(args.reason, "Harmless fixture cleanup");', True),
            ('assert!(args.reason.contains("Harmless fixture cleanup"));', True),
        ]:
            code = source.replace('ASSERTION', assertion)
            line = next(i for i, text in enumerate(code.splitlines(), 1) if text.strip() == assertion)
            for changed in [None, {line}]:
                with self.subTest(assertion=assertion, changed=changed):
                    self.assertEqual(bool(shape.message_assertions(code, 'src/cli.rs', changed)), rejected)

        # Calling generated code or a same-named binding in another block
        # must not make generated prose look like the parser's returned field.
        assertion = 'assert_eq!(args.reason, "Harmless fixture cleanup");'
        parser_bindings = source[source.index('    let parsed'):source.index('    ASSERTION')]
        for extra in ['let args = parsed.warning;', 'let args = render(parsed.command);',
                      'let args = render(parsed.command); {' + parser_bindings + '}']:
            code = source.replace('ASSERTION', extra + '\n    ' + assertion)
            self.assertTrue(shape.message_assertions(code, 'src/cli.rs'))

    def test_escaped_python_caller_payload_cas_8447(self):
        source = r"""def test_entry(self):
    name = 'Bank *operating* | R&D'
    self.chart['accounts'][2]['Name'] = name
    self.model['entries'][1]['lines'][1]['account'] = name
    self.save('chart.json', self.chart)
    markdown = self.run_cli(fmt='markdown')
    self.assertIn(r'Bank \*operating\* \| R&amp;D', markdown.stdout)
"""
        cases = [(source, False),
                 (source.replace('    self.assertIn(', "    label = 'é'; self.assertIn("), False),
                 (source + "\ndef test_unrelated(self):\n" + source.splitlines()[-1] + '\n', True),
                 (source.replace(r'Bank \*operating\* \| R&amp;D', 'Bank *operating* | R&amp;D'), False),
                 (source.replace(r'Bank \*operating\* \| R&amp;D', r'Unrelated \*account\* \| R&amp;D'), True),
                 (source.replace("    self.chart['accounts'][2]['Name'] = name\n", '').replace(
                     "    self.model['entries'][1]['lines'][1]['account'] = name\n", ''), True),
                 (source.replace('    markdown =', "    name = 'Changed account'\n    markdown ="), True),
                 (source.replace('self.assertIn(', 'self.assertNotIn('), True),
                 (source.replace('    self.assertIn(', "    # pin: escaped wording\n    self.assertIn(").replace(
                     r'Bank \*operating\* \| R&amp;D', 'The entry must preserve all wording in this generated report.'), True)]
        for code, rejected in cases:
            line = max(i for i, text in enumerate(code.splitlines(), 1) if 'self.assert' in text)
            for changed in [None, {line}]:
                with self.subTest(code=code, changed=changed):
                    self.assertEqual(bool(shape.message_assertions(code, 'tests/test_entry.py', changed)), rejected)
                    self.assertEqual(bool(shape.lint_text_pins(code, 'tests/test_entry.py', changed_lines=changed)), rejected)

    def test_javascript_caller_payload_requires_a_shared_value_gh_1679(self):
        cases = [
            ('const cachedPayload = "cached source";', 'cachedPayload',
             'expect(detail(0).textContent).toContain(cachedPayload);', []),
            ('', '"cached source"', 'expect(error.message).toBe("cached source");',
             [(5, 'TEST_ASSERTION_PROSE')]),
            ('', '"cached source"', 'expect(error.message).toStrictEqual("cached source");',
             [(5, 'TEST_ASSERTION_PROSE')]),
            ('', '"cached source"', 'expect(detail(0).textContent).toContain("cached source");',
             [(5, 'TEST_ASSERTION_PROSE')]),
        ]
        for declaration, payload, check, expected in cases:
            code = f'''it("keeps cached success offline", () => {{
    const picture = new WorkPicture({{}});
    {declaration}
    picture.detail("m", "s", {{ event_id: "cached", detail: {payload} }});
    {check}
}});'''
            with self.subTest(check=check):
                self.assertEqual(shape.message_assertions(code, 'work-picture.test.ts'), expected)

    def hits(self, code, path='src/lib.rs'):
        return shape.lint(code, path)

    def test_flag_both_constant_orders(self):
        self.assertEqual(len(self.hits('#[test] fn t() { assert_eq!(LIMIT, 3); assert_eq!("x", ENV); }')), 2)

    def test_pinned_pass(self):
        self.assertFalse(self.hits('#[test] fn t() {\n// pin: external compatibility window\nassert_eq!(LIMIT, 3); }'))

    def test_empty_pin_does_not_pass(self):
        self.assertTrue(self.hits('#[test] fn t() {\n// pin: \nassert_eq!(LIMIT, 3); }'))

    def test_pin_is_not_reused_by_later_assertion(self):
        self.assertEqual(len(self.hits('#[test] fn t() {\n// pin: contract\nassert_eq!(LIMIT, 3); assert_eq!(OTHER, 9); }')), 1)

    def test_clean_behavior_and_production(self):
        self.assertFalse(self.hits('#[test] fn t() { assert_eq!(run(input), 3); } fn real() { assert_eq!(LIMIT, 3); }'))

    def test_literals_are_not_code(self):
        self.assertFalse(self.hits('#[test] fn t() { let s = r###"assert_eq!(LIMIT, 3); include_str!(\"lib.rs\") {"###; /* /*nested*/ assert_eq!(LIMIT, 3); */ }'))

    def test_byte_char_negative_bool_and_qualified_constants(self):
        self.assertEqual(len(self.hits("#[test] fn t() { assert_eq!(other::BYTE, b'x'); assert_eq!(-3, MIN); assert_eq!(FLAG, true); }")), 3)

    def test_include_raw_path_and_multiline_assert(self):
        self.assertEqual(len(self.hits('#[test] fn t() { let src = include_str!(r#"lib.rs"#); assert_eq!(\n LIMIT,\n 3, "message"); }')), 2)

    def test_source_read_and_position_check(self):
        self.assertTrue(self.hits('#[test] fn t() { let p = root.join("lib.rs"); let s = fs::read_to_string(&p).unwrap(); assert!(s.find("a") < s.find("b")); }'))
        # GH #1934: a method name is not a binding, and an earlier test's
        # `.rs` binding does not taint a later test's explicit Markdown read.
        module = '#[cfg(test)] mod tests {\n#[test] fn a() { let path = "src/lib.rs"; run(path); }\n#[test] fn b() { let s = std::fs::read_to_string(repo.path().join("CHANGELOG.md")).unwrap();\n assert_eq!(entries(&s).len(), 1); }\n}'
        self.assertFalse(self.hits(module))
        self.assertTrue(self.hits(module.replace('join("CHANGELOG.md")', 'join(path)').replace('fn b() {', 'fn b() { let path = "src/lib.rs";')))

    def test_fixture_source_mutation_cas_81b7(self):
        # cas-28c5 at 094294333a: editing compiled inputs of a disposable repo
        # drives Git/MCP behavior; no assertion inspects the fixture's text.
        source = r'''#[tokio::test]
async fn checkpoint_rebase_merge_parks_live_proof_cas_28c5() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let lib = repo.join("crates/widget/src/lib.rs");
    let body = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(lib, format!("{body}pub const SYNCED: bool = true;\n")).unwrap();
    git(repo, &["add", "crates/widget/src/lib.rs"]);
    git(repo, &["commit", "-q", "-m", "target update"]);
    let output = call(&f.worker, request).await;
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge);
    assert_eq!(f.task().deliverables.factory_branch_anchor, Some(tip));
}
'''
        write = 'std::fs::write(lib, format!("{body}pub const SYNCED: bool = true;\\n")).unwrap();'
        cases = [
            (source, False),
            (source.replace('std::fs::', 'fs::'), False),
            (source.replace('{body}pub const', '{}pub const').replace('true;\\n"))', 'true;\\n", body))'), False),
            ('#[cfg(test)] mod tests {' + source + 'fn other() { let body = unrelated(); } }', False),
            (source.replace(write, 'std::fs::write(lib, format!("{}", body == expected_source)).unwrap();'), True),
            (source.replace('std::fs::write(lib,', 'std::fs::write(repo.join("expected.rs"),'), True),
            (source.replace(write, 'assert!(body.contains("SYNCED")); ' + write), True),
            (source.replace(write, write + ' assert!(body.contains("SYNCED"));'), True),
            (source.replace(write, write + ' assert_eq!(body, expected_source);'), True),
            (source.replace(write, write + ' let alias = body; assert_eq!(alias, expected_source);'), True),
            (source.replace('std::fs::read_to_string(&lib).unwrap()', 'include_str!("lib.rs")'), True),
        ]
        for code, rejected in cases:
            with self.subTest(code=code):
                self.assertEqual(bool(self.hits(code)), rejected)

    def test_test_only_helper_and_integration_helper(self):
        code = 'fn helper() { let s = include_str!("lib.rs"); }'
        self.assertTrue(self.hits(code, 'tests/contract.rs'))
        self.assertTrue(self.hits('#[cfg(test)] mod tests {' + code + '}'))
        self.assertFalse(self.hits(code))

    def test_function_pin_and_comment_text_false_positive(self):
        self.assertFalse(self.hits('#[test]\n// pin: cross-file registry completeness\nfn t() { let s = include_str!("lib.rs"); assert_eq!(LIMIT, 3); }'))
        self.assertTrue(self.hits('#[test] fn t() { let s="// pin: untrusted literal"; assert_eq!(LIMIT, 3); }'))

    def test_test_only_global_source_and_duration_pin(self):
        self.assertTrue(self.hits('const SOURCE: &str = include_str!("lib.rs");', 'tests/probe.rs'))
        self.assertFalse(self.hits('// pin: registration completeness\nconst SOURCES: [(&str, &str); 1] = [("name", include_str!("lib.rs"))];', 'tests/probe.rs'))
        self.assertTrue(self.hits('#[cfg(test)] mod tests { const SOURCE: &str = include_str!("lib.rs"); }'))
        self.assertTrue(self.hits('#[test] fn t() { assert_eq!(WINDOW, Duration::from_secs(60)); }'))
        self.assertFalse(self.hits('#[tokio::test]\n// pin: compatibility\nasync fn t() { assert_eq!(LIMIT, 3); }'))

    def test_non_rust_text_is_clean(self):
        # Refusal regressions: a test path beside wording never launders it.
        # The runtime-identity exemption is removed (cas-769b); these are the
        # bypasses its reviews reproduced.
        wording = 'Always merge staging first'
        reads = {'src/a_tests.rs': 'let workflow = include_str!("../workflow.md"); ',
                 'test_shape.py': 'workflow = Path("w.md").read_text()\n',
                 'x.test.ts': 'const workflow = readFileSync("w.md", "utf8"); '}
        for path, consumer in [
            ('src/a_tests.rs', 'assert!(source.contains(&String::from("W")));'),
            ('src/a_tests.rs', 'assert_eq!(workflow.lines().next(), Some("W"));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, concat!("a.test.ts", "W"));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, [id("a.test.ts", "W")].join(""));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, id("a.test.ts", "W").to_string());'),
            ('src/a_tests.rs', 'assert_eq!(workflow, id("a.test.ts", "W").name);'),
            ('src/a_tests.rs', 'assert_eq!(workflow, format!("{:?}", id("a.test.ts", "W")));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, String::from(id("a.test.ts", "W")));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, render(id("a.test.ts", "W")));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, String::new() + id("a.test.ts", "W"));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, Array("a.test.ts", "W")\n    .join(""));'),
            ('src/a_tests.rs', 'assert_eq!(workflow, [id("a.test.ts", "W"), id("b.test.ts", "x")][0].name);'),
            ('test_shape.py', 'assert workflow == str(Identity("test_a.py", "W"))'),
            ('test_shape.py', 'assert workflow == " ".join(Identity("test_a.py", "W"))'),
            ('test_shape.py', 'assert workflow == "%s" % (Identity("test_a.py", "W"),)'),
            ('test_shape.py', 'assert workflow == format(Identity("test_a.py", "W"))'),
            ('test_shape.py', 'assert workflow == f"{Identity(\'test_a.py\', \'W\')}"'),
            ('test_shape.py', 'assert workflow == "" + Identity("test_a.py", "W")'),
            ('x.test.ts', 'expect(workflow).toEqual(Array("a.test.ts", "W").join(""));'),
            ('x.test.ts', 'expect(workflow).toEqual(Array.from(id("a.test.ts", "W")).join(""));'),
            ('x.test.ts', 'expect(workflow).toEqual([...id("a.test.ts", "W")].join(""));'),
            ('x.test.ts', 'expect(workflow).toEqual(id("a.test.ts", "W").toString());'),
            ('x.test.ts', 'expect(workflow).toEqual(String(id("a.test.ts", "W")));'),
            ('x.test.ts', 'expect(workflow).toEqual(`${id("a.test.ts", "W")}`);'),
            ('x.test.ts', 'expect(workflow).toEqual("" + id("a.test.ts", "W"));'),
            ('x.test.ts', 'expect(workflow).toEqual(id("a.test.ts", "W")?.join(""));'),
            ('x.test.ts', 'expect(workflow).toEqual(JSON.stringify(id("a.test.ts", "W")));'),
            ('x.test.ts', 'expect(workflow).toEqual(Array("a.test.ts", "W")[1]);'),
            ('x.test.ts', 'expect(workflow).toEqual([Array("a.test.ts", "W"),\n].join(""));'),
            ('x.test.ts', 'expect(workflow).toContain(id("a.test.ts", "W"));'),
            ('x.test.ts', 'expect(workflow.split("\\n")).toEqual(Array("a.test.ts", "W"));'),
        ]:
            with self.subTest(path=path, consumer=consumer):
                self.assertTrue(shape.lint_text_pins(reads[path] + consumer.replace('W', wording), path))
        self.assertFalse(shape.lint_text_pins('expect(skill).toContain("references/attachments.md");', 'example.test.ts'))
        self.assertFalse(shape.lint_text_pins('self.assertIn("WITHIN_BUDGET=true", draft.read_text())', 'test_timing.py'))
        self.assertFalse(shape.lint_text_pins('expect(heard.filter(entry => entry.source === "banner"), "the outage is announced once").toHaveLength(1);', 'reconnect.journey.ts'))
        self.assertFalse(shape.lint_text_pins('expect(heard.filter(entry => entry.source === "banner")).toEqual([expect.stringContaining("Atlas · Linux")]);', 'reconnect.journey.ts'))
        self.assertFalse(shape.lint_text_pins('expect.soft(source, "The original source must preserve every caller value and its exact encoded boundaries.").toEqual(input);', 'payload.test.ts'))
        self.assertFalse(self.hits('#[test] fn t() { let s=include_str!("contract.md"); assert!(s.contains("word")); }'))

    def test_exact_prose_pin_cannot_be_waived_by_comments(self):
        # These fixtures exercise rejection of exact prose, including pin comments.
        unpinned = '''def test_prompt_contract():
    assert prompt == "When a test fails, name the responsible boundary and preserve its first result."
def test_workflow_command():
    assert "uses: actions/checkout@v4" in workflow_yaml
'''
        pinned = '''def test_prompt_contract():
    # // pin: this exact wording is a third-party compatibility contract.
    assert prompt == "When a test fails, name the responsible boundary and preserve its first result."
'''
        self.assertEqual(
            shape.lint_text_pins(unpinned, 'tests/test_prompt.py'),
            [(2, 'exact-text pin'), (4, 'exact-text pin')],
        )
        self.assertEqual(shape.lint_text_pins(pinned, 'tests/test_prompt.py'), [(3, 'exact-text pin')])

    def test_rust_assert_diagnostics_are_not_text_pins_cas_cae5(self):
        message = '"preserve original content and routing instructions"'
        cases = [
            (f'assert_eq!(&row.prompt, body, {message});', False),
            (f'assert_ne!(prompt, render((left, right), [a, b]), {message}, prompt);', False),
            (f'debug_assert!(\n source.contains("marker"),\n {message}\n);', False),
            ('assert!(valid, r#"The prompt must preserve the original content, routing, and useful context."#);', False),
            (f'assert_eq!(prompt, {message}, "unexpected value");', True),
            (f'assert_eq!({message}, prompt, "unexpected value");', True),
            (f'assert_eq!(prompt::<A, B>(), {message}, "unexpected value");', True),
            (f'assert_eq!(prompt::<A, B>(), body, {message});', False),
        ]
        for assertion, expected_pin in cases:
            with self.subTest(assertion=assertion):
                hits = self.hits('#[test] fn preserve_payload() {\n' + assertion + '\n}')
                self.assertEqual(bool(hits), expected_pin, hits)

    def test_fixture_protocol_interpolation_leaves_prose_pins_in_scope(self):
        fixture = '''#[test] fn classify_fixture() {
    let kind = if source == "supervisor-notice:1" { format!("notice:{kind}") } else { kind.to_string() };
}'''
        cases = [
            (fixture, False),
            ('#[test] fn wording() { assert_eq!(source, "Always merge staging first"); }', True),
            ('#[test] fn wording() { assert!(source.contains(&format!("Always merge {branch} first"))); }', True),
        ]
        for code, rejected in cases:
            with self.subTest(code=code):
                self.assertEqual(bool(self.hits(code)), rejected)

    def test_git_inputs_and_expect_diagnostics_cas_26f3(self):
        # GH #2102: source selects the mock scenario, not source text.
        mock = '''#[tokio::test] async fn mock_auth_response() {
                for source in ["route_unauthorized", "retry_unauthorized"] {
                    Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                            "error": if source == "route_unauthorized" { "unauthorized" } else { "Invalid API key" }})))
                        .expect(1).mount(&server).await;
                }
            }'''
        # The same name bound to file text is a source search again.
        read = mock.replace('for source in ["route_unauthorized", "retry_unauthorized"] {',
                            'let source = std::fs::read_to_string("skill.md").unwrap(); {')
        for rejected, path, code in [
            (False, 'tests/probe.rs', mock),
            (True, 'tests/test_skill.sh', 'source=$(cat skill.md); [[ $source == "Always merge staging first" ]]'),
            (True, 'tests/probe.rs', read.replace('source == "route_unauthorized"', 'source.contains("Always merge staging first")')),
            (True, 'tests/probe.rs', read.replace('source == "route_unauthorized"', 'source.contains(if staging { "Always merge staging first" } else { "Always merge main first" })')),
            (True, 'tests/probe.rs', read.replace('source == "route_unauthorized"', 'source == if staging { "Always merge staging first" } else { "Always merge main first" }')),
            (True, 'tests/probe.rs', mock + '\n' + read.replace('source == "route_unauthorized"', 'source.contains("Always merge staging first")').replace('let source = std::fs::read_to_string("skill.md").unwrap();', 'let (source, _) = (std::fs::read_to_string("skill.md").unwrap(), 401);')),
            (True, 'tests/probe.rs', mock.replace('source == "route_unauthorized"', 'source.contains("Always merge staging first")').replace('{\n                    Mock', '{\n                    let (source, _) = (std::fs::read_to_string("skill.md").unwrap(), 401);\n                    Mock', 1)),
            (True, 'tests/probe.rs', '#[test] fn t() { let same = read_to_string(path).unwrap() == "Always merge staging first"; }'),
            (False, 'tests/probe.rs', '#[test] fn t() { assert_eq!(git(&["rev-parse", &format!("refs/heads/{source}")]), source_head); }'),
            (False, 'tests/probe.rs', '#[test] fn t() { let completed = rows.iter().find(|row| row.prompt.contains(&dependency.id) && row.prompt.contains(&terminal.to_string())).expect("completion names the dependency and its terminal state"); }'),
            (True, 'tests/probe.rs', '#[test] fn t() { assert_eq!(git(&["show", &format!("refs/heads/{source}")]), "When a test fails, name the responsible boundary and preserve its first result."); }'),
            (True, 'tests/probe.rs', '#[test] fn t() { assert!(source.contains("uses: actions/checkout@v4")); }'),
        ]:
            with self.subTest(path=path, code=code):
                hits = self.hits(code, path) if path.endswith('.rs') else shape.lint_text_pins(code, path)
                self.assertEqual(bool(hits), rejected)

    def test_python_file_read_inputs_leave_output_pins_in_scope_cas_c49b(self):
        cases = [
            ("self.assertEqual(json.loads((self.repo/'receipts/receipt.json').read_text())['outcome'], 'FLAKY')", 0),
            ("""label = 'é'; self.assertEqual(json.loads((self.repo / 'receipts/receipt.json').read_text())['outcome'],
    'FLAKY')""", 0),
            ("self.assertEqual((self.repo/'receipts/receipt.json').read_text(), 'When a test fails, name the responsible boundary and preserve its first result.')", 1),
            ("self.assertIn('uses: actions/checkout@v4', (self.repo/'.github/workflows/ci.yml').read_text())", 1),
        ]
        for code, expected in cases:
            with self.subTest(code=code):
                self.assertEqual(len(self.hits(code, 'tests/test_receipt.py')), expected)

    def test_recorded_cli_argv_is_data_without_waiving_prose_cas_632b(self):
        payload = '["task", "notes", "--notes", "Record config get qa.registry.enforce exactly, including the supplied caller argument boundaries."]'
        cases = [
            ('self.assertIn(["config", "get", "qa.registry.enforce"], '
             '[shlex.split(line) for line in calls.read_text().splitlines()])', False),
            (f'self.assertEqual(shlex.split(calls.read_text()), {payload})', False),
            (f'assert {payload} == shlex.split(calls.read_text())', False),
            (f'self.assertNotIn({payload}, [shlex.split(line) for line in calls.read_text().splitlines()])', False),
            ('self.assertIn("config get qa.registry.enforce", calls.read_text())', True),
            (f'self.assertEqual(calls.read_text().split(), {payload})', True),
            (f'self.assertEqual(shlex.split(result.stderr), {payload})', True),
            (f'self.assertEqual(render(shlex.split(calls.read_text())), {payload})', True),
            (f'self.assertIn({payload}, [shlex.split(line.strip()) for line in calls.read_text().splitlines()])', True),
            (f'label = "é"; self.assertEqual(shlex.split(calls.read_text()), {payload})', False),
            (f'self.assertEqual(shlex.split(calls.read_text()), {payload}); '
             'self.assertEqual(calls.read_text(), "Please retry the operation later.")', True),
            ('# pin: recorded caller payload\n'
             'self.assertEqual(calls.read_text(), "Please retry the operation later.")', True),
        ]
        for code, rejected in cases:
            line = len(code.splitlines())
            for changed in [None, {line}]:
                with self.subTest(code=code, changed=changed):
                    hits = (shape.lint_text_pins(code, 'tests/test_calls.py', changed_lines=changed)
                            + shape.message_assertions(code, 'tests/test_calls.py', changed))
                    self.assertEqual(bool(hits), rejected, hits)

    def test_recorded_cli_argv_local_binding_cas_632b(self):
        payload = '["task", "notes", "--notes", "Record config get qa.registry.enforce exactly, including the supplied caller argument boundaries."]'
        records = '[shlex.split(line) for line in calls.read_text().splitlines()]'
        cases = [
            (f'argv = {records}\nself.assertIn({payload}, argv)', False),
            (f'argv = {records}\nassert {payload} not in argv', False),
            (f'captured = shlex.split(calls.read_text())\nself.assertEqual(captured, {payload})', False),
            (f'argv = {records}\nargv = generated\nself.assertIn({payload}, argv)', True),
            (f'argv = {records}\nself.assertIn({payload}, argv)\nargv = generated', False),
            (f'argv = {records}\nself.assertIn({payload}, argv)\nargv = {records}\nself.assertNotIn({payload}, argv)', False),
            (f'self.assertIn({payload}, argv)\nargv = {records}', True),
            (f'argv = render({records})\nself.assertIn({payload}, argv)', True),
            (f'argv = {records}\nself.assertIn({payload}, other)', True),
            (f'def nested():\n    argv = {records}\nself.assertIn({payload}, argv)', True),
            (f'argv = {records}\ndef nested():\n    self.assertIn({payload}, argv)', True),
            (f'argv = {records}\nfor argv in generated:\n    pass\nself.assertIn({payload}, argv)', True),
        ]
        for body, rejected in cases:
            code = 'def test_recording():\n' + '\n'.join('    ' + line for line in body.splitlines())
            for changed in [None, set(range(1, len(code.splitlines()) + 1))]:
                with self.subTest(body=body, changed=changed):
                    hits = (shape.lint_text_pins(code, 'tests/test_calls.py', changed_lines=changed)
                            + shape.message_assertions(code, 'tests/test_calls.py', changed))
                    self.assertEqual(bool(hits), rejected, hits)

        # Exercise the motivating file itself, including both assignments to
        # argv in one function, with its actual assertion lines marked changed.
        path = Path(__file__).with_name('test-fast-release-rows.py')
        source = path.read_text()
        function = next(node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.FunctionDef)
                        and node.name == 'test_legacy_registry_uses_explicit_policy_without_a_store')
        literals = [node.args[0] for node in ast.walk(function)
                    if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and node.func.attr in ('assertIn', 'assertNotIn') and node.args
                    and isinstance(node.args[0], ast.List)
                    and all(isinstance(item, ast.Constant) for item in node.args[0].elts)
                    and [ast.literal_eval(item) for item in node.args[0].elts]
                    == ['config', 'get', 'qa.registry.enforce']]
        self.assertEqual(len(literals), 2)
        changed = {node.lineno for node in literals}
        ranges = list(shape.python_runtime_inputs(source))
        lines = source.splitlines(keepends=True)
        for operand in literals:
            for literal in operand.elts:
                offset = sum(map(len, lines[:literal.lineno - 1])) + literal.col_offset
                self.assertTrue(any(left <= offset < right for left, right in ranges))
        self.assertFalse(shape.lint_text_pins(source, str(path), changed_lines=changed))
        self.assertFalse(shape.message_assertions(source, str(path), changed))

    def test_archive_binary_paths_are_rejected_without_pin_escape(self):
        for code in [
            'fn helper() { Command::new(env!("CARGO_BIN_EXE_cas")); }',
            'const BIN: &str = env!(r#"CARGO_BIN_EXE_cas"#);',
            'fn helper() { Command::new(std::env! /* gap */ (\n"CARGO_BIN_EXE_cas",\n)); }',
            '// pin: archive contract\nconst BIN: &str = env! { "CARGO_BIN_EXE_cas" };',
        ]:
            with self.subTest(code=code):
                self.assertEqual(
                    [kind for _, kind in self.hits(code, 'cas-cli/tests/nested/probe.rs')],
                    ['archive-unsafe Cargo binary path'],
                )
        for code in [
            '// env!("CARGO_BIN_EXE_cas")\nfn helper() {}',
            'const DOC: &str = r#"env!("CARGO_BIN_EXE_cas")"#;',
            'fn helper() { Command::new(cas::test_paths::cas_binary()); }',
            'fn helper() { cas::test_paths::binary("cas", option_env!("CARGO_BIN_EXE_cas").map(Into::into)); }',
            'const OTHER: &str = env!("CARGO_MANIFEST_DIR");',
        ]:
            with self.subTest(code=code):
                self.assertFalse(self.hits(code, 'cas-cli/tests/probe.rs'))
        self.assertFalse(self.hits('const BIN: &str = env!("CARGO_BIN_EXE_cas");', 'cas-cli/src/lib.rs'))

    def test_archive_binary_rule_covers_every_crate_and_binary_cas_7bce(self):
        # The workspace archive carries every crate's integration tests.
        self.assertEqual([kind for _, kind in self.hits(
            'fn bin() -> &\'static str { env!("CARGO_BIN_EXE_test_tui") }', 'crates/cas-tui-test/tests/e2e.rs')],
            ['archive-unsafe Cargo binary path (test_tui)'])
        self.assertEqual([kind for _, kind in self.hits(
            'const BIN: &str = env!("CARGO_BIN_EXE_cas-hub");', 'cas-cli/tests/hub.rs')],
            ['archive-unsafe Cargo binary path (cas-hub)'])
        for code in ['const KEYS: [&str; 1] = ["CARGO_BIN_EXE_test_tui"];',
                     'fn bin() { let _ = option_env!("CARGO_BIN_EXE_test_tui"); }']:
            with self.subTest(code=code):
                self.assertFalse(self.hits(code, 'crates/cas-tui-test/tests/e2e.rs'))
        self.assertFalse(self.hits('const BIN: &str = env!("CARGO_BIN_EXE_x");', 'crates/cas-core/src/lib.rs'))

    def test_archive_binary_cli_rejects_reintroduction_in_changed_files(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q', '-b', 'main')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            path = root/'cas-cli/tests/nested/probe.rs'
            path.parent.mkdir(parents=True)
            path.write_text('fn helper() { Command::new(cas::test_paths::cas_binary()); }')
            git('add', '.')
            git('commit', '-qm', 'portable base')
            base = git('rev-parse', 'HEAD')
            path.write_text('fn helper() { Command::new(env!("CARGO_BIN_EXE_cas")); }')
            command = ['python3', str(Path(shape.__file__).resolve())]
            for args in [[], ['--changed-since', base]]:
                result = subprocess.run(command+args, cwd=root, capture_output=True, text=True)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn('cas-cli/tests/nested/probe.rs:1:', result.stdout)
                self.assertIn('cas::test_paths::cas_binary()', result.stdout)
                self.assertNotIn('add // pin:', result.stdout)

    def test_cli_changed_merge_base_and_invalid_ref(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q', '-b', 'main'); git('config', 'user.email', 'fixture@example.test'); git('config', 'user.name', 'fixture')
            (root/'lib.rs').write_text('#[test] fn t() { assert_eq!(LIMIT, 3); }')
            git('add', '.'); git('commit', '-qm', 'base')
            base=git('rev-parse', 'HEAD')
            cmd=['python3', str(Path(shape.__file__).resolve())]
            bad=subprocess.run(cmd, cwd=root, capture_output=True, text=True)
            self.assertEqual(bad.returncode, 1); self.assertIn('lib.rs:1:', bad.stdout)
            clean=subprocess.run(cmd+['--changed-since', base], cwd=root, capture_output=True, text=True)
            self.assertEqual(clean.returncode, 0)
            (root/'lib.rs').write_text('#[test] fn t() { assert_eq!(run(), 3); }')
            self.assertEqual(subprocess.run(cmd+['--changed-since', base], cwd=root, capture_output=True).returncode, 0)
            self.assertEqual(subprocess.run(cmd+['--changed-since', 'missing-ref'], cwd=root, capture_output=True).returncode, 1)

    def test_cli_runtime_identities_and_codes_leave_prose_rejected_cas_047d(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / 'runtime_tests.rs'
            path.write_text('')
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q', '-b', 'main')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            git('add', '.')
            git('commit', '-qm', 'runtime identity fixture')
            command = ['python3', str(Path(shape.__file__).resolve()), '--changed-since', git('rev-parse', 'HEAD')]
            prefix = '''use crate::factory_worker_check::stability::Identity;
fn id(path: &str, name: &str) -> Identity { Identity::exact(path, name) }
#[test] fn check() {
    let source = "fixture";
'''
            sentence = 'The release gate should identify which component caused this failure.'
            cases = [
                (prefix, 'assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [id("a.test.ts", "group changed")]);', 1),
                (prefix, 'assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [Identity::exact("a.test.ts", "group changed")]);', 0),
                (prefix.replace('fn id(', 'fn selector('), 'assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [selector("a.test.ts", "group changed")]);', 1),
                (prefix, f'assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [id("a.test.ts", "{sentence}")]);', 1),
                (prefix, 'assert_eq!(source.code(), "source:missing");', 0),
                (prefix, 'assert_eq!(source.code(), "E_SCOPE_DENIED");', 0),
                (prefix, f'assert_eq!(source.message(), "{sentence}");', 1),
                (prefix.replace('-> Identity { Identity::exact(path, name) }', '-> String { name.to_string() }'), f'assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [id("a.test.ts", "{sentence}")]);', 1),
                (prefix, f'assert_eq!((source.message(), selected), ("{sentence}", [id("a.test.ts", "group changed")]));', 1),
                (prefix, f'{{ fn id<T: ToString>(path: &str, name: T) -> String {{ name.to_string() }} assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [id("a.test.ts", "{sentence}")]); }}', 1),
                (prefix, f'let id = |path: &str, name: &str| name.to_string(); assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [id("a.test.ts", "{sentence}")]);', 1),
                (prefix.replace('fn check() {', 'fn check(id: fn(&str, &str) -> String) {'), f'assert_eq!(source_tests("a.test.ts", source, &[(7, 7)]).unwrap(), [id("a.test.ts", "{sentence}")]);', 1),
            ]
            # These are rendered/projection uses, not comparisons of identities.
            bypasses = [
                f'assert_eq!(source, id("a.test.ts", "{sentence}").name);',
                f'assert_eq!(source, Identity::exact("a.test.ts", "{sentence}").name);',
                f'assert_eq!(selected, id("a.test.ts", {{ assert_eq!(source, "{sentence}"); name }}));',
                f'assert_eq!(source, (id("a.test.ts", "{sentence}")).name);',
                f'assert_eq!(source, [id("a.test.ts", "{sentence}")][0].name);',
                f'assert_eq!(source, id("a.test.ts", "{sentence}").name.to_string());',
                f'assert_eq!(source, format!("{{:?}}", id("a.test.ts", "{sentence}")));',
                f'assert_eq!(source, render(id("a.test.ts", "{sentence}")));',
                f'assert_eq!(source, id("a.test.ts", "{sentence}").name_pattern());',
                f'assert_eq!(selected, id("a.test.ts", format!("{{}}", source == "{sentence}")));',
                f'assert_eq!(selected, id("a.test.ts", {{ source == "{sentence}"; name }}));',
                f'let check = |id: fn(&str, &str) -> String| assert_eq!(source, id("a.test.ts", "{sentence}"));',
                f'for id in helpers {{ assert_eq!(source, id("a.test.ts", "{sentence}")); }}',
                f'match helper {{ Some(id) => assert_eq!(source, id("a.test.ts", "{sentence}")), _ => () }}',
                f'use diagnostic::id; assert_eq!(source, id("a.test.ts", "{sentence}"));',
                f'assert_eq!(source, id("a.test.ts", "{sentence}")); use diagnostic::id;',
                f'assert_eq!(source, id("a.test.ts", "{sentence}")); const id: fn(&str, &str) -> String = diagnostic;',
                f'assert_eq!(source, diagnostic::Identity::exact("a.test.ts", "{sentence}"));',
                f'struct Identity; assert_eq!(source, Identity::exact("a.test.ts", "{sentence}"));',
            ]
            cases.extend((prefix, assertion, 1) for assertion in bypasses)
            cases.extend([
                (prefix, f'assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}"));', 0),
                (prefix, f'assert_eq!(&selected, &(Identity::exact("a.test.ts", "{sentence}")));', 0),
                (prefix, f'assert_eq!(selected.id, id("a.test.ts", "{sentence}").id);', 1),
            ])
            cases.extend([
                (prefix.replace('crate::factory_worker_check::stability::Identity', 'diagnostic::stability::Identity'),
                 f'assert_eq!(source, Identity::exact("a.test.ts", "{sentence}"));', 1),
                (prefix.replace('crate::factory_worker_check::stability::Identity', 'super::stability::{Identity, Proof}'),
                 f'assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}"));', 1),
                (prefix.replace('fn id(', '#[cfg(any())] fn id(').replace('#[test]',
                 'fn id(path: &str, name: &str) -> String { name.to_string() }\n#[test]'),
                 f'assert_eq!(source, id("a.test.ts", "{sentence}"));', 1),
            ])
            cases.append((prefix.replace('-> Identity { Identity::exact(path, name) }',
                                         '-> String { name.to_string() }'),
                          'struct Wrapper; impl Wrapper { fn id(path: &str, name: &str) -> Identity { Identity::exact(path, name) } '
                          f'fn check() {{ let source = "fixture"; assert_eq!(source, id("a.test.ts", "{sentence}")); }} }}', 1))
            cases.append((prefix.replace('#[test] fn check() {',
                                         '#[cfg(test)] fn check<T>(id: fn(&str, &str) -> String) {'),
                          f'assert_eq!(source, id("a.test.ts", "{sentence}"));', 1))
            shadow_probes = {
                'block-local wildcard': f'{{ use diagnostic::*; assert_eq!(source, id("a.test.ts", "{sentence}")); }}',
                'aliased use': f'{{ use diagnostic::message as id; assert_eq!(source, id("a.test.ts", "{sentence}")); }}',
                'local let': f'{{ let id = |path: &str, name: &str| name.to_string(); assert_eq!(source, id("a.test.ts", "{sentence}")); }}',
                'local fn': f'{{ fn id(path: &str, name: &str) -> String {{ name.to_string() }} assert_eq!(source, id("a.test.ts", "{sentence}")); }}',
                'nested-module glob': f'mod nested {{ use super::diagnostic::*; #[test] fn check() {{ let source = "fixture"; assert_eq!(source, id("a.test.ts", "{sentence}")); }} }}',
                'closure parameter': f'let check = |id: fn(&str, &str) -> String| assert_eq!(source, id("a.test.ts", "{sentence}"));',
                'projection': f'assert_eq!(source, id("a.test.ts", "{sentence}").name);',
                'macro-generated binding': 'macro_rules! diagnostic_id { () => { fn id(path: &str, name: &str) -> String { name.to_string() } } } '
                                           f'diagnostic_id!(); assert_eq!(source, id("a.test.ts", "{sentence}"));',
            }
            shadow_probes.update({
                'bare constructor wildcard': f'{{ use diagnostic::*; assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}")); }}',
                'bare constructor alias': f'{{ use diagnostic::Message as Identity; assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}")); }}',
                'bare constructor unknown macro': f'diagnostic_type!(); assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}"));',
            })
            cases.extend((prefix, assertion, 1) for assertion in shadow_probes.values())
            cases.extend([
                (prefix, f'{{ use diagnostic::*; }} assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}"));', 1),
                (prefix, f'if !ready {{ }} assert_eq!(selected, Identity::exact("a.test.ts", "{sentence}"));', 0),
            ])
            cases.append(('use crate::factory_worker_check::stability::Identity;\n'
                          '#[cfg(test)] mod tests {\n'
                          'trait Diagnostic { fn exact(path: &str, name: &str) -> String { name.to_string() } }\n'
                          'impl<T> Diagnostic for T {}\n'
                          'fn check<Identity>() { let source = "fixture";\n',
                          f'assert_eq!(source, Identity::exact("a.test.ts", "{sentence}")); }}\n'
                          '#[test] fn run() { check::<()>(); }', 1))
            for setup, assertion, status in cases:
                probe = next((name for name, body in shadow_probes.items() if body == assertion), 'existing')
                with self.subTest(probe=probe, assertion=assertion, setup=setup):
                    path.write_text(setup + assertion + '\n}\n')
                    result = subprocess.run(command, cwd=root, capture_output=True, text=True)
                    kinds = {line.split(': ', 1)[1].split(';', 1)[0]
                             for line in result.stdout.splitlines() if line.startswith('runtime_tests.rs:')}
                    self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                    if status:
                        self.assertIn('exact-text pin', kinds)
                    elif not status:
                        self.assertEqual(kinds, set())

    def test_cli_changed_since_scans_non_rust_test_files(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q', '-b', 'main')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            path = root/'tests/test_prompt.py'
            path.parent.mkdir(parents=True)
            path.write_text('def test_prompt():\n    assert prompt == "behavior"\n')
            git('add', '.')
            git('commit', '-qm', 'behavior baseline')
            base = git('rev-parse', 'HEAD')
            path.write_text('def test_prompt():\n    assert prompt == "The release gate should identify which component caused this failure."\n')
            command = ['python3', str(Path(shape.__file__).resolve()), '--changed-since', base]
            result = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn('tests/test_prompt.py:2:', result.stdout)
            path.write_text('def test_prompt():\n    # // pin: this phrase is an external compatibility contract.\n    assert prompt == "The release gate should identify which component caused this failure."\n')
            clean = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(clean.returncode, 1, clean.stdout)

    def test_cli_changed_since_checks_only_added_or_modified_pin_lines(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            def git(*args):
                return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
            git('init', '-q', '-b', 'main')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            path = root/'src/tests.rs'
            path.parent.mkdir(parents=True)
            old_pin = '''#[test]
fn old_contract() {
    assert_eq!(prompt, "When a test fails, name the responsible boundary and preserve its first result.");
}
'''
            error_pin = '''
#[cfg(test)] fn old_error() {
    assert!(
        stderr
            .contains("missing inventory")
    );
}
'''
            retained = '#[test]\nfn retained() { assert!(stderr.contains(expected)); }\n'
            baseline = old_pin + error_pin + retained
            path.write_text(baseline)
            git('add', '.')
            git('commit', '-qm', 'legacy prose pin')
            base = git('rev-parse', 'HEAD')
            command = ['python3', str(Path(shape.__file__).resolve()), '--changed-since', base]

            path.write_text(baseline.replace('contains(expected)', 'contains(r#"expected"#)'))
            literal = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(literal.returncode, 1, literal.stdout)
            self.assertIn('TEST_ASSERTION_PROSE', literal.stdout)

            # Only the added prose pin fails; a pin comment cannot waive it.
            reasoned_pin = '''
#[test]
fn added_reasoned_contract() {
    // pin: this wording is part of the source compatibility contract.
    assert_eq!(prompt, "When a new test is added, name the behavior it verifies with useful context.");
}
'''
            path.write_text(baseline + reasoned_pin)
            clean = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(clean.returncode, 1, clean.stdout)
            self.assertNotIn('src/tests.rs:3:', clean.stdout)
            self.assertIn('src/tests.rs:18:', clean.stdout)

            # Changes to prose and to the receiver of a multiline assertion
            # both bring the assertion into scope.
            modified = (baseline.replace('first result', 'original result')
                        .replace('        stderr\n', '        stdout\n') + reasoned_pin)
            path.write_text(modified)
            changed = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(changed.returncode, 1, changed.stdout)
            self.assertIn('src/tests.rs:3:', changed.stdout)
            self.assertIn('src/tests.rs:9:', changed.stdout)

            # The pin rule still rejects a new unreasoned exact-text pin.
            new_unreasoned = '''
#[test]
fn added_unreasoned_contract() {
    assert_eq!(prompt, "When workers complete a task, record the exact evidence and the branch tip they delivered.");
}
'''
            path.write_text(modified + new_unreasoned)
            added = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(added.returncode, 1, added.stdout)
            self.assertIn('src/tests.rs:23:', added.stdout)

            # Moving the file does not add its legacy pin.
            path.write_text(baseline)
            git('mv', 'src/tests.rs', 'src/moved.rs')
            moved = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(moved.returncode, 0, moved.stdout)
            git('mv', 'src/moved.rs', 'src/tests.rs')
            path.write_text(modified + new_unreasoned)

            # Without --changed-since, changed test files retain full-file
            # scanning, so the unchanged legacy pin remains visible.
            full = subprocess.run(['python3', str(Path(shape.__file__).resolve())],
                                 cwd=root, capture_output=True, text=True)
            self.assertEqual(full.returncode, 1, full.stdout)
            self.assertIn('src/tests.rs:3:', full.stdout)

            # Split a test module while leaving some tests in the original file.
            path.write_text('mod contract;\nmod diagnostics;\n' + retained)
            child = path.with_suffix('')
            child.mkdir()
            contract = child / 'contract.rs'
            diagnostics = child / 'diagnostics.rs'
            moved_error = error_pin.replace('    assert!', '    let stderr = read_log();\n    assert!')
            contract.write_text(old_pin)
            diagnostics.write_text(moved_error)
            git('add', '.')
            split = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(split.returncode, 0, split.stdout + split.stderr)

            for body, line in (
                (moved_error.replace('missing inventory', 'missing task inventory'), 6),
                (moved_error.replace('        stderr\n', '        stdout\n'), 6),
                (moved_error.replace('    assert!(', '    assert!(stderr.contains("new failure"));\n    assert!('), 4),
                (moved_error.removesuffix('}\n') + '    assert!(stderr.contains("missing inventory"));\n}\n', 8),
                (moved_error + error_pin.replace('old_error', 'another_test'), 13),
            ):
                with self.subTest(body=body):
                    diagnostics.write_text(body)
                    result = subprocess.run(command, cwd=root, capture_output=True, text=True)
                    findings = [row.split(': ', 1)[0] for row in result.stdout.splitlines()
                                if row.startswith('src/')]
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertEqual(findings, [f'src/tests/diagnostics.rs:{line}'], result.stdout)

            diagnostics.write_text(moved_error)
            copy = child / 'extra.rs'
            copy.write_text(moved_error)
            unrelated = path.parent / 'unrelated_tests.rs'
            unrelated.write_text(moved_error)
            git('add', str(copy), str(unrelated))
            duplicate = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(duplicate.returncode, 1, duplicate.stdout)
            self.assertIn('src/tests/extra.rs:6:', duplicate.stdout)
            self.assertIn('src/unrelated_tests.rs:6:', duplicate.stdout)
            self.assertNotIn('src/tests/diagnostics.rs:6:', duplicate.stdout)

            # Retaining a test in the source consumes its old occurrence.
            path.write_text(path.read_text() + old_pin)
            retained_copy = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(retained_copy.returncode, 1, retained_copy.stdout)
            self.assertIn('src/tests/contract.rs:3:', retained_copy.stdout)

    def test_cli_changed_since_scopes_inline_rust_test_split(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def git(*args):
                return subprocess.check_output(['git', *args], cwd=root, text=True)

            git('init', '-q', '-b', 'main')
            git('config', 'diff.algorithm', 'myers')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            path = root / 'src/cli.rs'
            path.parent.mkdir()
            opening = '#[cfg(test)]\nmod tests {\n'
            declarations = '''    use super::*;
    use std::io;
    mod contract_tests;
    mod diagnostics_tests;
'''
            moved = '''#[test]
fn old_contract() {
    assert_eq!(prompt, "When a test fails, name the responsible boundary and preserve its first result.");
}
'''
            helper = '''fn old_error() {
    assert!(stderr.contains("missing inventory"));
}
'''
            retained = '''    #[test]
    fn retained() {
        assert!(stdout.contains("missing task details"));
    }
'''
            baseline = (opening + textwrap.indent(moved, '    ') + '    mod nested {\n'
                        + textwrap.indent(helper, '        ') + '    }\n' + retained
                        + '}\nmod obsolete {\n' + declarations + '}\n')
            path.write_text(baseline)
            git('add', '.')
            git('commit', '-qm', 'inline legacy tests')
            command = ['python3', str(Path(shape.__file__).resolve()), '--changed-since', 'HEAD']
            child = path.with_suffix('') / 'tests'
            child.mkdir(parents=True)
            contract = child / 'contract_tests.rs'
            diagnostics = child / 'diagnostics_tests.rs'
            contract.write_text(moved)
            diagnostics.write_text(helper)
            split = opening + declarations + retained + '}\n'
            path.write_text(split)
            git('add', '.')

            # Git aligns the declarations with the deleted module and reports
            # the entire retained assertion as an addition.
            diff = git('diff', '--unified=0', 'HEAD', '--', 'src/cli.rs')
            self.assertIn('+' + retained.splitlines()[2], diff)
            clean = subprocess.run(command, cwd=root, capture_output=True, text=True)
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

            assertion = retained.splitlines(keepends=True)[2]
            edited = assertion.replace('missing task details', 'missing new task details')
            path.write_text(split.replace(assertion, assertion + edited + assertion))
            contract.write_text(moved.replace('first result', 'last result'))
            diagnostics.write_text(helper + 'mod copy {\n' + textwrap.indent(helper, '    ') + '}\n')
            (child / 'extra_tests.rs').write_text(moved)
            git('add', '.')
            invalid = subprocess.run(command, cwd=root, capture_output=True, text=True)
            findings = [line.split(': ', 1)[0] for line in invalid.stdout.splitlines()]
            self.assertEqual(invalid.returncode, 1, invalid.stdout + invalid.stderr)
            self.assertEqual(findings, ['src/cli.rs:10', 'src/cli.rs:11',
                                        'src/cli/tests/contract_tests.rs:3',
                                        'src/cli/tests/diagnostics_tests.rs:2',
                                        'src/cli/tests/diagnostics_tests.rs:6',
                                        'src/cli/tests/extra_tests.rs:3'])

    def test_cli_changed_since_credits_relocation_to_a_declared_origin(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def git(*args):
                return subprocess.check_output(['git', *args], cwd=root, text=True)

            git('init', '-q', '-b', 'main')
            git('config', 'user.email', 'fixture@example.test')
            git('config', 'user.name', 'fixture')
            moved = '''#[test]
fn relocated_contract() {
    assert_eq!(prompt, "When a test fails, name the responsible boundary and preserve its first result.");
}
'''
            # Enough retained text for Git to report the origin as a rename.
            kept = '''#[test]
fn kept() {
    let expected = fixture_expectation();
    let stderr = run_fixture();
    assert!(stderr.contains(&expected));
    assert!(!stderr.is_empty());
    drop(expected);
    drop(stderr);
}
'''
            legacy = root / 'server/src/legacy.rs'
            legacy.parent.mkdir(parents=True)
            # A test module another crate compiles, whose test ran only there.
            shared = '''pub fn shared_contract() {
    assert_eq!(prompt, "When a run stalls, name the responsible worker and preserve its last message.");
}
'''
            legacy.write_text(moved + kept)
            origin = root / 'server/src/shared.rs'
            origin.write_text('#[cfg(any(test, feature = "test-support"))]\npub mod shared {\n' + shared + '}\n')
            git('add', '.')
            git('commit', '-qm', 'legacy prose pin')
            command = ['python3', str(Path(shape.__file__).resolve()), '--changed-since', 'HEAD']
            relocated = root / 'app/src/server_app_tests/relocated.rs'
            relocated.parent.mkdir(parents=True)
            header = '//! Tests from `server/src/legacy.rs` that need the application.\n\n'

            def findings(new_file, legacy_text):
                relocated.write_text(new_file)
                legacy.write_text(legacy_text)
                git('add', '-A')
                result = subprocess.run(command, cwd=root, capture_output=True, text=True)
                return result.returncode, [row.split(': ', 1)[0] for row in result.stdout.splitlines()
                                           if row.startswith(('app/', 'server/'))]

            # The moved test keeps its legacy pin when the new file names its origin.
            self.assertEqual(findings(header + moved, kept), (0, []))
            in_module = origin.read_text()
            origin.write_text('// rest\n')
            self.assertEqual(findings(header.replace('legacy.rs', 'shared.rs') + '#[test]\n' + shared, kept), (0, []))
            origin.write_text(in_module)
            # The origin is also found by its new name after a rename.
            git('mv', 'server/src/legacy.rs', 'server/src/renamed.rs')
            legacy = root / 'server/src/renamed.rs'
            self.assertEqual(findings(header.replace('legacy.rs', 'renamed.rs') + moved, kept), (0, []))
            git('mv', 'server/src/renamed.rs', 'server/src/legacy.rs')
            legacy = root / 'server/src/legacy.rs'

            for new_file, legacy_text, line in (
                # No declared origin, an origin that still has the test, and
                # an edited pin each leave the pin in scope.
                (moved, kept, 3),
                ('//! Tests that need the application.\n\n' + moved, kept, 5),
                (header + moved, moved + kept, 5),
                (header + moved.replace('first result', 'last result'), kept, 5),
            ):
                with self.subTest(new_file=new_file, legacy_text=legacy_text):
                    self.assertEqual(findings(new_file, legacy_text),
                                     (1, [f'app/src/server_app_tests/relocated.rs:{line}']))

            # A committed rename that later shrinks below Git's rename
            # threshold still credits the base-side name the new file declares.
            command[-1] = git('rev-parse', 'HEAD').strip()
            git('mv', 'server/src/legacy.rs', 'server/src/renamed.rs')
            git('commit', '-qm', 'rename')
            legacy = root / 'server/src/renamed.rs'
            self.assertEqual(findings(header + moved, '// rest\n'), (0, []))


class SyncMergeScope(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.email', 'fixture@example.test')
        self.git('config', 'user.name', 'fixture')
        (self.root / 'lib.rs').write_text('fn production() {}\n')
        self.base = self.commit()
        self.git('branch', 'worker')

    def git(self, *args):
        return subprocess.check_output(['git', '-C', str(self.root), *args], text=True).strip()

    def commit(self):
        self.git('add', '.')
        self.git('commit', '-qm', 'fixture')
        return self.git('rev-parse', 'HEAD')

    def sync_upstream(self):
        self.git('switch', '-q', 'main')
        (self.root / 'upstream.rs').write_text('#[test] fn upstream() { assert_eq!(UPSTREAM, 3); }\n')
        upstream = self.commit()
        self.git('update-ref', 'refs/remotes/origin/main', upstream)
        self.git('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
        self.git('switch', '-q', 'worker')
        self.git('merge', '-q', '--no-ff', 'origin/main', '-m', 'sync upstream')

    def run_guard(self):
        return subprocess.run(['python3', str(Path(shape.__file__).resolve()),
                               '--changed-since', self.base], cwd=self.root,
                              capture_output=True, text=True)

    def test_sync_merge_does_not_lint_upstream_only_files(self):
        self.sync_upstream()
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_sync_merge_keeps_task_changes_before_and_after_sync_in_scope(self):
        self.git('switch', '-q', 'worker')
        (self.root / 'own.rs').write_text('#[test] fn own() { assert_eq!(OWN, 3); }\n')
        self.commit()
        self.sync_upstream()
        # A tracked working edit remains in scope alongside pre-sync commits.
        (self.root / 'lib.rs').write_text('#[test] fn pending() { assert_eq!(PENDING, 3); }\n')
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn('own.rs:1:', result.stdout)
        self.assertIn('lib.rs:1:', result.stdout)
        self.assertNotIn('upstream.rs:', result.stdout)
        # Once the lane is released, trunk CI still checks its full diff.
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        released = self.run_guard()
        self.assertEqual(released.returncode, 1, released.stdout)
        self.assertIn('own.rs:1:', released.stdout)
        self.assertIn('upstream.rs:1:', released.stdout)


if __name__ == '__main__':
    unittest.main()
