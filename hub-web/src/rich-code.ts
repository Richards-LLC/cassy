import "./rich-content.css";
import type { ArtifactViewResult } from "./artifact-open";
import { LIVE_PAGE, liveHtmlFrame } from "./attachment-sheet";
import { setCodeFramePreview } from "./code-frame";
import { collapseToggle } from "./media-window";
import { registerReplyOpener, replyStage } from "./reply-images";
import type { StageItem } from "./stage";
import { viewerFailure, VIEWER_UPDATED } from "./viewer-chunk";

export type ResolveOnMachine = (reference: string, page?: boolean) => Promise<ArtifactViewResult | undefined>;

const NAMES: Record<string, string> = { diagram: "Diagram", chart: "Chart", diff: "Diff", deck: "Deck", live: "Live HTML" };

export async function fenceFigure(document: Document, kind: "diagram" | "chart" | "diff", source: string): Promise<HTMLElement | undefined> {
  if (kind === "diagram") return (await import("./rich-diagram")).diagram(document, source);
  if (kind === "chart") return (await import("./rich-chart")).chart(document, source);
  return (await import("./rich-diff")).unifiedDiff(document, source);
}

function openInStage(pre: HTMLPreElement, name: string, item: StageItem): void {
  const frame = pre.closest<HTMLElement>(".code-frame"), actions = frame?.querySelector(".code-frame-actions");
  if (!frame || !actions) return;
  const open = pre.ownerDocument.createElement("button");
  open.type = "button"; open.dataset.action = "stage"; open.textContent = "Open in Stage";
  open.setAttribute("aria-label", `Open in Stage: ${name}`);
  registerReplyOpener(frame, () => item);
  open.addEventListener("click", () => {
    const { items, index } = replyStage(frame);
    void import("./stage").then(({ openStage }) => openStage(open, items, index)).catch(async error => {
      const reason = await viewerFailure(open.ownerDocument, error);
      open.textContent = reason === VIEWER_UPDATED ? reason : "Try Open again";
    });
  });
  actions.prepend(open);
}

export async function enhanceCode(pre: HTMLPreElement, language: string, resolve?: ResolveOnMachine): Promise<void> {
  const kind = language === "mermaid" ? "diagram" : language === "patch" ? "diff" : language;
  const document = pre.ownerDocument, source = pre.textContent ?? "";
  const label = pre.closest(".code-frame")?.querySelector<HTMLElement>(".code-frame-label");
  const name = label?.title && label.textContent ? label.textContent : NAMES[kind]!;
  const file = (id: string, mime: string) => ({ artifact_id: id, name, mime, size_bytes: 0, sha256: "" });
  try {
    if (kind === "deck") {
      const { deckCard } = await import("./rich-deck");
      setCodeFramePreview(pre, deckCard(document, source, name, resolve!));
    } else if (kind === "live") {
      const page = await resolve!(LIVE_PAGE, true);
      if (!page?.ok) throw new Error("No live page");
      const live = document.createElement("div"); live.className = "rich-live"; live.dataset.testid = "rich-live";
      live.append(liveHtmlFrame(document, `${name}, live HTML from the supervisor`, page.view.url, source));
      setCodeFramePreview(pre, live);
      openInStage(pre, name, { kind, source, file: file(LIVE_PAGE, "text/html"), fetchView: () => resolve!(LIVE_PAGE, true) });
      const frame = pre.closest<HTMLElement>(".code-frame");
      frame?.querySelector(".code-frame-actions")?.append(collapseToggle(frame, name));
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
