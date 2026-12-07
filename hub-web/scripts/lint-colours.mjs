#!/usr/bin/env node
// A theme repaints Commander by writing the colour roles (theme-paint.ts ROLES). Every colour on screen has to
// come from one of them, or derive from one, or an agent's theme leaves it behind and can make it unreadable.
//   CSS: stylelint refuses hex, named and function colours in every declaration, custom properties included,
//        outside src/tokens.css (.stylelintrc.json: color-no-hex, color-named, function-disallowed-list).
//   Here: colour literals inside TypeScript strings, the raw colours tokens.css may carry, and tokens
//        that were retired because they painted outside the theme.
import ts from 'typescript';
import { readdirSync, readFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const src = resolve(root, 'src');

/** Colour literals a source file may keep: the exact count in `file`; a count that differs either way fails. */
export const EXCEPTIONS = [
  { file: 'provider-mark.ts', count: 1, reason: 'the Claude mark is a third-party brand colour' },
  { file: 'transcript-view.ts', count: 2, reason: 'terminal ANSI colours arrive with the transcript content, not from the interface' },
  { file: 'theme.ts', count: 7, reason: 'neutral shadow presets: the theme writes the whole value, never a colour of its own' },
  { file: 'theme-apply.ts', count: 7, reason: 'neutral shadow presets: the theme writes the whole value, never a colour of its own' },
  { file: 'cloud-brand.ts', count: 8, reason: 'lookup keys: the install icon\'s source colours, each swapped for a themed token before it paints' },
];

/** Custom properties tokens.css may set to a raw colour; everything else there derives from these. */
export const TOKEN_EXCEPTIONS = [
  { name: /^--(?:light|dark)-[a-z0-9-]+$/, reason: 'the colour roles: 30 a theme writes, and the status roles it cannot' },
  { name: /^--ask-rail-(?:fill|ink)$/, reason: 'the needs-you card rail, held outside every theme (generate-tokens.mjs)' },
  { name: /^--(?:overlay-backdrop|shadow-overlay)$/, reason: 'neutral shadow presets, which a theme replaces whole' },
];

/** Tokens that painted outside the theme and are gone; the replacement is named. */
export const RETIRED = [
  { token: /--accent(?:-fg|-soft)?(?![\w-])/, use: '--color-action, --color-on-action or --bg-active' },
];

const HEX = /(?<![\w&])#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{3,4})(?![\w-])/gi;
const FUNCTION = /\b(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch)\(/gi;
const LITERALS = [HEX, FUNCTION];
const colourCount = (text) => LITERALS.reduce((sum, pattern) => sum + (text.match(pattern)?.length ?? 0), 0);

/** The colour literals in each string of one TypeScript or JavaScript source, as `{ line, text }`. */
export function colourLiterals(text, file = 'source.ts') {
  const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true);
  const found = [];
  const visit = (node) => {
    const own = ts.isStringLiteralLike(node) || ts.isTemplateHead(node) || ts.isTemplateMiddle(node) || ts.isTemplateTail(node) ? node.text : undefined;
    const count = own === undefined ? 0 : colourCount(own);
    for (let at = 0; at < count; at += 1) found.push({ line: sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1, text: own });
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return found;
}

/** Raw colours that tokens.css sets on a custom property outside TOKEN_EXCEPTIONS, as `{ line, name }`. */
export function unthemedTokens(css, exceptions = TOKEN_EXCEPTIONS) {
  const found = [];
  css.split('\n').forEach((text, index) => {
    const declaration = text.match(/^\s*(--[\w-]+)\s*:\s*(.*)$/);
    if (declaration && colourCount(declaration[2]) > 0 && !exceptions.some((entry) => entry.name.test(declaration[1]))) found.push({ line: index + 1, name: declaration[1] });
  });
  return found;
}

/** Every use of a retired token in one source, as `{ line, use }`. */
export function retiredTokens(text) {
  return text.split('\n').flatMap((line, index) => RETIRED.filter((entry) => entry.token.test(line)).map((entry) => ({ line: index + 1, use: entry.use })));
}

function files(dir, pattern) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = resolve(dir, entry.name);
    if (entry.isDirectory()) return entry.name === 'node_modules' ? [] : files(path, pattern);
    return pattern.test(entry.name) ? [path] : [];
  });
}

/** Every refusal in the tree, plus any exception whose count has drifted. */
export function checkTree(base = root, exceptions = EXCEPTIONS) {
  const errors = [];
  const rel = (path) => relative(resolve(base, 'src'), path);
  const counts = new Map();
  for (const path of files(resolve(base, 'src'), /\.(?:ts|js)$/).filter((name) => !/\.(?:test|d)\.ts$/.test(name))) {
    const file = rel(path);
    const found = colourLiterals(readFileSync(path, 'utf8'), file);
    const entry = exceptions.find((item) => item.file === file);
    if (entry) counts.set(entry, found.length);
    else for (const { line, text } of found) errors.push(`${file}:${line}: raw colour in "${text.slice(0, 60)}"; take it from a theme token, or name an exception in scripts/lint-colours.mjs with its reason`);
  }
  for (const entry of exceptions) {
    const count = counts.get(entry) ?? 0;
    if (count !== entry.count) errors.push(`${entry.file}: ${count} raw colours found, exception allows ${entry.count} (${entry.reason}); update the exception`);
  }
  for (const { line, name } of unthemedTokens(readFileSync(resolve(base, 'src/tokens.css'), 'utf8'))) {
    errors.push(`src/tokens.css:${line}: ${name} is a raw colour no theme writes; derive it from a role, or name it in TOKEN_EXCEPTIONS with its reason`);
  }
  const retired = [...files(resolve(base, 'src'), /\.(?:css|ts|js)$/), ...files(resolve(base, 'e2e'), /\.(?:ts|mjs)$/)];
  for (const path of retired) {
    for (const { line, use } of retiredTokens(readFileSync(path, 'utf8'))) errors.push(`${relative(base, path)}:${line}: retired token painted outside the theme; use ${use}`);
  }
  return errors;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const errors = checkTree();
  if (errors.length) {
    console.error(errors.join('\n'));
    process.exitCode = 1;
  } else console.log('lint-colours: PASS (every painted colour comes from a theme token)');
}
