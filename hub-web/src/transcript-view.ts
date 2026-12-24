import {
  shouldFollowTail,
  shouldPageScrollback,
  transcriptLineKey,
  transcriptLines,
  type TranscriptLine,
  type TranscriptRow,
  type TranscriptTheme,
} from "./transcript";
import { scrollRegion, type ScrollRegion } from "./scroll-region";

/**
 * The pane's rows, as the transcript needs to see them. Implemented by the Raw
 * output source (raw-output.ts); kept as an interface so the reading view can
 * be driven from a test or a fixture.
 */
export interface TranscriptSource {
  rows(): readonly TranscriptRow[];
  theme(): TranscriptTheme;
  hasScrollbackAbove(): boolean;
  scrollRows(delta: number): void;
  scrollToBottom(): void;
}

/** Rows paged in when the reader reaches the top of the current screen. */
const SCROLLBACK_PAGE_ROWS = 5;

const isDiagram = (line: TranscriptLine): boolean => /[\u2500-\u257f]/u.test(line.text);

export class TranscriptView {
  readonly element: HTMLElement;

  private readonly lines: HTMLElement;
  private readonly jump: HTMLButtonElement;
  private readonly source: TranscriptSource;
  private readonly keys = new WeakMap<Element, string>();
  private readonly regions = new WeakMap<Element, ScrollRegion>();
  private readonly scroll: ScrollRegion;
  private following = true;
  private disposed = false;

  constructor(document: Document, source: TranscriptSource) {
    this.source = source;
    this.element = document.createElement("div");
    this.element.className = "transcript";
    // A transcript is a log, not a live region that re-reads itself: screen
    // readers get the role without being interrupted on every streamed frame.
    this.element.setAttribute("role", "log");
    this.lines = document.createElement("div");
    this.lines.className = "transcript-lines";
    this.jump = document.createElement("button");
    this.jump.type = "button";
    this.jump.className = "transcript-jump";
    this.jump.textContent = "Jump to latest";
    this.jump.hidden = true;
    this.jump.onclick = () => this.jumpToLatest();
    this.element.append(this.lines, this.jump);
    this.element.addEventListener("scroll", this.onScroll, { passive: true });
    this.scroll = scrollRegion(this.element);
  }

  /** Re-reads the grid and repaints the lines whose content actually changed. */
  update(): void {
    if (this.disposed) return;
    const lines = transcriptLines(this.source.rows(), this.source.theme());
    this.renderLines(lines);
    if (this.following) this.pinTail();
  }

  private renderLines(lines: readonly TranscriptLine[]): void {
    const blocks: TranscriptLine[][] = [];
    for (const line of lines) {
      const last = blocks[blocks.length - 1];
      if (last && isDiagram(last[0]!) && isDiagram(line)) last.push(line);
      else blocks.push([line]);
    }
    blocks.forEach((block, index) => {
      if (!isDiagram(block[0]!)) {
        this.paintLine(this.lines, index, block[0]!, false);
        return;
      }
      const existing = this.lines.children[index] as HTMLElement | undefined;
      const well = existing?.classList.contains("transcript-diagram") ? existing : this.newWell(existing);
      block.forEach((line, row) => this.paintLine(well, row, line, true));
      this.trim(well, block.length);
    });
    this.trim(this.lines, blocks.length);
  }

  private newWell(existing: HTMLElement | undefined): HTMLElement {
    const well = this.element.ownerDocument.createElement("div");
    well.className = "transcript-diagram";
    this.regions.set(well, scrollRegion(well, { role: "region", name: "Terminal diagram" }));
    this.place(this.lines, existing, well);
    return well;
  }

  private paintLine(parent: HTMLElement, index: number, line: TranscriptLine, diagram: boolean): void {
    const document = this.element.ownerDocument;
    const existing = parent.children[index] as HTMLElement | undefined;
    const key = transcriptLineKey(line);
    if (existing && this.keys.get(existing) === key) return;
    const node = existing?.tagName === "P" ? existing : document.createElement("p");
    node.className = ["transcript-line", line.blank ? "blank" : "", diagram ? "transcript-line--diagram" : ""].filter(Boolean).join(" ");
    // The hanging indent is the whole point of the reflow: a wrapped
    // continuation stays inside its own gutter instead of restarting at
    // column 0 the way the squeezed grid did.
    node.style.paddingLeft = !diagram && line.indent > 0 ? `${line.indent}ch` : "";
    node.style.textIndent = !diagram && line.indent > 0 ? `-${line.indent}ch` : "";
    node.replaceChildren(...line.segments.map((segment) => {
      const span = document.createElement("span");
      span.textContent = segment.text;
      span.style.color = `rgb(${segment.foreground.r}, ${segment.foreground.g}, ${segment.foreground.b})`;
      if (segment.background) {
        span.style.backgroundColor = `rgb(${segment.background.r}, ${segment.background.g}, ${segment.background.b})`;
      }
      if (segment.bold) span.style.fontWeight = "600";
      if (segment.italic) span.style.fontStyle = "italic";
      const decoration = [segment.underline ? "underline" : "", segment.strikethrough ? "line-through" : ""]
        .filter(Boolean)
        .join(" ");
      if (decoration) span.style.textDecoration = decoration;
      return span;
    }));
    this.keys.set(node, key);
    this.place(parent, existing, node);
  }

  private place(parent: HTMLElement, existing: HTMLElement | undefined, node: HTMLElement): void {
    if (!existing) parent.append(node);
    else if (existing !== node) {
      this.release(existing);
      existing.replaceWith(node);
    }
  }

  private trim(parent: HTMLElement, count: number): void {
    while (parent.children.length > count) {
      this.release(parent.lastElementChild!);
      parent.lastElementChild!.remove();
    }
  }

  private release(node: Element): void {
    this.regions.get(node)?.dispose();
    this.regions.delete(node);
  }

  private pinTail(): void {
    this.element.scrollTop = this.element.scrollHeight;
    this.setJumpVisible(false);
  }

  private readonly onScroll = (): void => {
    if (this.disposed) return;
    const viewport = {
      scrollTop: this.element.scrollTop,
      scrollHeight: this.element.scrollHeight,
      clientHeight: this.element.clientHeight,
    };
    this.following = shouldFollowTail(viewport);
    this.setJumpVisible(!this.following);
    // Past the top of the current screen there is nothing more to scroll to in
    // the DOM: history lives in the emulator's scrollback, so the gesture pages
    // that back instead of dead-ending.
    if (shouldPageScrollback({ scrollTop: viewport.scrollTop, hasScrollbackAbove: this.source.hasScrollbackAbove() })) {
      this.source.scrollRows(-SCROLLBACK_PAGE_ROWS);
    }
  };

  private setJumpVisible(visible: boolean): void {
    if (this.jump.hidden !== !visible) this.jump.hidden = !visible;
  }

  jumpToLatest(): void {
    this.following = true;
    this.source.scrollToBottom();
    this.update();
    this.pinTail();
  }

  /** True when the last update left no line of text to read. */
  get isBlank(): boolean {
    return this.lines.childElementCount === 0;
  }

  /** True while new output pins the tail rather than leaving the reader in place. */
  get isFollowing(): boolean {
    return this.following;
  }

  dispose(): void {
    this.disposed = true;
    this.element.removeEventListener("scroll", this.onScroll);
    this.scroll.dispose();
    this.trim(this.lines, 0);
    this.element.remove();
  }
}
