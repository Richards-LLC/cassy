import { registerTurnRenderer, type TurnRenderContext } from "./conversation-view";
import { mediaBar } from "./media-window";
import { joinSpoken } from "./spoken-names";
import type { ArtifactRef, OperatorReply } from "./types";


const TYPE_MARKS: ReadonlyArray<[RegExp, string]> = [
  [/^application\/pdf$/, "PDF"],
  [/^text\/html$/, "HTML"],
  [/^text\/markdown$/, "MD"],
  [/^text\/csv$/, "CSV"],
  [/^application\/json$/, "JSON"],
  [/^text\/plain$/, "TXT"],
  [/^image\/svg/, "SVG"],
  [/^image\/png$/, "PNG"],
  [/^image\/jpe?g$/, "JPG"],
  [/^application\/zip$/, "ZIP"],
];

export function attachmentTypeMark(mime: string, name: string): string {
  const type = mime.split(";")[0]!.trim().toLowerCase();
  for (const [pattern, mark] of TYPE_MARKS) if (pattern.test(type)) return mark;
  const extension = name.match(/\.([a-z0-9]{1,5})$/i)?.[1];
  if (extension) return extension.toUpperCase();
  const [, subtype] = type.split("/");
  const tail = subtype?.replace(/^(x-|vnd\.)/, "").split(/[.+-]/).pop();
  return tail && tail.length <= 5 ? tail.toUpperCase() : "FILE";
}

export function attachmentSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024; let unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
  return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
}

export const ARTIFACT_LINK_PREFIX = "#artifact:";

interface AttachmentNote {
  readonly text: string;
  readonly machineId?: string;
  readonly transient: boolean;
  readonly restate?: () => string;
  readonly quiet?: boolean;
}
const attachmentNotes = new Map<string, AttachmentNote>();

function applyAttachmentNote(sheet: HTMLAnchorElement, note: string | undefined, announce = true): void {
  const text = sheet.querySelector<HTMLElement>(".ftext");
  let line = sheet.querySelector<HTMLElement>(".fnote");
  if (note === undefined) {
    line?.remove();
  } else if (text) {
    const created = !line;
    if (!line) { line = sheet.ownerDocument.createElement("span"); line.className = "fnote"; line.dataset.testid = "fnote"; }
    // The card sits in the thread's role=log, which is itself a polite live
    // region, so dropping role=status alone still let the log speak the new
    // words. aria-live=off takes the note out of both.
    if (announce) { line.setAttribute("role", "status"); line.removeAttribute("aria-live"); }
    else { line.removeAttribute("role"); line.setAttribute("aria-live", "off"); }
    if (created) text.append(line);
    if (line.textContent !== note) line.textContent = note;
  }
  const label = sheet.dataset.label;
  if (label) sheet.setAttribute("aria-label", note === undefined ? label : `${label}. ${note}`);
}

export function setAttachmentNote(root: ParentNode, artifactId: string, note: string | undefined, options: { machineId?: string; transient?: boolean; restate?: () => string } = {}): number {
  if (note === undefined) attachmentNotes.delete(artifactId);
  else attachmentNotes.set(artifactId, { text: note, transient: options.transient ?? false, ...(options.machineId ? { machineId: options.machineId } : {}), ...(options.restate ? { restate: options.restate } : {}) });
  const sheets = [...root.querySelectorAll<HTMLAnchorElement>("a.sheet[data-artifact-id]")].filter((sheet) => sheet.dataset.artifactId === artifactId);
  for (const sheet of sheets) applyAttachmentNote(sheet, note);
  return sheets.length;
}

export function clearTransientAttachmentNotes(root: ParentNode, machineId: string): number {
  let cleared = 0;
  for (const [artifactId, note] of [...attachmentNotes]) {
    if (!note.transient || note.machineId !== machineId) continue;
    setAttachmentNote(root, artifactId, undefined);
    cleared += 1;
  }
  return cleared;
}

export function restateAttachmentNotes(root: ParentNode, machineId: string): number {
  let changed = 0;
  for (const [artifactId, note] of [...attachmentNotes]) {
    if (!note.restate || note.machineId !== machineId) continue;
    const text = note.restate();
    if (text === note.text) continue;
    attachmentNotes.set(artifactId, { ...note, text, quiet: true });
    for (const sheet of root.querySelectorAll<HTMLAnchorElement>("a.sheet[data-artifact-id]")) {
      if (sheet.dataset.artifactId === artifactId) applyAttachmentNote(sheet, text, false);
    }
    changed += 1;
  }
  return changed;
}

export function artifactHref(attachment: ArtifactRef): string {
  return `${ARTIFACT_LINK_PREFIX}${encodeURIComponent(attachment.artifact_id)}`;
}

export function renderAttachmentSheet(document: Document, attachment: ArtifactRef, supervisor?: string): HTMLAnchorElement {
  const sheet = document.createElement("a");
  sheet.className = "sheet";
  sheet.href = artifactHref(attachment);
  sheet.dataset.artifactId = attachment.artifact_id;
  sheet.dataset.mime = attachment.mime;
  const mark = attachmentTypeMark(attachment.mime, attachment.name);
  const size = attachmentSize(attachment.size_bytes);
  const label = `${joinSpoken([attachment.name, mark, size, supervisor && `from ${supervisor}`])}. Open`;
  sheet.dataset.label = label;
  sheet.setAttribute("aria-label", label);
  sheet.title = [attachment.mime, attachment.size_bytes >= 0 ? `${attachment.size_bytes} bytes` : "", attachment.sha256 ? `sha256 ${attachment.sha256.slice(0, 12)}…` : ""].filter(Boolean).join(" · ");
  const plate = document.createElement("span"); plate.className = "plate"; plate.textContent = mark; plate.setAttribute("aria-hidden", "true");
  const text = document.createElement("span"); text.className = "ftext";
  const name = document.createElement("span"); name.className = "fname"; name.textContent = attachment.name;
  const sub = document.createElement("span"); sub.className = "fsub";
  if (size) sub.append(size);
  text.append(name, sub);
  sheet.append(plate, text);
  const note = attachmentNotes.get(attachment.artifact_id);
  if (note !== undefined) applyAttachmentNote(sheet, note.text, !note.quiet);
  return sheet;
}

export type VisualPageSource = (artifactId: string, context: TurnRenderContext) => Promise<string | undefined>;

let visualPageSource: VisualPageSource | undefined;

export function isVisualPage(attachment: Pick<ArtifactRef, "mime">): boolean {
  return attachment.mime.split(";")[0]!.trim().toLowerCase() === "text/html";
}

function framedPageUrl(document: Document, url: string): string {
  const scheme = document.documentElement.dataset.scheme;
  if (scheme !== "light" && scheme !== "dark") return url;
  const framed = new URL(url, document.baseURI);
  framed.searchParams.set("theme", scheme);
  return framed.href;
}

const framedPages = new WeakMap<HTMLIFrameElement, () => Promise<string | undefined>>();
const liveHtmlByFrame = new WeakMap<HTMLIFrameElement, string>();
const watchedDocuments = new WeakSet<Document>();

function watchPageFrames(document: Document): void {
  const view = document.defaultView;
  if (!view || watchedDocuments.has(document)) return;
  watchedDocuments.add(document);
  const scheme = (iframe: HTMLIFrameElement) => {
    const scheme = document.documentElement.dataset.scheme;
    if (scheme === "light" || scheme === "dark") iframe.contentWindow?.postMessage({ stage: 1, type: "scheme", scheme }, "*");
  };
  view.addEventListener("message", (event) => {
    const data = event.data as { stage?: unknown; type?: unknown; height?: unknown } | null;
    if (data?.stage !== 1 || !event.source) return;
    // An opaque frame has no origin to check: the message counts only when it comes from that frame's own window.
    const iframe = [...document.querySelectorAll("iframe")].find((frame) => (framedPages.has(frame) || liveHtmlByFrame.has(frame)) && frame.contentWindow === event.source);
    if (!iframe) return;
    const html = liveHtmlByFrame.get(iframe);
    if (data.type === "live" && html !== undefined) { iframe.contentWindow?.postMessage({ stage: 1, type: "document", html }, "*"); scheme(iframe); }
    else if (data.type === "size" && typeof data.height === "number" && Number.isFinite(data.height) && data.height > 0) iframe.style.setProperty("--page-height", `${Math.ceil(data.height)}px`);
  });
  let shown = document.documentElement.dataset.scheme;
  new view.MutationObserver(() => {
    if (document.documentElement.dataset.scheme === shown) return;
    shown = document.documentElement.dataset.scheme;
    for (const iframe of document.querySelectorAll("iframe")) {
      if (liveHtmlByFrame.has(iframe)) scheme(iframe);
      void framedPages.get(iframe)?.().then((url) => {
        const next = url && framedPageUrl(document, url);
        if (next && next !== iframe.src && iframe.isConnected) iframe.src = next;
      }, () => {});
    }
  }).observe(document.documentElement, { attributes: true, attributeFilter: ["data-scheme"] });
}

/** What a page may do. Never `allow-same-origin` (Commander's device key) or `allow-top-navigation`. */
export const PAGE_SANDBOX = "allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads allow-pointer-lock allow-presentation";
const LIVE_SANDBOX ="allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads";
export const LIVE_PAGE = "stage-live";

function pageFrame(document: Document, title: string, url: string, sandbox: string): HTMLIFrameElement {
  const iframe = document.createElement("iframe");
  iframe.className = "page-frame";
  iframe.setAttribute("sandbox", sandbox);
  iframe.setAttribute("referrerpolicy", "no-referrer");
  iframe.setAttribute("allow", "");
  iframe.title = title;
  iframe.src = url;
  watchPageFrames(document);
  return iframe;
}

/**
 * The one renderer for a machine page, published or local. The page runs in
 * an opaque origin, set twice: {@link PAGE_SANDBOX} here and the machine's CSP
 * sandbox on the response. Its markup never enters this document: the frame
 * only ever gets a URL on the paired machine's origin, which `pageUrl` mints
 * again when Commander's scheme changes. Threat model:
 * docs/design/hub-web/visual-replies-threat-model.md.
 */
export function sandboxedPageFrame(document: Document, title: string, url: string, pageUrl: () => Promise<string | undefined>): HTMLIFrameElement {
  const iframe = pageFrame(document, title, framedPageUrl(document, url), PAGE_SANDBOX);
  framedPages.set(iframe, pageUrl);
  return iframe;
}

/**
 * HTML a reply wrote in a fence, running as a machine page does: in an opaque
 * origin under the machine's page policy, sized by the same bridge. `url` is
 * the machine's empty live page ({@link LIVE_PAGE}); `html` is posted to that
 * frame's own window when its bridge asks, so the markup never enters this
 * document and nothing is uploaded or stored.
 */
export function liveHtmlFrame(document: Document, title: string, url: string, html: string): HTMLIFrameElement {
  const iframe = pageFrame(document, title, url, LIVE_SANDBOX);
  liveHtmlByFrame.set(iframe, html);
  return iframe;
}

export function renderVisualPage(document: Document, attachment: ArtifactRef, sheet: HTMLAnchorElement, pageUrl: () => Promise<string | undefined>): HTMLElement {
  const figure = document.createElement("figure");
  figure.className = "visual-page";
  figure.dataset.artifactId = attachment.artifact_id;
  const frame = document.createElement("div");
  frame.className = "visual-frame";
  frame.dataset.testid = "visual-frame";
  const status = document.createElement("p");
  status.className = "visual-status";
  status.textContent = "Loading the page…";
  frame.append(status);
  figure.append(mediaBar(figure, attachment.name, sheet), frame);
  let started = false;
  const load = () => {
    if (started) return;
    started = true;
    void pageUrl().then((url) => {
      if (!url) { status.textContent = "This page can't be shown here. Open the file above to try it in a tab."; return; }
      status.remove();
      frame.append(sandboxedPageFrame(document, `${attachment.name}, a page from the supervisor`, url, pageUrl));
    }, () => { status.textContent = "This page can't be shown here. Open the file above to try it in a tab."; });
  };
  const view = document.defaultView;
  if (view && "IntersectionObserver" in view) {
    const observer = new view.IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) { observer.disconnect(); load(); }
    }, { rootMargin: "400px 0px" });
    observer.observe(figure);
  } else {
    load();
  }
  return figure;
}

export const attachmentSheetRenderer = (_reply: OperatorReply, context: TurnRenderContext): HTMLElement => {
  const attachment = context.attachment;
  if (!attachment) throw new Error("attachment renderer called without an attachment");
  const sheet = renderAttachmentSheet(context.document, attachment, context.turn.event.kind === "send" ? "you" : context.spokenSupervisor ? `the ${context.spokenSupervisor}` : context.supervisor);
  const pages = visualPageSource;
  return pages && isVisualPage(attachment) ? renderVisualPage(context.document, attachment, sheet, () => pages(attachment.artifact_id, context)) : sheet;
};

/** Each card and the reply's batch action use the same save and failure message. */
export const downloads = new WeakMap<HTMLElement, () => Promise<boolean>>();

export function installAttachmentSheet(preview?: (sheet: HTMLElement, file: ArtifactRef, context: TurnRenderContext) => HTMLElement, pages?: VisualPageSource, download?: (file: ArtifactRef, context: TurnRenderContext) => Promise<string | undefined>): () => void {
  visualPageSource = pages;
  const unregister = registerTurnRenderer("attachment", (reply, context) => {
    const sheet = attachmentSheetRenderer(reply, context);
    let node = preview ? preview(sheet, context.attachment!, context) : sheet;
    if (download && context.turn.event.kind !== "send") {
      // Beside the sheet, never inside it: the sheet is one link, and it opens the file.
      const file = context.attachment!, document = context.document, shown = node;
      const save = document.createElement("button"); save.type = "button"; save.className = "btn btn-secondary"; save.textContent = "Download"; save.setAttribute("aria-label", `Download ${file.name}`);
      const failure = document.createElement("span"); failure.className = "preview-note"; failure.setAttribute("role", "status");
      const saveFile = async () => {
        const reason = await download(file, context);
        failure.textContent = reason ?? "";
        return !reason;
      };
      save.onclick = () => { void saveFile(); };
      node = document.createElement("div"); node.className = "sheet-file"; node.append(shown, save, failure);
      downloads.set(node, saveFile);
    }
    node.dataset.attachmentSignature = JSON.stringify(context.attachment);
    return node;
  });
  return () => { unregister(); if (visualPageSource === pages) visualPageSource = undefined; };
}
