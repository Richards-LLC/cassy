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
import { imageCompare } from "./image-compare";

const IMAGE_PATH = /\.(png|jpe?g|webp|gif|avif|svg)$/i;
const REMOTE_IMAGE = /^https:\/\/[^\s/@]+(?:[/?#]|$)/i;
const PATH_CONTROL = /[\x00-\x1f\x7f-\x9f]/;

function base64Url(text: string): string {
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
  const compare = button.closest(".image-compare");
  if (compare) compare.replaceWith(...compare.querySelectorAll(".markdown-image"));
  button.replaceWith(button.ownerDocument.createTextNode(button.dataset.imageSource ?? ""));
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

/** Only whitespace may separate a Before image from its After image. */
export function pairReplyImages(nodes: HTMLElement[]): HTMLElement[] {
  const document = nodes[0]?.ownerDocument;
  if (!document) return nodes;
  const fragment = document.createDocumentFragment(); fragment.append(...nodes);
  const images = [...fragment.querySelectorAll<HTMLElement>(".markdown-image")];
  for (let index = 0; index + 1 < images.length; index++) {
    const before = images[index]!, after = images[index + 1]!;
    if (!/^before/i.test(before.querySelector("img")!.alt) || !/^after/i.test(after.querySelector("img")!.alt)) continue;
    const gap = document.createRange(); gap.setStartAfter(before); gap.setEndBefore(after);
    const between = gap.cloneContents();
    // A blank line may cross paragraphs, but never prose, code or list boundaries.
    if (between.textContent?.trim() || [...between.querySelectorAll("*")].some(node => node.tagName !== "P")) continue;
    const oldParent = after.parentElement!;
    const marker = document.createTextNode(""); before.before(marker);
    for (const image of [before, after]) if (image.dataset.compareRef) image.dataset.imageRef = image.dataset.compareRef;
    marker.replaceWith(imageCompare(before, after));
    if (oldParent.tagName === "P" && !oldParent.children.length && !oldParent.textContent?.trim()) oldParent.remove();
    index++;
  }
  return [...fragment.children] as HTMLElement[];
}

/** Point each placeholder at its machine-issued URL; a refusal becomes the reply's own text. */
export function hydrateReplyImages(nodes: readonly HTMLElement[], resolveOnMachine: (reference: string) => Promise<ArtifactViewResult | undefined>): void {
  const buttons = nodes.flatMap(node => [...(node.matches(".markdown-image") ? [node] : []), ...node.querySelectorAll<HTMLButtonElement>(".markdown-image")]);
  const resolve = (reference: string): Promise<ArtifactViewResult | undefined> => REMOTE_IMAGE.test(reference)
    ? Promise.resolve({ ok: true, view: { artifact_id: reference, url: reference } }) : resolveOnMachine(reference);
  for (const button of buttons) {
    const reference = button.dataset.imageRef!;
    if (!REMOTE_IMAGE.test(reference)) {
      watchImage(button);
      void resolve(reference).then(result => {
        if (result?.ok) button.querySelector("img")!.src = result.view.url; else showAsText(button);
      }, () => showAsText(button));
    }
    button.onclick = event => {
      if (button.dataset.state !== "ready") return;
      event.preventDefault();
      const gallery = buttons.filter(item => item.isConnected && item.dataset.state === "ready");
      void import("./image-viewer").then(({ openImageViewer }) => openImageViewer(button, gallery.map(item => ({
        file: { artifact_id: item.dataset.imageRef!, name: item.querySelector("img")!.alt || "Image", mime: "image/*", size_bytes: 0, sha256: "" },
        fetchView: () => resolve(item.dataset.imageRef!),
      })), gallery.indexOf(button)));
    };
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
      const preview = inlineAttachment(name, file, fetchView);
      preview.classList.add("reply-file-card");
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
      open.onclick = () => { void import("./reply-file-viewer").then(({ openReplyFile }) => openReplyFile(open, file, view)).catch(() => { open.textContent = "Try Open again"; }); };
      copy.onclick = () => {
        const clipboard = document.defaultView?.navigator.clipboard;
        void (clipboard ? clipboard.writeText(holder.dataset.filePath!) : Promise.reject()).then(() => { copy.textContent = "Copied"; }, () => { copy.textContent = "Copy failed · retry"; });
      };
      actions.append(open, copy); preview.append(actions);
      holder.replaceWith(preview);
    }).catch(fallback);
  }
}
