#!/usr/bin/env python3
"""Fast source-impact regressions; no browser, npm install or server required."""
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
SCRIPT = Path(os.environ.get('JOURNEYS_SELECTOR_SCRIPT', REPO / 'scripts/journeys-for-diff.py'))


class SelectionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.email', 'fixture@example.test')
        self.git('config', 'user.name', 'fixture')
        self.write('docs/qa/journeys.md', '# Catalog\n\n## hub-web\n\n- **Surface-wide:** `hub-web/dist/*`, `hub-web/src/main.ts`, `hub-web/src/styles.css`\n\n' + '\n'.join(self.entry(i, name) for i, name in [(1, 'reply'), (2, 'pair'), (3, 'fleet')]))
        for i, name in [(1, 'reply'), (2, 'pair'), (3, 'fleet')]:
            self.write(f'hub-web/e2e/{name}.journey.ts', f'import {{ test }} from "./fixture";\ntest("HUB-J{i} {name}", async () => {{ await journey.stage("Open", async () => {{}}); }});\n')
            self.write(f'hub-web/src/{name}.ts', f'export const {name} = `<div class="{name}-card">ready</div>`;\n')
        self.write('hub-web/e2e/fixture.ts', 'export const test = () => {};\n')
        self.write('hub-web/src/main.ts', 'import { reply } from "./reply";\nimport { fleet } from "./fleet";\nfunction renderReply() { return reply; }\nfunction renderFleet() { return fleet; }\n')
        self.write('hub-web/src/styles.css', 'body { margin: 0; }\n.reply-card { color: blue; }\n.fleet-card { color: green; }\n')
        self.write('hub-web/src/tokens.css', ':root { --ink: black; }\n')
        self.write('hub-web/package.json', json.dumps({'scripts': {'build': 'vite build'}, 'devDependencies': {'vitest': '1'}}))
        self.base = self.commit()

    def tearDown(self):
        self.temp.cleanup()

    def entry(self, i, name):
        return f'''### HUB-J{i} · {name}

- **Entry:** app
- **Goal:** {name}
- **Touches:** `hub-web/src/{name}.ts`
- **Suite:** `hub-web/e2e/{name}.journey.ts`
- **Gaps:** none

**Steps**
1. Open — see it
**Expected experience**
- visible
**Edge paths**
- denied
'''

    def write(self, path, text):
        p = self.root / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def git(self, *args):
        return subprocess.check_output(['git', '-C', str(self.root), *args], text=True).strip()

    def commit(self):
        self.git('add', '-A')
        self.git('commit', '-q', '-m', 'fixture')
        return self.git('rev-parse', 'HEAD')

    def run_selector(self, *args, head=None, base=None, check=True):
        env = dict(os.environ, CAS_JOURNEYS_ROOT=str(self.root))
        for key in ['CAS_JOURNEYS_HEAD', 'CAS_JOURNEYS_BASE']:
            env.pop(key, None)
        if head:
            env['CAS_JOURNEYS_HEAD'] = head
        if base:
            env['CAS_JOURNEYS_BASE'] = base
        r = subprocess.run(['python3', str(SCRIPT), *args], env=env, capture_output=True, text=True)
        if check:
            self.assertEqual(r.returncode, 0, r.stderr)
        return r

    def ids(self, *paths, head=None, base=None):
        result = self.run_selector('--paths', *paths, head=head, base=base)
        return {j['id'] for j in json.loads(result.stdout)['journeys']}

    def test_dist_never_selects_even_with_catalog_wide_glob(self):
        self.assertEqual(self.ids('hub-web/dist/app.css', 'hub-web/dist/app.js'), set())

    def test_transitive_source_and_cycle(self):
        self.write('hub-web/src/reply.ts', 'import { value } from "./nested"; export const reply = value;')
        self.write('hub-web/src/nested.ts', 'export { value } from "./leaf.js";')
        self.write('hub-web/src/leaf.ts', 'import "./nested"; export const value = 1;')
        self.assertEqual(self.ids('hub-web/src/leaf.ts'), {'HUB-J1'})

    def test_static_spec_fixture_import_graph(self):
        self.write('hub-web/e2e/fixture.ts', 'import "../src/transport"; export const test = () => {};')
        self.write('hub-web/src/transport.ts', 'export const transport = true;')
        self.assertEqual(self.ids('hub-web/src/transport.ts'), {'HUB-J1', 'HUB-J2', 'HUB-J3'})

    def test_supplemental_spec_titles_join_catalog_ids(self):
        self.write('hub-web/e2e/extra.journey.ts', 'import "../src/replay"; test("HUB-J1 extra", () => {});')
        self.write('hub-web/src/replay.ts', 'export const replay = true;')
        self.assertEqual(self.ids('hub-web/src/replay.ts'), {'HUB-J1'})

    def test_removed_import_still_selected_from_base(self):
        self.write('hub-web/src/reply.ts', 'import "./removed"; export const reply = true;')
        self.write('hub-web/src/removed.ts', 'export const removed = true;')
        base = self.commit()
        (self.root / 'hub-web/src/removed.ts').unlink()
        self.write('hub-web/src/reply.ts', 'export const reply = true;')
        head = self.commit()
        self.assertEqual(self.ids('hub-web/src/removed.ts', base=base, head=head), {'HUB-J1'})

    def test_component_css_and_conditional_rules_are_narrow(self):
        self.write('hub-web/src/styles.css', 'body { margin: 0; }\n.reply-card { color: red; }\n.fleet-card { color: green; }\n')
        self.assertEqual(self.ids('hub-web/src/styles.css', base=self.base), {'HUB-J1'})
        self.write('hub-web/src/styles.css', 'body { margin: 0; }\n.reply-card { color: blue; }\n.fleet-card { color: green; }\n@media(max-width:390px){.fleet-card{display:block;}}')
        self.assertEqual(self.ids('hub-web/src/styles.css', base=self.base), {'HUB-J3'})

    def test_css_base_and_tokens_are_surface_wide(self):
        self.write('hub-web/src/styles.css', 'body { margin: 1px; }\n.reply-card { color: blue; }\n.fleet-card { color: green; }\n')
        self.assertEqual(self.ids('hub-web/src/styles.css', base=self.base), {'HUB-J1', 'HUB-J2', 'HUB-J3'})
        self.assertEqual(self.ids('hub-web/src/tokens.css'), {'HUB-J1', 'HUB-J2', 'HUB-J3'})

    def test_unknown_css_fails_safe_with_reason(self):
        self.write('hub-web/src/styles.css', 'body { margin: 0; }\n.reply-card { color: blue; }\n.fleet-card { color: green; }\n.unknown{color:red}')
        result = json.loads(self.run_selector('--paths', 'hub-web/src/styles.css', base=self.base).stdout)
        self.assertEqual(len(result['journeys']), 3)
        self.assertTrue(all('unmapped-css' in j['reason'] for j in result['journeys']))

    def test_main_handler_and_import_hunks_are_narrow(self):
        self.write('hub-web/src/main.ts', 'import { reply } from "./reply";\nimport { fleet } from "./fleet";\nfunction renderReply() { return reply + "changed"; }\nfunction renderFleet() { return fleet; }\n')
        self.assertEqual(self.ids('hub-web/src/main.ts', base=self.base), {'HUB-J1'})
        self.write('hub-web/src/main.ts', 'import { reply as renderedReply } from "./reply";\nimport { fleet } from "./fleet";\nfunction renderReply() { return reply; }\nfunction renderFleet() { return fleet; }\n')
        self.assertEqual(self.ids('hub-web/src/main.ts', base=self.base), {'HUB-J1'})

    def test_extracted_rich_inspection_retains_its_journey_in_real_diff(self):
        catalog = self.root / 'docs/qa/journeys.md'
        catalog.write_text(catalog.read_text() + self.entry(22, 'rich'))
        self.write('hub-web/src/rich.ts', 'export const rich = `<figure class="rich-diagram"></figure><div class="rich-diff"></div>`;\n')
        self.write('hub-web/e2e/rich.journey.ts', 'test("HUB-J22 rich", async () => { await journey.stage("Open", async () => {}); });\n')
        usage = 'export function countUsage(action: string) { record(action); }\n'
        self.write('hub-web/src/usage.ts', usage)
        self.write('hub-web/src/reply.ts', 'import { countUsage } from "./usage"; export const reply = () => countUsage("reply");\n')
        imports = 'import { reply } from "./reply";\nimport { countUsage } from "./usage";\n'
        self.write('hub-web/src/main.ts', imports + 'function inspect(event) { if (event.target.closest(".rich-diagram, .rich-diff")) countUsage("rich-content.inspect"); }\n')
        base = self.commit()
        self.write('hub-web/src/usage.ts', usage + 'export function bindRichInspectionUsage(root) { root.querySelector(".pair-card" + suffix); root.addEventListener("click", event => { if (event.target.closest(".rich-diagram, .rich-diff")) countUsage("rich-content.inspect"); }); }\n')
        self.write('hub-web/src/main.ts', imports.replace('{ countUsage }', '{ bindRichInspectionUsage }') + 'bindRichInspectionUsage(app);\n')
        head = self.commit()
        result = json.loads(self.run_selector(base, head).stdout)
        self.assertEqual({j['id'] for j in result['journeys']}, {'HUB-J1', 'HUB-J22'})
        self.assertEqual(next(j['reason'] for j in result['journeys'] if j['id'] == 'HUB-J22'), 'dom-selectors:hub-web/src/usage.ts')

    def test_main_state_type_words_do_not_select_unrelated_handlers(self):
        self.write('hub-web/src/main.ts', 'import { reply } from "./reply";\nimport { fleet } from "./fleet";\nconst kept: Map<string, string> = new Map();\nfunction renderReply() { return reply + kept.size; }\nfunction renderFleet(label: string) { return fleet + label; }\n')
        base = self.commit()
        p = self.root / 'hub-web/src/main.ts'
        p.write_text(p.read_text().replace('Map<string, string>', 'Map<string, number>'))
        self.assertEqual(self.ids('hub-web/src/main.ts', base=base), {'HUB-J1'})

    def test_main_bootstrap_or_unattributed_is_wide(self):
        self.write('hub-web/src/main.ts', (self.root / 'hub-web/src/main.ts').read_text() + '\nwindow.addEventListener("load", () => {});\n')
        self.assertEqual(self.ids('hub-web/src/main.ts', base=self.base), {'HUB-J1', 'HUB-J2', 'HUB-J3'})

    def test_dev_dependencies_only_do_not_select(self):
        self.write('hub-web/package.json', json.dumps({'scripts': {'build': 'vite build'}, 'devDependencies': {'vitest': '1', 'fake-indexeddb': '6'}}))
        self.assertEqual(self.ids('hub-web/package.json', base=self.base), set())

    def test_dev_lock_classification_and_unknown_lock(self):
        old = {'lockfileVersion': 3, 'packages': {'': {'devDependencies': {'vitest': '1'}}, 'node_modules/vitest': {'version': '1', 'dev': True}}}
        self.write('hub-web/package-lock.json', json.dumps(old))
        base = self.commit()
        self.write('hub-web/package.json', json.dumps({'scripts': {'build': 'vite build'}, 'devDependencies': {'vitest': '1', 'fake-indexeddb': '6'}}))
        new = json.loads(json.dumps(old));new['packages']['']['devDependencies']['fake-indexeddb'] = '6';new['packages']['node_modules/fake-indexeddb'] = {'version': '6', 'dev': True}
        self.write('hub-web/package-lock.json', json.dumps(new))
        self.assertEqual(self.ids('hub-web/package-lock.json', base=base), set())
        new['packages']['node_modules/runtime'] = {'version': '1'}
        self.write('hub-web/package-lock.json', json.dumps(new))
        self.assertEqual(self.ids('hub-web/package-lock.json', base=base), {'HUB-J1', 'HUB-J2', 'HUB-J3'})

    def test_runtime_build_config_and_unknown_source_are_wide(self):
        self.write('hub-web/package.json', json.dumps({'scripts': {'build': 'vite build'}, 'dependencies': {'runtime': '1'}, 'devDependencies': {'vitest': '1'}}))
        for path in ['hub-web/package.json', 'hub-web/vite.config.ts', 'hub-web/tsconfig.json', 'hub-web/src/unmapped.ts']:
            self.assertEqual(self.ids(path, base=self.base), {'HUB-J1', 'HUB-J2', 'HUB-J3'})

        # An unmapped renderer remains unknown even when it queries owned UI.
        path = 'hub-web/src/orphan.ts'
        self.write(path, 'export const panel = `<section class="new-panel"></section>`; document.querySelector(".reply-card");\n')
        result = json.loads(self.run_selector('--paths', path, base=self.base).stdout)
        self.assertEqual({j['id'] for j in result['journeys']}, {'HUB-J1', 'HUB-J2', 'HUB-J3'})
        self.assertTrue(all(j['reason'] == f'surface-wide:unmapped-source:{path}' for j in result['journeys']))

    def test_explicit_head_ignores_working_tree_drift(self):
        self.write('hub-web/src/reply.ts', 'import "./leaf"; export const reply = true;')
        self.write('hub-web/src/leaf.ts', 'export const leaf = true;')
        head = self.commit()
        self.write('hub-web/src/reply.ts', 'export const reply = true;')
        self.assertEqual(self.ids('hub-web/src/leaf.ts', head=head), {'HUB-J1'})
        self.write('docs/qa/journeys.md', 'broken')
        self.assertEqual(self.run_selector('--check', head=head).returncode, 0)
        self.assertNotEqual(self.run_selector('--paths', 'hub-web/src/reply.ts', head='missing-sha', check=False).returncode, 0)

    def test_responsive_goals_real_diff_parses_regex_apostrophe(self):
        # Its own fixture: a regex literal holding an apostrophe, then quoted
        # code, so a parser that reads the apostrophe as a string opener misses
        # the edit (the copied real file lost this regex in cas-d8cd).
        path = 'hub-web/e2e/journeys/responsive-goals.ts'
        source = ("export async function phonePairLink(page, journey, token, earlier) {\n"
                  "  const label = /Machine's hub address/;\n"
                  "  return page.getByText(label).filter({ hasText: 'paired' });\n"
                  "}\n")
        self.write(path, source)
        spec = self.root / 'hub-web/e2e/reply.journey.ts'
        spec.write_text(spec.read_text() + '\nimport { phonePairLink } from "./journeys/responsive-goals";\nphonePairLink(page, journey, token, earlier);\n')
        base = self.commit()
        self.write(path, source.replace("/Machine's hub address/", "/Machine's address/"))
        head = self.commit()
        result = json.loads(self.run_selector(base, head).stdout)
        self.assertEqual({j['id'] for j in result['journeys']}, {'HUB-J1'})

    def test_regex_quotes_and_braces_do_not_hide_fixture_ownership(self):
        path = 'hub-web/e2e/fixture.ts'
        source = "export function replyOnly() { return /[}']+\\/[{]/.test(value); }\nexport function fleetOnly() { return value / 2 / 3; }\nexport function share() { return values[0]! / 2; }\n"
        self.write(path, source)
        spec = self.root / 'hub-web/e2e/reply.journey.ts'
        spec.write_text(spec.read_text() + 'replyOnly();')
        base = self.commit()
        self.write(path, source.replace('.test(value)', '.test(other)'))
        self.assertEqual(self.ids(path, base=base), {'HUB-J1'})

    def test_uncertain_fixture_parser_selects_all_with_reason(self):
        path = 'hub-web/e2e/fixture.ts'
        self.write(path, 'export function replyOnly() { return 1; }\n')
        base = self.commit()
        self.write(path, 'export function replyOnly() { return 2;\n')
        head = self.commit()
        for args, kwargs in [((base, head), {}), (('--paths', path), {'base': base, 'head': head})]:
            with self.subTest(args=args):
                result = json.loads(self.run_selector(*args, **kwargs).stdout)
                self.assertEqual({j['id'] for j in result['journeys']}, {'HUB-J1', 'HUB-J2', 'HUB-J3'})
                self.assertTrue(all('uncertain-source-parser' in j['reason'] for j in result['journeys']))

    def test_unterminated_regex_cannot_yield_empty_or_narrow_selection(self):
        path = 'hub-web/e2e/fixture.ts'
        self.write(path, 'export function replyOnly() { return /ready/.test(value); }\n')
        base = self.commit()
        self.write(path, 'export function replyOnly() { return /unterminated\n}\n')
        head = self.commit()
        for args, kwargs in [((base, head), {}), (('--paths', path), {'base': base, 'head': head}), (('--paths', path), {'head': head})]:
            with self.subTest(args=args, kwargs=kwargs):
                result = json.loads(self.run_selector(*args, **kwargs).stdout)
                self.assertEqual({j['id'] for j in result['journeys']}, {'HUB-J1', 'HUB-J2', 'HUB-J3'})
                self.assertTrue(all('uncertain-source-parser' in j['reason'] for j in result['journeys']))

    def test_shared_fixture_option_method_narrows_to_users(self):
        self.write('hub-web/e2e/fixture.ts', 'export class Double {\n private operation(route: unknown): void {\n const fleet = this.options.fleet;\n if (!fleet) return;\n fleet.count = 1;\n }\n}\n')
        spec = self.root / 'hub-web/e2e/fleet.journey.ts'
        spec.write_text(spec.read_text() + 'const settings = { fleet: true };')
        base = self.commit()
        p = self.root / 'hub-web/e2e/fixture.ts'
        p.write_text(p.read_text().replace('fleet.count = 1', 'fleet.count = 2'))
        self.assertEqual(self.ids('hub-web/e2e/fixture.ts', base=base), {'HUB-J3'})

    def test_shared_fixture_constructor_and_dispatch_stay_wide(self):
        self.write('hub-web/e2e/fixture.ts', 'export class Double {\n constructor() { this.ready = true; }\n handleSessionFrame() { this.ready = true; }\n}\n')
        base = self.commit()
        p = self.root / 'hub-web/e2e/fixture.ts'
        p.write_text(p.read_text().replace('this.ready = true', 'this.ready = false'))
        r = json.loads(self.run_selector('--paths', 'hub-web/e2e/fixture.ts', base=base).stdout)
        self.assertEqual(len(r['journeys']), 3)
        self.assertTrue(all('fixture-core' in j['reason'] for j in r['journeys']))

    def test_additive_dispatch_recorder_only_selects_observers(self):
        before = 'export class Double {\n handleSessionFrame(message: unknown) {\n this.ready = true;\n }\n}\n'
        self.write('hub-web/e2e/fixture.ts', before)
        spec = self.root / 'hub-web/e2e/reply.journey.ts'
        spec.write_text(spec.read_text() + 'expect(double.receipts).toHaveLength(1);')
        base = self.commit()
        after = before.replace(' handleSessionFrame', ' readonly receipts: unknown[] = [];\n handleSessionFrame').replace(' this.ready = true;', ' this.ready = true;\n if (message.Persisted) this.receipts.push({ id: Number(message.Persisted.id) });')
        self.write('hub-web/e2e/fixture.ts', after)
        self.assertEqual(self.ids('hub-web/e2e/fixture.ts', base=base), {'HUB-J1'})
        for unsafe in [after.replace('true;', 'false;'),
                       after.replace('Number(message.Persisted.id)', 'await observe(message)'),
                       after.replace('Number(message.Persisted.id)', 'observe(message)'),
                       after.replace('if (message.Persisted)', 'if (this.ready)'),
                       after.replace('this.receipts.push({ id: Number(message.Persisted.id) });', 'return;'),
                       after.replace('this.receipts.push', 'this.ready.push')]:
            with self.subTest(unsafe=unsafe):
                self.write('hub-web/e2e/fixture.ts', unsafe)
                self.assertEqual(self.ids('hub-web/e2e/fixture.ts', base=base), {'HUB-J1', 'HUB-J2', 'HUB-J3'})

    def test_shared_fixture_field_and_composition_provider(self):
        self.write('hub-web/e2e/fixture.ts', 'export class Double {\n readonly receipts: unknown[] = [];\n}\n')
        p = self.root / 'hub-web/e2e/reply.journey.ts'
        p.write_text(p.read_text() + 'expect(double.receipts).toHaveLength(1);')
        base = self.commit()
        self.write('hub-web/e2e/fixture.ts', 'export class Double {\n readonly receipts: unknown[] = [1];\n}\n')
        self.assertEqual(self.ids('hub-web/e2e/fixture.ts', base=base), {'HUB-J1'})
        self.write('hub-web/src/provider.ts', 'export const progress = true;')
        self.write('hub-web/src/main.ts', 'import { fleet } from "./fleet";\nimport { progress } from "./provider";\nfunction renderFleet() { return fleet + progress; }')
        self.assertEqual(self.ids('hub-web/src/provider.ts'), {'HUB-J3'})

    def test_literal_dynamic_import(self):
        self.write('hub-web/src/reply.ts', 'export const reply = () => import("./leaf");')
        self.write('hub-web/src/leaf.ts', 'export const leaf = true;')
        self.assertEqual(self.ids('hub-web/src/leaf.ts'), {'HUB-J1'})

    def test_catalog_selects_changed_entries_and_preserves_global_fallback(self):
        path = 'docs/qa/journeys.md'
        catalog = (self.root / path).read_text()
        self.write(path, catalog + '\n' + self.entry(4, 'guide'))
        self.assertEqual(self.ids(path, base=self.base), {'HUB-J4'})
        self.assertEqual(self.ids(path), {'HUB-J1', 'HUB-J2', 'HUB-J3', 'HUB-J4'})
        prose = catalog.replace('### HUB-J2', 'An instruction for the reply journey.\n\n### HUB-J2')
        self.assertEqual(self.ids(path, head=self.base, base=self.base), set())
        self.write(path, prose)
        self.assertEqual(self.ids(path, base=self.base), {'HUB-J1'})
        for contents, expected in (
            (catalog.replace('`hub-web/dist/*`', '`hub-web/index.html`'), {'HUB-J1', 'HUB-J2', 'HUB-J3'}),
            (catalog.replace('## hub-web\n', '## hub-web\n- **Surface-wide:** `hub-web/index.html`\n'), {'HUB-J1', 'HUB-J2', 'HUB-J3'}),
            ('Revised preamble.\n' + catalog, {'HUB-J1', 'HUB-J2', 'HUB-J3'}),
            (catalog.replace(self.entry(2, 'pair'), ''), {'HUB-J1', 'HUB-J3'}),
        ):
            with self.subTest(contents=contents[:80]):
                self.write(path, contents)
                self.assertEqual(self.ids(path, base=self.base), expected)

    def test_lazy_panel_addition_retains_owners_and_release_readers(self):
        path = 'docs/qa/journeys.md'
        catalog = (self.root / path).read_text()
        self.write(path, catalog.replace('`hub-web/src/reply.ts`', '`hub-web/src/reply.ts`, `hub-web/src/connection.ts`, `hub-web/src/conversation-shell.ts`'))
        self.write('docs/qa/journeys.yaml', 'main_journeys: [HUB-J3, FACTORY-RELEASE]\n')
        self.write('hub-web/src/pair.ts', 'import "./connection"; import "./conversation-shell"; import "./usage";\n'
                   'export const existing = `<button id="new-session-toggle" data-palette-action="start">Start</button>`;')
        connection = 'class Connection {\n  ping() { return this.request("GET", "/ping"); }\n}\n'
        self.write('hub-web/src/connection.ts', connection)
        shell = 'export function render(model: Model) {\n  return `<header></header>`;\n}\n'
        self.write('hub-web/src/conversation-shell.ts', shell)
        usage = 'export const USAGE_ACTIONS = {\n  "pair.open": "HUB-J2",\n} as const;\n'
        self.write('hub-web/src/usage.ts', usage)
        main = (self.root / 'hub-web/src/main.ts').read_text() + 'function bindEvents() {\n  bindPair();\n}\n'
        self.write('hub-web/src/main.ts', main)
        base = self.commit()
        self.write(path, (self.root / path).read_text() + '\n' + self.entry(4, 'guide-panel'))
        self.write('hub-web/e2e/guide-panel.journey.ts', 'test("HUB-J4 open Guide", () => {});')
        self.write('hub-web/src/guide-panel.ts', 'import "./guide-panel.css";\nimport { guide } from "./guide-model";\nexport const markup = `<div class="guide-sheet">${guide}</div>`;')
        self.write('hub-web/src/guide-model.ts', 'export const guide = "Guide";\nexport type Guide = object;')
        self.write('hub-web/src/guide-panel.css', '.guide-sheet > li + li { color: green; }')
        self.write('hub-web/src/connection.ts', 'import type { Guide } from "./guide-model";\n' + connection[:-2] +
                   '\n  async guide(): Promise<Guide> {\n    return this.request("GET", "/guide");\n  }\n}\n')
        self.write('hub-web/src/conversation-shell.ts', 'const GUIDE_BUTTON = \'<button id="guide-toggle">Guide</button>\';\n' +
                   shell.replace('</header>', '${model.paired ? GUIDE_BUTTON : ""}</header>'))
        self.write('hub-web/src/usage.ts', usage.replace('} as const;', '  "guide.open": "HUB-J4",\n} as const;'))
        self.write('hub-web/src/main.ts', main.replace('function bindEvents()', '''let guideSheet: Promise<import("./guide-panel").GuideSheet> | undefined;
function openGuide(): void {
  guideSheet ??= import("./guide-panel").then(({ GuideSheet }) => new GuideSheet(() => connection.guide()));
}
function bindEvents()''').replace('  bindPair();', '''  bindPair();
  const button = document.querySelector<HTMLButtonElement>("#guide-toggle");
  if (button) button.onclick = openGuide;'''))
        head = self.commit()
        result = self.run_selector(base, head)
        self.assertEqual({j['id'] for j in json.loads(result.stdout)['journeys']}, {'HUB-J1', 'HUB-J3', 'HUB-J4'}, result.stdout)
        self.assertEqual(self.ids('hub-web/src/guide-model.ts', base=base, head=head), {'HUB-J4'})
        self.assertEqual(self.ids('hub-web/src/connection.ts', base=base, head=head), {'HUB-J4'})
        all_ids = {'HUB-J1', 'HUB-J2', 'HUB-J3', 'HUB-J4'}
        main_path = 'hub-web/src/main.ts'
        guide_main = (self.root / main_path).read_text()
        for selector in ('#app #new-session-toggle', '#new-session-toggle', "[data-palette-action='start']", '[data-projects', '#missing'):
            with self.subTest(selector=selector):
                contents = guide_main.replace('#guide-toggle', selector)
                if selector.startswith('[data-palette-action='):
                    contents = contents.replace('document.querySelector', 'palette.querySelector')
                self.write(main_path, contents)
                self.assertEqual(self.ids(main_path, base=base), all_ids)
        self.write(main_path, guide_main)
        css = 'hub-web/src/guide-panel.css'
        component = (self.root / css).read_text()
        for selector in ('body', '#new-session-toggle', '.guide-sheet + #new-session-toggle', 'button:not(.guide-sheet)'):
            with self.subTest(selector=selector):
                self.write(css, component + f'\n{selector} {{ display: none; }}')
                self.assertEqual(self.ids(css, base=base), all_ids)
        self.write(css, component + '\n#new-session-toggle { display: none; }')
        self.assertEqual(self.ids(css, base=head), all_ids)

    def test_split_hub_handlers_retain_server_journeys(self):
        catalog = 'docs/qa/journeys.md'
        self.write(catalog, (REPO / catalog).read_text())
        for path in ('server.rs', 'server/launch.rs', 'server/device_auth.rs', 'server/operations.rs'):
            with self.subTest(path=path):
                self.assertEqual(self.ids('crates/cas-hub/src/' + path),
                                 {'HUB-J13', 'HUB-J14', 'HUB-J27', 'HUB-J29'})

    def test_factory_adapters_select_their_commander_journeys_in_isolation(self):
        catalog = 'docs/qa/journeys.md'
        self.write(catalog, (REPO / catalog).read_text())
        for path, expected in [
            ('cas-cli/src/ui/factory/relay_token.rs', 'HUB-J27'),
            ('crates/cas-factory-ops/src/agent_model.rs', 'HUB-J26'),
            ('cas-cli/src/ops/factory_ops_host.rs', 'HUB-J26'),
            ('cas-cli/src/ops/hooks_adapter.rs', 'HUB-J26'),
        ]:
            with self.subTest(path=path):
                self.assertIn(expected, self.ids(path))

    def test_non_hub_delivery_reads_no_hub_web_source(self):
        # cas-d78a: a Rust-only close spent 30-50 s building a hub-web import graph it never used.
        trace = self.root / 'git.trace'
        with mock.patch.dict(os.environ, {'GIT_TRACE': str(trace)}):
            self.assertEqual(self.ids('cas-cli/src/lib.rs', 'scripts/release.sh', head=self.base), set())
        self.assertNotIn(':hub-web/', trace.read_text())

    def test_property_names_do_not_create_function_call_edges(self):
        self.write('hub-web/src/main.ts', 'import { reply } from "./reply";\nimport { fleet } from "./fleet";\nfunction action() { return reply; }\nfunction signature() { return fleet.confirm.action; }\nfunction renderFleet() { return signature(); }\n')
        base = self.commit()
        p = self.root / 'hub-web/src/main.ts'
        p.write_text(p.read_text().replace('return signature();', 'return signature() + 1;'))
        self.assertEqual(self.ids('hub-web/src/main.ts', base=base), {'HUB-J3'})

    def test_empty_catalog_and_invalid_revision_refuse_selection(self):
        self.write('docs/qa/journeys.md', 'broken')
        self.assertNotEqual(self.run_selector('--all', check=False).returncode, 0)
        self.assertNotEqual(self.run_selector('--paths', 'README.md', check=False).returncode, 0)
        self.assertEqual(self.run_selector('--check', check=False).returncode, 1)

    def test_check_still_detects_catalog_drift(self):
        self.write('hub-web/e2e/reply.journey.ts', 'test("HUB-J1 reply", () => {});')
        result = self.run_selector('--check', check=False)
        self.assertEqual(result.returncode, 1)


if __name__ == '__main__':
    unittest.main()
