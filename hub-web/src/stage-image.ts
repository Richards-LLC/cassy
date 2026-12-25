import { imageCompare } from "./image-compare";
import type { StageHost, StageItem, StageSource, StageViewer } from "./stage";

const MAX_ZOOM = 8;
/** How much closer the loupe looks than the picture behind it. */
const LOUPE_POWER = 2;
/** A touch this far sideways at fit walks to the neighbouring item. */
export const SWIPE = 48;

function picture(document: Document, source: StageSource): HTMLImageElement {
  const image = document.createElement("img");
  image.alt = source.file.name; image.draggable = false; image.referrerPolicy = "no-referrer";
  return image;
}

/**
 * The image is in the document first, so its bytes arrive at a node that is already laid out.
 * A picture the Stage leaves before it arrives stops downloading.
 */
function loaded(image: HTMLImageElement, url: string, left: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const leave = () => { image.removeAttribute("src"); reject(new Error("Image left")); };
    image.onload = () => { left.removeEventListener("abort", leave); resolve(); };
    image.onerror = () => { left.removeEventListener("abort", leave); reject(new Error("Image unavailable")); };
    left.addEventListener("abort", leave, { once: true });
    image.src = url;
  });
}

/** One picture: fit, zoom to 8×, pan, 1:1, fit width and a loupe. */
export async function imageViewer(viewport: HTMLElement, item: StageItem, host: StageHost): Promise<StageViewer> {
  const document = viewport.ownerDocument;
  const url = await host.url();
  const element = <K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text = ""): HTMLElementTagNameMap[K] => {
    const node = document.createElement(tag); node.className = className; node.textContent = text;
    return node;
  };
  const canvas = element("div", "stage-canvas");
  canvas.setAttribute("role", "region"); canvas.setAttribute("aria-label", "Image inspection"); canvas.tabIndex = 0;
  const image = picture(document, item);
  const lens = element("div", "stage-loupe"); lens.hidden = true; lens.setAttribute("aria-hidden", "true");
  const magnified = element("img", ""); magnified.alt = ""; magnified.draggable = false; magnified.referrerPolicy = "no-referrer";
  lens.append(magnified); canvas.append(image, lens);

  const control = (text: string, name: string | undefined, act: () => void, className = "btn btn-secondary") => {
    const node = element("button", className, text); node.type = "button"; node.disabled = true;
    if (name) node.setAttribute("aria-label", name);
    node.onclick = act;
    return node;
  };
  const output = element("output", "stage-zoom-value", "Fit"); output.setAttribute("aria-label", "Image zoom");
  const zoomOut = control("−", "Zoom out", () => setZoom(zoom - 0.5), "btn btn-secondary btn-icon");
  const zoomIn = control("+", "Zoom in", () => setZoom(zoom + 0.5), "btn btn-secondary btn-icon");
  const fit = control("Fit", "Fit image", () => setZoom(1));
  const actual = control("1:1", "1:1, actual size", () => setZoom(actualSize(), Infinity));
  const width = control("Fit width", undefined, () => fitWidth());
  const loupe = control("Loupe", undefined, () => setLoupe(loupe.getAttribute("aria-pressed") !== "true"), "btn btn-secondary stage-loupe-toggle");
  loupe.setAttribute("aria-pressed", "false");
  const controls = [zoomOut, zoomIn, fit, actual, width, loupe];
  const bar = element("div", "stage-zoom"); bar.setAttribute("role", "group"); bar.setAttribute("aria-label", "Zoom");
  bar.append(zoomOut, output, zoomIn, fit, actual, width, loupe);

  let zoom = 1, x = 0, y = 0, ready = false;
  const pointers = new Map<number, { x: number; y: number }>();
  let swipe: { id: number; x: number; y: number } | undefined;
  let hover: { x: number; y: number } | undefined;
  // The size laid out at fit, not the natural one: an SVG without a pixel size is drawn at another size.
  const actualSize = () => image.clientWidth ? Math.max(1, image.naturalWidth / image.clientWidth) : 1;
  const look = () => {
    const bounds = canvas.getBoundingClientRect(), drawn = image.getBoundingClientRect();
    const inside = hover && drawn.width > 0 && hover.x >= drawn.left && hover.x <= drawn.right && hover.y >= drawn.top && hover.y <= drawn.bottom;
    lens.hidden = !inside || loupe.getAttribute("aria-pressed") !== "true";
    if (lens.hidden || !hover) return;
    const size = lens.offsetWidth, power = zoom * LOUPE_POWER;
    lens.style.transform = `translate(${hover.x - bounds.left - size / 2}px, ${hover.y - bounds.top - size / 2}px)`;
    magnified.style.width = `${image.clientWidth * power}px`;
    magnified.style.transform = `translate(${size / 2 - (hover.x - drawn.left) * LOUPE_POWER}px, ${size / 2 - (hover.y - drawn.top) * LOUPE_POWER}px)`;
  };
  const draw = () => {
    const bounds = canvas.getBoundingClientRect();
    const maxX = Math.max(0, (image.clientWidth * zoom - bounds.width) / 2);
    const maxY = Math.max(0, (image.clientHeight * zoom - bounds.height) / 2);
    x = Math.max(-maxX, Math.min(maxX, x)); y = Math.max(-maxY, Math.min(maxY, y));
    image.style.transform = `translate(${x}px, ${y}px) scale(${zoom})`;
    output.textContent = zoom === 1 ? "Fit" : `${zoom.toFixed(1)}×`;
    canvas.dataset.zoomed = String(zoom > 1);
    for (const node of controls) node.disabled = !ready;
    zoomOut.disabled = !ready || zoom <= 1;
    zoomIn.disabled = !ready || zoom >= MAX_ZOOM;
    look();
  };
  const setZoom = (value: number, most = MAX_ZOOM) => {
    if (!ready) return;
    // 1:1 and fit width may pass 8×; zooming in from there holds, never steps back.
    zoom = Math.max(1, Math.min(value, Math.max(most, zoom)));
    if (zoom === 1) { x = 0; y = 0; }
    draw();
  };
  const fitWidth = () => {
    if (!image.clientWidth) return;
    setZoom(canvas.getBoundingClientRect().width / image.clientWidth, Infinity);
    // A tall screenshot starts at its top.
    y = Infinity; draw();
  };
  const setLoupe = (on: boolean) => { loupe.setAttribute("aria-pressed", String(on)); canvas.dataset.loupe = String(on); look(); };

  canvas.addEventListener("wheel", event => { event.preventDefault(); setZoom(zoom * Math.exp(-event.deltaY * 0.002)); }, { passive: false });
  canvas.addEventListener("pointerdown", event => {
    if (!ready || event.pointerType === "mouse" && event.button !== 0) return;
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
    swipe = pointers.size === 1 && zoom === 1 && event.pointerType === "touch" ? { id: event.pointerId, x: event.clientX, y: event.clientY } : undefined;
    try { canvas.setPointerCapture(event.pointerId); } catch { /* Synthetic or already released pointer. */ }
  });
  canvas.addEventListener("pointermove", event => {
    if (event.pointerType !== "touch") hover = { x: event.clientX, y: event.clientY };
    const previous = pointers.get(event.pointerId);
    if (!previous) { look(); return; }
    const before = [...pointers.values()];
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
    const after = [...pointers.values()];
    if (before.length === 2) {
      const distance = (points: typeof before) => Math.hypot(points[1]!.x - points[0]!.x, points[1]!.y - points[0]!.y);
      const oldDistance = distance(before);
      if (oldDistance > 0) setZoom(zoom * distance(after) / oldDistance);
      x += (event.clientX - previous.x) / 2; y += (event.clientY - previous.y) / 2;
    } else if (zoom > 1) { x += event.clientX - previous.x; y += event.clientY - previous.y; }
    draw();
  });
  const release = (event: PointerEvent) => {
    pointers.delete(event.pointerId);
    const from = swipe?.id === event.pointerId ? swipe : undefined;
    if (from) swipe = undefined;
    if (!from || event.type !== "pointerup" || zoom !== 1) return;
    const across = event.clientX - from.x;
    if (Math.abs(across) >= SWIPE && Math.abs(across) > 2 * Math.abs(event.clientY - from.y)) host.step(across < 0 ? 1 : -1);
  };
  canvas.addEventListener("pointerup", release);
  canvas.addEventListener("pointercancel", release);
  canvas.addEventListener("lostpointercapture", release);
  canvas.addEventListener("pointerleave", () => { hover = undefined; look(); });
  document.defaultView?.addEventListener("resize", draw, { signal: host.signal });

  viewport.replaceChildren(canvas); host.tools.replaceChildren(bar);
  await loaded(image, url, host.signal);
  magnified.src = url; ready = true; draw();
  return {
    help: "+ − zoom · 0 fit · 1 actual size · Shift + arrows pan",
    key(event) {
      if (event.shiftKey && event.key.startsWith("Arrow")) {
        x += event.key === "ArrowLeft" ? 40 : event.key === "ArrowRight" ? -40 : 0;
        y += event.key === "ArrowUp" ? 40 : event.key === "ArrowDown" ? -40 : 0; draw();
        return true;
      }
      if (event.key === "1") { setZoom(actualSize(), Infinity); return true; }
      if (!["+", "=", "-", "0"].includes(event.key)) return false;
      setZoom(event.key === "0" ? 1 : zoom + (event.key === "-" ? -0.5 : 0.5));
      return true;
    },
  };
}

/** Before and After at full size, in the reply's own four ways to compare. */
export async function compareViewer(viewport: HTMLElement, item: StageItem, host: StageHost): Promise<StageViewer | void> {
  if (!item.before) return imageViewer(viewport, item, host);
  const document = viewport.ownerDocument;
  const sides = [item.before, item] as const;
  const urls = await Promise.all(sides.map(side => host.url(side)));
  const frames = sides.map(side => {
    const frame = document.createElement("span"); frame.className = "stage-picture";
    frame.append(picture(document, side));
    return frame;
  });
  viewport.replaceChildren(imageCompare(frames[0]!, frames[1]!));
  await Promise.all(frames.map((frame, at) => loaded(frame.querySelector("img")!, urls[at]!, host.signal)));
}
