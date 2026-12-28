#!/usr/bin/env node
// A theme repaints Commander by writing the colour roles (theme-paint.ts ROLES). Every colour on screen has to
// come from one of them, or derive from one, or an agent's theme leaves it behind and can make it unreadable.
//   CSS: stylelint refuses hex, named and function colours in every declaration, custom properties included,
//        outside src/tokens.css (.stylelintrc.json: color-no-hex, color-named, function-disallowed-list).
//   Here: colour literals (hex, function and named) inside TypeScript strings, and named colours assigned to a colour
//        property or shorthand (color, background, border, outline, box-shadow), the raw colours tokens.css may
//        carry, every token that traces back to a fixed colour (a status role, the needs-you rail, a shadow
//        preset) and where it may paint, and tokens that were retired because they painted outside the theme.
import ts from 'typescript';
import { readdirSync, readFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const src = resolve(root, 'src');
const quoted = (text) => text.match(/"([^"]+)"/g).map((item) => item.slice(1, -1));
/** The colour roles a theme writes, read from the one list the engine uses (theme-paint.ts). */
export const WRITABLE_ROLES = quoted(readFileSync(resolve(src, 'theme-paint.ts'), 'utf8').match(/export const ROLES = \[([^\]]*)\]/)[1]);
/** The status roles no theme writes (generate-tokens.mjs STATUS): fixed by design, agent-themes.md section 4. */
export const STATUS_ROLES = ['needs', 'on-needs', 'needs-ink', 'needs-mark', 'ok', 'danger', 'idle'];

/** Colour literals a source file may keep: the exact count in `file`; a count that differs either way fails. */
export const EXCEPTIONS = [
  { file: 'provider-mark.ts', count: 1, reason: 'the Claude mark is a third-party brand colour' },
  { file: 'transcript-view.ts', count: 2, reason: 'terminal ANSI colours arrive with the transcript content, not from the interface' },
  { file: 'firework-paint.ts', count: 1, reason: 'the grey a spark falls back to when a show names a colour the page cannot resolve; the show\'s colours come from the theme' },
  { file: 'cloud-brand.ts', count: 8, reason: 'lookup keys: the install icon\'s source colours, each swapped for a themed token before it paints' },
];

/** Custom properties tokens.css may set to a raw colour; everything else there derives from these. */
export const TOKEN_EXCEPTIONS = [
  { name: new RegExp(`^--(?:light|dark)-(?:${[...WRITABLE_ROLES, ...STATUS_ROLES].join('|')})$`), reason: 'the colour roles: 30 a theme writes, and the status roles it cannot' },
  { name: /^--ask-rail-(?:fill|ink)$/, reason: 'the needs-you card rail, held outside every theme (generate-tokens.mjs)' },
  { name: /^--(?:overlay-backdrop|shadow-[\w-]+)$/, reason: 'neutral shadow presets (surface-tokens.json), which a theme replaces whole' },
];

/**
 * Where a token that traces back to something no theme writes (a status role, the needs-you rail, a shadow
 * preset) may paint: the files below, each with the tokens it uses and why. A decorative surface does not appear
 * here, so it takes its colour from a role. A token listed and no longer used fails too.
 */
export const FIXED_USES = [
  { file: 'accounts-panel.css', tokens: ['--state-warn', '--tint-warn', '--crit-bg'], reason: 'status: a profile that needs cleanup is warned, and Remove is critical' },
  { file: 'composer-uploads.css', tokens: ['--state-crit'], reason: 'status: a failed upload is critical' },
  { file: 'guide-panel.css', tokens: ['--state-warn', '--state-crit'], reason: 'status: drift between a project and its directory entry is warned, and a save the machine refused is critical' },
  { file: 'inbox/inbox-view.css', tokens: ['--warn-text', '--state-ok', '--crit-bg'], reason: 'status: pending, enrolled and refused inbox devices' },
  { file: 'launch-session.css', tokens: ['--state-ok', '--state-warn'], reason: 'status: machine readiness and launch warnings' },
  { file: 'quality-panel.css', tokens: ['--state-ok', '--state-warn', '--state-crit'], reason: 'status: a rubric trend and a severity are better, warning or worse' },
  { file: 'rich-content.css', tokens: ['--state-ok', '--crit-bg'], reason: 'status: an added diff line is ok and a removed one critical' },
  { file: 'rich-diff.css', tokens: ['--state-ok', '--crit-bg'], reason: 'status: an added word is ok and a removed one critical' },
  { file: 'styles.css', tokens: ['--state-ok', '--state-warn', '--state-crit', '--state-idle', '--tint-warn', '--tint-crit', '--warn-text', '--crit-bg'], reason: 'status: ok, warning, critical and idle dots, flags, banners and chips' },
  { file: 'styles.css', tokens: ['--ask-bg', '--ask-fg', '--ask-deep', '--ask-tint', '--ask-tint-fg', '--ask-tint-deep', '--tray-focus'], reason: 'the needs-you card and tray keep their own colours (agent-themes.md section 4)' },
  { file: 'styles.css', tokens: ['--overlay-backdrop'], reason: 'the modal scrim: a neutral wash, which a theme does not write' },
];

/** Tokens that painted outside the theme and are gone; the replacement is named. */
export const RETIRED = [
  { token: /--accent(?:-fg|-soft)?(?![\w-])/, use: '--color-action, --color-on-action or --bg-active' },
];

/** The CSS named colours; a string that sets a colour property to one is refused like a hex. */
const NAMED = new Set('aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue blueviolet brown burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream mistyrose moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen steelblue tan teal thistle tomato turquoise violet wheat white whitesmoke yellow yellowgreen'.split(' '));
const SIDE = '(?:-(?:top|right|bottom|left|block|inline)(?:-(?:start|end))?)?';
/** The properties that take a colour, shorthands included: `border: 1px solid red` and `box-shadow: 0 0 4px red` set one. */
const COLOUR_PROPERTY = `(?:fill|stroke|stop-color|flood-color|lighting-color|color|background(?:-(?:color|image))?|border${SIDE}(?:-color)?|(?:outline|text-decoration|column-rule)(?:-color)?|(?:caret|accent)-color|(?:box|text)-shadow)`;
const COLOUR_NAME = new RegExp(`^${COLOUR_PROPERTY}$`, 'i');
const DECLARATION = new RegExp(`(?<![\\w-])${COLOUR_PROPERTY}\\s*[:=]\\s*\\\\?["']?([^;"'}<>\`]*)`, 'gi');
const HEX = /(?<![\w&])#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{3,4})(?![\w-])/gi;
const FUNCTION = /(?<![\w-])(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch|device-cmyk)\(|(?<![\w-])color\((?!\s*from\b)/gi;
const LITERALS = [HEX, FUNCTION];
/** The named colours in a value: whole words, not part of a name, a path or a function call. */
const namedWords = (value) => [...value.matchAll(/(?<![\w./#-])[a-z]+(?![\w./(-])/gi)].filter((word) => NAMED.has(word[0].toLowerCase()));
const namedCount = (text) => [...text.matchAll(DECLARATION)].reduce((sum, match) => sum + namedWords(match[1]).length, 0);
const colourCount = (text) => LITERALS.reduce((sum, pattern) => sum + (text.match(pattern)?.length ?? 0), namedCount(text));
const isColourName = (name) => COLOUR_NAME.test(name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`)) || /^(?:(?:fill|stroke)Style|shadowColor)$/.test(name);
const literalName = (node) => (node !== undefined && ts.isStringLiteralLike(node) ? node.text : undefined);
const stripComments = (css) => css.replace(/\/\*[\s\S]*?\*\//g, (comment) => comment.replace(/[^\n]/g, ' '));

/** Each string under `root`, as `{ line, text }`; a template with substitutions is one string, each substitution a NUL, so `border: ${w}px solid red` reads whole. */
function stringsIn(root, sf) {
  const found = [];
  const visit = (node) => {
    const text = ts.isStringLiteralLike(node) ? node.text : ts.isTemplateExpression(node) ? node.head.text + node.templateSpans.map((span) => `\0${span.literal.text}`).join('') : undefined;
    if (text !== undefined) found.push({ line: sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1, text });
    ts.forEachChild(node, visit);
  };
  visit(root);
  return found;
}

function stringsOf(text, file) {
  const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true);
  return stringsIn(sf, sf);
}

/** The value a node paints a colour property with: `x.color = v`, `x["color"] = v`, `{ color: v }`, `x.setProperty("color", v)`; undefined for anything else. */
function paintedValue(node) {
  if (ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
    const name = ts.isPropertyAccessExpression(node.left) ? node.left.name.text : ts.isElementAccessExpression(node.left) ? literalName(node.left.argumentExpression) : undefined;
    return name !== undefined && isColourName(name) ? node.right : undefined;
  }
  if (ts.isPropertyAssignment(node)) {
    const name = ts.isIdentifier(node.name) ? node.name.text : literalName(node.name);
    return name !== undefined && isColourName(name) ? node.initializer : undefined;
  }
  if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) && /^(?:setProperty|setAttribute)$/.test(node.expression.name.text)) {
    const name = literalName(node.arguments[0]);
    return name !== undefined && isColourName(name) ? node.arguments[1] : undefined;
  }
  return undefined;
}

/** The colour literals in one TypeScript or JavaScript source, as `{ line, text }`: one per hex or function colour in a string, per named colour set on a colour property or shorthand inside a string, and per named colour a colour property is assigned. */
export function colourLiterals(text, file = 'source.ts') {
  const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true);
  const found = stringsIn(sf, sf).flatMap(({ line, text: own }) => Array.from({ length: colourCount(own) }, () => ({ line, text: own })));
  const visit = (node) => {
    const value = paintedValue(node);
    const named = value === undefined ? [] : stringsIn(value, sf).flatMap(({ text: own }) => namedWords(own));
    for (const _ of named) found.push({ line: sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1, text: node.getText(sf) });
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return found;
}

/** Custom properties tokens.css declares whose colour traces back to something no theme writes: a status role or a raw colour. */
export function fixedTokens(css) {
  const values = new Map();
  for (const match of stripComments(css).matchAll(/(--[\w-]+)\s*:\s*([^;{}]+)/g)) values.set(match[1], [...(values.get(match[1]) ?? []), match[2]]);
  const memo = new Map();
  const fixed = (name, path = new Set()) => {
    if (memo.has(name)) return memo.get(name);
    const role = name.match(/^--(?:light|dark)-([a-z0-9-]+)$/)?.[1];
    let result = false;
    if (/^--shadow-/.test(name)) result = false;
    else if (role !== undefined && (WRITABLE_ROLES.includes(role) || STATUS_ROLES.includes(role))) result = STATUS_ROLES.includes(role);
    else if (!path.has(name)) {
      path.add(name);
      result = (values.get(name) ?? []).some((value) => colourCount(value) > 0 || [...value.matchAll(/var\((--[\w-]+)/g)].some((ref) => fixed(ref[1], path)));
      path.delete(name);
    }
    memo.set(name, result);
    return result;
  };
  return new Set([...values.keys()].filter((name) => fixed(name)));
}

/** Every use of a fixed token in one CSS or TypeScript source, as `{ line, token }`. */
export function fixedUses(text, fixed, file = 'source.css') {
  const refs = (chunk, line) => [...chunk.matchAll(/var\((--[\w-]+)/g)].filter((ref) => fixed.has(ref[1])).map((ref) => ({ line, token: ref[1] }));
  if (/\.(?:ts|js)$/.test(file)) return stringsOf(text, file).flatMap(({ line, text: own }) => own.split('\n').flatMap((chunk, index) => refs(chunk, line + index)));
  return stripComments(text).split('\n').flatMap((chunk, index) => refs(chunk, index + 1));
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
export function checkTree(base = root, exceptions = EXCEPTIONS, fixedUsesAllowed = FIXED_USES) {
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
  const fixed = fixedTokens(readFileSync(resolve(base, 'src/tokens.css'), 'utf8'));
  const used = new Set();
  for (const path of files(resolve(base, 'src'), /\.(?:css|ts|js)$/).filter((name) => !/(?:\.(?:test|d)\.ts|(?:^|\/)tokens\.css)$/.test(name))) {
    const file = rel(path);
    const allowed = new Set(fixedUsesAllowed.filter((entry) => entry.file === file).flatMap((entry) => entry.tokens));
    for (const { line, token } of fixedUses(readFileSync(path, 'utf8'), fixed, file)) {
      used.add(`${file} ${token}`);
      if (!allowed.has(token)) errors.push(`${file}:${line}: ${token} traces back to a colour no theme writes; take the colour from a role, or name the file and token in FIXED_USES with its reason`);
    }
  }
  for (const entry of fixedUsesAllowed) {
    for (const token of entry.tokens) if (!used.has(`${entry.file} ${token}`)) errors.push(`${entry.file}: ${token} is named in FIXED_USES (${entry.reason}) and no longer used there; update the exception`);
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
