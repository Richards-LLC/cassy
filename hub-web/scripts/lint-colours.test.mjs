import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import stylelint from 'stylelint';
import { EXCEPTIONS, FIXED_USES, checkTree, colourLiterals, fixedTokens, fixedUses, retiredTokens, unthemedTokens } from './lint-colours.mjs';

const config = fileURLToPath(new URL('../.stylelintrc.json', import.meta.url));
const refusals = async (code, codeFilename) => (await stylelint.lint({ code, codeFilename, configFile: config })).results[0].warnings.map((warning) => warning.rule);

test('a raw colour in a string is refused; comments, entities and references are not colours', () => {
  const bad = ['const a = "#D97757";', 'const b = `<g stroke="#fff">${x}</g>`;', 'const c = `rgb(${r}, ${g}, ${b})`;', 'el.style.color = "oklch(0.6 0.1 20)";',
    'const d = `<rect fill="red"/>`;', 'const e = "color: Teal; margin: 0";', 'el.style.backgroundColor = "navy";', 'el.setAttribute("stroke", "gold");'];
  const good = ['// #fff0f0 in a comment', 'const a = "&#x27; and &#8230;";', 'const b = "cassy#910";', 'const c = "var(--color-action)";',
    'const d = `<path fill="currentColor" stroke="none"/>`;', 'const e = "color: var(--ink)";', 'const f = "the colour red is not set";', 'el.style.color = "var(--ink)";'];
  for (const text of bad) assert.equal(colourLiterals(text).length, 1, text);
  for (const text of good) assert.deepEqual(colourLiterals(text), [], text);
});

test('tokens.css may hold raw colours only for the roles, the needs-you rail and the shadow presets', () => {
  assert.deepEqual(unthemedTokens('  --light-ink2: #123456;\n  --dark-needs: #F4B740 !important;\n  --shadow-overlay: 0 16px 40px rgb(20 16 10 / 0.24);'), []);
  assert.deepEqual(unthemedTokens('  --brand: #123456;\n  --wash: rgb(1 2 3);\n  --light-brand: #abcdef;').map((entry) => entry.name), ['--brand', '--wash', '--light-brand']);
});

test('a token that traces back to a status role or a raw colour is fixed, and a derived one is themed', () => {
  const tokens = ':root {\n  --light-ink: #111111;\n  --light-ok: #00aa00;\n  --state-ok: var(--light-ok);\n  --ink: var(--light-ink);\n  --warn-text: color-mix(in srgb, var(--state-ok) 50%, var(--ink));\n  --mixed: color-mix(in oklab, var(--ink) 60%, var(--light-ink));\n  --rail: #123456;\n}';
  assert.deepEqual([...fixedTokens(tokens)].sort(), ['--light-ok', '--rail', '--state-ok', '--warn-text']);
  const fixed = fixedTokens(tokens);
  assert.deepEqual(fixedUses('.a { color: var(--state-ok); background: var(--ink); }\n/* var(--warn-text) */\n.b { border: 1px solid var(--warn-text); }', fixed), [{ line: 1, token: '--state-ok' }, { line: 3, token: '--warn-text' }]);
  assert.deepEqual(fixedUses('const a = `<i style="color:var(--state-ok)"></i>`;', fixed, 'view.ts'), [{ line: 1, token: '--state-ok' }]);
});

test('the accent tokens that ignored the theme stay retired', () => {
  assert.deepEqual(retiredTokens('.a { background: var(--accent); }\n.b { color: var(--accent-fg); }').map((entry) => entry.line), [1, 2]);
  assert.deepEqual(retiredTokens('.a { color: var(--accent-color); background: var(--color-action); }'), []);
});

test('a raw colour in a custom property is refused outside tokens.css and allowed inside it', async () => {
  const code = '.a { --spark: #f5a623; --edge: rgb(1 2 3); background: red; }';
  assert.deepEqual(await refusals(code, 'src/release-firework.css'), ['color-named', 'color-no-hex', 'function-disallowed-list']);
  assert.deepEqual(await refusals(':root { --light-ink: #123456; }', 'src/tokens.css'), []);
});

test('the tree holds, and an exception whose count drifts fails either way', () => {
  assert.deepEqual(checkTree(), []);
  assert.match(checkTree(undefined, EXCEPTIONS, FIXED_USES.filter((entry) => entry.file !== 'quality-panel.css')).join('\n'), /quality-panel\.css:\d+: --state-ok traces back to a colour no theme writes/);
  assert.match(checkTree(undefined, EXCEPTIONS, [...FIXED_USES, { file: 'code-frame.css', tokens: ['--state-ok'], reason: 'test' }]).join('\n'), /code-frame\.css: --state-ok is named in FIXED_USES .* no longer used there/);
  const fewer = EXCEPTIONS.map((entry) => entry.file === 'provider-mark.ts' ? { ...entry, count: 2 } : entry);
  assert.match(checkTree(undefined, fewer).join('\n'), /provider-mark\.ts: 1 raw colours found, exception allows 2/);
  assert.match(checkTree(undefined, EXCEPTIONS.filter((entry) => entry.file !== 'provider-mark.ts')).join('\n'), /provider-mark\.ts:\d+: raw colour/);
});
