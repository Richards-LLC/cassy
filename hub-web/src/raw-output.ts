import { TRANSCRIPT_CELL_WIDE, type TranscriptCell, type TranscriptColor, type TranscriptRow, type TranscriptTheme } from "./transcript";
import type { TranscriptSource } from "./transcript-view";


/** A rendered row of a pane's screen (cas-factory-protocol `CacheRow`). */
export interface ScrollbackRow {
  readonly screen_row: number;
  readonly text: string;
  readonly style_runs?: readonly ScrollbackStyleRun[];
}

/** A run of cells sharing one style (cas-factory-protocol `StyleRun`). */
export interface ScrollbackStyleRun {
  readonly text: string;
  readonly fg: readonly [number, number, number];
  readonly bg: readonly [number, number, number];
  readonly flags: number;
}

export interface ScrollbackPage {
  readonly pane_id: string;
  readonly generation: number;
  readonly start_row: number;
  readonly next_row?: number | null;
  readonly rows: readonly ScrollbackRow[];
}

export interface PaneBootstrap {
  readonly pane_id: string;
  readonly epoch: number;
  readonly cols: number;
  readonly rows: number;
  readonly scrollback_start_row: number;
  readonly scrollback_end_row: number;
}

export const SCROLLBACK_PAGE_ROWS = 200;
const PAGE_WAIT_MS = 5_000;
export const RAW_OUTPUT_ROWS = 600;
export const RAW_OUTPUT_BYTES = 256 * 1024;

export const RAW_OUTPUT_THEME: TranscriptTheme = {
  foreground: { r: 201, g: 209, b: 217 },
  background: { r: 13, g: 17, b: 23 },
};

// cas-factory-protocol STYLE_* flags.
const STYLE_BOLD = 1 << 0;
const STYLE_ITALIC = 1 << 1;
const STYLE_UNDERLINE = 1 << 2;
const STYLE_STRIKETHROUGH = 1 << 3;
const STYLE_INVISIBLE = 1 << 5;

function cell(text: string, foreground: TranscriptColor, flags = 0, theme = RAW_OUTPUT_THEME): TranscriptCell {
  return {
    text,
    wide: TRANSCRIPT_CELL_WIDE.narrow,
    foreground,
    background: theme.background,
    bold: (flags & STYLE_BOLD) !== 0,
    italic: (flags & STYLE_ITALIC) !== 0,
    invisible: (flags & STYLE_INVISIBLE) !== 0,
    strikethrough: (flags & STYLE_STRIKETHROUGH) !== 0,
    underline: (flags & STYLE_UNDERLINE) !== 0,
  };
}

function textRow(text: string, theme = RAW_OUTPUT_THEME): TranscriptRow {
  return { cells: text ? [cell(text, theme.foreground, 0, theme)] : [], text, isWrapContinuation: false, wrapsToNext: false };
}

export function rowFromScrollback(row: ScrollbackRow, theme: TranscriptTheme = RAW_OUTPUT_THEME): TranscriptRow {
  const runs = row.style_runs ?? [];
  if (runs.length === 0) return textRow(row.text, theme);
  const cells = runs.filter((run) => run.text.length > 0).map((run) => {
    const [r, g, b] = run.fg;
    const foreground = r === 0 && g === 0 && b === 0 ? theme.foreground : { r, g, b };
    return cell(run.text, foreground, run.flags, theme);
  });
  return { cells, text: runs.map((run) => run.text).join(""), isWrapContinuation: false, wrapsToNext: false };
}

const CONTROL_SEQUENCE = /\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001b[PX^_][^\u001b]*\u001b\\|\u001b\[[0-?]*[ -/]*[@-~]|\u001b[@-Z\\-_]|\u001b./gu;
const OTHER_CONTROLS = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/gu;

export function rowsFromOutputBytes(bytes: Uint8Array, limit = RAW_OUTPUT_ROWS, theme: TranscriptTheme = RAW_OUTPUT_THEME): TranscriptRow[] {
  const text = new TextDecoder().decode(bytes).replace(CONTROL_SEQUENCE, "").replace(OTHER_CONTROLS, "");
  const lines = text.split("\n").map((line) => {
    const visible = line.replace(/\r+$/u, "");
    const redraw = visible.lastIndexOf("\r");
    return (redraw === -1 ? visible : visible.slice(redraw + 1)).replace(/\t/gu, "    ");
  });
  if (lines.at(-1) === "") lines.pop();
  return lines.slice(-limit).map((line) => textRow(line, theme));
}

abstract class BoundedSource implements TranscriptSource {
  abstract rows(): readonly TranscriptRow[];
  theme(): TranscriptTheme { return RAW_OUTPUT_THEME; }
  hasScrollbackAbove(): boolean { return false; }
  scrollRows(): void {  }
  scrollToBottom(): void {  }
}

export type TailState = "reading" | "unanswered" | "settled";

export const RAW_OUTPUT_NOTICE = {
  disconnected: "The supervisor's output appears here once the conversation is connected.",
  reading: "Reading the terminal…",
  unanswered: "The terminal has not answered. Asking again…",
  settled: "The terminal shows no text right now.",
  noOutput: "No output has arrived from the terminal yet.",
} as const;

type TailRead =
  | { readonly phase: "locate"; window: number; floor: number; ceiling: number | undefined; step: number }
  | { readonly phase: "load"; readonly until: number };

export class ScrollbackTail extends BoundedSource {
  private readonly byRow = new Map<number, TranscriptRow>();
  private end: number;
  private read: TailRead | undefined;
  private asked: { readonly start: number; readonly at: number; readonly sent: boolean } | undefined;
  private unanswered = false;
  private refreshOwed = false;

  constructor(
    readonly paneId: string,
    readonly generation: number,
    endRow: number,
    private readonly request: (startRow: number, count: number) => boolean,
    private readonly limit = RAW_OUTPUT_ROWS,
  ) {
    super();
    this.end = Math.max(0, endRow);
  }

  get state(): TailState {
    return this.asked === undefined ? "settled" : this.unanswered ? "unanswered" : "reading";
  }

  open(): void { this.locate(this.limit); }

  refresh(now = Date.now()): void {
    if (this.waiting(now)) { this.refreshOwed = true; return; }
    if (this.asked) this.unanswered = true;
    this.locate(SCROLLBACK_PAGE_ROWS);
  }

  retry(now = Date.now()): void {
    if (!this.asked || this.waiting(now)) return;
    this.unanswered = true;
    this.ask(this.asked.start);
  }

  accept(page: ScrollbackPage): boolean {
    if (page.pane_id !== this.paneId || page.generation !== this.generation || page.start_row !== this.asked?.start || !this.read) return false;
    this.asked = undefined;
    this.unanswered = false;
    for (const row of page.rows) this.byRow.set(row.screen_row, rowFromScrollback(row));
    const last = page.rows.at(-1)?.screen_row;
    if (this.read.phase === "locate") this.located(this.read, page, last);
    else if (last === undefined) this.loaded(page.start_row);
    else if (last + 1 >= this.read.until) this.loaded(last + 1);
    else this.ask(last + 1);
    return true;
  }

  rows(): readonly TranscriptRow[] {
    return [...this.byRow.entries()].sort(([left], [right]) => left - right).map(([, row]) => row);
  }

  private waiting(now: number): boolean {
    return this.asked !== undefined && this.asked.sent && now - this.asked.at < PAGE_WAIT_MS;
  }

  private locate(window: number): void {
    this.read = { phase: "locate", window, floor: 0, ceiling: undefined, step: SCROLLBACK_PAGE_ROWS };
    this.ask(Math.max(0, this.end - 1));
  }

  private located(read: Extract<TailRead, { phase: "locate" }>, page: ScrollbackPage, last: number | undefined): void {
    if (last !== undefined && page.rows.length < SCROLLBACK_PAGE_ROWS) { this.load(last + 1, read.window, page.start_row); return; }
    read.window = this.limit;
    if (last !== undefined) {
      read.floor = last + 1;
      if (read.ceiling !== undefined && read.ceiling <= read.floor) read.ceiling = undefined;
    } else {
      this.byRow.clear();
      if (page.start_row === read.floor) { this.load(read.floor, read.window, read.floor); return; }
      read.ceiling = page.start_row;
    }
    if (read.ceiling === undefined) {
      this.ask(read.floor + read.step);
      read.step *= 2;
    } else if (read.floor === 0 || read.ceiling - read.floor <= SCROLLBACK_PAGE_ROWS) {
      this.ask(read.floor);
    } else {
      this.ask(read.floor + Math.floor((read.ceiling - read.floor) / 2));
    }
  }

  private load(end: number, window: number, heldFrom: number): void {
    const from = Math.max(0, end - window);
    if (heldFrom <= from) { this.loaded(end); return; }
    this.read = { phase: "load", until: end };
    this.ask(from);
  }

  private loaded(end: number): void {
    this.read = undefined;
    this.end = end;
    for (const row of [...this.byRow.keys()]) if (row >= end || row < end - this.limit) this.byRow.delete(row);
    if (this.refreshOwed) { this.refreshOwed = false; this.refresh(); }
  }

  private ask(startRow: number): void {
    this.asked = { start: startRow, at: Date.now(), sent: this.request(startRow, SCROLLBACK_PAGE_ROWS) };
  }
}

export class OutputBytesSource extends BoundedSource {
  private cached: { bytes: Uint8Array; rows: readonly TranscriptRow[] } | undefined;

  constructor(private readonly bytes: () => Uint8Array | undefined) { super(); }

  rows(): readonly TranscriptRow[] {
    const bytes = this.bytes();
    if (!bytes) return [];
    if (this.cached?.bytes !== bytes) this.cached = { bytes, rows: rowsFromOutputBytes(bytes) };
    return this.cached.rows;
  }
}

export function appendOutputTail(previous: Uint8Array | undefined, data: Uint8Array, limit = RAW_OUTPUT_BYTES): Uint8Array {
  const length = (previous?.length ?? 0) + data.length;
  const next = new Uint8Array(Math.min(length, limit));
  const joined = previous ? [previous, data] : [data];
  let skip = length - next.length;
  let offset = 0;
  for (const chunk of joined) {
    const part = skip >= chunk.length ? chunk.subarray(chunk.length) : chunk.subarray(skip);
    skip = Math.max(0, skip - chunk.length);
    next.set(part, offset);
    offset += part.length;
  }
  return next;
}
