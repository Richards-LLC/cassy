/**
 * Inline images in supervisor replies (cas-85bfb).
 *
 * `![alt](artifact:<id>)` names a published artifact; `![alt](<path>)` names an
 * image file the supervisor saved under its project's artifacts directory.
 * Both resolve only through the publishing machine's session media ticket,
 * which re-proves the file on the machine. `![alt](https://…)` loads straight
 * from its address. Any other scheme stays literal text, and an image that is
 * refused or doesn't load falls back to that same text.
 */
import type { ArtifactViewResult } from "./artifact-open";
import type { ArtifactRef } from "./types";
import { contactSheet, imageCompare } from "./image-compare";
import { pairClips } from "./rich-attachment";
import type { StageItem, StageSource } from "./stage";

/** A reply's openers and what each shows, so its pictures and file cards share the Stage's filmstrip. */
type Openers = Map<HTMLElement, () => StageItem | undefined>;
const replyOpeners = new WeakMap<readonly HTMLElement[], Openers>();
/** The rendering each opener was drawn by. A card outlives it when its bubble is redrawn around it. */
const drawnBy = new WeakMap<HTMLElement, Openers>();
const pairs = new WeakMap<Element, StageItem>();
/** What holds one reply's pictures and cards: a turn's bubble, or a Markdown file drawn as a document. */
const REPLY = ".reply-markdown-document, .conversation-turn";
const OPENER = ".markdown-image, .reply-file-card, .code-frame";

function openersOf(nodes: readonly HTMLElement[]): Openers {
  let openers = replyOpeners.get(nodes);
  if (!openers) replyOpeners.set(nodes, openers = new Map());
  return openers;
}

function register(openers: Openers, node: HTMLElement, item: () => StageItem | undefined): void {
  openers.set(node, item); drawnBy.set(node, openers);
}

/** A fence drawn after its reply was hydrated (a diagram, a chart, a diff, live HTML) joins the reply's walk. */
export function registerReplyOpener(node: HTMLElement, item: () => StageItem | undefined): void {
  register(new Map(), node, item);
}

/**
 * The reply's items in the order drawn, and where the pressed one sits among
 * them. The reply is read from the page as it stands, so a card kept through a
 * redraw of its bubble still walks with the pictures drawn around it; nodes
 * outside any bubble fall back to the rendering that drew the pressed one.
 */
export function replyStage(pressed: HTMLElement): { items: StageItem[]; index: number } {
  const reply = pressed.closest(REPLY);
  const drawn = reply
    ? [...reply.querySelectorAll<HTMLElement>(OPENER)].filter(node => drawnBy.has(node) && node.closest(REPLY) === reply)
    : [...drawnBy.get(pressed)?.keys() ?? []].filter(node => node.isConnected)
      .sort((a, b) => a.compareDocumentPosition(b) & 4 /* b follows a */ ? -1 : 1);
  const items: StageItem[] = []; let index = 0;
  for (const node of drawn) {
    const item = drawnBy.get(node)!.get(node)!();
    if (!item) continue;
    // Both halves of a comparison open the one comparison.
    let at = items.indexOf(item);
    if (at < 0) at = items.push(item) - 1;
    if (node === pressed) index = at;
  }
  // Either clip of a Before and After pair opens the one comparison.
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

/** The machine-side reference an image URL names, or undefined to keep it as text. */
export function imageReference(url: string): string | undefined {
  const value = url.trim();
  if (!value || /[\s<>"]/.test(value) || value.length > 2_048) return undefined;
  const artifact = /^artifact:([A-Za-z0-9_-]{1,200})$/.exec(value);
  if (artifact) return artifact[1];
  if (REMOTE_IMAGE.test(value)) return value;
  // Any other scheme (http:, data:, file:, javascript:) or a protocol-relative URL is never fetched.
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith("//") || !IMAGE_PATH.test(value)) return undefined;
  return `local-${base64Url(value)}`;
}

/** The machine path a `local-…` or `file-…` reference names. */
export function referencePath(reference: string): string | undefined {
  const encoded = /^(?:local|file)-([A-Za-z0-9_-]+)$/.exec(reference)?.[1];
  if (!encoded) return undefined;
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(encoded.replace(/-/g, "+").replace(/_/g, "/")), byte => byte.charCodeAt(0)));
  } catch { return undefined; }
}

/** Give a loaded image's box the image's own shape; a raster is never drawn past its own size. */
export function showNaturalAspect(box: HTMLElement, image: HTMLImageElement, vector = false): void {
  const { naturalWidth: width, naturalHeight: height } = image;
  if (!width || !height) return;
  box.style.setProperty("--media-ratio", String(width / height));
  if (!vector) box.style.setProperty("--media-width", `${width}px`);
}

function showAsText(button: HTMLElement): void {
  const source = button.dataset.imageSource ?? "";
  const sheet = button.parentElement;
  if (sheet?.matches(".contact-sheet")) {
    const row = button.ownerDocument.createElement("span");
    row.className = "contact-sheet-source";
    row.textContent = source;
    button.replaceWith(row);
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
  button.replaceWith(button.ownerDocument.createTextNode(source));
}

function watchImage(button: HTMLElement): void {
  const image = button.querySelector("img")!;
  button.dataset.state = "loading";
  image.onload = () => {
    button.dataset.state = "ready";
    const vector = /\.svg\b/i.test(button.dataset.imageSource ?? "");
    showNaturalAspect(button, image, vector);
    // A pair shares one stage, shaped by its wider image.
    const compare = button.closest<HTMLElement>(".image-compare");
    if (compare && image.naturalWidth / image.naturalHeight > Number(compare.style.getPropertyValue("--media-ratio") || 0)) showNaturalAspect(compare, image, vector);
  };
  image.onerror = () => showAsText(button);
}

/**
 * The placeholder the Markdown renderer emits; a machine's image loads once the
 * machine resolves it, an `https` one at once. `.markdown-image` reserves a box
 * until the image arrives with its own shape.
 */
export function imagePlaceholder(document: Document, alt: string, reference: string, source: string, compareReference?: string): HTMLElement {
  const button = document.createElement("button");
  button.type = "button"; button.className = "markdown-image"; button.dataset.imageRef = reference; button.dataset.imageSource = source;
  if (compareReference) button.dataset.compareRef = compareReference;
  button.setAttribute("aria-label", alt ? `${alt}. Enlarge image` : "Enlarge image");
  const image = document.createElement("img");
  image.alt = alt; image.setAttribute("loading", "lazy"); image.setAttribute("decoding", "async"); image.referrerPolicy = "no-referrer"; image.draggable = false;
  button.append(image);
  if (REMOTE_IMAGE.test(reference)) { watchImage(button); image.src = reference; }
  return button;
}

/**
 * Only whitespace may separate a Before image from its After image, or the
 * three or more pictures of a contact sheet.
 */
export function pairReplyImages(nodes: HTMLElement[]): HTMLElement[] {
  const document = nodes[0]?.ownerDocument;
  if (!document) return nodes;
  const fragment = document.createDocumentFragment(); fragment.append(...nodes);
  const images = [...fragment.querySelectorAll<HTMLElement>(".markdown-image")];
  const adjacent = (first: HTMLElement, second: HTMLElement) => {
    const gap = document.createRange(); gap.setStartAfter(first); gap.setEndBefore(second);
    const between = gap.cloneContents();
    // A blank line may cross paragraphs, but never prose, code or list boundaries.
    return !between.textContent?.trim() && [...between.querySelectorAll("*")].every(node => node.tagName === "P");
  };
  /** Draw `together` where its first image stood; paragraphs it emptied go. */
  const gather = (together: readonly HTMLElement[], arrange: () => HTMLElement) => {
    const parents = together.map(image => image.parentElement!);
    // The line breaks that sat between them would each draw as an empty line.
    for (let at = 1; at < together.length; at++) {
      const gap = document.createRange(); gap.setStartAfter(together[at - 1]!); gap.setEndBefore(together[at]!);
      gap.deleteContents();
    }
    const marker = document.createTextNode(""); together[0]!.before(marker);
    marker.replaceWith(arrange());
    for (const parent of parents) if (parent.tagName === "P" && !parent.children.length && !parent.textContent?.trim()) parent.remove();
  };
  const loose: HTMLElement[][] = [];
  for (let index = 0; index < images.length; index++) {
    const before = images[index]!, after = images[index + 1];
    if (after && /^before/i.test(before.querySelector("img")!.alt) && /^after/i.test(after.querySelector("img")!.alt) && adjacent(before, after)) {
      for (const image of [before, after]) if (image.dataset.compareRef) image.dataset.imageRef = image.dataset.compareRef;
      gather([before, after], () => imageCompare(before, after));
      loose.push([]); index++;
    } else if (loose.at(-1)?.length && adjacent(loose.at(-1)!.at(-1)!, before)) loose.at(-1)!.push(before);
    else loose.push([before]);
  }
  for (const run of loose) if (run.length >= 3) gather(run, () => contactSheet(run));
  return [...fragment.children] as HTMLElement[];
}

/** Point each placeholder at its machine-issued URL; a refusal becomes the reply's own text. */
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
      watchImage(button);
      void resolve(reference).then(result => {
        if (result?.ok) button.querySelector("img")!.src = result.view.url; else showAsText(button);
      }, () => showAsText(button));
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
      void import("./stage").then(({ openStage }) => openStage(button, items, index));
    };
  }
}

/** A deck or live HTML fence draws once its reply has a machine to ask; without one it stays source. */
export function hydrateReplyFences(nodes: readonly HTMLElement[], resolve: (reference: string, page?: boolean) => Promise<ArtifactViewResult | undefined>): void {
  for (const pre of nodes.flatMap(node => [...node.querySelectorAll<HTMLPreElement>("pre[data-fence]")])) {
    void import("./rich-code").then(({ enhanceCode }) => enhanceCode(pre, pre.dataset.fence!, resolve)).catch(() => { pre.dataset.richState = "fallback"; });
  }
}

export function isLocalFilePath(path: string): boolean {
  return path.startsWith("/") && !path.startsWith("//") && !PATH_CONTROL.test(path);
}

/** Strip the URL fragment before decoding so encoded hashes remain part of the path. */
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

/** File cards accept absolute machine paths; the machine decides roots and type. */
export function fileReference(path: string): string | undefined {
  return isLocalFilePath(path) && path.length <= 2_048
    && !/[<>]/.test(path) && /\.(png|jpe?g|webp|gif|avif|svg|mp4|m4v|webm|mp3|wav|m4a|ogg|opus|pdf|html?|md|markdown)$/i.test(path)
    ? `file-${base64Url(path)}` : undefined;
}

/** Bare paths stop at whitespace; spaces belong in inline code or a link target. */
export function bareFilePathAt(source: string, index: number): string | undefined {
  if (index > 0 && !/[\s(]/.test(source[index - 1]!)) return undefined;
  const path = /^\/[^\s<>"`\[\]]+/.exec(source.slice(index))?.[0]?.replace(/[.,;:!?)*]+$/, "");
  return path && fileReference(path) ? path : undefined;
}

export function filePlaceholder(document: Document, path: string, fallback: Node): HTMLElement | undefined {
  const reference = fileReference(path);
  if (!reference) return undefined;
  const holder = document.createElement("span"); holder.className = "reply-file-pending";
  holder.dataset.fileRef = reference; holder.dataset.filePath = path;
  holder.append(fallback);
  return holder;
}

/** Upgrade only after the owning machine admits the path; refusals keep the original DOM. */
export function hydrateReplyFiles(nodes: readonly HTMLElement[], resolve: (reference: string, page?: boolean) => Promise<ArtifactViewResult | undefined>): void {
  const holders = nodes.flatMap(node => [...(node.matches(".reply-file-pending") ? [node] : []), ...node.querySelectorAll<HTMLElement>(".reply-file-pending")]);
  const openers = openersOf(nodes);
  for (const holder of holders) {
    const reference = holder.dataset.fileRef!;
    const fallback = () => holder.replaceWith(...holder.childNodes);
    void resolve(reference).then(async result => {
      if (!result?.ok || result.view.artifact_id !== reference || !result.view.name || !result.view.mime) { fallback(); return; }
      const file: ArtifactRef = { artifact_id: reference, name: result.view.name, mime: result.view.mime, size_bytes: 0, sha256: "" };
      if (!/^(image\/(png|jpeg|webp|gif|avif|svg\+xml)|video\/(mp4|webm)|audio\/(mpeg|mp4|ogg|opus|wav|webm)|application\/pdf|text\/(html|markdown))$/.test(file.mime)) { fallback(); return; }
      const { inlineAttachment } = await import("./rich-attachment");
      const document = holder.ownerDocument;
      const name = document.createElement("span"); name.className = "reply-file-name"; name.textContent = file.name;
      // GH #2987: an HTML file is framed from the machine's page route, never read as media.
      const page = file.mime === "text/html";
      // A Markdown file asks for the images it names through the same session.
      const view = (image?: string) => image ? resolve(image) : resolve(reference, page);
      // An offscreen preview may start after the admission ticket expired.
      let initial: ArtifactViewResult | undefined = page ? undefined : result;
      const fetchView = (image?: string) => {
        if (image) return view(image);
        const current = initial; initial = undefined;
        return current?.ok && (!current.view.expires_at || Date.parse(current.view.expires_at) > Date.now())
          ? Promise.resolve(current) : view();
      };
      const preview = inlineAttachment(name, file, fetchView, { gallery: () => replyStage(preview).items });
      preview.classList.add("reply-file-card");
      // The card's own picture, or a PDF's first page, is its filmstrip tile.
      register(openers, preview, () => ({ file, fetchView: view, thumb: preview.querySelector<HTMLImageElement>("commander-media-preview img")?.src }));
      preview.dataset.filePath = holder.dataset.filePath!;
      const original = [...holder.childNodes];
      const viewport = preview.querySelector<HTMLElement & { previewStateChanged?: (state: string) => void }>("commander-media-preview");
      if (viewport) {
        const update = viewport.previewStateChanged;
        viewport.previewStateChanged = state => {
          if (state === "failed" || state === "waiting") preview.replaceWith(...original);
          else update?.(state);
        };
      }
      const actions = document.createElement("span"); actions.className = "reply-file-actions";
      const open = document.createElement("button"); open.type = "button"; open.className = "btn"; open.textContent = "Open"; open.setAttribute("aria-label", `Open ${file.name}`);
      const copy = document.createElement("button"); copy.type = "button"; copy.className = "btn"; copy.textContent = "Copy path"; copy.setAttribute("aria-label", `Copy path for ${file.name}`);
      open.onclick = () => {
        const { items, index } = replyStage(preview);
        void import("./stage").then(({ openStage }) => openStage(open, items, index)).catch(() => { open.textContent = "Try Open again"; });
      };
      copy.onclick = () => {
        const clipboard = document.defaultView?.navigator.clipboard;
        void (clipboard ? clipboard.writeText(holder.dataset.filePath!) : Promise.reject()).then(() => { copy.textContent = "Copied"; }, () => { copy.textContent = "Copy failed · retry"; });
      };
      actions.append(open, copy); preview.append(actions);
      holder.replaceWith(preview);
    }).catch(fallback);
  }
}
