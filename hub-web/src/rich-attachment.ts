import type { ArtifactViewResult } from "./artifact-open";
import type { ArtifactRef } from "./types";
import { setHtml, trustedHtml } from "./html";
import type { StageItem } from "./stage";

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
const INLINE_MIME = /^(image\/(png|jpeg|gif|webp|avif|svg\+xml)|video\/(mp4|webm|ogg)|audio\/(mpeg|mp4|ogg|opus|wav|webm)|application\/pdf)$/;
const mimeOf = (file: ArtifactRef) => file.mime.split(";")[0]!.trim().toLowerCase();
/** A machine file read as a document; a published page has its own frame (attachment-sheet.ts). */
const localDocument = (file: ArtifactRef) => file.artifact_id.startsWith("file-") && /^text\/(html|markdown)$/.test(mimeOf(file));
const previewed = (file: ArtifactRef) => INLINE_MIME.test(mimeOf(file)) || localDocument(file);

type FetchFile = (file: ArtifactRef) => Promise<ArtifactViewResult | undefined>;

/** The files of a turn the Stage can show: everything previewed inline, and a published page. */
export function stageItems(files: readonly ArtifactRef[], fetchView: FetchFile, fetchOriginal?: FetchFile): StageItem[] {
  return pairClips(files.filter(file => previewed(file) || mimeOf(file) === "text/html")
    .map(file => ({ file, fetchView: () => fetchView(file), ...(fetchOriginal ? { fetchOriginal: () => fetchOriginal(file) } : {}) })));
}

/** Two clips drawn one after the other, named alike but for "before" and "after", open as one synced comparison. */
export function pairClips(items: readonly StageItem[]): StageItem[] {
  const rest = (item: StageItem | undefined, word: RegExp) => item && !item.before && mimeOf(item.file).startsWith("video/") && word.test(item.file.name) ? item.file.name.replace(word, "") : undefined;
  const paired: StageItem[] = [];
  for (const item of items) {
    const before = paired.at(-1), name = rest(item, /after/i);
    // `kind` keeps the pair out of the picture comparison, which is what a Before alone would name.
    if (before && name !== undefined && name === rest(before, /before/i)) paired[paired.length - 1] = { ...item, kind: "video", before };
    else paired.push(item);
  }
  return paired;
}

/** Reserve media's final viewport before any lazy code, URL or bytes arrive. `gallery` is the turn the Stage walks. */
export function inlineAttachment(sheet: HTMLElement, file: ArtifactRef, fetchView: () => Promise<ArtifactViewResult | undefined>, options: { machineId?: string; available?: () => boolean; gallery?: () => readonly StageItem[]; explain?: (refusal: Extract<ArtifactViewResult, { ok: false }>) => string } = {}): HTMLElement {
  const mime = mimeOf(file);
  const image = INLINE_IMAGE_MIME.test(mime);
  const page = mime === "text/html" && !localDocument(file);
  const textDocument = localDocument(file);
  if (!previewed(file) && !page) return sheet;
  const document = sheet.ownerDocument;
  // A published page arrives as a figure around its card; the card is what is pressed and named.
  const card = sheet.querySelector<HTMLElement>("a.sheet") ?? sheet;
  const note = document.createElement("span"); note.className = "preview-note"; note.setAttribute("role", "status"); note.setAttribute("aria-label", "Preview status");
  let viewerUnavailable = false, previewReason = "";
  const updateNote = () => {
    const label = card.dataset.label ?? file.name;
    const previousLabel = `${label}. ${note.textContent}`;
    const message = viewerUnavailable ? "The viewer didn't open. Try again." : previewReason;
    if (message) {
      if (note.textContent !== message) note.textContent = message;
      // A failed image says why inside its own box; every other note sits under the card.
      const host = image && previewReason && !viewerUnavailable ? viewport : card.querySelector(".ftext");
      if (note.parentElement !== host) host?.append(note);
      card.setAttribute("aria-label", `${label}. ${message}`);
    } else {
      note.remove();
      if (card.getAttribute("aria-label") === previousLabel) card.setAttribute("aria-label", label);
    }
  };
  /** The picture a card of the turn already shows, for the Stage's filmstrip. */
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
    // A file this machine couldn't show keeps its Open: the hosted copy, or the reason on the card.
    if (previewReason) return;
    event.preventDefault();
    const turn = options.gallery?.() ?? [];
    const at = turn.findIndex(item => [item, item.before].some(side => side?.file.artifact_id === file.artifact_id));
    const items = (at < 0 ? [{ file, fetchView }] : turn).map(item => ({ ...item, thumb: item.thumb ?? shown(item.file.artifact_id) }));
    void import("./stage").then(({ openStage }) => {
      if (!sheet.isConnected) return;
      openStage(card, items, Math.max(0, at));
      viewerUnavailable = false; updateNote();
    }).catch(() => {
      viewerUnavailable = true; updateNote();
    });
  });
  // A published page keeps the frame attachment-sheet.ts drew under its card.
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
  // A clip's studio names itself to the Stage as it loads, ahead of the first press; until then the Stage has a plain player.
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
