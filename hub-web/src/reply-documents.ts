import type { ArtifactViewResult } from "./artifact-open";
import { sandboxedPageFrame } from "./attachment-sheet";
import type { ArtifactRef } from "./types";

/**
 * Documents never enter Commander's origin, even when the hub shares it.
 * Markdown is drawn from its source in the reply dialect. An HTML file
 * (GH #2987) is framed from `url`, the machine's page route, so the file's own
 * response policy governs it and Commander's policy cannot strip its styling.
 */
export async function documentPreview(viewport: HTMLElement, file: ArtifactRef, url: string, fetchView: () => Promise<ArtifactViewResult | undefined>): Promise<void> {
  if (file.mime !== "text/markdown") {
    viewport.replaceChildren(sandboxedPageFrame(viewport.ownerDocument, `${file.name} preview`, url, async () => {
      const next = await fetchView();
      return next?.ok && next.view.artifact_id === file.artifact_id ? next.view.url : undefined;
    }));
    return;
  }
  const response = await fetch(url, { credentials: "omit", referrerPolicy: "no-referrer", cache: "no-store" });
  if (!response.ok) throw Object.assign(new Error("Document unavailable"), { status: response.status });
  const source = await response.text();
  if (!viewport.isConnected) return;
  const document = viewport.ownerDocument;
  // Use the reply dialect: no raw HTML or automatic file hydration inside files.
  const { renderMarkdown } = await import("./markdown-renderer");
  const body = document.createElement("div"); body.className = "reply-markdown-document";
  body.append(...renderMarkdown(document, source));
  // A document has no session image resolver: preserve the source instead
  // of leaving image placeholders that can never finish loading.
  for (const compare of body.querySelectorAll(".image-compare")) {
    compare.replaceWith(...compare.querySelectorAll(".markdown-image"));
  }
  for (const image of body.querySelectorAll<HTMLElement>(".markdown-image")) {
    image.replaceWith(document.createTextNode(image.dataset.imageSource ?? ""));
  }
  viewport.replaceChildren(body);
}
