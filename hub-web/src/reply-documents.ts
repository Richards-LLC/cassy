import type { ArtifactViewResult } from "./artifact-open";
import { sandboxedPageFrame } from "./attachment-sheet";
import { fileReference, hydrateReplyImages, referencePath } from "./reply-images";
import type { ArtifactRef } from "./types";

/**
 * The reference for an image a Markdown file names: a path is relative to the
 * file itself, not to the project's artifacts directory.
 */
function documentImageReference(file: string | undefined, reference: string): string {
  const path = referencePath(reference);
  if (!path || !file) return reference;
  const parts: string[] = [];
  for (const part of (path.startsWith("/") ? path : `${file.slice(0, file.lastIndexOf("/"))}/${path}`).split("/")) {
    if (part === "..") parts.pop();
    else if (part && part !== ".") parts.push(part);
  }
  return fileReference(`/${parts.join("/")}`) ?? reference;
}

/**
 * Documents never enter Commander's origin, even when the hub shares it.
 * Markdown is drawn from its source in the reply dialect, and `fetchView`
 * given an image reference resolves the images it names. An HTML file
 * (GH #2987) is framed from `url`, the machine's page route, so the file's own
 * response policy governs it and Commander's policy cannot strip its styling.
 */
export async function documentPreview(viewport: HTMLElement, file: ArtifactRef, url: string, fetchView: (image?: string) => Promise<ArtifactViewResult | undefined>): Promise<void> {
  if (/^(video|audio)\//.test(file.mime)) {
    const { loadMedia } = await import("./rich-media");
    return loadMedia(viewport, file, fetchView);
  }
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
  const path = referencePath(file.artifact_id);
  for (const image of body.querySelectorAll<HTMLElement>(".markdown-image")) image.dataset.imageRef = documentImageReference(path, image.dataset.imageRef!);
  viewport.replaceChildren(body);
  hydrateReplyImages([body], async reference => {
    const result = await fetchView(reference);
    // A caller that only knows the document answers with the document.
    return result?.ok && result.view.artifact_id !== reference ? undefined : result;
  });
}
