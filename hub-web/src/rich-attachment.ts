import type { ArtifactViewResult } from "./artifact-open";
import type { ArtifactRef } from "./types";
import { setHtml, trustedHtml } from "./html";
import { viewerFailure, VIEWER_OFFLINE } from "./viewer-chunk";
import { mediaBar } from "./media-window";
import type { StageItem } from "./stage";

type Preview = HTMLElement & {
  loadPreview?: () => Promise<void>;
  retryPreview?: () => void;
  machineId?: string;
  available?: () => boolean;
  loadEagerly?: boolean;
  previewStateChanged?: (state: string) => void;
};

function installPreview(document: Document): Promise<void> {
  return import("./rich-media").then(({ installMediaPreviews }) => installMediaPreviews(document));
}

const BROKEN_IMAGE = '<svg class="rich-broken-glyph" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M13 4H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"/><path d="M3 16l5-5 3 3"/><path d="M21 4l-6 6 3 3-5 5"/><circle cx="8.5" cy="8.5" r="1.3"/></svg>';
const INLINE_IMAGE_MIME = /^image\/(png|jpeg|gif|webp|avif|svg\+xml)$/;
const INLINE_MIME = /^(image\/(png|jpeg|gif|webp|avif|svg\+xml)|video\/(mp4|webm|ogg)|audio\/(mpeg|mp4|ogg|opus|wav|webm)|application\/pdf)$/;
const mimeOf = (file: ArtifactRef) => file.mime.split(";")[0]!.trim().toLowerCase();
const localDocument = (file: ArtifactRef) => file.artifact_id.startsWith("file-") && /^text\/(html|markdown)$/.test(mimeOf(file));
const previewed = (file: ArtifactRef) => INLINE_MIME.test(mimeOf(file)) || localDocument(file);

type FetchFile = (file: ArtifactRef) => Promise<ArtifactViewResult | undefined>;

export function stageItems(files: readonly ArtifactRef[], fetchView: FetchFile, fetchOriginal?: FetchFile, fetchDownload?: FetchFile): StageItem[] {
  return pairClips(files.filter(file => previewed(file) || mimeOf(file) === "text/html")
    .map(file => ({ file, fetchView: () => fetchView(file), ...(fetchOriginal ? { fetchOriginal: () => fetchOriginal(file) } : {}), ...(fetchDownload ? { fetchDownload: () => fetchDownload(file) } : {}) })));
}

export function pairClips(items: readonly StageItem[]): StageItem[] {
  const rest = (item: StageItem | undefined, word: RegExp) => item && !item.before && mimeOf(item.file).startsWith("video/") && word.test(item.file.name) ? item.file.name.replace(word, "") : undefined;
  const paired: StageItem[] = [];
  for (const item of items) {
    const before = paired.at(-1), name = rest(item, /after/i);
    if (before && name !== undefined && name === rest(before, /before/i)) paired[paired.length - 1] = { ...item, kind: "video", before };
    else paired.push(item);
  }
  return paired;
}

export function inlineAttachment(sheet: HTMLElement, file: ArtifactRef, fetchView: () => Promise<ArtifactViewResult | undefined>, options: { machineId?: string; available?: () => boolean; gallery?: () => readonly StageItem[]; explain?: (refusal: Extract<ArtifactViewResult, { ok: false }>) => string } = {}): HTMLElement {
  const mime = mimeOf(file);
  const image = INLINE_IMAGE_MIME.test(mime);
  const page = mime === "text/html" && !localDocument(file);
  const textDocument = localDocument(file);
  if (!previewed(file) && !page) return sheet;
  const document = sheet.ownerDocument;
  const card = sheet.querySelector<HTMLElement>("a.sheet") ?? sheet;
  const note = document.createElement("span"); note.className = "preview-note"; note.setAttribute("role", "status"); note.setAttribute("aria-label", "Preview status");
  let viewerUnavailable = "", previewReason = "";
  const updateNote = () => {
    const label = card.dataset.label ?? file.name;
    const previousLabel = `${label}. ${note.textContent}`;
    const message = viewerUnavailable || previewReason;
    if (message) {
      if (note.textContent !== message) note.textContent = message;
      const host = image && previewReason && !viewerUnavailable ? viewport : card.querySelector(".ftext");
      if (note.parentElement !== host) host?.append(note);
      card.setAttribute("aria-label", `${label}. ${message}`);
    } else {
      note.remove();
      if (card.getAttribute("aria-label") === previousLabel) card.setAttribute("aria-label", label);
    }
  };
  const shown = (artifactId: string) => {
    for (const preview of document.querySelectorAll<HTMLElement>("commander-media-preview")) {
      const drawn = preview.dataset.artifactId === artifactId ? preview.querySelector("img") : null;
      if (drawn?.complete && drawn.naturalWidth) return drawn.src;
    }
    return undefined;
  };
  card.addEventListener("click", event => {
    const click = event as MouseEvent;
    if (event.defaultPrevented || click.button !== 0 || click.metaKey || click.ctrlKey || click.shiftKey || click.altKey) return;
    if (previewReason) return;
    event.preventDefault();
    const turn = options.gallery?.() ?? [];
    const at = turn.findIndex(item => [item, item.before].some(side => side?.file.artifact_id === file.artifact_id));
    const items = (at < 0 ? [{ file, fetchView }] : turn).map(item => ({ ...item, thumb: item.thumb ?? shown(item.file.artifact_id) }));
    void import("./stage").then(({ openStage }) => {
      if (!sheet.isConnected) return;
      openStage(card, items, Math.max(0, at));
      viewerUnavailable = ""; updateNote();
    }).catch(async error => {
      viewerUnavailable = await viewerFailure(document, error); updateNote();
    });
  });
  if (page) return sheet;
  const root = document.createElement("div"); root.className = "rich-attachment"; root.dataset.testid = "rich-attachment"; root.style.width = image ? "40rem" : "640px"; root.style.maxWidth = "100%"; root.style.minWidth = "0";
  const viewport = document.createElement("commander-media-preview") as Preview; viewport.className = "rich-media"; viewport.dataset.testid = "rich-media";
  viewport.dataset.artifactId = file.artifact_id;
  viewport.machineId = options.machineId; viewport.available = options.available;
  viewport.loadEagerly = file.artifact_id.startsWith("file-");
  viewport.dataset.previewState = "pending";
  if (image) viewport.classList.add("rich-inline-image");
  else {
    viewport.style.width = "100%"; viewport.style.display = "grid"; viewport.style.overflow = "hidden";
    if (textDocument) viewport.classList.add("rich-document");
    else if (mime.startsWith("audio/")) viewport.style.height = "64px"; else viewport.style.aspectRatio = mime === "application/pdf" ? "4 / 5" : "16 / 9";
  }
  viewport.setAttribute("aria-label", `${file.name} preview`);
  const label = document.createElement("p"); label.textContent = "Loading preview…"; viewport.append(label);
  const chunkFailed = async (error: unknown) => {
    const reason = await viewerFailure(document, error);
    const state = reason === VIEWER_OFFLINE ? "waiting" : "failed";
    viewport.dataset.previewReason = reason; viewport.dataset.previewState = state;
    viewport.previewStateChanged?.(state);
  };
  void installPreview(document).catch(chunkFailed);
  if (mime.startsWith("video/")) void import("./stage-video").catch(() => {});
  else if (mime.startsWith("audio/")) void import("./stage-audio").catch(() => {});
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
    } catch (error) { await chunkFailed(error); }
  };
  if (image) {
    // The picture fills its sheet, so the bar names it: a card's own name moves up there, a link's stays in the link.
    let title: HTMLElement | undefined;
    if (!card.matches("a")) { title = sheet.cloneNode(false) as HTMLElement; title.append(...sheet.childNodes); }
    sheet.classList.add("sheet-image"); sheet.querySelector(".plate")?.remove();
    sheet.prepend(viewport); root.append(mediaBar(root, file.name, title), sheet);
  } else root.append(mediaBar(root, file.name, sheet), viewport);
  return root;
}

export function retryAttachmentPreviews(root: ParentNode, machineId: string): void {
  for (const preview of root.querySelectorAll<Preview>("commander-media-preview")) {
    if (preview.machineId !== machineId) continue;
    if (preview.retryPreview) preview.retryPreview();
    else void installPreview(preview.ownerDocument).catch(() => {  });
  }
}
