export interface TranscriptColor {
  readonly r: number;
  readonly g: number;
  readonly b: number;
}

export const TRANSCRIPT_CELL_WIDE = {
  narrow: 0,
  wide: 1,
  spacerTail: 2,
  spacerHead: 3,
} as const;

export interface TranscriptCell {
  readonly text: string;
  readonly wide: number;
  readonly foreground: TranscriptColor;
  readonly background: TranscriptColor;
  readonly bold: boolean;
  readonly italic: boolean;
  readonly invisible: boolean;
  readonly strikethrough: boolean;
  readonly underline: boolean;
}

export interface TranscriptRow {
  readonly cells: readonly TranscriptCell[];
  readonly text: string;
  readonly isWrapContinuation: boolean;
  readonly wrapsToNext: boolean;
}



export interface TranscriptSegment {
  readonly text: string;
  readonly foreground: TranscriptColor;
  readonly background: TranscriptColor | null;
  readonly bold: boolean;
  readonly italic: boolean;
  readonly underline: boolean;
  readonly strikethrough: boolean;
}

export interface TranscriptLine {
  readonly segments: readonly TranscriptSegment[];
  readonly text: string;
  readonly indent: number;
  readonly blank: boolean;
}

export interface TranscriptTheme {
  readonly foreground: TranscriptColor;
  readonly background: TranscriptColor;
}

const GUTTER_MARKERS = new Set([
  "›", ">", "⎿", "•", "·", "▪", "▸", "▶", "●", "○", "⏺", "✻", "✽", "✢", "-", "*", "+", "│", "|", "┃",
]);

const MAX_INDENT = 10;

function sameColor(left: TranscriptColor, right: TranscriptColor): boolean {
  return left.r === right.r && left.g === right.g && left.b === right.b;
}

function cellText(cell: TranscriptCell): string {
  if (cell.wide === TRANSCRIPT_CELL_WIDE.spacerTail) return "";
  if (cell.invisible) return " ";
  return cell.text || " ";
}

function sameStyle(left: TranscriptSegment, cell: TranscriptCell, background: TranscriptColor | null): boolean {
  return sameColor(left.foreground, cell.foreground)
    && (left.background === null ? background === null : background !== null && sameColor(left.background, background))
    && left.bold === cell.bold
    && left.italic === cell.italic
    && left.underline === cell.underline
    && left.strikethrough === cell.strikethrough;
}

export function transcriptIndent(text: string): number {
  const characters = [...text];
  let index = 0;
  while (index < characters.length && characters[index] === " ") index += 1;
  const marker = characters[index];
  if (marker !== undefined && GUTTER_MARKERS.has(marker) && characters[index + 1] === " ") {
    index += 1;
    while (index < characters.length && characters[index] === " ") index += 1;
  }
  return Math.min(index, MAX_INDENT);
}

function buildLine(cells: readonly TranscriptCell[], theme: TranscriptTheme): TranscriptLine {
  const segments: TranscriptSegment[] = [];
  let text = "";
  for (const cell of cells) {
    const value = cellText(cell);
    if (value === "") continue;
    text += value;
    const background = sameColor(cell.background, theme.background) ? null : cell.background;
    const last = segments.at(-1);
    if (last && sameStyle(last, cell, background)) {
      segments[segments.length - 1] = { ...last, text: last.text + value };
      continue;
    }
    segments.push({
      text: value,
      foreground: cell.foreground,
      background,
      bold: cell.bold,
      italic: cell.italic,
      underline: cell.underline,
      strikethrough: cell.strikethrough,
    });
  }
  const trimmed = text.replace(/\s+$/u, "");
  if (trimmed.length !== text.length) {
    let excess = text.length - trimmed.length;
    while (excess > 0 && segments.length > 0) {
      const last = segments[segments.length - 1]!;
      if (last.text.length <= excess) {
        excess -= last.text.length;
        segments.pop();
        continue;
      }
      segments[segments.length - 1] = { ...last, text: last.text.slice(0, last.text.length - excess) };
      excess = 0;
    }
  }
  return {
    segments,
    text: trimmed,
    indent: transcriptIndent(trimmed),
    blank: trimmed.length === 0,
  };
}

export function transcriptLines(rows: readonly TranscriptRow[], theme: TranscriptTheme): TranscriptLine[] {
  const groups: TranscriptCell[][] = [];
  let previousWraps = false;
  for (const row of rows) {
    const continuation = row.isWrapContinuation || previousWraps;
    if (continuation && groups.length > 0) groups[groups.length - 1]!.push(...row.cells);
    else groups.push([...row.cells]);
    previousWraps = row.wrapsToNext;
  }
  const lines = groups.map((cells) => buildLine(cells, theme));
  let start = 0;
  let end = lines.length;
  while (start < end && lines[start]!.blank) start += 1;
  while (end > start && lines[end - 1]!.blank) end -= 1;
  const collapsed: TranscriptLine[] = [];
  for (const line of lines.slice(start, end)) {
    if (line.blank && collapsed.at(-1)?.blank === true) continue;
    collapsed.push(line);
  }
  return collapsed;
}

export function transcriptLineKey(line: TranscriptLine): string {
  return line.segments
    .map((segment) => [
      segment.text,
      `${segment.foreground.r},${segment.foreground.g},${segment.foreground.b}`,
      segment.background ? `${segment.background.r},${segment.background.g},${segment.background.b}` : "",
      `${segment.bold ? "b" : ""}${segment.italic ? "i" : ""}${segment.underline ? "u" : ""}${segment.strikethrough ? "s" : ""}`,
    ].join(""))
    .join("");
}

export interface TranscriptViewport {
  readonly scrollTop: number;
  readonly scrollHeight: number;
  readonly clientHeight: number;
}

/**
 * Fractional CSS pixels: a zoomed phone reports a scroll position a hair short
 * of the bottom it is actually resting on.
 */
const TAIL_TOLERANCE_PX = 2;

export function shouldFollowTail(viewport: TranscriptViewport): boolean {
  return viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop <= TAIL_TOLERANCE_PX;
}

export function shouldPageScrollback(state: { scrollTop: number; hasScrollbackAbove: boolean }): boolean {
  return state.hasScrollbackAbove && state.scrollTop <= TAIL_TOLERANCE_PX;
}
