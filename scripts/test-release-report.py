#!/usr/bin/env python3
"""Behavioral checks for the portable release renderer: python3 scripts/test-release-report.py."""
import contextlib
import importlib.util
import io
import re
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location('release_renderer', ROOT / 'cas-cli/src/builtins/skills/cas-release-report/scripts/render.py')
renderer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(renderer)
# `cas deliverable brand` runs this resolver; reports wear what it returns.
BRAND_SPEC = importlib.util.spec_from_file_location('deliverable_brand', ROOT / 'crates/cas-delivery/src/deliverable/assets/brand.py')
brand = importlib.util.module_from_spec(BRAND_SPEC)
BRAND_SPEC.loader.exec_module(brand)
DEFAULTS = ROOT / 'cas-cli/src/builtins/skills/design-spec/references/design-tokens.json'
EXEMPLAR = (ROOT / 'docs/release-reports/2026-09-08-v3.19.0.md').read_text()
BY_AREA = '''---
version: 9.99.1
date: 2026-10-16
areas: ["Sessions", "Tasks and merges"]
---

# Orchard v9.99.1

Published 16 October 2026 · 13:04 UTC

Typing no longer competes with cleanup.

## Change map

3 changes shipped: 2 in Sessions and 1 in Tasks and merges.

One dot is one change listed in the v9.99.1 CHANGELOG. Dots count changes, not their size or importance.

| Area | Changes | What changed |
| --- | ---: | --- |
| Sessions | 2 | Typing during cleanup; Peer ownership board |
| Tasks and merges | 1 | Loaded-proof receipts |
| Total | 3 | 2 areas |

Source: CHANGELOG.

## Release at a glance

| Measure | Value | Definition |
| --- | ---: | --- |
| Changes shipped | 3 | 1 added, 2 fixed |
| GitHub issues closed | 2 | Closed from PR #1 opening to 15 min after merge |

No manual interventions.

## What you can do now

### Sessions

#### Typing during cleanup

Was: typing could stall.

Now: it does not.

## Under the hood

No developer changes.

## Fixes ledger

| Issue | Title | Closed | Area |
| --- | --- | --- | --- |
| [#1215](https://example.org/issues/1215) | Peer report | 2026-10-16T13:03:40Z | Sessions |
| [#1222](https://example.org/issues/1222) | Receipts | 2026-10-16T13:03:41Z | Tasks and merges |

## Install

Use the release archive.

## Evidence and scope

Source: release assets.
'''


class ReleaseRendererTests(unittest.TestCase):
    def test_exemplar_accounts_for_every_closure_and_change(self):
        output = renderer.render(EXEMPLAR, project_root=ROOT)
        self.assertEqual(output.count('data-issue="'), 21)
        self.assertEqual(output.count('<article class="change">'), 36)
        self.assertIn('data-total="21"', output)
        self.assertIn('break-before:auto', output)
        self.assertNotIn('break-before:page', output)
        self.assertNotIn('{{', output)
        # The renderer holds no brand: `cas deliverable` fills these markers.
        self.assertEqual(output.count('/*cas:brand*/'), 1)
        self.assertEqual(output.count('<!--cas:brand-mark-->'), 1)
        # This repo's brand-guide/ wins and inherits its brand from the root DESIGN.md: hub
        # variables behind the report roles, Commander's faces and mark inlined, no self-alias.
        found = brand.resolve(ROOT, defaults=DEFAULTS)
        css = found['css']
        receipt = found['receipt']
        self.assertEqual((receipt['source'], receipt['design']['path'], receipt['design']['found_by']),
                         ('design-md-css', 'brand-guide/DESIGN.md', 'brand-guide'))
        self.assertEqual(receipt['guide']['path'], 'brand-guide/README.md')
        self.assertEqual(receipt['tokens']['from'], 'DESIGN.md')
        self.assertEqual(receipt['mark']['path'], 'hub-web/public/favicon.svg')
        self.assertIn('--verdict:var(--color-verdict)', css)
        self.assertEqual(css.count('url("data:font/woff2;base64,'), 2)
        self.assertIn('font-family: Inter;', css)
        self.assertIn('font-family: "JetBrains Mono";', css)
        self.assertTrue(found['mark_uri'].startswith('data:image/svg+xml;base64,'))
        self.assertNotIn('--ink:var(--ink)', css)
        # Print is the light set without the beforeprint hook: dark blocks are screen-only.
        self.assertIn('@media screen and (prefers-color-scheme: dark)', css)
        self.assertNotRegex(css, r'@media\s*\(\s*prefers-color-scheme\s*:\s*dark')

    def test_publication_over_budget_row_survives_html_rendering(self):
        source = EXEMPLAR.replace("| Green to published |",
            "| Tag to published | 15m 8s — over budget (10m 0s budget) | First tag workflow to publication |\n| Green to published |")
        output = renderer.render(source, project_root=ROOT)
        self.assertIn("15m 8s — over budget (10m 0s budget)", output)
        self.assertIn("Tag to published", output)

    def test_intervention_count_and_unknown_survive_html_rendering(self):
        for value in ("8", "0", "unavailable"):
            source = EXEMPLAR.replace("| Green to published |",
                f"| Manual interventions | {value} | Distinct rescued stages plus recorded hand fixes |\n| Green to published |")
            output = renderer.render(source, project_root=ROOT)
            self.assertIn(f'<span class="stat-value">{value}</span><span class="stat-label">Manual interventions</span>', output)
            self.assertIn("Manual interventions", output)

    def test_different_project_and_partial_tokens(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'design-tokens.json').write_text('{"color":{"light":{"verdict":{"$value":"#123456"}}}}')
            output = renderer.render(EXEMPLAR.replace('Cassy', 'Orchard').replace('v3.19.0', 'v9.99.1'), project_root=root)
            self.assertIn('Orchard v9.99.1', output)
            self.assertNotIn('Cassy', output)
            css = brand.resolve(root, defaults=DEFAULTS)['css']
            self.assertIn('--verdict:#123456', css)
            self.assertIn('--bg:#F7F4EE', css)
            # A DESIGN.md source that would reach the network falls back, with a warning.
            (root / 'DESIGN.md').write_text('---\nsource: [tokens.css]\nmaps:\n  bg: "--paper"\n---\n')
            for remote in ('--art:url(https://example.org/a.png)', '}@import "https://example.org/t.css";:root{'):
                (root / 'tokens.css').write_text(':root{--paper:#fff;' + remote + '}')
                with self.subTest(remote=remote):
                    found = brand.resolve(root, defaults=DEFAULTS)
                    self.assertIn('--verdict:#123456', found['css'])
                    self.assertNotIn('example.org/a.png', found['css'])
                    self.assertTrue(found['receipt']['warnings'])

    def test_bad_totals_and_duplicate_issues_fail(self):
        for source in (EXEMPLAR.replace('| Total | 21 |', '| Total | 22 |'),
                       EXEMPLAR.replace('#705, #746', '#705, #705'),
                       EXEMPLAR.replace('| Factory | 4 |', '| Factory | 3 |')):
            with self.subTest(source=source[:30]), self.assertRaises(ValueError):
                renderer.render(source)

    def test_ledger_disagreement_fails(self):
        source = EXEMPLAR.replace('[#705]', '[#99999]')
        self.assertNotEqual(source, EXEMPLAR)
        with self.assertRaises(ValueError):
            renderer.render(source)

    def test_unsafe_links_and_html_are_not_executable(self):
        with self.assertRaises(ValueError):
            renderer.inline('[open](javascript:alert)')
        self.assertEqual(renderer.inline('<script>'), '&lt;script&gt;')
        self.assertEqual(renderer.inline('[safe](https://example.org/?a=1&b=2)'),
                         '<a href="https://example.org/?a=1&amp;b=2">safe</a>')
        # cas-1a83: `cas release report` writes Evidence URLs as autolinks.
        self.assertEqual(renderer.inline('PR: <https://example.org/pull/9?a=1&b=2>.'),
                         'PR: <a href="https://example.org/pull/9?a=1&amp;b=2">'
                         'https://example.org/pull/9?a=1&amp;b=2</a>.')
        self.assertEqual(renderer.inline('<javascript:alert(1)>'), '&lt;javascript:alert(1)&gt;')

    def test_section_loss_fails(self):
        with self.assertRaises(ValueError):
            renderer.render(EXEMPLAR.replace('## Evidence and scope', '## Missing'))

    def test_empty_release_has_no_invented_closures(self):
        source = '''# Orchard v9.99.1

Published today

Installation is simpler.

## Change map

Install improved without issue closures.

Dots count closed issues, not impact.

| Surface | Issues closed | Issue numbers |
| --- | ---: | --- |
| Install | 0 | No listed issue |
| Total | 0 | No closures |

Source: release assets.

## Release at a glance

| Measure | Value | Definition |
| --- | ---: | --- |
| Issues | 0 | Verified closures |

No latency evidence available.

## What you can do now

No user changes.

## Under the hood

No developer changes.

## Fixes ledger

| Issue | Title |
| --- | --- |

## Install

Use the release archive.

## Evidence and scope

Source: release assets.
'''
        output = renderer.render(source)
        self.assertIn('data-total="0"', output)
        self.assertNotIn('data-issue="', output)
        self.assertNotIn('data-surface="Install"', output)
        self.assertIn('No user changes.', output)

    def test_changes_by_area_lead_page_one_with_issues_secondary(self):
        output = renderer.render(BY_AREA)
        hero = output[output.index('data-section="hero"'):output.index('data-section="glance"')]
        self.assertEqual(hero.count('data-change="'), 3)
        self.assertIn('data-area="Sessions" data-count="2"', hero)
        self.assertIn('<title>Typing during cleanup</title>', hero)
        self.assertNotIn('data-issue="', hero)
        glance = output[output.index('data-section="glance"'):output.index('data-section="users"')]
        self.assertLess(glance.index('id="map-data"'), glance.index('class="stats"'))

        # Later reconciliation belongs in prose, outside the counted table.
        source = BY_AREA.replace(
            '| [#1215](https://example.org/issues/1215) | Peer report | 2026-10-16T13:03:40Z | Sessions |\n'
            '| [#1222](https://example.org/issues/1222) | Receipts | 2026-10-16T13:03:41Z | Tasks and merges |',
            '\nLater reconciliation: [#1215](https://example.org/issues/1215) closed after the counting window.')
        source = source.replace('| GitHub issues closed | 2 |', '| GitHub issues closed | 0 |')
        output = renderer.render(source)
        hero = output[output.index('data-section="hero"'):output.index('data-section="glance"')]
        self.assertEqual(hero.count('data-change="'), 3)
        self.assertIn('data-total="3"', hero)
        self.assertNotIn('data-issue="', output)
        self.assertIn('closed after the counting window.', output)

    def test_eight_changes_draw_on_one_row(self):
        titles = '; '.join(f'Change {n}' for n in range(1, 9))
        source = BY_AREA.replace('| Sessions | 2 | Typing during cleanup; Peer ownership board |',
                                 f'| Sessions | 8 | {titles} |').replace('| Total | 3 |', '| Total | 9 |')
        output = renderer.render(source)
        group = output[output.index('data-area="Sessions"'):output.index('data-area="Tasks and merges"')]
        self.assertEqual(len(set(re.findall(r'<circle cx="\d+" cy="(\d+)"', group))), 1)

    def test_change_with_before_and_after_captures_shows_the_pair(self):
        with tempfile.TemporaryDirectory() as tmp:
            for side in ('before', 'after'):
                (Path(tmp) / f'{side}.png').write_bytes(b'\x89PNG\r\n\x1a\n' + side.encode())
            source = BY_AREA.replace('Now: it does not.\n', 'Now: it does not.\n\nBefore: before.png\n\nAfter: after.png\n')
            output = renderer.render(source, project_root=Path(tmp))
        card = output[output.index('<article class="change"><h4>Typing during cleanup'):]
        card = card[:card.index('</article>')]
        self.assertEqual(re.findall(r'<img src="data:image/png;base64,[^"]+" alt="(\w+): Typing during cleanup"', card), ['Before', 'After'])

    def test_change_without_a_real_pair_shows_no_captures(self):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / 'after.png').write_bytes(b'\x89PNG\r\n\x1a\nafter')
            for lone in ('Now: it does not.\n', 'Now: it does not.\n\nAfter: after.png\n'):
                warning = io.StringIO()
                with self.subTest(lone=lone), contextlib.redirect_stderr(warning):
                    output = renderer.render(BY_AREA.replace('Now: it does not.\n', lone), project_root=Path(tmp))
                    self.assertNotIn('class="captures"', output)
                    self.assertNotIn('<img src="data:image/png', output)
                    self.assertEqual('After:' in lone, 'needs both Before: and After:' in warning.getvalue())

    def test_changes_by_area_rejects_zero_rows_miscounts_and_repeated_issues(self):
        row = '| Sessions | 2 | Typing during cleanup; Peer ownership board |'
        for name, bad in {
            'zero-change row': BY_AREA.replace(row, row + '\n| Commander | 0 | Nothing |'),
            'miscount': BY_AREA.replace('| Sessions | 2 |', '| Sessions | 3 |'),
            'repeated ledger issue': BY_AREA.replace('[#1222]', '[#1215]'),
        }.items():
            with self.subTest(name), self.assertRaises(ValueError):
                renderer.render(bad)

    def test_brand_guide_precedence_inheritance_and_adoption(self):
        import subprocess

        def git(root, *args):
            subprocess.run(
                ['git', '-C', str(root), '-c', 'user.name=t', '-c', 'user.email=t@example.org', *args],
                check=True, capture_output=True, text=True,
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / '.cas').mkdir()
            (root / '.cas/config.toml').write_text('[project]\ncanonical_id = "cedar-ops"\n')
            (root / 'styles').mkdir()
            (root / 'styles/tokens.css').write_text(
                ':root{--p-bg:#faf9f6;--p-surface:#ffffff;--p-ink:#1d2428;--p-muted:#5c6870;'
                '--p-line:#dde3e6;--p-accent:#336699;--font-body:"BodyBase",sans-serif;}\n'
            )
            (root / 'DESIGN.md').write_text(
                '---\nname: Cedar Ops\nsource:\n  - styles/tokens.css\nmaps:\n'
                '  bg: "--p-bg"\n  surface: "--p-surface"\n  ink: "--p-ink"\n'
                '  ink-muted: "--p-muted"\n  line: "--p-line"\n  verdict: "--p-accent"\n---\n'
            )
            (root / 'brand-guide').mkdir()
            (root / 'brand-guide/README.md').write_text('# Cedar Ops Brand Guide\n\nDocument rules.\n')
            (root / 'brand-guide/mark.svg').write_text('<svg xmlns="http://www.w3.org/2000/svg"><circle r="4"/></svg>')
            (root / 'brand-guide/DESIGN.md').write_text(
                '---\nname: Cedar Ops Documents\ninherits: ../DESIGN.md\nbrand-mark: brand-guide/mark.svg\n'
                'colors:\n  verdict: "#1a4d2e"\ntypography:\n  display: { fontFamily: Newsreader }\n---\n'
            )
            (root / 'docs/sow').mkdir(parents=True)
            (root / 'docs/sow/DELIVERY.md').write_text(
                '# SOW Delivery\n\n## Brand\n\n| Key | Value |\n| --- | --- |\n'
                '| `design_md` | `DESIGN.md` |\n| `logo` | `brand-guide/mark.svg` |\n'
            )
            git(root, 'init', '-q')
            git(root, 'add', '.')
            git(root, 'commit', '-q', '-m', 'guide')

            found = brand.resolve(root, defaults=DEFAULTS, audience='customer',
                                  required=('bg', 'surface', 'surface-hero', 'ink', 'line', 'verdict', 'evidence'))
            receipt = found['receipt']
            self.assertEqual(receipt['findings'], [], receipt)
            self.assertEqual(receipt['project'], 'cedar-ops')
            self.assertEqual(receipt['guide']['path'], 'brand-guide/README.md')
            self.assertTrue(receipt['guide']['revision'])
            self.assertEqual(receipt['design']['path'], 'brand-guide/DESIGN.md')
            self.assertEqual(receipt['design']['found_by'], 'brand-guide')
            self.assertEqual(receipt['design']['inherits'][0]['path'], 'DESIGN.md')
            self.assertEqual(receipt['mark']['path'], 'brand-guide/mark.svg')
            self.assertIn('--verdict:#1a4d2e', found['css'])
            self.assertIn('--font-display:Newsreader,', found['css'])
            # Inherited body stack is preserved when brand-guide/DESIGN.md overrides display only.
            self.assertNotIn('--font-body:Newsreader', found['css'])

            # A guide naming an unusable mark refuses and names the file, though the parent's mark is
            # valid or PROFILE.md's is unreadable; a guide that omits brand-mark inherits the parent's.
            parent, guide_md = root / 'DESIGN.md', root / 'brand-guide/DESIGN.md'
            guided = guide_md.read_text()
            unmarked = parent.read_text()
            marked = unmarked.replace('name: Cedar Ops\n', 'name: Cedar Ops\nbrand-mark: old.svg\n')
            (root / 'old.svg').write_text('<svg xmlns="http://www.w3.org/2000/svg"/>')
            (root / 'brand-guide/empty.svg').write_bytes(b'')
            (root / 'docs/deliverables').mkdir()
            (root / 'docs/deliverables/PROFILE.md').write_text('---\nmark: brand-guide/locked.svg\n---\n')
            (root / 'brand-guide/mark.gif').write_bytes(b'GIF89a')
            (root / 'brand-guide/locked.svg').write_text('<svg/>')
            (root / 'brand-guide/locked.svg').chmod(0)
            for name, parent_text in (('gone.svg', marked), ('mark.gif', marked), ('locked.svg', marked),
                                      ('empty.svg', marked), ('gone.svg', unmarked)):
                parent.write_text(parent_text)
                guide_md.write_text(guided.replace('brand-guide/mark.svg', f'brand-guide/{name}'))
                refused = brand.resolve(root, defaults=DEFAULTS, audience='customer')
                self.assertEqual([f['code'] for f in refused['receipt']['findings']], ['brand-mark-unusable'], name)
                self.assertIn(f'brand-guide/{name}', refused['receipt']['findings'][0]['message'])
                self.assertIsNone(refused['css'])
                self.assertIsNone(refused['mark_uri'])
            parent.write_text(marked)
            guide_md.write_text(guided.replace('brand-mark: brand-guide/mark.svg\n', ''))
            inherited = brand.resolve(root, defaults=DEFAULTS, audience='customer')['receipt']
            self.assertEqual((inherited['findings'], inherited['mark']['path']), ([], 'old.svg'))

        # Guide README without brand-guide/DESIGN.md uses project DESIGN.md + DELIVERY.md logo.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'brand-guide').mkdir()
            (root / 'brand-guide/README.md').write_text('# Guide Rules\n')
            (root / 'apps/web').mkdir(parents=True)
            (root / 'apps/web/DESIGN.md').write_text(
                '---\nname: WebApp\ncolors:\n  bg: "#f8fafc"\n  surface: "#ffffff"\n'
                '  ink: "#0f172a"\n  ink-muted: "#475569"\n  line: "#cbd5e1"\n  verdict: "#0284c7"\n---\n'
            )
            (root / 'assets').mkdir()
            (root / 'assets/logo.svg').write_text('<svg xmlns="http://www.w3.org/2000/svg"/>')
            (root / 'docs/sow').mkdir(parents=True)
            (root / 'docs/sow/DELIVERY.md').write_text(
                '## Brand\n\n| Key | Value |\n| --- | --- |\n'
                '| `design_md` | `apps/web/DESIGN.md` |\n| `logo` | `assets/logo.svg` |\n'
            )
            found = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertEqual(found['receipt']['findings'], [], found['receipt'])
            self.assertEqual(found['receipt']['guide']['path'], 'brand-guide/README.md')
            self.assertEqual(found['receipt']['design']['path'], 'apps/web/DESIGN.md')
            self.assertEqual(found['receipt']['mark']['path'], 'assets/logo.svg')

            # With no DESIGN.md mark, an empty or missing PROFILE.md mark or DELIVERY.md logo warns by
            # name and never becomes an empty image; a valid lower logo still wins.
            (root / 'assets/empty.svg').write_bytes(b'')
            (root / 'docs/deliverables').mkdir()
            profile_md, delivery_md = root / 'docs/deliverables/PROFILE.md', root / 'docs/sow/DELIVERY.md'
            delivery_text = delivery_md.read_text()
            for mark, logo, wins in (('empty', 'logo', 'logo'), ('gone', 'logo', 'logo'), ('logo', 'logo', 'logo'),
                                     ('none', 'empty', None), ('none', 'gone', None), ('empty', 'empty', None)):
                with self.subTest(mark=mark, logo=logo):
                    profile_md.write_text('---\nmark: ' + (mark if mark == 'none' else f'assets/{mark}.svg') + '\n---\n')
                    delivery_md.write_text(delivery_text.replace('assets/logo.svg', f'assets/{logo}.svg'))
                    legacy = brand.resolve(root, defaults=DEFAULTS, audience='customer')
                    receipt = legacy['receipt']
                    self.assertEqual(receipt['findings'], [])
                    self.assertEqual(receipt['mark'] and receipt['mark']['path'], wins and f'assets/{wins}.svg')
                    self.assertEqual(bool(legacy['mark_uri']), bool(wins))
                    for owner, name in (('PROFILE.md names mark', mark), ('DELIVERY.md names logo', logo)):
                        named = [w for w in receipt['warnings'] if f'{owner} assets/{name}.svg' in w]
                        self.assertEqual(len(named), int(name in ('empty', 'gone')), receipt['warnings'])

        # External --brand-guide suite paired with a real source checkout resolves portable
        # relative assets and `inherits: ../DESIGN.md`, and checks optional `project:` identity.
        with tempfile.TemporaryDirectory() as repo_tmp, tempfile.TemporaryDirectory() as suite_tmp:
            repo, suite = Path(repo_tmp), Path(suite_tmp) / 'brand-guide'
            (repo / '.cas').mkdir()
            (repo / '.cas/config.toml').write_text('[project]\ncanonical_id = "cobalt-ledger"\n')
            (repo / 'DESIGN.md').write_text(
                '---\nname: Cobalt\ncolors:\n  bg: "#f4f7fb"\n  surface: "#ffffff"\n'
                '  ink: "#102a43"\n  ink-muted: "#486581"\n  line: "#d9e2ec"\n  verdict: "#334e68"\n---\n'
            )
            suite.mkdir()
            (suite / 'README.md').write_text('# Cobalt Brand Guide\n')
            (suite / 'mark.svg').write_text('<svg xmlns="http://www.w3.org/2000/svg"><rect width="8" height="8"/></svg>')
            (suite / 'DESIGN.md').write_text(
                '---\nname: Cobalt Documents\nproject: cobalt-ledger\ninherits: ../DESIGN.md\n'
                'brand-mark: brand-guide/mark.svg\ncolors:\n  verdict: "#0b5fff"\n---\n'
            )
            ext = brand.resolve(repo, defaults=DEFAULTS, audience='customer', brand_guide=suite)
            self.assertEqual(ext['receipt']['findings'], [], ext['receipt'])
            self.assertEqual(ext['receipt']['project'], 'cobalt-ledger')
            self.assertEqual(ext['receipt']['guide']['found_by'], 'explicit')
            self.assertTrue(ext['receipt']['guide']['digest'].startswith('sha256:'))
            self.assertTrue(ext['receipt']['design']['digest'].startswith('sha256:'))
            first_digest = ext['receipt']['design']['digest']
            self.assertEqual(ext['receipt']['design']['inherits'][0]['path'], 'DESIGN.md')
            self.assertIn('--verdict:#0b5fff', ext['css'])
            self.assertIn('--bg:#f4f7fb', ext['css'])
            self.assertTrue(ext['mark_uri'].startswith('data:image/svg+xml;base64,'))

            # Modifying an external suite DESIGN.md changes its recorded content digest.
            (suite / 'DESIGN.md').write_text(
                '---\nname: Cobalt Documents\nproject: cobalt-ledger\ninherits: ../DESIGN.md\n'
                'brand-mark: brand-guide/mark.svg\ncolors:\n  verdict: "#0948cc"\n---\n'
            )
            ext2 = brand.resolve(repo, defaults=DEFAULTS, audience='customer', brand_guide=suite)
            self.assertNotEqual(ext2['receipt']['design']['digest'], first_digest)

            (suite / 'DESIGN.md').write_text(
                '---\nname: Wrong\nproject: other-app\ncolors:\n  bg: "#fff"\n  surface: "#fff"\n'
                '  ink: "#111"\n  ink-muted: "#555"\n  line: "#ddd"\n  verdict: "#0b5fff"\n---\n'
            )
            mismatch = brand.resolve(repo, defaults=DEFAULTS, audience='customer', brand_guide=suite)
            self.assertIsNone(mismatch['css'])
            self.assertEqual(mismatch['receipt']['findings'][0]['code'], 'brand-guide-project-mismatch')

    def test_brand_conflicts_invalid_guide_and_tokens_override(self):
        import json
        import subprocess

        complete_tokens = json.dumps({
            'color': {
                'light': {
                    'bg': {'$value': '#fafbfc'},
                    'surface': {'$value': '#ffffff'},
                    'ink': {'$value': '#102a43'},
                    'ink-muted': {'$value': '#486581'},
                    'line': {'$value': '#d9e2ec'},
                    'verdict': {'$value': '#123456'},
                }
            }
        })
        partial_tokens = '{"color":{"light":{"verdict":{"$value":"#123456"}}}}'

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Without a guide, complete explicit --tokens works for customer with zero Petrastella bleed.
            full_tok = root / 'complete.json'
            full_tok.write_text(complete_tokens)
            unguided_tok = brand.resolve(root, defaults=DEFAULTS, tokens=full_tok, audience='customer')
            self.assertEqual(unguided_tok['receipt']['findings'], [], unguided_tok['receipt'])
            self.assertEqual(unguided_tok['receipt']['source'], 'tokens')
            self.assertIn('--verdict:#123456', unguided_tok['css'])
            self.assertIn('color-scheme:light', unguided_tok['css'])
            self.assertNotIn('#F7F4EE', unguided_tok['css'])
            self.assertNotIn('Iowan Old Style', unguided_tok['css'])
            self.assertNotIn('prefers-color-scheme:dark', unguided_tok['css'])

            # Partial --tokens with no brand refuses customer and never emits Petrastella defaults.
            override = root / 'override.json'
            override.write_text(partial_tokens)
            partial_cust = brand.resolve(root, defaults=DEFAULTS, tokens=override, audience='customer')
            self.assertIsNone(partial_cust['css'])
            self.assertIsNone(partial_cust['receipt']['source'])
            self.assertEqual(partial_cust['receipt']['findings'][0]['code'], 'brand-roles-unresolved')

            # Partial color.dark in customer --tokens is also refused (no half-applied dark scheme).
            partial_dark = root / 'partial-dark.json'
            partial_dark_doc = json.loads(complete_tokens)
            partial_dark_doc['color']['dark'] = {'bg': {'$value': '#111111'}}
            partial_dark.write_text(json.dumps(partial_dark_doc))
            pd_res = brand.resolve(root, defaults=DEFAULTS, tokens=partial_dark, audience='customer')
            self.assertIsNone(pd_res['css'])
            self.assertEqual(pd_res['receipt']['findings'][0]['code'], 'brand-roles-unresolved')

            # Empty brand-guide/ directory is invalid, and also counts as guide-managed for --tokens.
            (root / 'brand-guide').mkdir()
            cust = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertIsNone(cust['css'])
            self.assertIsNone(cust['receipt']['source'])
            self.assertEqual(cust['receipt']['findings'][0]['code'], 'brand-guide-invalid')
            internal = brand.resolve(root, defaults=DEFAULTS, audience='internal')
            self.assertEqual(internal['receipt']['source'], 'defaults')
            self.assertTrue(any('brand-guide/' in w for w in internal['receipt']['warnings']))

            (root / 'brand-guide/README.md').write_text('   \n')
            bad_guide_tok = brand.resolve(root, defaults=DEFAULTS, tokens=override, audience='customer')
            self.assertIsNone(bad_guide_tok['css'])
            codes = [f['code'] for f in bad_guide_tok['receipt']['findings']]
            self.assertIn('tokens-override-guide', codes)
            self.assertIn('brand-guide-invalid', codes)

            # Incomplete value-key guide refuses customer with brand-roles-unresolved.
            (root / 'brand-guide/README.md').write_text('# Guide\n')
            (root / 'brand-guide/DESIGN.md').write_text(
                '---\nname: IncompleteGuide\ncolors:\n  bg: "#ffffff"\n  ink: "#111111"\n  verdict: "#0055aa"\n---\n'
            )
            incomplete = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertIsNone(incomplete['css'])
            self.assertIsNone(incomplete['receipt']['source'])
            self.assertEqual(incomplete['receipt']['findings'][0]['code'], 'brand-roles-unresolved')
            for missing_role in ('--surface', '--surface-hero', '--line', '--evidence'):
                self.assertIn(missing_role, incomplete['receipt']['findings'][0]['message'])

            # Valid guide + standalone brand-guide/DESIGN.md with differing DELIVERY.md: guide wins + warns.
            complete_guide_md = (
                '---\nname: GuideOnly\ncolors:\n  bg: "#ffffff"\n  surface: "#f8fafc"\n'
                '  ink: "#111111"\n  ink-muted: "#4b5563"\n  line: "#d1d5db"\n  verdict: "#0055aa"\n---\n'
            )
            (root / 'brand-guide/DESIGN.md').write_text(complete_guide_md)
            (root / 'DESIGN.md').write_text(
                '---\nname: RootOnly\ncolors:\n  bg: "#fefefe"\n  surface: "#ffffff"\n'
                '  ink: "#222222"\n  ink-muted: "#555555"\n  line: "#dddddd"\n  verdict: "#aa5500"\n---\n'
            )
            (root / 'docs/sow').mkdir(parents=True)
            (root / 'docs/sow/DELIVERY.md').write_text(
                '## Brand\n\n| Key | Value |\n| --- | --- |\n| `design_md` | `DESIGN.md` |\n'
            )
            diff = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertEqual(diff['receipt']['findings'], [], diff['receipt'])
            self.assertEqual(diff['receipt']['design']['path'], 'brand-guide/DESIGN.md')
            self.assertIn('--verdict:#0055aa', diff['css'])
            self.assertTrue(any('differs from resolved brand-guide/DESIGN.md' in w for w in diff['receipt']['warnings']))

            # Missing inherits target refuses customer output.
            (root / 'docs/sow/DELIVERY.md').unlink()
            (root / 'brand-guide/DESIGN.md').write_text(
                '---\nname: BrokenInherit\ninherits: ../missing.md\n'
                'colors:\n  bg: "#ffffff"\n  surface: "#f8fafc"\n  ink: "#111111"\n'
                '  ink-muted: "#4b5563"\n  line: "#d1d5db"\n  verdict: "#0055aa"\n---\n'
            )
            missing_inh = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertIsNone(missing_inh['css'])
            self.assertEqual(missing_inh['receipt']['findings'][0]['code'], 'inherits-missing')

            # Explicit --tokens override refused on guide-managed customer, warns on internal.
            (root / 'brand-guide/DESIGN.md').write_text(complete_guide_md)
            cust_tok = brand.resolve(root, defaults=DEFAULTS, tokens=override, audience='customer')
            self.assertIsNone(cust_tok['css'])
            self.assertIsNone(cust_tok['receipt']['source'])
            self.assertEqual(cust_tok['receipt']['findings'][0]['code'], 'tokens-override-guide')
            self.assertEqual(cust_tok['receipt']['guide']['path'], 'brand-guide/README.md')
            int_tok = brand.resolve(root, defaults=DEFAULTS, tokens=override, audience='internal')
            self.assertEqual(int_tok['receipt']['source'], 'tokens')
            self.assertEqual(int_tok['receipt']['guide']['path'], 'brand-guide/README.md')
            self.assertTrue(any('--tokens overrides' in w for w in int_tok['receipt']['warnings']))

            # Missing .css source in guide refuses customer instead of silently wearing parent brand.
            (root / 'brand-guide/DESIGN.md').write_text(
                '---\nname: MissingCssGuide\ninherits: ../DESIGN.md\nsource: [missing.css]\n'
                'maps:\n  bg: "--g-bg"\n  surface: "--g-surface"\n  ink: "--g-ink"\n'
                '  ink-muted: "--g-muted"\n  line: "--g-line"\n  verdict: "--g-verdict"\n---\n'
            )
            miss_css = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertIsNone(miss_css['css'])
            self.assertEqual(miss_css['receipt']['findings'][0]['code'], 'css-source-missing')
            miss_css_int = brand.resolve(root, defaults=DEFAULTS, audience='internal')
            self.assertTrue(any('missing.css' in w for w in miss_css_int['receipt']['warnings']))

        # Light color overrides over inherited CSS strip the parent's dark scheme and lock color-scheme:light;
        # typography-only overrides preserve the parent's dark scheme.
        with tempfile.TemporaryDirectory() as suite_tmp:
            suite = Path(suite_tmp) / 'brand-guide'
            suite.mkdir()
            (suite / 'README.md').write_text('# Cassy Document Guide\n')
            (suite / 'DESIGN.md').write_text(
                '---\nname: Cassy Docs\ninherits: ../DESIGN.md\n'
                'colors:\n  verdict: "#1a4d2e"\n  ink: "#1a1f24"\n---\n'
            )
            colored = brand.resolve(ROOT, defaults=DEFAULTS, audience='customer', brand_guide=suite)
            self.assertEqual(colored['receipt']['findings'], [], colored['receipt'])
            self.assertIn('--verdict:#1a4d2e', colored['css'])
            self.assertIn('--ink:#1a1f24', colored['css'])
            self.assertIn('color-scheme:light', colored['css'])
            no_comments = re.sub(r'/\*.*?\*/', '', colored['css'], flags=re.S)
            self.assertNotRegex(no_comments, r'prefers-color-scheme\s*:\s*dark')

            (suite / 'DESIGN.md').write_text(
                '---\nname: Cassy Docs\ninherits: ../DESIGN.md\n'
                'typography:\n  display: { fontFamily: Newsreader }\n---\n'
            )
            type_only = brand.resolve(ROOT, defaults=DEFAULTS, audience='customer', brand_guide=suite)
            self.assertEqual(type_only['receipt']['findings'], [], type_only['receipt'])
            self.assertIn('@media screen and (prefers-color-scheme: dark)', type_only['css'])

        # Repo-local `inherits: ../DESIGN.md` resolves inside target repo and never escapes above repo root.
        with tempfile.TemporaryDirectory() as outer_tmp:
            outer = Path(outer_tmp)
            (outer / 'DESIGN.md').write_text(
                '---\nname: OutsideDecoy\ncolors:\n  bg: "#990099"\n  surface: "#990099"\n'
                '  ink: "#111111"\n  ink-muted: "#555555"\n  line: "#cccccc"\n  verdict: "#990099"\n---\n'
            )
            repo = outer / 'target-app'
            (repo / 'brand-guide').mkdir(parents=True)
            (repo / 'brand-guide/README.md').write_text('# Target Guide\n')
            (repo / 'brand-guide/DESIGN.md').write_text(
                '---\nname: Target Docs\ninherits: ../DESIGN.md\ncolors:\n  verdict: "#0a6640"\n---\n'
            )
            # Without repo/DESIGN.md, must NOT inherit outer/DESIGN.md.
            escaped = brand.resolve(repo, defaults=DEFAULTS, audience='customer')
            self.assertIsNone(escaped['css'])
            self.assertEqual(escaped['receipt']['findings'][0]['code'], 'inherits-missing')
            # With repo/DESIGN.md present, inherits target-app/DESIGN.md, never outer/DESIGN.md.
            (repo / 'DESIGN.md').write_text(
                '---\nname: Target App\ncolors:\n  bg: "#f5f7fa"\n  surface: "#ffffff"\n'
                '  ink: "#1a202c"\n  ink-muted: "#4a5568"\n  line: "#cbd5e0"\n  verdict: "#2b6cb0"\n---\n'
            )
            inside = brand.resolve(repo, defaults=DEFAULTS, audience='customer')
            self.assertEqual(inside['receipt']['findings'], [], inside['receipt'])
            self.assertEqual(inside['receipt']['design']['inherits'][0]['path'], 'DESIGN.md')
            self.assertIn('--bg:#f5f7fa', inside['css'])
            self.assertNotIn('#990099', inside['css'])

            # Clean vs dirty in-git design file sets dirty flag accurately.
            subprocess.run(['git', '-C', str(repo), 'init', '-q'], check=True)
            subprocess.run(['git', '-C', str(repo), 'add', '.'], check=True)
            subprocess.run(['git', '-C', str(repo), '-c', 'user.name=t', '-c', 'user.email=t@t',
                            'commit', '-q', '-m', 'init'], check=True)
            clean_res = brand.resolve(repo, defaults=DEFAULTS, audience='customer')
            self.assertFalse(clean_res['receipt']['design']['dirty'])
            self.assertTrue(clean_res['receipt']['design']['revision'])
            (repo / 'brand-guide/DESIGN.md').write_text(
                '---\nname: Target Docs\ninherits: ../DESIGN.md\ncolors:\n  verdict: "#0f7a4d"\n---\n'
            )
            dirty_res = brand.resolve(repo, defaults=DEFAULTS, audience='customer')
            self.assertTrue(dirty_res['receipt']['design']['dirty'])
            self.assertNotEqual(dirty_res['receipt']['design']['digest'], clean_res['receipt']['design']['digest'])

        # Target lacking canonical_id warns on declared external project and never adopts external suite name.
        with tempfile.TemporaryDirectory() as repo_tmp, tempfile.TemporaryDirectory() as suite_tmp:
            repo = Path(repo_tmp) / 'goaldone'
            repo.mkdir()
            suite = Path(suite_tmp) / 'pantheon-suite'
            suite.mkdir()
            (suite / 'README.md').write_text('# Pantheon Guide\n')
            (suite / 'DESIGN.md').write_text(
                '---\nname: Pantheon\nproject: pantheon\ncolors:\n  bg: "#f9f8f6"\n  surface: "#ffffff"\n'
                '  ink: "#1c1917"\n  ink-muted: "#57534e"\n  line: "#d6d3d1"\n  verdict: "#b45309"\n---\n'
            )
            unverified = brand.resolve(repo, defaults=DEFAULTS, audience='customer', brand_guide=suite)
            self.assertEqual(unverified['receipt']['findings'], [], unverified['receipt'])
            self.assertEqual(unverified['receipt']['project'], 'goaldone')
            self.assertTrue(
                any("declares project 'pantheon'" in w and 'canonical_id' in w for w in unverified['receipt']['warnings']),
                unverified['receipt']['warnings'],
            )

    def test_light_palette_overrides_backing_values_and_rgb_arity(self):
        import json

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'styles').mkdir()
            (root / 'styles/tokens.css').write_text(
                ':root{--p-bg:#111318;--p-surface:#1b1f27;--p-ink:#f0f2f5;'
                '--p-muted:#9aa3b2;--p-line:#2d3440;--p-accent:#7aa7ff}\n'
                '@media not (prefers-color-scheme: dark){:root{'
                '--p-bg:#faf9f6;--p-surface:#ffffff;--p-ink:#1d2428;'
                '--p-muted:#5c6870;--p-line:#dde3e6;--p-accent:#336699}}\n'
                '@media (prefers-color-scheme: dark){:root{--p-bg:#0d0f14;--p-accent:#8ab4ff}}\n'
            )
            (root / 'DESIGN.md').write_text(
                '---\nname: NegatedDark\nsource:\n  - styles/tokens.css\nmaps:\n'
                '  bg: "--p-bg"\n  surface: "--p-surface"\n  ink: "--p-ink"\n'
                '  ink-muted: "--p-muted"\n  line: "--p-line"\n  verdict: "--p-accent"\n---\n'
            )
            (root / 'brand-guide').mkdir()
            (root / 'brand-guide/README.md').write_text('# NegatedDark Brand Guide\n')
            (root / 'brand-guide/DESIGN.md').write_text(
                '---\nname: NegatedDark Docs\ninherits: ../DESIGN.md\n'
                'colors:\n  verdict: "#1a4d2e"\n---\n'
            )
            res = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertEqual(res['receipt']['findings'], [], res['receipt'])
            self.assertIn('--p-bg:#faf9f6', res['css'])
            self.assertIn('--p-surface:#ffffff', res['css'])
            self.assertIn('--verdict:#1a4d2e', res['css'])
            self.assertIn('color-scheme:light', res['css'])
            self.assertNotIn('#0d0f14', res['css'])
            self.assertNotRegex(re.sub(r'/\*.*?\*/', '', res['css'], flags=re.S), r'prefers-color-scheme\s*:\s*dark')

            (root / 'brand-guide/DESIGN.md').write_text(
                '---\nname: BadOverride\ninherits: ../DESIGN.md\n'
                'colors:\n  verdict: "rgb(12,34)"\n---\n'
            )
            bad_override = brand.resolve(root, defaults=DEFAULTS, audience='customer')
            self.assertIsNone(bad_override['css'])
            self.assertEqual(bad_override['receipt']['findings'][0]['code'], 'brand-roles-unresolved')
            self.assertIn('--verdict', bad_override['receipt']['findings'][0]['message'])

            (root / 'brand-guide/DESIGN.md').unlink()
            (root / 'brand-guide/README.md').unlink()
            (root / 'brand-guide').rmdir()
            for label, css_text in (
                ('missing-var', ':root{--p-bg:#faf9f6;--p-surface:#fff;--p-ink:#1d2428;--p-muted:#5c6870;--p-line:#dde3e6}'),
                ('dark-only', '@media (prefers-color-scheme: dark){:root{--p-bg:#111;--p-surface:#222;--p-ink:#eee;--p-muted:#aaa;--p-line:#333;--p-accent:#7af}}'),
                ('comment-and-nonroot', '/* --p-accent:#336699; */ .dark{--p-accent:#336699} :root{--p-bg:#faf9f6;--p-surface:#fff;--p-ink:#1d2428;--p-muted:#5c6870;--p-line:#dde3e6}'),
                ('cyclic-var', ':root{--p-bg:#faf9f6;--p-surface:#fff;--p-ink:#1d2428;--p-muted:#5c6870;--p-line:#dde3e6;--p-accent:var(--loop);--loop:var(--p-accent)}'),
                ('bad-rgb-arity', ':root{--p-bg:#faf9f6;--p-surface:#fff;--p-ink:#1d2428;--p-muted:#5c6870;--p-line:#dde3e6;--p-accent:rgb(12,34)}'),
            ):
                with self.subTest(case=label):
                    (root / 'styles/tokens.css').write_text(css_text)
                    unbacked = brand.resolve(root, defaults=DEFAULTS, audience='customer')
                    self.assertIsNone(unbacked['css'], label)
                    self.assertEqual(unbacked['receipt']['findings'][0]['code'], 'brand-roles-unresolved', label)

            for good_val in ('rgb(12, 34, 56)', 'rgba(35, 33, 36, 0.14)', 'rgb(100%, 50%, 0%)', 'rgb(20 16 10 / 0.18)'):
                with self.subTest(good_token=good_val):
                    tok_path = root / 'good-tokens.json'
                    tok_path.write_text(json.dumps({
                        'color': {'light': {
                            'bg': {'$value': '#fafbfc'}, 'surface': {'$value': '#ffffff'},
                            'ink': {'$value': '#102a43'}, 'ink-muted': {'$value': '#486581'},
                            'line': {'$value': '#d9e2ec'}, 'verdict': {'$value': good_val},
                        }}
                    }))
                    ok = brand.resolve(root, defaults=DEFAULTS, tokens=tok_path, audience='customer')
                    self.assertEqual(ok['receipt']['findings'], [], good_val)
                    self.assertIn(f'--verdict:{good_val}', ok['css'])

            for bad_val in ('rgb(12,34)', 'rgba(12, 34, 56)', 'rgb(12, 34, 56, 0.5)', 'rgba(1, 2, 3, 0.5, 1)', 'rgb(12 34 56 0.5)', 'rgb(12, 50%, 56)', 'rgb(256, 0, 0)'):
                with self.subTest(bad_token=bad_val):
                    tok_path = root / 'bad-tokens.json'
                    tok_path.write_text(json.dumps({
                        'color': {'light': {
                            'bg': {'$value': '#fafbfc'}, 'surface': {'$value': '#ffffff'},
                            'ink': {'$value': '#102a43'}, 'ink-muted': {'$value': '#486581'},
                            'line': {'$value': '#d9e2ec'}, 'verdict': {'$value': bad_val},
                        }}
                    }))
                    with self.assertRaises(ValueError):
                        brand.resolve(root, defaults=DEFAULTS, tokens=tok_path, audience='customer')
                    (root / 'DESIGN.md').write_text(
                        '---\nname: BadColorMd\ncolors:\n  bg: "#fafbfc"\n  surface: "#ffffff"\n'
                        f'  ink: "#102a43"\n  ink-muted: "#486581"\n  line: "#d9e2ec"\n  verdict: "{bad_val}"\n---\n'
                    )
                    bad_md = brand.resolve(root, defaults=DEFAULTS, audience='customer')
                    self.assertIsNone(bad_md['css'], bad_val)
                    self.assertEqual(bad_md['receipt']['findings'][0]['code'], 'brand-roles-unresolved', bad_val)



@unittest.skipUnless(importlib.util.find_spec('pymupdf'), 'check-pdf needs PyMuPDF')
class PdfCheckTests(unittest.TestCase):
    def test_empty_assets_header_requires_its_first_row_on_the_same_page(self):
        """A printable PDF may pass bounds while leaving a table header alone."""
        import pymupdf, subprocess, sys
        check = ROOT / 'crates/cas-delivery/src/deliverable/assets/check-pdf.py'

        with tempfile.TemporaryDirectory() as tmp:
            for orphaned in (True, False):
                pdf = pymupdf.open()
                first = pdf.new_page()
                first.insert_text((60, 80), 'Install')
                header_page = first if orphaned else pdf.new_page()
                header_page.insert_text((60, 730 if orphaned else 80), 'Release assets')
                header_page.insert_text((60, 750 if orphaned else 100), 'Asset       Digest       Size')
                row_page = pdf.new_page() if orphaned else header_page
                row_page.insert_text((60, 80 if orphaned else 120),
                                     'No published assets       unavailable       unavailable')
                path = Path(tmp) / 'report.pdf'
                pdf.save(path)
                result = subprocess.run([sys.executable, str(check), str(path), tmp],
                                        capture_output=True, text=True)
                if orphaned:
                    self.assertNotEqual(result.returncode, 0)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)

    def test_footer_only_last_page_is_refused(self):
        """GH #1305: a last page holding only the closing folio stays inside the
        bounds yet prints an empty sheet; check-pdf must refuse it."""
        import pymupdf, subprocess, sys
        check = ROOT / 'crates/cas-delivery/src/deliverable/assets/check-pdf.py'

        def run(last_page_body):
            with tempfile.TemporaryDirectory() as tmp:
                pdf = pymupdf.open()
                pdf.new_page().insert_text((60, 80), 'Evidence and scope')
                last = pdf.new_page()
                if last_page_body:
                    last.insert_text((60, 80), last_page_body)
                last.insert_text((60, 120), 'Cassy v9.99.1 / Release report   Markdown source · Print edition')
                last.insert_text((290, 820), '2 / 2')
                pdf.save(Path(tmp) / 'report.pdf')
                return subprocess.run([sys.executable, str(check), str(Path(tmp) / 'report.pdf'), tmp],
                                      capture_output=True, text=True)

        refused = run('')
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(run('Source: release assets.').returncode, 0)
        # The closing folio, not an evidence line that also names the source, is the anchor.
        self.assertEqual(run('Markdown source: the v9.99.1 CHANGELOG section.').returncode, 0)

    def test_local_file_links_are_refused_cas_692a(self):
        """cas-692a: a link into the generating checkout is dead for every reader."""
        import pymupdf, subprocess, sys
        check = ROOT / 'crates/cas-delivery/src/deliverable/assets/check-pdf.py'

        def run(link):
            with tempfile.TemporaryDirectory() as tmp:
                pdf = pymupdf.open()
                page = pdf.new_page()
                page.insert_text((60, 80), 'Evidence and scope. Markdown source')
                page.insert_link({'from': pymupdf.Rect(60, 70, 200, 85), **link})
                pdf.save(Path(tmp) / 'report.pdf')
                return subprocess.run([sys.executable, str(check), str(Path(tmp) / 'report.pdf'), tmp],
                                      capture_output=True, text=True)

        # Chromium prints a relative link as a launch link to the local file.
        launch = run({'kind': pymupdf.LINK_LAUNCH, 'file': '/home/x/.cas/worktrees/w/docs/release-reports/v9.99.1.md'})
        self.assertNotEqual(launch.returncode, 0)
        uri = run({'kind': pymupdf.LINK_URI, 'uri': 'file:///home/x/docs/release-reports/v9.99.1.pdf'})
        self.assertNotEqual(uri.returncode, 0)
        published = 'https://github.com/o/r/blob/main/docs/release-reports/v9.99.1.md'
        self.assertEqual(run({'kind': pymupdf.LINK_URI, 'uri': published}).returncode, 0)

if __name__ == '__main__':
    unittest.main()
