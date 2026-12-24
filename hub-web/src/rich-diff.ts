import "./rich-diff.css";
import { scrollRegion } from "./scroll-region";

const HUNK = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;
const SPLIT_MEDIA_QUERY = "(min-width: 60rem)";
/** Word pairs compared per changed line; past this the whole differing middle is marked. */
const WORD_CELLS = 40_000;
const LANGUAGES = /\.(?:[cm]?(js|ts)|(jsx|tsx|json|py|rs|sh|bash))$/i;

type Change = "add" | "remove" | "context" | "hunk" | "header";
type Layout = "split" | "unified";
interface Span { start: number; end: number }
interface Row {
  change: Change;
  /** The line as written; `body` is where its code starts, after any marker. */
  line: string;
  body: number;
  old?: number;
  new?: number;
  words: Span[];
  syntax: (Span & { name: string })[];
}

/** The last explicit choice, so a repainted work row keeps the operator's layout. */
let preferred: Layout = "split";

/** A hand-written change has no hunk to bound it: a --- / +++ pair is its file header, and any other marker is a change. */
function hunklessChange(lines: readonly string[], index: number): Change {
  const line = lines[index]!;
  if ((line.startsWith("--- ") && lines[index + 1]?.startsWith("+++ ")) || (line.startsWith("+++ ") && lines[index - 1]?.startsWith("--- "))) return "header";
  return line.startsWith("+") ? "add" : line.startsWith("-") ? "remove" : "context";
}

function parse(lines: readonly string[], hunked: boolean): Row[] {
  let oldLine = 0, newLine = 0, oldRemaining = 0, newRemaining = 0;
  return lines.map((line, index) => {
    const row = (change: Change, body: number): Row => ({ change, line, body, words: [], syntax: [] });
    if (!hunked) {
      const change = hunklessChange(lines, index);
      return row(change, change === "add" || change === "remove" ? 1 : 0);
    }
    const hunk = HUNK.exec(line);
    if (hunk) {
      oldLine = Number(hunk[1]); newLine = Number(hunk[3]);
      oldRemaining = Number(hunk[2] ?? 1); newRemaining = Number(hunk[4] ?? 1);
      return row("hunk", 0);
    }
    if ((oldRemaining <= 0 && newRemaining <= 0) || line.startsWith("\\")) return row("header", 0);
    const parsed = row(line.startsWith("+") ? "add" : line.startsWith("-") ? "remove" : "context", 1);
    if (parsed.change !== "add") { parsed.old = oldLine++; oldRemaining--; }
    if (parsed.change !== "remove") { parsed.new = newLine++; newRemaining--; }
    return parsed;
  });
}

/** Old beside new. A run of removals meets the additions after it, line by line. */
function pairRows(rows: readonly Row[]): [Row | undefined, Row | undefined][] {
  const pairs: [Row | undefined, Row | undefined][] = [];
  let before: Row[] = [], after: Row[] = [], side: "before" | "after" | undefined, heading = false;
  const flush = () => {
    for (let index = 0; index < Math.max(before.length, after.length); index++) pairs.push([before[index], after[index]]);
    before = []; after = [];
  };
  for (const row of rows) {
    // "\ No newline at end of file" belongs to the line above it.
    if (!row.line.startsWith("\\") || row.change !== "header") {
      // A file heading pairs only with its own other half, never with code.
      if (heading !== (row.change === "header")) flush();
      heading = row.change === "header";
      side = row.change === "remove" || (row.change === "header" && row.line.startsWith("--- ")) ? "before"
        : row.change === "add" || (row.change === "header" && row.line.startsWith("+++ ")) ? "after" : undefined;
    }
    if (side === "after") after.push(row);
    else if (side === "before") { if (after.length) flush(); before.push(row); }
    else { flush(); pairs.push([row, row.change === "context" ? row : undefined]); }
  }
  flush();
  return pairs;
}

const wordsOf = (row: Row): string[] => row.line.slice(row.body).match(/[\p{L}\p{N}_]+|\s+|[^\p{L}\p{N}_\s]/gu) ?? [];
const inkOf = (words: readonly string[]): number => words.reduce((sum, word) => sum + word.trim().length, 0);

function changedSpans(words: readonly string[], kept: readonly boolean[]): Span[] {
  const spans: Span[] = [];
  let at = 0;
  words.forEach((word, index) => {
    // A space between two changed words is part of one change, not a gap in it.
    const bridge = !word.trim() && index > 0 && index < words.length - 1 && !kept[index - 1] && !kept[index + 1];
    if (!kept[index] || bridge) {
      const last = spans.at(-1);
      if (last?.end === at) last.end += word.length;
      else spans.push({ start: at, end: at + word.length });
    }
    at += word.length;
  });
  return spans;
}

/** Mark the words that differ, unless the lines share too little to be one edit. */
function markWords(removed: Row, added: Row): void {
  const a = wordsOf(removed), b = wordsOf(added);
  let head = 0, tail = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const keptA = a.map((_, index) => index < head || index >= a.length - tail);
  const keptB = b.map((_, index) => index < head || index >= b.length - tail);
  const height = a.length - head - tail, width = b.length - head - tail;
  if (height * width <= WORD_CELLS) {
    // Longest common subsequence of the differing middle.
    const stride = width + 1;
    const common = new Uint16Array((height + 1) * stride);
    for (let i = height - 1; i >= 0; i--) for (let j = width - 1; j >= 0; j--) {
      common[i * stride + j] = a[head + i] === b[head + j] ? common[(i + 1) * stride + j + 1]! + 1
        : Math.max(common[(i + 1) * stride + j]!, common[i * stride + j + 1]!);
    }
    for (let i = 0, j = 0; i < height && j < width;) {
      if (a[head + i] === b[head + j]) { keptA[head + i++] = true; keptB[head + j++] = true; }
      else if (common[(i + 1) * stride + j]! >= common[i * stride + j + 1]!) i++;
      else j++;
    }
  }
  if (inkOf(a.filter((_, index) => keptA[index])) * 3 < Math.max(inkOf(a), inkOf(b))) return;
  removed.words = changedSpans(a, keptA);
  added.words = changedSpans(b, keptB);
}

/** Consecutive code lines of one file, each with the language its header names. */
function codeSections(rows: readonly Row[]): { language: string; rows: Row[] }[] {
  const sections: { language: string; rows: Row[] }[] = [];
  let language: string | undefined, open = false;
  for (const row of rows) {
    if (row.change === "hunk" || row.change === "header") {
      // Git quotes a path it had to escape: +++ "b/caf\303\251.ts"
      const path = /^(?:---|\+\+\+) (.+?)(?:\t.*)?$/.exec(row.line)?.[1]?.replace(/^"(.*)"$/, "$1");
      if (row.change === "header" && path && path !== "/dev/null") {
        const extension = LANGUAGES.exec(path);
        language = extension?.[1] ?? extension?.[2];
      }
      if (!row.line.startsWith("\\")) open = false;
    } else if (language) {
      if (!open) sections.push({ language, rows: [] });
      open = true;
      sections.at(-1)!.rows.push(row);
    }
  }
  return sections;
}

/** Color each side as continuous source, so a comment or string may cross lines. */
async function colorRows(document: Document, sections: ReturnType<typeof codeSections>): Promise<void> {
  const { highlightCode } = await import("./rich-syntax");
  for (const { language, rows } of sections) for (const own of ["remove", "add"] as const) {
    const side = rows.filter((row) => row.change === own || row.change === "context");
    const pre = document.createElement("pre"), code = document.createElement("code");
    code.textContent = side.map((row) => row.line.slice(row.body)).join("\n");
    pre.append(code);
    if (highlightCode(pre, language)) continue;
    let line = 0, column = 0;
    for (const node of code.childNodes) {
      const name = (node as Partial<HTMLElement>).className;
      for (const [index, part] of node.textContent!.split("\n").entries()) {
        if (index) { line++; column = 0; }
        const row = side[line]!;
        // Context sits on both sides; it takes its colors from the new one.
        if (name && part && (own === "add" || row.change === "remove")) row.syntax.push({ start: column, end: column + part.length, name });
        column += part.length;
      }
    }
  }
}

function paintCode(code: HTMLElement, row: Row): void {
  const document = code.ownerDocument;
  const text = row.line.slice(row.body);
  const colored = (parent: HTMLElement, from: number, to: number) => {
    let at = from;
    for (const run of row.syntax) {
      const start = Math.max(run.start, from), end = Math.min(run.end, to);
      if (start >= end) continue;
      const span = document.createElement("span"); span.className = run.name; span.textContent = text.slice(start, end);
      parent.append(text.slice(at, start), span);
      at = end;
    }
    parent.append(text.slice(at, to));
  };
  code.replaceChildren(row.line.slice(0, row.body));
  let at = 0;
  for (const { start, end } of row.words) {
    colored(code, at, start);
    const word = document.createElement(row.change === "add" ? "ins" : "del"); word.className = "diff-word";
    colored(word, start, end);
    code.append(word);
    at = end;
  }
  colored(code, at, text.length);
  code.append("\n");
}

/**
 * Mount a diff viewer in `host`; false, with `host` untouched, when `source` is not a diff.
 * It holds no listener outside `host`, so removing `host` is the whole teardown.
 */
export function mountDiff(host: HTMLElement, source: string): boolean {
  const document = host.ownerDocument, view = document.defaultView;
  const lines = source.replace(/\r(?=\n|$)/g, "").split("\n");
  const hunked = lines.some((line) => HUNK.test(line));
  // Without a hunk or a changed line there is nothing to color: stay plain code.
  if (!hunked && !lines.some((_, index) => ["add", "remove"].includes(hunklessChange(lines, index)))) return false;
  host.classList.add("rich-diff"); host.dataset.testid = "rich-diff";
  const toolbar = document.createElement("div"); toolbar.className = "diff-layout"; toolbar.setAttribute("role", "group"); toolbar.setAttribute("aria-label", "Diff layout");
  const body = document.createElement("div"); body.className = "diff-body";
  let rows: Row[] | undefined, pairs: ReturnType<typeof pairRows> = [], digits = 0, painted: Layout | undefined;
  const codes = new Map<HTMLElement, Row>();

  const lineOf = (row: Row | undefined, numbers: readonly (number | undefined)[], across?: Row): HTMLElement => {
    const line = document.createElement("span"); line.className = "diff-line";
    // Only code can be missing from a side; a file or hunk heading simply has one.
    line.dataset.change = row?.change ?? (across?.change === "add" || across?.change === "remove" ? "empty" : "header");
    const code = document.createElement("code");
    if (row) { line.dataset.testid = "diff-line"; paintCode(code, row); codes.set(code, row); }
    else { line.setAttribute("aria-hidden", "true"); code.textContent = "\n"; }
    // Without a hunk no positions were written, so no line-number gutter is drawn.
    if (hunked) {
      const gutter = document.createElement("span"); gutter.className = "diff-numbers"; gutter.setAttribute("aria-hidden", "true");
      gutter.textContent = numbers.map((number) => String(number ?? "").padStart(digits)).join(" ");
      line.append(gutter);
    }
    line.append(code);
    return line;
  };
  const pane = (name: string, children: HTMLElement[]): HTMLPreElement => {
    const pre = document.createElement("pre"); pre.setAttribute("role", "group"); pre.setAttribute("aria-label", name);
    pre.append(...children);
    scrollRegion(pre);
    return pre;
  };
  const layout = (): Layout => view?.matchMedia?.(SPLIT_MEDIA_QUERY).matches ? preferred : "unified";
  const paint = () => {
    painted = layout();
    codes.clear();
    body.dataset.layout = painted;
    body.style.setProperty("--diff-rows", String(pairs.length));
    body.replaceChildren(...painted === "split"
      ? [pane("Before", pairs.map(([row, across]) => lineOf(row, [row?.old], across))), pane("After", pairs.map(([across, row]) => lineOf(row, [row?.new], across)))]
      : [pane(hunked ? "Unified diff" : "Diff", rows!.map((row) => lineOf(row, [row.old, row.new])))]);
    for (const button of toolbar.querySelectorAll("button")) button.setAttribute("aria-pressed", String(button.dataset.layout === painted));
  };
  const populate = () => {
    if (rows) return;
    rows = parse(lines, hunked);
    pairs = pairRows(rows);
    digits = String(rows.reduce((most, row) => Math.max(most, row.old ?? 0, row.new ?? 0), 0)).length;
    for (const [before, after] of pairs) if (before?.change === "remove" && after?.change === "add") markWords(before, after);
    paint();
    const sections = codeSections(rows);
    // The painter stays out of the initial bundle; plain text reads until it lands, or if it cannot.
    if (sections.length) void colorRows(document, sections).then(() => { for (const [code, row] of codes) if (row.syntax.length) paintCode(code, row); }).catch(() => undefined);
  };
  for (const [value, label] of [["split", "Side by side"], ["unified", "Unified"]] as const) {
    const button = document.createElement("button"); button.type = "button"; button.dataset.layout = value; button.textContent = label;
    button.addEventListener("click", () => { preferred = value; paint(); });
    toolbar.append(button);
  }
  // The toolbar shows only while two columns fit, so crossing that width always resizes the host.
  if (view && typeof view.ResizeObserver === "function") new view.ResizeObserver(() => { if (painted && painted !== layout()) paint(); }).observe(host);
  // The summary tells the reader the exact expansion cost before opening it.
  if (lines.length > 24) {
    const details = document.createElement("details");
    const summary = document.createElement("summary"); summary.textContent = `Show diff · ${lines.length} lines`;
    details.addEventListener("toggle", () => { if (details.open) populate(); });
    details.append(summary, toolbar, body); host.replaceChildren(details);
  } else { populate(); host.replaceChildren(toolbar, body); }
  return true;
}

/** A detached diff viewer for a code frame's preview. */
export function unifiedDiff(document: Document, source: string): HTMLElement | undefined {
  const root = document.createElement("div");
  return mountDiff(root, source) ? root : undefined;
}
