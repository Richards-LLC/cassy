import { describe, expect, it } from "vitest";
import {
  OutputBytesSource,
  RAW_OUTPUT_THEME,
  SCROLLBACK_PAGE_ROWS,
  ScrollbackTail,
  appendOutputTail,
  rowFromScrollback,
  rowsFromOutputBytes,
  type ScrollbackPage,
  type ScrollbackRow,
} from "./raw-output";
import { transcriptLines } from "./transcript";

const encode = (text: string) => new TextEncoder().encode(text);
const row = (screen_row: number, text = `row ${screen_row}`): ScrollbackRow => ({ screen_row, text, style_runs: [{ text, fg: [0, 0, 0], bg: [0, 0, 0], flags: 0 }] });
const page = (start: number, count: number, generation = 7, pane = "supervisor"): ScrollbackPage => ({
  pane_id: pane,
  generation,
  start_row: start,
  next_row: count > 0 ? start + count : null,
  rows: Array.from({ length: count }, (_, index) => row(start + index)),
});

describe("the daemon's rendered rows (cas-f285)", () => {
  it("keep their style runs' colour and weight, with the default foreground themed", () => {
    const rendered = rowFromScrollback({
      screen_row: 3,
      text: "ok failed",
      style_runs: [
        { text: "ok ", fg: [0, 0, 0], bg: [0, 0, 0], flags: 1 },
        { text: "failed", fg: [255, 123, 114], bg: [0, 0, 0], flags: 2 | 4 },
      ],
    });
    expect(rendered.text).toBe("ok failed");
    expect(rendered.cells[0]).toMatchObject({ text: "ok ", foreground: RAW_OUTPUT_THEME.foreground, bold: true, italic: false });
    expect(rendered.cells[1]).toMatchObject({ text: "failed", foreground: { r: 255, g: 123, b: 114 }, italic: true, underline: true, bold: false });
    const [line] = transcriptLines([rendered], RAW_OUTPUT_THEME);
    expect(line?.text).toBe("ok failed");
    expect(line?.segments.map((segment) => segment.background)).toEqual([null, null]);
  });

  it("read as plain text when a row carries no runs", () => {
    expect(rowFromScrollback({ screen_row: 0, text: "plain" }).cells.map((cell) => cell.text)).toEqual(["plain"]);
    expect(rowFromScrollback({ screen_row: 0, text: "" }).cells).toEqual([]);
  });
});

describe("an old daemon's raw bytes (cas-f285 fallback)", () => {
  it("lose their control sequences, a carriage return redraws its line, and only the newest lines stay", () => {
    const bytes = encode("\u001b]0;title\u0007\u001b[1;32mready\u001b[0m\r\nprogress 10%\rprogress 100%\r\n\u001b[2Kdone\u0007\ttab\r\n");
    expect(rowsFromOutputBytes(bytes).map((line) => line.text)).toEqual(["ready", "progress 100%", "done    tab"]);
    expect(rowsFromOutputBytes(bytes, 2).map((line) => line.text)).toEqual(["progress 100%", "done    tab"]);
  });

  it("are kept as a bounded tail", () => {
    let tail = appendOutputTail(undefined, encode("abcdef"), 8);
    tail = appendOutputTail(tail, encode("ghij"), 8);
    expect(new TextDecoder().decode(tail)).toBe("cdefghij");
    expect(new TextDecoder().decode(appendOutputTail(tail, encode("0123456789"), 8))).toBe("23456789");
  });

  it("are re-read only when the bytes change", () => {
    let bytes: Uint8Array | undefined = encode("one\n");
    const source = new OutputBytesSource(() => bytes);
    const first = source.rows();
    expect(source.rows()).toBe(first);
    bytes = appendOutputTail(bytes, encode("two\n"));
    expect(source.rows().map((line) => line.text)).toEqual(["one", "two"]);
    bytes = undefined;
    expect(source.rows()).toEqual([]);
  });
});

describe("the scrollback tail Raw output reads (cas-f285)", () => {
  /** A tail given `endRow` at attach, and a pane of `total` rows answering its requests as the daemon does. */
  function tail(endRow: number, total = endRow) {
    const requests: number[] = [];
    let connected = true;
    const source = new ScrollbackTail("supervisor", 7, endRow, (start) => { requests.push(start); return connected; }, 600);
    const answer = () => source.accept(page(requests.at(-1)!, Math.max(0, Math.min(SCROLLBACK_PAGE_ROWS, total - requests.at(-1)!))));
    return { source, requests, answer, connect: (up: boolean) => { connected = up; }, settle: () => { while (source.state !== "settled") answer(); } };
  }

  it("finds where the pane ends, then reads the newest rows before it page by page", () => {
    // The pane grew by 12 rows since attach.
    const { source, requests, settle } = tail(1000, 1012);
    source.open();
    expect(requests).toEqual([999]);
    settle();
    expect(requests).toEqual([999, 412, 612, 812]);
    const rows = source.rows();
    expect(rows).toHaveLength(600);
    expect(rows[0]?.text).toBe("row 412");
    expect(rows.at(-1)?.text).toBe("row 1011");
  });

  // cas-42fc: the hub replays the Welcome it cached when the session's
  // upstream first connected, so the end row can be far from the pane's.
  it.each([
    { given: 5000, total: 40, why: "a quiet pane now far shorter (the incident: no row was ever read)" },
    { given: 5000, total: 1300, why: "a pane that was cleared and has grown again" },
    { given: 900, total: 0, why: "a pane with no rows at all" },
    { given: 40, total: 5000, why: "a pane that has grown far past its attach" },
  ])("reads the pane's newest rows without new output when its end row is stale: $why", ({ given, total }) => {
    const { source, requests, settle } = tail(given, total);
    source.open();
    settle();
    const rows = source.rows();
    expect(rows).toHaveLength(Math.min(600, total));
    expect(rows.at(-1)?.text).toBe(total > 0 ? `row ${total - 1}` : undefined);
    expect(rows[0]?.text).toBe(total > 0 ? `row ${Math.max(0, total - 600)}` : undefined);
    // Found by halving and doubling, not by walking every page between.
    expect(requests.length).toBeLessThanOrEqual(12);
  });

  it("re-reads the last page on refresh, and a refresh asked for mid-read waits its turn", () => {
    const { source, requests, answer } = tail(150);
    source.open();
    source.refresh();
    expect(requests).toEqual([149]);
    answer();
    answer();
    // The owed refresh runs once the read lands.
    expect(requests).toEqual([149, 0, 149]);
    answer();
    expect(requests.at(-1)).toBe(0);
    source.accept({ ...page(0, 150), rows: [...page(0, 149).rows, row(149, "redrawn")] });
    expect(source.state).toBe("settled");
    expect(source.rows().at(-1)?.text).toBe("redrawn");
  });

  it("ignores another pane's, generation's or request's page, and never pages above its bounded log", () => {
    const { source, settle } = tail(10);
    expect(source.hasScrollbackAbove()).toBe(false);
    expect(source.theme()).toBe(RAW_OUTPUT_THEME);
    source.open();
    expect(source.accept(page(9, 1, 8))).toBe(false);
    expect(source.accept(page(9, 1, 7, "worker-1"))).toBe(false);
    expect(source.accept(page(5, 5))).toBe(false);
    expect(source.rows()).toEqual([]);
    expect(source.state).toBe("reading");
    settle();
    expect(source.rows()).toHaveLength(10);
  });

  it("asks again for a page that was refused or never came back, and says so until one lands (cas-42fc)", () => {
    const { source, requests, connect, settle } = tail(10);
    connect(false);
    source.open();
    // Refused by a connection that is not up: asked again at once, with no new output.
    source.retry();
    expect(requests).toEqual([9, 9]);
    expect(source.state).toBe("unanswered");
    connect(true);
    source.retry();
    // Sent this time: it is given its wait before being asked for again.
    source.retry(Date.now() + 1_000);
    expect(requests).toHaveLength(3);
    source.retry(Date.now() + 6_000);
    expect(requests).toEqual([9, 9, 9, 9]);
    expect(source.state).toBe("unanswered");
    settle();
    expect(source.state).toBe("settled");
    expect(source.rows()).toHaveLength(10);
  });
});
