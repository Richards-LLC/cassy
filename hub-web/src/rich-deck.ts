import { LIVE_PAGE } from "./attachment-sheet";
import { fileReference, imageReference } from "./reply-images";
import type { ResolveOnMachine } from "./rich-code";
import type { StageItem } from "./stage";
import { viewerFailure, VIEWER_UPDATED } from "./viewer-chunk";

const MAX_SOURCE = 65_536, MAX_ITEMS = 24, MAX_TITLE = 160, MAX_CAPTION = 500;
const MIME: Record<string, string> = {
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp", gif: "image/gif", avif: "image/avif", svg: "image/svg+xml",
  mp4: "video/mp4", m4v: "video/mp4", webm: "video/webm", mp3: "audio/mpeg", wav: "audio/wav", m4a: "audio/mp4", ogg: "audio/ogg", opus: "audio/opus",
  pdf: "application/pdf", html: "text/html", htm: "text/html", md: "text/markdown", markdown: "text/markdown",
};
const ARTIFACT: Record<string, string> = { image: "image/*", page: "text/html", pdf: "application/pdf", video: "video/*", audio: "audio/*" };
const INLINE: Record<string, [kind: string, name: string]> = {
  chart: ["chart", "Chart"], diagram: ["diagram", "Diagram"], mermaid: ["diagram", "Diagram"], diff: ["diff", "Diff"], html: ["live", "Live HTML"],
};

function deckItem(entry: unknown, resolve: ResolveOnMachine): StageItem {
  if (typeof entry !== "object" || entry === null || Array.isArray(entry)) throw new Error("A deck item is an object");
  const { src, ref, kind, source, title, caption } = entry as Record<string, unknown>;
  const text = (value: unknown, limit: number) => {
    if (value === undefined) return undefined;
    if (typeof value !== "string" || !value.trim() || value.length > limit) throw new Error("A title or caption is too long or empty");
    return value.trim();
  };
  const words = { title: text(title, MAX_TITLE), caption: text(caption, MAX_CAPTION) };
  const said = { ...(words.title ? { title: words.title } : {}), ...(words.caption ? { caption: words.caption } : {}) };
  const file = (id: string, name: string, mime: string) => ({ artifact_id: id, name: words.title ?? name, mime, size_bytes: 0, sha256: "" });
  const shown = typeof kind === "string" ? kind.toLowerCase() : "";
  if (source !== undefined) {
    const inline = INLINE[shown];
    if (!inline) throw new Error("Unknown kind of source");
    const written = typeof source === "string" ? source : JSON.stringify(source);
    return inline[0] === "live"
      ? { kind: "live", source: written, file: file(LIVE_PAGE, inline[1], "text/html"), fetchView: () => resolve(LIVE_PAGE, true), ...said }
      : { kind: inline[0], source: written, file: file(`deck-${inline[0]}`, inline[1], "text/plain"), fetchView: async () => undefined, ...said };
  }
  const target = typeof src === "string" ? src.trim() : typeof ref === "string" ? `artifact:${ref.trim()}` : "";
  const artifact = /^artifact:([A-Za-z0-9_-]{1,200})$/.exec(target)?.[1];
  if (artifact) {
    const mime = ARTIFACT[shown || "image"];
    if (!mime) throw new Error("Unknown kind of artifact");
    return { file: file(artifact, artifact, mime), fetchView: () => resolve(artifact, mime === "text/html"), fetchDownload: () => resolve(artifact), ...said };
  }
  const path = fileReference(target), mime = MIME[/\.([a-z0-9]+)$/i.exec(target)?.[1]?.toLowerCase() ?? ""];
  if (path && mime) {
    return { file: file(path, target.slice(target.lastIndexOf("/") + 1), mime), fetchView: (image?: string) => image ? resolve(image) : resolve(path, mime === "text/html"), fetchDownload: () => resolve(path), ...said };
  }
  const image = imageReference(target);
  if (!image) throw new Error("Nothing the Stage can show");
  return { file: file(image, "Image", "image/*"), fetchView: () => image === target ? Promise.resolve({ ok: true, view: { artifact_id: image, url: image } }) : resolve(image), ...said };
}

export function deckCard(document: Document, source: string, name: string, resolve: ResolveOnMachine): HTMLElement {
  if (source.length > MAX_SOURCE) throw new Error("A deck is at most 64 KiB");
  const entries: unknown = JSON.parse(source);
  if (!Array.isArray(entries) || !entries.length || entries.length > MAX_ITEMS) throw new Error("A deck is an array of 1–24 items");
  const items = entries.map(entry => deckItem(entry, resolve));
  const card = document.createElement("figure"); card.className = "rich-deck"; card.dataset.testid = "rich-deck";
  const play = (opener: HTMLElement, at: number) => void import("./stage")
    .then(({ openStage }) => openStage(opener, items, at, { deck: true }))
    .catch(async error => {
      const reason = await viewerFailure(document, error);
      start.textContent = reason === VIEWER_UPDATED ? reason : "Try Play again";
    });
  const head = document.createElement("figcaption"); head.className = "deck-head";
  const title = document.createElement("strong"); title.textContent = name;
  const count = document.createElement("span"); count.className = "deck-count"; count.textContent = `${items.length} ${items.length === 1 ? "item" : "items"}`;
  const start = document.createElement("button"); start.type = "button"; start.className = "btn btn-secondary"; start.textContent = "Play deck";
  start.setAttribute("aria-label", `Play deck: ${name}, ${count.textContent}`);
  start.addEventListener("click", () => play(start, 0));
  head.append(title, count, start);
  const list = document.createElement("ol"); list.className = "deck-items";
  items.forEach((item, at) => {
    const row = document.createElement("li");
    const open = document.createElement("button"); open.type = "button"; open.className = "deck-item";
    const number = document.createElement("span"); number.className = "deck-number"; number.textContent = String(at + 1); number.setAttribute("aria-hidden", "true");
    const label = document.createElement("span"); label.className = "deck-name"; label.textContent = item.title ?? item.file.name;
    open.append(number, label);
    if (item.caption) { const line = document.createElement("span"); line.className = "deck-line"; line.textContent = item.caption; open.append(line); }
    open.addEventListener("click", () => play(open, at));
    row.append(open); list.append(row);
  });
  card.append(head, list);
  return card;
}
