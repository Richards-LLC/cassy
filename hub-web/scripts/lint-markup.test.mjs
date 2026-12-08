import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { EXCEPTIONS, checkTree, lintSource } from './lint-markup.mjs';

const RULES = [
  ['label-in-name', 'const a = `<button aria-label="Send this message again">Send again</button>`;', 'const a = `<button aria-label="Send again: this message">Send again</button>`;'],
  ['label-in-name', 'const b = document.createElement("button"); b.textContent = "Try again"; b.setAttribute("aria-label", "Try image again");', 'const b = document.createElement("button"); b.textContent = "Try again"; b.setAttribute("aria-label", "Try again: image");'],
  ['label-in-name', 'const a = `<button aria-label="‹ Conversations"><span>‹</span> Conversations</button>`;', 'const a = `<button><span aria-hidden="true">‹</span> Conversations</button>`;'],
  ['label-in-name', 'const close = document.createElement("button"); close.textContent = "Show less"; close.setAttribute("aria-label", `Show ${run.count} messages not confirmed as one notice`); close.setAttribute("aria-expanded", "true");', 'const close = document.createElement("button"); close.textContent = "Show less"; close.setAttribute("aria-expanded", "true");'],
  ['label-in-name', 'const a = `<button aria-label="Show ${count} messages">Show less</button>`;', 'const a = `<button aria-label="Show less: ${count} messages">Show less</button>`;'],
  ['label-in-name', 'const a = `<button aria-label="${name}">Show less</button>`;', 'const a = `<button aria-label="Show less ${name}">Show less</button>`;'],
  ['label-needs-role', 'const a = `<div aria-label="Hub status"></div>`;', 'const a = `<div role="group" aria-label="Hub status"></div>`;'],
  ['title-only', 'const a = `<button title="Switch between Commander and Explorer">Apps</button>`;', 'const a = `<button title="Switch between Commander and Explorer" aria-description="Switch between Commander and Explorer">Apps</button>`;'],
  ['region', 'const a = `<section aria-label="Gateway"><h4>Gateway</h4></section>`;', 'const a = `<section><h4>Gateway</h4></section>`;'],
  ['heading', 'const a = `<dialog><h3>Commands</h3></dialog>`;', 'const a = `<dialog><h2>Commands</h2></dialog>`;'],
  ['heading', 'const a = `<header><strong>Emoji</strong></header>`;', 'const a = `<header><h2>Emoji</h2></header>`;'],
  ['heading', 'const a = `<h1>Another page title</h1>`;', 'const a = `<h2>Another page title</h2>`;'],
  ['repeated-name', 'const rows = items.map(item => `<button data-task="${item.id}">Retry</button>`);', 'const rows = items.map(item => `<button data-task="${item.id}">Retry<span class="sr-only"> ${item.id}</span></button>`);'],
  ['state-in-name', 'const a = `<button aria-pressed="false">Muted on</button>`;', 'const a = `<button aria-pressed="false">Mute</button>`;'],
  ['state-in-name', 'function paint(mic, on) { mic.setAttribute("aria-pressed", String(on)); mic.setAttribute("aria-label", on ? "Stop" : "Start"); }', 'const NAME = "Voice input"; function paint(mic, on) { mic.setAttribute("aria-pressed", String(on)); mic.setAttribute("aria-label", NAME); }'],
  ['table-header', 'const a = `<table><tbody><tr><td>1</td></tr></tbody></table>`;', 'const a = `<table><thead class="sr-only">${head}</thead><tbody><tr><td>1</td></tr></tbody></table>`;'],
  ['alt-text', 'const i = document.createElement("img"); i.alt = file.name;', 'const i = document.createElement("img"); i.alt = "";'],
  ['icon-stroke', 'const a = `<svg viewBox="0 0 8 8" stroke-width="1.35" aria-hidden="true"><path d="M1 1l6 6"/></svg>`;', 'const a = `<svg viewBox="0 0 8 8" stroke-width="1.8" aria-hidden="true"><path d="M1 1l6 6"/></svg>`;'],
];

const code = (...rows) => rows.join('\n');

const AUDITED = [
  ['A11Y-28', 'image-viewer.ts', 'label-in-name', code(
    'function open(dialog) {',
    '  dialog.innerHTML = `<p id="image-viewer-help">← → images · + − zoom · Escape close</p><button type="button" class="image-viewer-retry" aria-label="Try image again" hidden>Try again</button>`;',
    '}')],
  ['A11Y-29', 'conversation-view.ts', 'label-in-name', code(
    'function unconfirmed(bubble, send) {',
    '  const again = document.createElement("button"); again.type = "button"; again.className = "conversation-send-again"; again.textContent = "Send again";',
    '  again.setAttribute("aria-label", "Send this message again");',
    '}')],
  ['A11Y-30', 'conversation-view.ts', 'label-in-name', code(
    'function review(bubble, run) {',
    '  const close = document.createElement("button"); close.type = "button"; close.className = "conversation-review-less conversation-send-again"; close.textContent = "Show less";',
    '  close.setAttribute("aria-label", `Show ${run.count} messages not confirmed as one notice`);',
    '  close.setAttribute("aria-expanded", "true");',
    '}')],
  ['A11Y-32', 'transcript-view.ts', 'label-needs-role', code(
    'function paint(lines, existing, line) {',
    '  const node = existing ?? document.createElement("p");',
    '  const diagram = /[\\u2500-\\u257f]/u.test(line.text);',
    '  if (diagram) {',
    '    node.tabIndex = 0;',
    '    node.setAttribute("aria-label", "Terminal diagram; scroll horizontally to read");',
    '  }',
    '}')],
  ['A11Y-38', 'attention-view.ts', 'label-needs-role', code(
    'function severityDot(severity) {',
    '  const dot = document.createElement("span");',
    '  dot.className = `attention-dot attention-dot--${severity}`;',
    '  dot.setAttribute("aria-label", severity);',
    '  return dot;',
    '}')],
  ['A11Y-39', 'conversation-shell.ts', 'label-needs-role',
    'export const footer = `<footer><div id="hub-footer-badges" class="hub-footer-badges" data-testid="hub-footer-badges" aria-label="Hub status"></div></footer>`;'],
  ['A11Y-42', 'pair-dialog-markup.ts', 'label-needs-role',
    'export const pair = `<dialog id="pair-dialog" aria-labelledby="pair-title"><h2 id="pair-title">Pair a machine</h2><div class="pair-code" aria-label="Pairing code">${escapeHtml(code)}</div></dialog>`;'],
  ['A11Y-43', 'conversation-shell.ts', 'heading',
    'export const list = `<header class="conversation-list-heading" data-testid="conversation-list-heading"><div class="conversation-list-title"><h1>Conversations</h1></div></header>`;'],
  ['A11Y-44', 'main.ts', 'heading',
    'export const palette = `<dialog id="command-palette" class="command-palette" aria-label="Commands"><section><header><strong>Commands</strong><button id="command-palette-close" type="button" aria-label="Close command palette">×</button></header><div class="palette-commands"><h3 id="palette-group-conversations">Conversations</h3></div></section></dialog>`;'],
  ['A11Y-46', 'emoji-picker.ts', 'heading', code(
    'function build(tray) {',
    '  tray.innerHTML = `<header><strong>Emoji</strong><button type="button" aria-label="Close emoji picker">×</button></header><p class="emoji-count" role="status" aria-live="polite"></p>`;',
    '}')],
  ['A11Y-47', 'accounts-panel.ts', 'region',
    'const off = html`<section class="accounts-gateway" data-testid="accounts-gateway" data-gateway-status="off" aria-label="Home gateway on ${name}"><div class="accounts-group-head"><h4 class="accounts-provider">Home gateway · Off</h4></div><p class="accounts-quiet">Gateway routing is off on ${name}. Workers run direct.</p></section>`;'],
  ['A11Y-48', 'quality-panel.ts', 'region',
    'const split = html`<h3 id="quality-records-title">Behind ${label}</h3><div class="quality-split"><section aria-label="Merged deliveries"><p class="quality-eyebrow">Merged deliveries</p>${merged}</section><section aria-label="Friction filed"><p class="quality-eyebrow">Friction filed</p>${friction}</section></div>`;'],
  ['A11Y-49', 'launch-session.ts', 'region',
    'export const plan = `<section class="launch-plan" data-testid="launch-plan" aria-label="This session" aria-live="polite"><div data-plan="project"><p class="launch-plan-k">Project</p><p class="launch-plan-v"></p></div></section>`;'],
  ['A11Y-50', 'main.ts', 'region',
    'export const palette = `<dialog id="command-palette" class="command-palette" aria-label="Commands"><div class="palette-commands"><section class="palette-group" data-palette-group="conversations" aria-labelledby="palette-group-conversations"><h3 id="palette-group-conversations" class="palette-group-heading">Conversations</h3></section></div></dialog>`;'],
  ['A11Y-58', 'composer-markup.ts', 'state-in-name', code(
    'export function applyMicState(mic, state, presentation, listening) {',
    '  mic.setAttribute("aria-pressed", String(listening));',
    '  mic.setAttribute("aria-label", MIC_LABEL[presentation]);',
    '}')],
  ['A11Y-59', 'conversation-shell.ts', 'label-in-name',
    'export const back = `<button id="conversation-back" type="button" aria-label="‹ Conversations"><span class="back-glyph">‹</span><span class="back-label"> Conversations</span></button>`;'],
  ['A11Y-60', 'accounts-panel.ts', 'repeated-name', code(
    'function failed(body, machine) {',
    '  body.innerHTML = `<p role="alert">Could not load accounts on ${escapeHtml(machine.label)}.</p><button type="button" data-retry data-machine="${escapeHtml(machine.id)}">Try again</button>`;',
    '}')],
  ['A11Y-61', 'main.ts', 'repeated-name', code(
    'for (const task of tasks) {',
    '  const link = document.createElement("a"); link.className = "status-preview-link"; link.href = previewUrl;',
    '  link.target = "_blank"; link.rel = "noopener noreferrer"; link.textContent = "Preview this delivery";',
    '  row.append(link);',
    '}')],
  ['A11Y-64', 'context-resize.ts', 'title-only', code(
    'function grip(shell) {',
    '  const grip = shell.ownerDocument.createElement("div");',
    '  grip.setAttribute("role", "separator"); grip.setAttribute("aria-label", "Resize tasks and progress");',
    '  grip.title = "Drag to resize. Left widens, Right narrows; Home and End set limits.";',
    '}')],
  ['A11Y-68', 'quality-panel.ts', 'table-header',
    'const serious = html`<table class="quality-drill"><caption class="quality-eyebrow">Serious friction filed this release</caption><tbody>${view.serious.map(row => html`<tr><td class="quality-sev">${row.severity}</td><td>${row.title}</td><td class="quality-state">${row.state}</td></tr>`)}</tbody></table>`;'],
  ['A11Y-69', 'conversation-view.ts', 'repeated-name', code(
    'export function renderBody(document, reply) {',
    '  for (const block of messageBlocks(reply.message)) {',
    '    const native = document.createElement("table"); native.className = "evi-body"; native.setAttribute("aria-label", "Evidence");',
    '  }',
    '}')],
  ['A11Y-70', 'rich-media.ts', 'alt-text', code(
    'function preview(file) {',
    '  const image = document.createElement("img"); image.alt = file.name; image.loading = "lazy";',
    '}')],
  ['A11Y-70', 'image-viewer.ts', 'alt-text', code(
    'function show(entry) {',
    '  const image = document.createElement("img"); image.alt = entry.file.name;',
    '}')],
];

test('each rule fires on the audit defect and stays quiet on its fix', () => {
  for (const [rule, bad, good] of RULES) {
    assert.deepEqual(lintSource(bad).map(found => found.rule), [rule], `${rule} fires: ${bad}`);
    assert.deepEqual(lintSource(good), [], `${rule} accepts: ${good}`);
  }
});

test('every audited defect fails the lint in its original file', () => {
  const quiet = AUDITED.filter(([, file, rule, source]) => !lintSource(source, file).some(found => found.file === file && found.rule === rule));
  assert.deepEqual(quiet.map(([finding, file, rule]) => `${finding} ${file} ${rule}`), []);
});

test('the sidebar title is an h1 only while no thread is open, and no other h1 in the shell passes', () => {
  const shipped = 'export const list = `<div class="conversation-list-title">${model.selected ? "<h2>Conversations</h2>" : "<h1>Conversations</h1>"}</div>`;';
  assert.deepEqual(lintSource(shipped, 'conversation-shell.ts'), []);
  assert.ok(lintSource(shipped.replace('<h2>Conversations', '<h2>Chats'), 'conversation-shell.ts').some(found => found.rule === 'heading'));
  const dir = mkdtempSync(join(tmpdir(), 'lint-markup-'));
  try {
    writeFileSync(join(dir, 'conversation-shell.ts'), [
      'export const title = `<div><h1><b title="${escapeHtml(title)}">${escapeHtml(title)}</b></h1></div>`;',
      'export const list = `<div><h1>Conversations</h1></div>`;',
    ].join('\n'));
    const errors = checkTree(dir, EXCEPTIONS.filter(entry => entry.file === 'conversation-shell.ts' && entry.rule === 'heading'));
    assert.equal(errors.length, 1);
    assert.match(errors[0], /conversation-shell\.ts:2: heading/);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test('an exception must match the violations it covers exactly', () => {
  const dir = mkdtempSync(join(tmpdir(), 'lint-markup-'));
  try {
    writeFileSync(join(dir, 'view.ts'), 'export const a = `<div aria-label="Hub status"></div>`;\n');
    const exception = (count) => [{ file: 'view.ts', rule: 'label-needs-role', count, reason: 'test' }];
    assert.equal(checkTree(dir, []).length, 1);
    assert.deepEqual(checkTree(dir, exception(1)), []);
    assert.equal(checkTree(dir, exception(2)).length, 1);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});
