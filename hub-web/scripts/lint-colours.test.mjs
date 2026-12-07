import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import stylelint from 'stylelint';
import { EXCEPTIONS, checkTree, colourLiterals, retiredTokens, unthemedTokens } from './lint-colours.mjs';

const config = fileURLToPath(new URL('../.stylelintrc.json', import.meta.url));
const refusals = async (code, codeFilename) => (await stylelint.lint({ code, codeFilename, configFile: config })).results[0].warnings.map((warning) => warning.rule);

test('a raw colour in a string is refused; comments, entities and references are not colours', () => {
  const bad = ['const a = "#D97757";', 'const b = `<g stroke="#fff">${x}</g>`;', 'const c = `rgb(${r}, ${g}, ${b})`;', 'el.style.color = "oklch(0.6 0.1 20)";'];
  const good = ['// #fff0f0 in a comment', 'const a = "&#x27; and &#8230;";', 'const b = "cassy#910";', 'const c = "var(--color-action)";'];
  for (const text of bad) assert.equal(colourLiterals(text).length, 1, text);
  for (const text of good) assert.deepEqual(colourLiterals(text), [], text);
});

test('tokens.css may hold raw colours only for the roles, the needs-you rail and the shadow presets', () => {
  assert.deepEqual(unthemedTokens('  --light-ink2: #123456;\n  --dark-needs: #F4B740 !important;\n  --shadow-overlay: 0 16px 40px rgb(20 16 10 / 0.24);'), []);
  assert.deepEqual(unthemedTokens('  --brand: #123456;\n  --wash: rgb(1 2 3);').map((entry) => entry.name), ['--brand', '--wash']);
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
  const fewer = EXCEPTIONS.map((entry) => entry.file === 'provider-mark.ts' ? { ...entry, count: 2 } : entry);
  assert.match(checkTree(undefined, fewer).join('\n'), /provider-mark\.ts: 1 raw colours found, exception allows 2/);
  assert.match(checkTree(undefined, EXCEPTIONS.filter((entry) => entry.file !== 'provider-mark.ts')).join('\n'), /provider-mark\.ts:\d+: raw colour/);
});
