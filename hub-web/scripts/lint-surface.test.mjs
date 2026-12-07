import { test } from 'node:test';
import assert from 'node:assert/strict';
import { EXCEPTIONS, check, literals } from './lint-surface.mjs';
import { readdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const src = fileURLToPath(new URL('../src', import.meta.url));
const sheet = (css) => literals([resolve(src, 'x.css')], () => css);

// One bad declaration and its tokenised fix for every kind of literal a theme cannot reach.
const RULES = [
  ['type-size', 'a { font-size: 14px; }', 'a { font-size: var(--fs-base); }'],
  ['type-size', 'a { line-height: 20px; }', 'a { line-height: var(--line-ui); }'],
  ['type-size', 'a { font-size: 14pt; }', 'a { font-size: var(--fs-base); }'],
  ['type-size', 'a { font-size: large; }', 'a { font-size: var(--fs-base); }'],
  ['type-size', 'a { font: var(--weight-medium) x-small/1.2 var(--font-ui); }', 'a { font: var(--weight-medium) var(--fs-meta)/1.2 var(--font-ui); }'],
  ['type-size', 'a { font: var(--weight-medium) 13px/1.2 var(--font-ui); }', 'a { font: var(--weight-medium) var(--fs-meta)/1.2 var(--font-ui); }'],
  ['font-family', 'a { font-family: Georgia, serif; }', 'a { font-family: var(--font-display); }'],
  ['font-weight', 'a { font-weight: 700; }', 'a { font-weight: var(--weight-semibold); }'],
  ['font-shorthand', 'a { font: var(--weight-medium) var(--fs-base)/1.3 "Inter"; }', 'a { font: var(--weight-medium) var(--fs-base)/1.3 var(--font-mono); }'],
  ['font-shorthand', 'a { font: 500 var(--fs-base)/1.3 var(--font-ui); }', 'a { font: var(--weight-medium) var(--fs-base)/1.3 var(--font-ui); }'],
  ['tracking', 'a { letter-spacing: 2px; }', 'a { letter-spacing: var(--tracking-label); }'],
  ['spacing', 'a { padding: 0 12px; }', 'a { padding: 0 var(--space-3); }'],
  ['spacing', 'a { gap: 6px; }', 'a { gap: calc(6 * var(--space-unit)); }'],
  ['border-width', 'a { border: 2px var(--line-style) red; }', 'a { border: var(--line-width) var(--line-style) red; }'],
  ['border-width', 'a { outline: 3px solid red; }', 'a { outline: var(--focus-ring-width) solid red; }'],
  ['border-style', 'a { border: var(--line-width) solid red; }', 'a { border: var(--line-width) var(--line-style) red; }'],
  ['animation-time', 'a { animation: fade 300ms ease; }', 'a { animation: fade var(--motion-reveal) ease; }'],
];

test('each literal fires its rule and the tokenised fix stays quiet', () => {
  for (const [rule, bad, good] of RULES) {
    assert.deepEqual(sheet(bad).map((found) => found.rule), [rule], `${rule} fires: ${bad}`);
    assert.deepEqual(sheet(good), [], `${rule} accepts: ${good}`);
  }
});

test('a 1px hairline offset and a custom property definition are not literals', () => {
  assert.deepEqual(sheet('a { margin-top: -1px; padding: 1px; --space-x: 9px; }'), []);
});

test('a new literal fails, a stale exception fails, a matching count passes', () => {
  const found = sheet('a { padding: 0 12px; }');
  const covered = [{ file: 'x.css', rule: 'spacing', count: 1, reason: 'test' }];
  assert.deepEqual(check(found, covered), []);
  assert.match(check(found, [])[0], /x\.css:1 spacing/);
  assert.match(check([], covered)[0], /1 allowed, 0 found/);
  assert.match(check(found, [{ ...covered[0], count: 2 }])[0], /2 allowed, 1 found/);
});

test('the shipped stylesheets carry only the named exceptions', () => {
  const files = readdirSync(src).filter((name) => name.endsWith('.css') && !['tokens.css', 'fonts.css'].includes(name)).map((name) => resolve(src, name));
  assert.deepEqual(check(literals(files), EXCEPTIONS), []);
});
