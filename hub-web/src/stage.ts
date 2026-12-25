import "./stage.css";
import { openArtifact, type ArtifactViewResult } from "./artifact-open";
import { attachmentTypeMark } from "./attachment-sheet";
import { bindModal, closeModal, dismissModal, openModal } from "./modal";
import { compareViewer, imageViewer } from "./stage-image";
import type { ArtifactRef } from "./types";

/** A file and how to ask its machine for a current address. */
export interface StageSource {
  file: ArtifactRef;
  fetchView: () => Promise<ArtifactViewResult | undefined>;
  /** A picture of it the thread already shows, for the filmstrip. */
  thumb?: string;
}

/** One thing the Stage shows: the image viewer's old gallery entry, and more. */
export interface StageItem extends StageSource {
  /** The viewer to use; the file's type decides when this is absent. */
  kind?: string;
  /** A comparison: this is Before and the item's own file is After. */
  before?: StageSource;
  /** The stored copy "Open original" opens, when it is not the view itself. */
  fetchOriginal?: () => Promise<ArtifactViewResult | undefined>;
}

export interface StageHost {
  readonly density: "card" | "stage";
  /** The viewer's own controls, drawn in Commander's bar under the well. */
  readonly tools: HTMLElement;
  /** Aborts when the Stage moves to another item or closes. */
  readonly signal: AbortSignal;
  /** A current address for the item or one of its parts; rejects when the machine refuses it. */
  url(source?: StageSource): Promise<string>;
  /** Walk the turn's items, as ← and → do. */
  step(by: number): void;
}

export interface StageViewer {
  unmount?(): void;
  /** True when the viewer used the key, so the Stage leaves it alone. */
  key?(event: KeyboardEvent): boolean;
  /** The viewer's own keys, said after the Stage's. */
  help?: string;
}

/**
 * Draws one item into `viewport`; a rejection is shown as the item's failure.
 * `viewport` and `host.tools` belong to this one showing of the item: once the
 * Stage moves on they are out of the document, so a late write lands nowhere.
 * A viewer still stops its own downloads and timers when `host.signal` aborts.
 */
export type StageViewerFactory = (viewport: HTMLElement, item: StageItem, host: StageHost) => StageViewer | void | Promise<StageViewer | void>;

const viewers = new Map<string, StageViewerFactory>();

/** Name the viewer for a kind of item; a later registration replaces an earlier one. */
export function registerStageViewer(kind: string, factory: StageViewerFactory): void {
  viewers.set(kind, factory);
}

function kindOf(item: StageItem): string {
  if (item.kind) return item.kind;
  if (item.before) return "compare";
  const mime = item.file.mime.split(";")[0]!.trim().toLowerCase();
  if (mime === "application/pdf") return "pdf";
  if (mime === "text/html" || mime === "text/markdown") return "page";
  return /^(image|video|audio)\//.exec(mime)?.[1] ?? mime;
}

registerStageViewer("image", imageViewer);
registerStageViewer("compare", compareViewer);
registerStageViewer("page", async (viewport, item, host) => {
  const url = await host.url();
  const { documentPreview } = await import("./reply-documents");
  if (host.signal.aborted) return;
  const page = viewport.ownerDocument.createElement("div"); page.className = "stage-page";
  viewport.replaceChildren(page);
  await documentPreview(page, item.file, url, item.fetchView);
});
registerStageViewer("pdf", async (viewport, item, host) => {
  const url = await host.url();
  const { mountPdfViewer } = await import("./rich-pdf");
  if (host.signal.aborted) return;
  const viewer = mountPdfViewer(viewport, { url, name: item.file.name }, { density: host.density });
  // Leaving the item or the Stage stops the download and the parse at once.
  host.signal.addEventListener("abort", viewer.unmount, { once: true });
  try { await viewer.ready; } catch (error) { viewer.unmount(); throw error; }
  return { unmount: viewer.unmount };
});
for (const tag of ["video", "audio"] as const) registerStageViewer(tag, async (viewport, item, host) => {
  const url = await host.url();
  const player = viewport.ownerDocument.createElement(tag);
  player.controls = true; player.preload = "metadata"; player.setAttribute("aria-label", item.file.name);
  if (player instanceof HTMLVideoElement) player.playsInline = true;
  const stop = () => { player.pause(); player.removeAttribute("src"); player.load(); };
  const loaded = new Promise<void>((resolve, reject) => {
    player.addEventListener("loadedmetadata", () => resolve(), { once: true });
    player.addEventListener("error", () => reject(new Error("Clip unavailable")), { once: true });
    // A clip left before it answered stops buffering.
    host.signal.addEventListener("abort", () => { stop(); reject(new Error("Clip left")); }, { once: true });
  });
  player.src = url; viewport.replaceChildren(player);
  await loaded;
  return { unmount: stop };
});

/** A comparison is named for both of its pictures. */
const nameOf = (item: StageItem) => item.before ? `${item.before.file.name} / ${item.file.name}` : item.file.name;

const stages = new WeakMap<Document, () => void>();
const HELP = "← → items · Escape close";

/**
 * Show one turn's items full-bleed. Commander owns the chrome: the name, the
 * position, Close, Open original and the filmstrip; a viewer draws only inside
 * the well and its tool bar. Addresses and viewer state live only in this dialog.
 */
export function openStage(opener: HTMLElement, items: readonly StageItem[], selected: number): void {
  if (!items.length) return;
  const document = opener.ownerDocument;
  stages.get(document)?.();
  const scroll = [] as Array<{ node: HTMLElement; top: number; left: number }>;
  for (let node = opener.parentElement; node; node = node.parentElement) scroll.push({ node, top: node.scrollTop, left: node.scrollLeft });
  const element = <K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text = ""): HTMLElementTagNameMap[K] => {
    const node = document.createElement(tag); node.className = className; node.textContent = text;
    return node;
  };
  const button = (className: string, text: string) => { const node = element("button", className, text); node.type = "button"; return node; };
  // `image-viewer` is the theme surface this dialog answers to (surface-tokens.json).
  const dialog = element("dialog", "stage image-viewer");
  dialog.setAttribute("aria-labelledby", "stage-title");
  const title = element("h2", "stage-title"); title.id = "stage-title";
  const position = element("p", "stage-position"); position.setAttribute("aria-live", "polite");
  const names = element("div", "stage-names"); names.append(title, position);
  const original = button("btn btn-quiet", "Open original");
  const close = button("btn btn-secondary", "Close");
  const head = element("header", "stage-head"); head.append(names, original, close);
  let viewport = element("div", "stage-viewport");
  const status = element("p", "stage-status"); status.setAttribute("role", "status");
  const retry = button("btn btn-secondary stage-retry", "Try again"); retry.hidden = true;
  const notice = element("div", "stage-notice"); notice.append(status, retry);
  const well = element("div", "stage-well"); well.append(viewport, notice);
  let tools = element("div", "stage-tools");
  const note = element("p", "stage-note"); note.setAttribute("role", "status");
  const film = element("div", "stage-filmstrip"); film.setAttribute("role", "group"); film.setAttribute("aria-label", "Items in this turn");
  const help = element("p", "stage-help", HELP);
  dialog.append(head, well, tools, note, film, help);

  const tiles = items.map((item, at) => {
    const mime = item.file.mime;
    const tile = button("stage-tile", item.before ? "A | B" : mime.endsWith("/*") ? "IMG" : attachmentTypeMark(mime, item.file.name));
    tile.setAttribute("aria-label", `${nameOf(item)}, ${at + 1} of ${items.length}`);
    if (item.thumb) {
      const thumb = element("img", ""); thumb.alt = ""; thumb.draggable = false; thumb.referrerPolicy = "no-referrer";
      // An address the thread no longer holds leaves the type mark showing.
      thumb.onerror = () => thumb.remove();
      thumb.src = item.thumb; tile.append(thumb);
    }
    tile.onclick = () => { if (at !== index) { index = at; void show(); } };
    return tile;
  });
  film.append(...tiles); film.hidden = items.length < 2;

  let index = Math.max(0, Math.min(items.length - 1, selected));
  let generation = 0, closed = false;
  let life: AbortController | undefined, viewer: StageViewer | undefined;
  const unmount = () => {
    life?.abort(); life = undefined;
    try { viewer?.unmount?.(); } catch { /* A viewer that failed to leave is gone with its nodes. */ }
    viewer = undefined;
  };
  const step = (by: number) => {
    const next = Math.max(0, Math.min(items.length - 1, index + by));
    if (next !== index) { index = next; void show(); }
  };
  const show = async () => {
    const turn = ++generation;
    const item = items[index]!;
    // Focus inside a viewer leaves with it; the keyboard stays in the dialog.
    const held = viewport.contains(document.activeElement) || tools.contains(document.activeElement);
    unmount();
    // Each showing gets a well and a bar of its own: a viewer the Stage has left keeps only the nodes that left with it.
    const fresh = element("div", "stage-viewport"), bar = element("div", "stage-tools");
    viewport.replaceWith(fresh); tools.replaceWith(bar); viewport = fresh; tools = bar;
    if (held) (film.hidden ? close : tiles[index]!).focus({ preventScroll: true });
    title.textContent = nameOf(item);
    position.textContent = `${index + 1} / ${items.length}`;
    tiles.forEach((tile, at) => { if (at === index) tile.setAttribute("aria-current", "true"); else tile.removeAttribute("aria-current"); });
    tiles[index]!.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    dialog.dataset.state = "loading"; dialog.dataset.kind = kindOf(item);
    status.textContent = `Loading ${nameOf(item)}…`; retry.hidden = true; note.textContent = ""; help.textContent = HELP;
    const mine = life = new AbortController();
    const current = () => !closed && turn === generation;
    const host: StageHost = {
      density: "stage", tools: bar, signal: mine.signal, step,
      url: async (source = item) => {
        const result = await source.fetchView();
        // A viewer the Stage has moved on from stops here, before it draws over its successor.
        if (mine.signal.aborted || !result?.ok || result.view.artifact_id !== source.file.artifact_id) throw new Error("File unavailable");
        return result.view.url;
      },
    };
    const factory = viewers.get(kindOf(item));
    try {
      if (!factory) throw new Error("No viewer");
      const mounted = (await factory(fresh, item, host)) ?? undefined;
      if (!current()) { mounted?.unmount?.(); return; }
      viewer = mounted;
      dialog.dataset.state = "ready"; status.textContent = "";
      if (mounted?.help) help.textContent = `${HELP} · ${mounted.help}`;
    } catch {
      if (!current()) return;
      unmount(); viewport.replaceChildren(); tools.replaceChildren();
      dialog.dataset.state = "failed";
      status.textContent = factory ? `Couldn't load ${nameOf(item)}. Try again or choose another item.` : `${nameOf(item)} has no viewer here. Open original to see it.`;
      retry.hidden = !factory;
    }
  };
  // The shared modal returns focus when the dialog closes, ahead of this scroll restore.
  const teardown = () => {
    if (closed) return;
    closed = true; generation++; unmount();
    if (stages.get(document) === replace) stages.delete(document);
    dialog.remove();
    for (const saved of scroll) if (saved.node.isConnected) { saved.node.scrollTop = saved.top; saved.node.scrollLeft = saved.left; }
  };
  const replace = () => { closeModal(dialog); };
  stages.set(document, replace);
  bindModal(dialog);
  dialog.addEventListener("close", teardown);
  close.onclick = () => { dismissModal(dialog); };
  retry.onclick = () => { close.focus({ preventScroll: true }); void show(); };
  original.onclick = () => {
    const item = items[index]!;
    note.textContent = "";
    void openArtifact({
      fetchView: async () => (await (item.fetchOriginal ?? item.fetchView)()) ?? { ok: false, status: 0 },
      openWindow: () => document.defaultView?.open("about:blank", "_blank") ?? null,
      notify: (message, result) => { if (!closed && !result?.ok) note.textContent = message; },
      machineLabel: "that machine",
      fileName: item.file.name,
    });
  };
  dialog.addEventListener("keydown", event => {
    if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return;
    // A field, a slider and a playing clip keep their own arrow keys.
    if (event.target instanceof Element && event.target.closest("input, textarea, select, video, audio, [contenteditable]")) return;
    if (viewer?.key?.(event)) { event.preventDefault(); return; }
    if (!event.shiftKey && (event.key === "ArrowLeft" || event.key === "ArrowRight")) { event.preventDefault(); step(event.key === "ArrowLeft" ? -1 : 1); }
  });
  document.body.append(dialog);
  openModal(dialog, { opener, focus: close });
  void show();
}
