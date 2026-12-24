import type { ArtifactViewResult } from "./artifact-open";
import type { ArtifactRef } from "./types";
import { setHtml, trustedHtml } from "./html";

type Preview = HTMLElement & {
  loadPreview?: () => Promise<void>;
  retryPreview?: () => void;
  machineId?: string;
  available?: () => boolean;
  loadEagerly?: boolean;
  previewStateChanged?: (state: string) => void;
};

/** The lifecycle travels with media code, leaving only the reserved box here. */
function installPreview(document: Document): Promise<void> {
  return import("./rich-media").then(({ installMediaPreviews }) => installMediaPreviews(document));
}

/** The media code itself did not arrive; the next reconnect retries it. */
const CHUNK_FAILED = "The preview didn't load. It tries again when the connection is back.";
/** A failed image keeps its reserved box and says why inside it (GH #1729). */
const BROKEN_IMAGE = '<svg class="rich-broken-glyph" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M13 4H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"/><path d="M3 16l5-5 3 3"/><path d="M21 4l-6 6 3 3-5 5"/><circle cx="8.5" cy="8.5" r="1.3"/></svg>';
const INLINE_IMAGE_MIME = /^image\/(png|jpeg|gif|webp|avif|svg\+xml)$/;

/** Reserve media's final viewport before any lazy code, URL or bytes arrive. */
export function inlineAttachment(sheet: HTMLElement, file: ArtifactRef, fetchView: () => Promise<ArtifactViewResult | undefined>, options: { machineId?: string; available?: () => boolean; gallery?: readonly ArtifactRef[]; fetchImage?: (file: ArtifactRef) => Promise<ArtifactViewResult | undefined>; explain?: (refusal: Extract<ArtifactViewResult, { ok: false }>) => string } = {}): HTMLElement {
  const mime = file.mime.split(";")[0]!.trim().toLowerCase();
  const image = INLINE_IMAGE_MIME.test(mime);
  const textDocument = file.artifact_id.startsWith("file-") && /^text\/(html|markdown)$/.test(mime);
  if (!image && !textDocument && !/^(video\/(mp4|webm|ogg)|audio\/(mpeg|mp4|ogg|opus|wav|webm)|application\/pdf)$/.test(mime)) return sheet;
  const document = sheet.ownerDocument;
  const note = document.createElement("span"); note.className = "preview-note"; note.setAttribute("role", "status"); note.setAttribute("aria-label", "Preview status");
  let viewerUnavailable = false, previewReason = "";
  const updateNote = () => {
    const label = sheet.dataset.label ?? file.name;
    const previousLabel = `${label}. ${note.textContent}`;
    const message = viewerUnavailable ? "Image viewer unavailable. Try again." : previewReason;
    if (message) {
      if (note.textContent !== message) note.textContent = message;
      // A failed image says why inside its own box; every other note sits under the card.
      const host = image && previewReason && !viewerUnavailable ? viewport : sheet.querySelector(".ftext");
      if (note.parentElement !== host) host?.append(note);
      sheet.setAttribute("aria-label", `${label}. ${message}`);
    } else {
      note.remove();
      if (sheet.getAttribute("aria-label") === previousLabel) sheet.setAttribute("aria-label", label);
    }
  };
  if (image) sheet.addEventListener("click", event => {
    const click = event as MouseEvent;
    if (event.defaultPrevented || click.button !== 0 || click.metaKey || click.ctrlKey || click.shiftKey || click.altKey) return;
    event.preventDefault();
    const files = options.fetchImage ? (options.gallery ?? [file]).filter(entry => INLINE_IMAGE_MIME.test(entry.mime.split(";")[0]!.trim().toLowerCase())) : [file];
    void import("./image-viewer").then(({ openImageViewer }) => {
      if (!sheet.isConnected) return;
      openImageViewer(sheet, files.map(entry => ({ file: entry, fetchView: () => entry.artifact_id === file.artifact_id ? fetchView() : options.fetchImage!(entry) })), Math.max(0, files.findIndex(entry => entry.artifact_id === file.artifact_id)));
      viewerUnavailable = false; updateNote();
    }).catch(() => {
      viewerUnavailable = true; updateNote();
    });
  });
  const root = document.createElement("div"); root.className = "rich-attachment"; root.dataset.testid = "rich-attachment"; root.style.width = image ? "40rem" : "640px"; root.style.maxWidth = "100%"; root.style.minWidth = "0";
  const viewport = document.createElement("commander-media-preview") as Preview; viewport.className = "rich-media"; viewport.dataset.testid = "rich-media";
  viewport.machineId = options.machineId; viewport.available = options.available;
  viewport.loadEagerly = file.artifact_id.startsWith("file-");
  viewport.dataset.previewState = "pending";
  if (image) viewport.classList.add("rich-inline-image");
  else {
    viewport.style.width = "100%"; viewport.style.display = "grid"; viewport.style.overflow = "hidden";
    // A page or document is as tall as its content, up to the limit in styles.css.
    if (textDocument) viewport.classList.add("rich-document");
    else if (mime.startsWith("audio/")) viewport.style.height = "64px"; else viewport.style.aspectRatio = mime === "application/pdf" ? "4 / 5" : "16 / 9";
  }
  viewport.setAttribute("aria-label", `${file.name} preview`);
  const label = document.createElement("p"); label.textContent = "Loading preview…"; viewport.append(label);
  const chunkFailed = () => {
    viewport.dataset.previewReason = CHUNK_FAILED; viewport.dataset.previewState = "waiting";
    viewport.previewStateChanged?.("waiting");
  };
  void installPreview(document).catch(chunkFailed);
  viewport.previewStateChanged = (state) => {
    const failed = state === "waiting" || state === "failed";
    previewReason = failed ? viewport.dataset.previewReason ?? "" : "";
    if (!image) viewport.style.display = failed ? "none" : "grid";
    else if (failed) setHtml(viewport, trustedHtml(BROKEN_IMAGE));
    else if (state !== "ready") viewport.replaceChildren(label);
    updateNote();
  };
  viewport.loadPreview = async () => {
    try {
      const { loadMedia } = await import("./rich-media");
      await loadMedia(viewport, file, fetchView, options.explain);
    } catch { chunkFailed(); }
  };
  if (image) {
    // The file card's plate and name give way to the picture; the sheet stays its link.
    sheet.classList.add("sheet-image"); sheet.querySelector(".plate")?.remove();
    sheet.prepend(viewport); root.append(sheet);
  } else root.append(sheet, viewport);
  return root;
}

/** Only transient failures on this machine retry; loaded media keeps its node. */
export function retryAttachmentPreviews(root: ParentNode, machineId: string): void {
  for (const preview of root.querySelectorAll<Preview>("commander-media-preview")) {
    if (preview.machineId !== machineId) continue;
    if (preview.retryPreview) preview.retryPreview();
    else void installPreview(preview.ownerDocument).catch(() => { /* Next reconnect can retry the chunk. */ });
  }
}
