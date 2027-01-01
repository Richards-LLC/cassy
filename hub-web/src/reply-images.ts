import { artifactRefusal, betweenDownloads, downloadArtifact, downloadFailure, type ArtifactViewResult } from "./artifact-open";
import { attachmentSize, attachmentTypeMark, downloads } from "./attachment-sheet";
import type { ArtifactRef } from "./types";
import { contactSheet, imageCompare } from "./image-compare";
import { copyCollapsed, mediaWindow } from "./media-window";
import { viewerFailure } from "./viewer-chunk";
import { pairClips } from "./rich-attachment";
import type { StageItem, StageSource } from "./stage";

type Openers = Map<HTMLElement, () => StageItem | undefined>;
const replyOpeners = new WeakMap<readonly HTMLElement[], Openers>();
const drawnBy = new WeakMap<HTMLElement, Openers>();
const pairs = new WeakMap<Element, StageItem>();
const REPLY = ".reply-markdown-document, .conversation-turn";
const OPENER = ".markdown-image, .reply-file-card, .code-frame";

/** An embedded Markdown document owns its own media, even after its card moves to a new turn. */
export function withinReply(reply: Element, selector: string): HTMLElement[] {
  return [...reply.querySelectorAll<HTMLElement>(selector)].filter(node => node.closest(REPLY) === reply);
}

function openersOf(nodes: readonly HTMLElement[]): Openers {
  let openers = replyOpeners.get(nodes);
  if (!openers) replyOpeners.set(nodes, openers = new Map());
  return openers;
}

function register(openers: Openers, node: HTMLElement, item: () => StageItem | undefined): void {
  openers.set(node, item); drawnBy.set(node, openers);
}

export function registerReplyOpener(node: HTMLElement, item: () => StageItem | undefined): void {
  register(new Map(), node, item);
}

export function replyStage(pressed: HTMLElement): { items: StageItem[]; index: number } {
  const reply = pressed.closest(REPLY);
  const drawn = reply
    ? withinReply(reply, OPENER).filter(node => drawnBy.has(node))
    : [...drawnBy.get(pressed)?.keys() ?? []].filter(node => node.isConnected)
      .sort((a, b) => a.compareDocumentPosition(b) & 4  ? -1 : 1);
  const items: StageItem[] = []; let index = 0;
  for (const node of drawn) {
    const item = drawnBy.get(node)!.get(node)!();
    if (!item) continue;
    let at = items.indexOf(item);
    if (at < 0) at = items.push(item) - 1;
    if (node === pressed) index = at;
  }
  const chosen = items[index], paired = pairClips(items);
  return { items: paired, index: Math.max(0, paired.findIndex(item => item === chosen || item.before === chosen || item.file === chosen?.file)) };
}

const IMAGE_PATH = /\.(png|jpe?g|webp|gif|avif|svg)$/i;
const REMOTE_IMAGE = /^https:\/\/[^\s/@]+(?:[/?#]|$)/i;
const PATH_CONTROL = /[\x00-\x1f\x7f-\x9f]/;

export function base64Url(text: string): string {
  let binary = "";
  for (const byte of new TextEncoder().encode(text)) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function unwrapLinkTarget(target: string): string {
  return target.startsWith("<") && target.endsWith(">") ? target.slice(1, -1) : target;
}

export function imageReference(url: string): string | undefined {
  const target = unwrapLinkTarget(url.trim()), value = localFileUrlPath(target) ?? target;
  if (!value || /[<>"]/.test(value) || PATH_CONTROL.test(value) || value.length > 2_048) return undefined;
  const artifact = /^artifact:([A-Za-z0-9_-]{1,200})$/.exec(value);
  if (artifact) return artifact[1];
  if (REMOTE_IMAGE.test(value)) return /\s/.test(value) ? undefined : value;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith("//") || !IMAGE_PATH.test(value)) return undefined;
  return fileReference(value) ?? `local-${base64Url(value)}`;
}

export function referencePath(reference: string): string | undefined {
  const encoded = /^(?:local|file)-([A-Za-z0-9_-]+)$/.exec(reference)?.[1];
  if (!encoded) return undefined;
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(encoded.replace(/-/g, "+").replace(/_/g, "/")), byte => byte.charCodeAt(0)));
  } catch { return undefined; }
}

export function showNaturalAspect(box: HTMLElement, image: HTMLImageElement, vector = false): void {
  const { naturalWidth: width, naturalHeight: height } = image;
  if (!width || !height) return;
  box.style.setProperty("--media-ratio", String(width / height));
  if (!vector) box.style.setProperty("--media-width", `${width}px`);
}

function unavailable(document: Document, label: readonly (Node | string)[], reason = "Preview unavailable. Check file access or reload to try again."): HTMLElement {
  const note = document.createElement("span");
  note.className = "preview-note";
  note.append(...label, ` · ${reason}`);
  return note;
}

export const NO_CONNECTION = "No connection to the machine right now. This loads when it's back.";
const waiting = new Set<() => void>();
let reconnects = 0;

/** Loads reply images and file cards that found no connection. They may be scrolled out of the document. */
export function retryReplyMedia(): void {
  reconnects += 1;
  const loads = [...waiting]; waiting.clear();
  for (const load of loads) load();
}

/** `since` is `reconnects` when the load began: a reconnect it missed retries now. */
function loadOnReconnect(load: () => void, since: number): void {
  if (since === reconnects) waiting.add(load); else load();
}

function unanswered(result: ArtifactViewResult | undefined): boolean {
  return !result || (!result.ok && result.status === 0);
}

function showWaiting(node: HTMLElement, ...label: string[]): void {
  const note = node.ownerDocument.createElement("span");
  note.className = "preview-note"; note.textContent = label.join(" · ");
  node.dataset.state = "waiting"; node.setAttribute("aria-description", note.textContent);
  node.append(note);
}

function clearWaiting(node: HTMLElement): void {
  if (node.dataset.state !== "waiting") return;
  delete node.dataset.state; node.removeAttribute("aria-description");
  node.querySelector(":scope > .preview-note")?.remove();
}

function imageLabel(button: HTMLElement): string {
  const reference = button.dataset.imageRef!;
  return referencePath(reference) ?? (REMOTE_IMAGE.test(reference) ? reference : button.querySelector("img")!.alt || "Image");
}

function showAsText(button: HTMLElement): void {
  const note = unavailable(button.ownerDocument, [imageLabel(button)]);
  const sheet = button.parentElement;
  if (sheet?.matches(".contact-sheet")) {
    note.classList.add("contact-sheet-source");
    button.replaceWith(note);
    const count = sheet.querySelectorAll(":scope > .markdown-image").length;
    if (count) sheet.setAttribute("aria-label", count === 1 ? "1 image" : `${count} images`);
    else {
      sheet.removeAttribute("aria-label");
      sheet.removeAttribute("role");
    }
    return;
  }
  const compare = button.closest(".image-compare");
  if (compare) compare.replaceWith(...compare.querySelectorAll(".markdown-image"));
  button.replaceWith(note);
}

function watchImage(button: HTMLElement): void {
  const image = button.querySelector("img")!;
  button.dataset.state = "loading";
  image.onload = () => {
    button.dataset.state = "ready";
    const vector = /\.svg\b/i.test(button.dataset.imageSource ?? "");
    showNaturalAspect(button, image, vector);
    const compare = button.closest<HTMLElement>(".image-compare");
    if (compare && image.naturalWidth / image.naturalHeight > Number(compare.style.getPropertyValue("--media-ratio") || 0)) showNaturalAspect(compare, image, vector);
  };
  image.onerror = () => showAsText(button);
}

export function imagePlaceholder(document: Document, alt: string, reference: string, source: string): HTMLElement {
  const button = document.createElement("button");
  button.type = "button"; button.className = "markdown-image"; button.dataset.imageRef = reference; button.dataset.imageSource = source;
  button.setAttribute("aria-label", alt ? `${alt}. Enlarge image` : "Enlarge image");
  const image = document.createElement("img");
  image.alt = alt; image.setAttribute("loading", "lazy"); image.setAttribute("decoding", "async"); image.referrerPolicy = "no-referrer"; image.draggable = false;
  button.append(image);
  if (REMOTE_IMAGE.test(reference)) { watchImage(button); image.src = reference; }
  return button;
}

export function pairReplyImages(nodes: HTMLElement[]): HTMLElement[] {
  const document = nodes[0]?.ownerDocument;
  if (!document) return nodes;
  const fragment = document.createDocumentFragment(); fragment.append(...nodes);
  const images = [...fragment.querySelectorAll<HTMLElement>(".markdown-image")];
  const adjacent = (first: HTMLElement, second: HTMLElement) => {
    const gap = document.createRange(); gap.setStartAfter(first); gap.setEndBefore(second);
    const between = gap.cloneContents();
    return !between.textContent?.trim() && [...between.querySelectorAll("*")].every(node => node.tagName === "P");
  };
  const gather = (together: readonly HTMLElement[], arrange: () => HTMLElement) => {
    const parents = together.map(image => image.parentElement!);
    for (let at = 1; at < together.length; at++) {
      const gap = document.createRange(); gap.setStartAfter(together[at - 1]!); gap.setEndBefore(together[at]!);
      gap.deleteContents();
    }
    const marker = document.createTextNode(""); together[0]!.before(marker);
    marker.replaceWith(arrange());
    for (const parent of parents) if (parent.tagName === "P" && !parent.children.length && !parent.textContent?.trim()) parent.remove();
  };
  const inWindow = (media: HTMLElement, name: string, shown: readonly HTMLElement[]) => mediaWindow(media, name, JSON.stringify(shown.map(image => image.dataset.imageSource)));
  const loose: HTMLElement[][] = [];
  for (let index = 0; index < images.length; index++) {
    const before = images[index]!, after = images[index + 1];
    if (after && /^before/i.test(before.querySelector("img")!.alt) && /^after/i.test(after.querySelector("img")!.alt) && adjacent(before, after)) {
      gather([before, after], () => inWindow(imageCompare(before, after), "Before / After", [before, after]));
      loose.push([]); index++;
    } else if (loose.at(-1)?.length && adjacent(loose.at(-1)!.at(-1)!, before)) loose.at(-1)!.push(before);
    else loose.push([before]);
  }
  for (const run of loose) {
    if (run.length >= 3) gather(run, () => inWindow(contactSheet(run), "Images", run));
    else for (const image of run) inWindow(image, image.querySelector("img")!.alt || "Image", [image]);
  }
  return [...fragment.children] as HTMLElement[];
}

export function hydrateReplyImages(nodes: readonly HTMLElement[], resolveOnMachine: (reference: string) => Promise<ArtifactViewResult | undefined>): void {
  const buttons = nodes.flatMap(node => [...(node.matches(".markdown-image") ? [node] : []), ...node.querySelectorAll<HTMLButtonElement>(".markdown-image")]);
  const openers = openersOf(nodes);
  const ready = (button?: HTMLElement): button is HTMLElement => button?.dataset.state === "ready";
  const resolve = (reference: string): Promise<ArtifactViewResult | undefined> => REMOTE_IMAGE.test(reference)
    ? Promise.resolve({ ok: true, view: { artifact_id: reference, url: reference } }) : resolveOnMachine(reference);
  const source = (button: HTMLElement): StageSource => {
    const image = button.querySelector("img")!, reference = button.dataset.imageRef!;
    return { file: { artifact_id: reference, name: image.alt || "Image", mime: "image/*", size_bytes: 0, sha256: "" }, fetchView: () => resolve(reference), thumb: image.src };
  };
  for (const button of buttons) {
    const reference = button.dataset.imageRef!;
    if (!REMOTE_IMAGE.test(reference)) {
      let refreshed = false;
      const load = () => {
        const since = reconnects;
        clearWaiting(button); watchImage(button);
        void resolve(reference).catch(() => undefined).then(result => {
          if (result?.ok) {
            const image = button.querySelector("img")!, expires = Date.parse(result.view.expires_at ?? "");
            // A lazy image below the fold can outlive its ticket before the browser asks for it.
            image.onerror = () => {
              if (refreshed || !(expires <= Date.now())) { showAsText(button); return; }
              refreshed = true; load();
            };
            image.src = result.view.url;
          } else if (unanswered(result)) {
            showWaiting(button, imageLabel(button), NO_CONNECTION);
            loadOnReconnect(load, since);
          } else showAsText(button);
        });
      };
      load();
    }
    register(openers, button, () => {
      if (!ready(button)) return undefined;
      const compare = button.closest(".image-compare");
      const [before, after] = compare ? [...compare.querySelectorAll<HTMLElement>(".markdown-image")] : [];
      if (!compare || !ready(before) || !ready(after)) return source(button);
      let pair = pairs.get(compare);
      if (!pair) pairs.set(compare, pair = { ...source(after), before: source(before) });
      return pair;
    });
    button.onclick = event => {
      if (!ready(button)) return;
      event.preventDefault();
      const { items, index } = replyStage(button);
      void import("./stage").then(({ openStage }) => openStage(button, items, index)).catch(async error => {
        let note = button.querySelector<HTMLElement>(".preview-note");
        if (!note) {
          note = button.ownerDocument.createElement("span");
          note.className = "preview-note";
          button.append(note);
        }
        note.textContent = await viewerFailure(button.ownerDocument, error);
      });
    };
  }
}

export function hydrateReplyFences(nodes: readonly HTMLElement[], resolve: (reference: string, page?: boolean) => Promise<ArtifactViewResult | undefined>): void {
  for (const pre of nodes.flatMap(node => [...node.querySelectorAll<HTMLPreElement>("pre[data-fence]")])) {
    void import("./rich-code").then(({ enhanceCode }) => enhanceCode(pre, pre.dataset.fence!, resolve)).catch(() => { pre.dataset.richState = "fallback"; });
  }
}

export function isLocalFilePath(path: string): boolean {
  return path.startsWith("/") && !path.startsWith("//") && !PATH_CONTROL.test(path);
}

export function localFileUrlPath(target: string): string | undefined {
  const match = /^file:\/\/(?:localhost)?(\/[^?#\\]*)(?:#.*)?$/i.exec(target);
  if (!match || PATH_CONTROL.test(target)) return undefined;
  try {
    const path = decodeURIComponent(match[1]!);
    return isLocalFilePath(path) ? path : undefined;
  } catch {
    return undefined;
  }
}

export const hasPreview = (path: string): boolean => /\.(png|jpe?g|webp|gif|avif|svg|mp4|m4v|webm|mp3|wav|m4a|ogg|opus|pdf|html?|md|markdown)$/i.test(path);

export function fileReference(path: string): string | undefined {
  return isLocalFilePath(path) && path.length <= 2_048
    && !/[<>]/.test(path) && (hasPreview(path) || /\.(xlsx|csv|docx|pptx|zip|txt|json)$/i.test(path))
    ? `file-${base64Url(path)}` : undefined;
}

export function bareFilePathAt(source: string, index: number): string | undefined {
  if (index > 0 && !/[\s(]/.test(source[index - 1]!)) return undefined;
  const path = /^\/[^\s<>"`\[\]]+/.exec(source.slice(index))?.[0]?.replace(/[.,;:!?)*]+$/, "");
  return path && fileReference(path) ? path : undefined;
}

export function filePlaceholder(document: Document, path: string, fallback: Node, label?: string): HTMLElement | undefined {
  const reference = fileReference(path);
  if (!reference) return undefined;
  const holder = document.createElement("span"); holder.className = "reply-file-pending";
  holder.dataset.fileRef = reference; holder.dataset.filePath = path;
  if (label) holder.dataset.fileLabel = label;
  holder.append(fallback);
  return holder;
}

const PREVIEWED = /^(image\/(png|jpeg|webp|gif|avif|svg\+xml)|video\/(mp4|webm)|audio\/(mpeg|mp4|ogg|opus|wav|webm)|application\/pdf|text\/(html|markdown))$/;
const published = new WeakMap<HTMLElement, readonly HTMLElement[]>();

export function offerDownloadAll(reply: HTMLElement | null, sheets?: readonly HTMLElement[]): void {
  if (!reply) return;
  // Ordinary turns render sheets beside the bubble. Questions render them inside it.
  if (sheets?.length) published.set(reply, sheets);
  const cards = () => withinReply(reply, ".reply-file-card, .sheet-file").concat(published.get(reply) ?? []).filter(card => downloads.has(card));
  const drawn = withinReply(reply, ".reply-file-all")[0], count = cards().length;
  if (count < 2) { drawn?.remove(); return; }
  const document = reply.ownerDocument;
  const row = drawn ?? document.createElement("div"); row.className = "reply-file-all";
  const all = row.querySelector("button") ?? document.createElement("button"); all.type = "button"; all.className = "btn btn-secondary";
  const status = row.querySelector("span") ?? document.createElement("span"); status.className = "preview-note"; status.setAttribute("role", "status");
  all.textContent = `Download all (${count})`;
  all.onclick = async () => {
    // The saves are taken now: a card that leaves the reply while this runs still gets its turn.
    const saves = cards().map(card => downloads.get(card)!); let failed = 0;
    all.disabled = true;
    for (const [at, save] of saves.entries()) {
      if (at) await betweenDownloads();
      status.textContent = `Downloading ${at + 1} of ${saves.length}…`;
      if (!await save().catch(() => false)) failed += 1;
    }
    status.textContent = failed ? `${failed} of ${saves.length} didn't download. Each card says why.` : `${saves.length} downloads started.`;
    all.disabled = false;
  };
  row.append(all, status);
  reply.classList.remove("bub-empty");
  if (!drawn) (reply.querySelector(":scope > .reply-fold-content") ?? reply).append(row);
}

export function hydrateReplyFiles(nodes: readonly HTMLElement[], resolve: (reference: string, page?: boolean) => Promise<ArtifactViewResult | undefined>): void {
  const holders = nodes.flatMap(node => [...(node.matches(".reply-file-pending") ? [node] : []), ...node.querySelectorAll<HTMLElement>(".reply-file-pending")]);
  const openers = openersOf(nodes);
  for (const holder of holders) {
    const reference = holder.dataset.fileRef!, path = holder.dataset.filePath!;
    const document = holder.ownerDocument;
    // A file with nothing to preview that the machine cannot hand over reads as it was written, unless the machine says why.
    const fallback = (reason?: string) => reason || hasPreview(path) ? holder.replaceWith(unavailable(document, [...holder.childNodes], reason)) : holder.replaceWith(...holder.childNodes);
    const load = () => {
      const since = reconnects;
      const wait = (reason: string) => { showWaiting(holder, reason); loadOnReconnect(load, since); };
      clearWaiting(holder);
      void resolve(reference).catch(() => undefined).then(async result => {
        if (unanswered(result)) { wait(NO_CONNECTION); return; }
        if (!result?.ok || result.view.artifact_id !== reference || !result.view.name || !result.view.mime) { fallback(result?.ok ? undefined : artifactRefusal(result?.code)); return; }
        const file: ArtifactRef = { artifact_id: reference, name: result.view.name, mime: result.view.mime, size_bytes: 0, sha256: "" };
        const name = document.createElement("span"); name.className = "reply-file-name"; name.textContent = file.name;
        const label = holder.dataset.fileLabel, size = typeof result.view.size_bytes === "number" ? attachmentSize(result.view.size_bytes) : "";
        const sub = document.createElement("span"); sub.className = "reply-file-sub"; sub.textContent = [label && label !== file.name && label !== path ? label : "", size].filter(Boolean).join(" · ");
        const actions = document.createElement("span"); actions.className = "reply-file-actions";
        const action = (label: string, spoken: string) => {
          const button = document.createElement("button"); button.type = "button"; button.className = "btn"; button.textContent = label; button.setAttribute("aria-label", spoken);
          return button;
        };
        const note = () => { const said = document.createElement("span"); said.className = "preview-note"; said.setAttribute("role", "status"); return said; };
        const unseen = note(), failure = note();
        const save = async () => {
          const saved = await downloadArtifact(document, () => resolve(reference), file.name);
          failure.textContent = saved.ok ? "" : downloadFailure(saved);
          return saved.ok;
        };
        const download = action("Download", `Download ${file.name}`), copy = action("Copy path", `Copy path for ${file.name}`);
        download.onclick = () => { void save(); };
        copy.onclick = () => {
          const clipboard = document.defaultView?.navigator.clipboard;
          void (clipboard ? clipboard.writeText(path) : Promise.reject()).then(() => { copy.textContent = "Copied"; }, () => { copy.textContent = "Copy failed · retry"; });
        };
        let card: HTMLElement, open: HTMLButtonElement | undefined;
        if (PREVIEWED.test(file.mime)) {
          const { inlineAttachment } = await import("./rich-attachment");
          const page = file.mime === "text/html";
          const view = (image?: string) => image ? resolve(image) : resolve(reference, page);
          let initial: ArtifactViewResult | undefined = page ? undefined : result;
          const fetchView = (image?: string) => {
            if (image) return view(image);
            const current = initial; initial = undefined;
            return current?.ok && (!current.view.expires_at || Date.parse(current.view.expires_at) > Date.now())
              ? Promise.resolve(current) : view();
          };
          const preview: HTMLElement = card = inlineAttachment(name, file, fetchView, { gallery: () => replyStage(preview).items });
          copyCollapsed(holder, preview);
          const opens = open = action("Open", `Open ${file.name}`);
          opens.onclick = () => {
            const { items, index } = replyStage(preview);
            void import("./stage").then(({ openStage }) => openStage(opens, items, index)).catch(async error => { failure.textContent = await viewerFailure(document, error); });
          };
          register(openers, preview, () => opens.hidden ? undefined : { file, fetchView: view, fetchDownload: () => resolve(reference), thumb: preview.querySelector<HTMLImageElement>("commander-media-preview img")?.src });
          const viewport = preview.querySelector<HTMLElement & { previewStateChanged?: (state: string) => void }>("commander-media-preview");
          if (viewport) {
            const update = viewport.previewStateChanged;
            viewport.previewStateChanged = state => {
              update?.(state);
              // The machine can still hand over a file the viewer cannot draw: the card stays, says so, and saves it.
              const failed = state === "failed";
              opens.hidden = failed; download.classList.toggle("btn-primary", failed);
              unseen.textContent = failed && !preview.querySelector('[aria-label="Preview status"]') ? viewport.dataset.previewReason || "Preview unavailable." : "";
              if (state !== "waiting") return;
              // No machine to ask: the card leaves the reply until it is back, and Download all counts what is left.
              downloads.delete(preview);
              copyCollapsed(preview, holder);
              preview.replaceWith(holder);
              offerDownloadAll(holder.closest(REPLY));
              wait(viewport.dataset.previewReason || NO_CONNECTION);
            };
          }
          const toggle = preview.querySelector(".media-window-toggle");
          if (toggle) toggle.before(sub); else card.append(sub);
        } else {
          card = document.createElement("div"); card.classList.add("reply-file-deliverable");
          const mark = document.createElement("span"); mark.className = "reply-file-mark"; mark.textContent = attachmentTypeMark(file.mime, file.name); mark.setAttribute("aria-hidden", "true");
          const text = document.createElement("span"); text.className = "reply-file-text"; text.append(name, sub);
          card.append(mark, text);
          download.classList.add("btn-primary");
        }
        card.classList.add("reply-file-card"); card.dataset.filePath = path;
        actions.append(...(open ? [open] : []), download, copy);
        card.append(unseen, actions, failure);
        downloads.set(card, save);
        holder.replaceWith(card);
        offerDownloadAll(card.closest(REPLY));
      }).catch(() => fallback());
    };
    load();
  }
}
