import "./rich-content.css";
import type { ArtifactViewResult } from "./artifact-open";
import { LIVE_PAGE, liveHtmlFrame } from "./attachment-sheet";
import { setCodeFramePreview } from "./code-frame";
import { registerReplyOpener, replyStage } from "./reply-images";
import type { StageItem } from "./stage";

/** Asks the reply's machine for a file's address, or for a page's when `page` is set. */
export type ResolveOnMachine = (reference: string, page?: boolean) => Promise<ArtifactViewResult | undefined>;

const NAMES: Record<string, string> = { diagram: "Diagram", chart: "Chart", diff: "Diff", deck: "Deck", live: "Live HTML" };

/** What a diagram, chart or diff fence draws, in the reply and in the Stage alike; undefined when the text is not a diff. */
export async function fenceFigure(document: Document, kind: "diagram" | "chart" | "diff", source: string): Promise<HTMLElement | undefined> {
  if (kind === "diagram") return (await import("./rich-diagram")).diagram(document, source);
  if (kind === "chart") return (await import("./rich-chart")).chart(document, source);
  return (await import("./rich-diff")).unifiedDiff(document, source);
}

/** The frame's own way into the Stage, where its item walks with the rest of the reply. */
function openInStage(pre: HTMLPreElement, name: string, item: StageItem): void {
  const frame = pre.closest<HTMLElement>(".code-frame"), actions = frame?.querySelector(".code-frame-actions");
  if (!frame || !actions) return;
  const open = pre.ownerDocument.createElement("button");
  open.type = "button"; open.dataset.action = "stage"; open.textContent = "Open in Stage";
  open.setAttribute("aria-label", `Open in Stage: ${name}`);
  registerReplyOpener(frame, () => item);
  open.addEventListener("click", () => {
    const { items, index } = replyStage(frame);
    void import("./stage").then(({ openStage }) => openStage(open, items, index)).catch(() => { open.textContent = "Try Open again"; });
  });
  actions.prepend(open);
}

/**
 * Progressive enhancement: on failure the original, selectable code survives.
 * A deck and live HTML need `resolve`, the reply's machine; every other fence draws from its own text.
 */
export async function enhanceCode(pre: HTMLPreElement, language: string, resolve?: ResolveOnMachine): Promise<void> {
  const kind = language === "mermaid" ? "diagram" : language === "patch" ? "diff" : language;
  const document = pre.ownerDocument, source = pre.textContent ?? "";
  const label = pre.closest(".code-frame")?.querySelector<HTMLElement>(".code-frame-label");
  // Only a fence that was given a name carries one beside its language (code-frame.ts); the rest are called by what they draw.
  const name = label?.title && label.textContent ? label.textContent : NAMES[kind]!;
  const file = (id: string, mime: string) => ({ artifact_id: id, name, mime, size_bytes: 0, sha256: "" });
  try {
    if (kind === "deck") {
      const { deckCard } = await import("./rich-deck");
      setCodeFramePreview(pre, deckCard(document, source, name, resolve!));
    } else if (kind === "live") {
      const page = await resolve!(LIVE_PAGE, true);
      // A machine that serves no live page leaves the HTML as source.
      if (!page?.ok) throw new Error("No live page");
      const live = document.createElement("div"); live.className = "rich-live"; live.dataset.testid = "rich-live";
      live.append(liveHtmlFrame(document, `${name}, live HTML from the supervisor`, page.view.url, source));
      setCodeFramePreview(pre, live);
      openInStage(pre, name, { kind, source, file: file(LIVE_PAGE, "text/html"), fetchView: () => resolve!(LIVE_PAGE, true) });
    } else {
      const figure = await fenceFigure(document, kind as "diagram" | "chart" | "diff", source);
      if (!figure) return;
      setCodeFramePreview(pre, figure);
      openInStage(pre, name, { kind, source, file: file(`fence-${kind}`, "text/plain"), fetchView: async () => undefined });
    }
  } catch {
    pre.dataset.richState = "fallback";
    pre.setAttribute("aria-label", `${NAMES[kind]} source — preview unavailable`);
  }
}
