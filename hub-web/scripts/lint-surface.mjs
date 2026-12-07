#!/usr/bin/env node
// A component sets no literal shape, type, spacing or motion value that a theme
// cannot reach (hub-web/surface-tokens.json is the list of what a theme can turn).
// Every size is a multiple of a token's unit, every border draws with
// --line-width and --line-style, every face is a --font-* token. Radii, shadows
// and transitions are stylelint's (.stylelintrc.json).
import postcss from 'postcss';
import { readdirSync, readFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const src = fileURLToPath(new URL('../src', import.meta.url));
/** Generated, or the font files themselves. */
const SKIPPED = new Set(['tokens.css', 'fonts.css']);

/**
 * Deliberate exceptions: the exact count of `rule` allowed in `file`. A count that
 * differs either way fails, so a fixed site cannot leave room for a new one.
 */
export const EXCEPTIONS = [
  { file: 'styles.css', rule: 'type-size', count: 4, reason: 'sizes with a floor or ceiling the scale must not cross: the 16px floor that stops iOS zooming into an input, and the pairing code, which sizes itself from its box' },
  { file: 'styles.css', rule: 'border-width', count: 2, reason: 'a CSS triangle drawn with a border, and a colour swatch whose ring is part of the swatch; neither is a line' },
  { file: 'styles.css', rule: 'border-style', count: 2, reason: 'the same triangle and swatch' },
  { file: 'styles.css', rule: 'animation-time', count: 7, reason: 'decorative loops (pulse, shimmer, spin): the period is the rhythm, and reduced motion stops them' },
  { file: 'styles.css', rule: 'animation-time', count: 2, reason: 'one-shot arrival flourishes with their own timing (a state arriving, the crown settling)' },
  { file: 'release-firework.css', rule: 'animation-time', count: 1, reason: 'the release celebration runs on its own timeline' },
  { file: 'styles.css', rule: 'font-family', count: 2, reason: 'the emoji in text and the composer\'s emoji fallback name colour-emoji faces, which no theme face replaces' },
  { file: 'styles.css', rule: 'font-weight', count: 1, reason: 'the emoji picker button resets a weight it never had' },
];

const OUTSIDE_VARS = /var\((?:[^()]|\([^()]*\))*\)/g;
const LENGTH = /(?<![\w.#-])-?\d*\.?\d+(?:px|rem|pt|pc|cm|mm|in|Q)\b/g;
const SIZE_KEYWORD = /(?<![\w.#-])(?:x{1,2}-small|x{1,3}-large|small|medium|large)(?![\w-])/;
const TIME = /(?<![\w.-])(?=[\d.]*[1-9])(?:\d+\.?\d*|\.\d+)m?s\b/;
const FACE = /^(?:var\(--font-(?:ui|mono|display)\)|inherit|initial|unset)$/;
const WEIGHT = /^(?:var\(--weight-(?:regular|medium|semibold)\)|inherit|initial|unset)$/;
const lengths = (value) => value.replace(OUTSIDE_VARS, ' ').match(LENGTH) ?? [];
const sizeKeyword = (value) => SIZE_KEYWORD.test(value.replace(OUTSIDE_VARS, ' ').replace(/(["'])(?:(?!\1).)*\1/g, ' '));

/** Where a declaration is allowed, so a rule need not know about each property. */
const RULES = [
  { rule: 'type-size', hint: 'use var(--fs-*) or calc(N * var(--type-unit))', test: (prop, value) => /^(?:font|font-size|line-height)$/.test(prop) && (lengths(value).length > 0 || (/^font(?:-size)?$/.test(prop) && sizeKeyword(value))) },
  { rule: 'font-family', hint: 'use var(--font-ui), var(--font-mono) or var(--font-display)', test: (prop, value) => prop === 'font-family' && !FACE.test(value.trim()) },
  { rule: 'font-weight', hint: 'use var(--weight-regular), var(--weight-medium) or var(--weight-semibold)', test: (prop, value) => prop === 'font-weight' && !WEIGHT.test(value.trim()) },
  { rule: 'font-shorthand', hint: 'a face is var(--font-*) and a weight is var(--weight-*)', test: (prop, value) => prop === 'font' && !/^(?:inherit|initial|unset)$/.test(value.trim()) && (!/var\(--font-(?:ui|mono|display)\)\s*$/.test(value) || /(?<![\w.#-])(?:[1-9]00|bold|bolder|lighter)(?![\w.%-])/.test(value.replace(OUTSIDE_VARS, ' '))) },
  { rule: 'tracking', hint: 'use var(--tracking-label), or an em value', test: (prop, value) => prop === 'letter-spacing' && lengths(value).length > 0 },
  { rule: 'spacing', hint: 'use var(--space-*) or calc(N * var(--space-unit))', test: (prop, value) => /^(?:padding|margin|gap|row-gap|column-gap)(?:-|$)/.test(prop) && lengths(value).some((length) => !/^-?1px$/.test(length)) },
  { rule: 'border-width', hint: 'draw with var(--line-width), var(--state-rule-width) or var(--icon-stroke)', test: (prop, value) => /^(?:border|outline)(?:-(?:top|right|bottom|left|inline|block)(?:-(?:start|end))?)?(?:-width)?$/.test(prop) && lengths(value).length > 0 },
  { rule: 'border-style', hint: 'a border is drawn with var(--line-style)', test: (prop, value) => /^border(?:-(?:top|right|bottom|left|inline|block)(?:-(?:start|end))?)?(?:-style)?$/.test(prop) && !value.includes('var(--icon-stroke)') && /(?<![\w-])solid(?![\w-])/.test(value.replace(OUTSIDE_VARS, ' ')) },
  { rule: 'animation-time', hint: 'a one-shot reveal runs for var(--motion-reveal), a change of state for var(--motion-chrome)', test: (prop, value) => /^animation(?:-duration)?$/.test(prop) && TIME.test(value.replace(OUTSIDE_VARS, ' ')) },
];

const stylesheets = () => readdirSync(src).filter((name) => name.endsWith('.css') && !SKIPPED.has(name)).map((name) => resolve(src, name));

/** Every literal in `files` as { file, line, rule, text, hint }. */
export function literals(files, read = (file) => readFileSync(file, 'utf8')) {
  const found = [];
  for (const path of files) {
    postcss.parse(read(path), { from: path }).walkDecls((decl) => {
      if (decl.prop.startsWith('--')) return;
      for (const { rule, hint, test } of RULES) {
        if (test(decl.prop, decl.value)) found.push({ file: relative(src, path), line: decl.source.start.line, rule, text: `${decl.prop}: ${decl.value}`, hint });
      }
    });
  }
  return found;
}

/** The refusals: a literal no exception covers, and an exception its count no longer matches. */
export function check(found, exceptions = EXCEPTIONS) {
  const failures = [];
  const budget = new Map();
  for (const { file, rule, count } of exceptions) budget.set(`${file} ${rule}`, (budget.get(`${file} ${rule}`) ?? 0) + count);
  const seen = new Map();
  for (const item of found) seen.set(`${item.file} ${item.rule}`, [...(seen.get(`${item.file} ${item.rule}`) ?? []), item]);
  for (const [key, items] of seen) {
    const allowed = budget.get(key) ?? 0;
    if (items.length === allowed) continue;
    if (items.length < allowed) { failures.push(`${key}: ${allowed} allowed, ${items.length} found; lower the count in EXCEPTIONS`); continue; }
    for (const item of items.slice(allowed)) failures.push(`${item.file}:${item.line} ${item.rule}: ${item.text}\n    ${item.hint}; a theme cannot reach a literal`);
  }
  for (const [key, allowed] of budget) if (!seen.has(key)) failures.push(`${key}: ${allowed} allowed, 0 found; remove it from EXCEPTIONS`);
  return failures;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const failures = check(literals(stylesheets()));
  if (failures.length) {
    console.error(failures.join('\n'));
    process.exitCode = 1;
  }
}
