import { getDocument, GlobalWorkerOptions, TextLayer, type PDFDocumentProxy, type PDFPageProxy } from "pdfjs-dist";
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import "./stage-pdf.css";

GlobalWorkerOptions.workerSrc = workerUrl;

/** CSS pixels per PDF point at 100%. */
const ACTUAL_SIZE = 96 / 72;
const MIN_ZOOM = ACTUAL_SIZE / 4;
const MAX_ZOOM = ACTUAL_SIZE * 5;
/** A wide window opens at a readable size rather than one page several screens tall. */
const OPENING_ZOOM = ACTUAL_SIZE * 1.25;
/** Safari refuses to draw a canvas with more pixels than this. */
const MAX_CANVAS_PIXELS = 16_777_216;
const THUMBNAIL_WIDTH = 72;
/** Narrower than this, thumbnails start closed so the page keeps the screen. */
const RAIL_MIN_WIDTH = 720;

export interface PdfSource { url: string; name: string }
export interface PdfViewer {
  /** Settles once the first page (card) or the page list (stage) is in place; rejects with the HTTP `status` when there is one. */
  ready: Promise<void>;
  unmount(): void;
}

/** One page, or one thumbnail, that holds pixels only while it is near the reader. */
interface Frame { number: number; box: HTMLElement; canvas?: HTMLCanvasElement; work?: AbortController }
interface PageFrame extends Frame { width: number; height: number; unit: number; text?: { root: HTMLElement; layer: TextLayer; marked: Set<number> } }
interface Match { page: number; start: number; end: number }
interface PageText { text: string; starts: number[] }

function element<K extends keyof HTMLElementTagNameMap>(document: Document, tag: K, className = "", text = ""): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag); node.className = className; node.textContent = text;
  return node;
}

/** Zeroing the size frees the backing store now instead of at the next collection. */
function release(canvas?: HTMLCanvasElement): void {
  if (!canvas) return;
  canvas.width = canvas.height = 0; canvas.remove();
}

/** Render pixels only: no PDF actions, annotations, HTML or scripting layer. */
async function raster(page: PDFPageProxy, cssWidth: number, document: Document, signal: AbortSignal): Promise<HTMLCanvasElement> {
  const size = page.getViewport({ scale: 1 });
  const cssHeight = cssWidth * size.height / size.width;
  const ratio = Math.min(document.defaultView?.devicePixelRatio || 1, Math.sqrt(MAX_CANVAS_PIXELS / (cssWidth * cssHeight)));
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.floor(cssWidth * ratio)); canvas.height = Math.max(1, Math.floor(cssHeight * ratio));
  const task = page.render({ canvas, viewport: page.getViewport({ scale: canvas.width / size.width }), annotationMode: 0 });
  const cancel = () => task.cancel();
  signal.addEventListener("abort", cancel, { once: true });
  try { await task.promise; } catch (error) { release(canvas); throw error; } finally { signal.removeEventListener("abort", cancel); }
  return canvas;
}

async function readText(page: PDFPageProxy): Promise<PageText> {
  const starts: number[] = []; let text = "";
  for (const item of (await page.getTextContent()).items) {
    if (!("str" in item)) continue;
    starts.push(text.length); text += item.str + (item.hasEOL ? "\n" : "");
  }
  return { text, starts };
}

export function mountPdfViewer(viewport: HTMLElement, source: PdfSource, { density }: { density: "card" | "stage" }): PdfViewer {
  const life = new AbortController();
  const { signal } = life;
  const load = async () => {
    try {
      const response = await fetch(source.url, { credentials: "omit", referrerPolicy: "no-referrer", signal });
      if (!response.ok) {
        await response.body?.cancel();
        throw Object.assign(new Error("PDF could not be loaded"), { status: response.status });
      }
      const data = new Uint8Array(await response.arrayBuffer());
      if (signal.aborted || !viewport.isConnected) return;
      const task = getDocument({ data, useWasm: false, useSystemFonts: true, disableFontFace: true });
      const destroy = () => { void task.destroy(); };
      signal.addEventListener("abort", destroy, { once: true });
      try {
        const pdf = await task.promise;
        const first = await pdf.getPage(1);
        if (signal.aborted || !viewport.isConnected) { life.abort(); return; }
        if (density === "stage") { mountStage(viewport, source.name, pdf, first, signal); return; }
        await mountCard(viewport, source.name, pdf.numPages, first, signal);
      } catch (error) { destroy(); throw error; }
      // A card keeps its pixels, not the document behind them.
      signal.removeEventListener("abort", destroy); destroy();
    } catch (error) { if (!signal.aborted) throw error; }
  };
  return { ready: load(), unmount: () => life.abort() };
}

async function mountCard(viewport: HTMLElement, name: string, total: number, page: PDFPageProxy, signal: AbortSignal): Promise<void> {
  const document = viewport.ownerDocument;
  const size = page.getViewport({ scale: 1 });
  const width = Math.min(viewport.clientWidth || 640, (viewport.clientHeight || 800) * size.width / size.height);
  const canvas = await raster(page, width, document, signal);
  if (signal.aborted) { release(canvas); return; }
  // A still image: a conversation full of cards holds no live canvases.
  const image = element(document, "img");
  image.width = canvas.width; image.height = canvas.height; image.src = canvas.toDataURL("image/png"); release(canvas);
  image.alt = `${name} · PDF preview, page 1 of ${total}. Open the file below for a larger view.`;
  const card = element(document, "div", "pdf-card");
  card.append(image, element(document, "span", "pdf-count", `page 1 / ${total}`));
  viewport.replaceChildren(card);
  signal.addEventListener("abort", () => card.remove(), { once: true });
}

function mountStage(viewport: HTMLElement, name: string, pdf: PDFDocumentProxy, first: PDFPageProxy, signal: AbortSignal): void {
  const document = viewport.ownerDocument;
  const total = pdf.numPages;
  const button = (text: string, label: string, act: () => void) => {
    const node = element(document, "button", "", text); node.type = "button"; node.setAttribute("aria-label", label); node.onclick = act;
    return node;
  };

  const root = element(document, "div", "pdf-studio");
  const toolbar = element(document, "div", "pdf-toolbar");
  const rail = element(document, "div", "pdf-rail"); rail.id = "pdf-rail"; rail.setAttribute("role", "group"); rail.setAttribute("aria-label", "Page thumbnails");
  const scroll = element(document, "div", "pdf-scroll"); scroll.tabIndex = 0; scroll.setAttribute("role", "group"); scroll.setAttribute("aria-label", `${name} pages`);
  const body = element(document, "div", "pdf-body"); body.append(rail, scroll);
  const position = element(document, "span", "pdf-count");

  // Every page starts at page 1's size and takes its own when it is first read,
  // so opening a long document reads one page, not all of them.
  const opening = first.getViewport({ scale: 1 });
  const pages: PageFrame[] = []; const thumbs: Frame[] = [];
  for (let number = 1; number <= total; number++) {
    const box = element(document, "div", "pdf-page"); box.dataset.page = String(number);
    pages.push({ number, box, width: opening.width, height: opening.height, unit: first.userUnit || 1 });
    const thumb = button("", `Go to page ${number}`, () => goTo(number)); thumb.dataset.page = String(number); thumb.tabIndex = -1;
    const plate = element(document, "span", "pdf-thumb"); plate.style.aspectRatio = `${opening.width} / ${opening.height}`;
    thumb.append(plate, element(document, "span", "pdf-count", String(number)));
    thumbs.push({ number, box: thumb });
  }
  scroll.append(...pages.map(page => page.box)); rail.append(...thumbs.map(thumb => thumb.box));

  let zoom: number | "fit" = "fit";
  let current = 1;
  let repaint: ReturnType<typeof setTimeout> | undefined;

  const available = () => {
    const style = getComputedStyle(scroll);
    return scroll.clientWidth - (parseFloat(style.paddingLeft) || 0) - (parseFloat(style.paddingRight) || 0);
  };
  const scaleOf = (page: PageFrame, room = available()) => zoom === "fit" ? Math.max(room / page.width, MIN_ZOOM / 4) : zoom;
  const size = (page: PageFrame, room?: number) => {
    const scale = scaleOf(page, room);
    page.box.style.width = `${Math.round(page.width * scale)}px`; page.box.style.height = `${Math.round(page.height * scale)}px`;
    page.box.style.setProperty("--total-scale-factor", String(scale * page.unit));
  };

  const locate = () => {
    const line = scroll.scrollTop + scroll.clientHeight / 3;
    let number = 1;
    for (const page of pages) { if (page.box.offsetTop > line) break; number = page.number; }
    if (scroll.scrollTop > 0 && scroll.scrollTop + scroll.clientHeight >= scroll.scrollHeight - 1) number = total;
    thumbs[current - 1]!.box.removeAttribute("aria-current"); thumbs[current - 1]!.box.tabIndex = -1;
    const thumb = thumbs[number - 1]!.box; thumb.setAttribute("aria-current", "page"); thumb.tabIndex = 0;
    if (number !== current && !rail.hidden) thumb.scrollIntoView({ block: "nearest", inline: "nearest" });
    current = number;
    position.textContent = `page ${number} / ${total}`;
    percent.textContent = `${Math.round(scaleOf(pages[number - 1]!) / ACTUAL_SIZE * 100)}%`;
  };
  const goTo = (number: number) => { scroll.scrollTop = pages[number - 1]!.box.offsetTop - pages[0]!.box.offsetTop; locate(); };

  /** Resize every page, keeping the point under (x, y) where it is. */
  const layout = (x: number, y: number) => {
    const anchor = pages.find(page => page.box.getBoundingClientRect().bottom >= y) ?? pages[total - 1]!;
    const before = anchor.box.getBoundingClientRect();
    const room = available();
    for (const page of pages) size(page, room);
    const after = anchor.box.getBoundingClientRect();
    scroll.scrollLeft += after.left - x + (x - before.left) * (after.width / before.width || 0);
    scroll.scrollTop += after.top - y + (y - before.top) * (after.height / before.height || 0);
    fit.setAttribute("aria-pressed", String(zoom === "fit"));
    actual.setAttribute("aria-pressed", String(zoom === ACTUAL_SIZE));
    locate();
    // The old pixels stretch until the size settles, then the visible pages sharpen.
    clearTimeout(repaint);
    repaint = setTimeout(() => { for (const page of pages) if (page.work) void start(page, paintPage); }, 150);
  };
  const setZoom = (next: number | "fit", x?: number, y?: number) => {
    zoom = next === "fit" ? next : Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, next));
    const area = scroll.getBoundingClientRect();
    layout(x ?? area.left + area.width / 2, y ?? area.top + area.height / 2);
  };
  const step = (factor: number) => setZoom(scaleOf(pages[current - 1]!) * factor);

  const start = async <F extends Frame>(frame: F, paint: (frame: F, signal: AbortSignal) => Promise<void>) => {
    frame.work?.abort();
    const work = frame.work = new AbortController();
    try { await paint(frame, work.signal); delete frame.box.dataset.failed; }
    catch { if (!work.signal.aborted) frame.box.dataset.failed = "This page couldn't be drawn."; }
  };
  const stop = (frame: Frame) => { frame.work?.abort(); frame.work = undefined; release(frame.canvas); frame.canvas = undefined; };

  const paintPage = async (frame: PageFrame, work: AbortSignal) => {
    const page = await pdf.getPage(frame.number);
    if (work.aborted) return;
    const own = page.getViewport({ scale: 1 });
    if (own.width !== frame.width || own.height !== frame.height) {
      const above = frame.box.offsetTop < scroll.scrollTop; const was = frame.box.offsetHeight;
      frame.width = own.width; frame.height = own.height; frame.unit = page.userUnit || 1; size(frame);
      if (above) scroll.scrollTop += frame.box.offsetHeight - was;
    }
    const canvas = await raster(page, Math.round(frame.width * scaleOf(frame)), document, work);
    if (work.aborted) { release(canvas); return; }
    canvas.setAttribute("role", "img"); canvas.setAttribute("aria-label", `${name} · Page ${frame.number} of ${total}`);
    release(frame.canvas); frame.canvas = canvas; frame.box.prepend(canvas);
    if (frame.text) return;
    const text = element(document, "div", "pdf-text");
    const layer = new TextLayer({ textContentSource: await page.getTextContent(), container: text, viewport: own });
    await layer.render();
    if (work.aborted) return;
    frame.text = { root: text, layer, marked: new Set() }; frame.box.append(text);
    mark(frame); reveal();
  };
  const leavePage = (frame: PageFrame) => {
    stop(frame); frame.text?.root.remove(); frame.text = undefined;
    void pdf.getPage(frame.number).then(page => page.cleanup()).catch(() => { /* The document is already gone. */ });
  };
  const paintThumb = async (frame: Frame, work: AbortSignal) => {
    const page = await pdf.getPage(frame.number);
    if (work.aborted) return;
    const canvas = await raster(page, THUMBNAIL_WIDTH, document, work);
    if (work.aborted) { release(canvas); return; }
    const plate = frame.box.querySelector<HTMLElement>(".pdf-thumb")!;
    release(frame.canvas); frame.canvas = canvas; plate.style.aspectRatio = `${canvas.width} / ${canvas.height}`; plate.append(canvas);
  };
  const watch = <F extends Frame>(area: HTMLElement, frames: F[], enter: (frame: F) => void, leave: (frame: F) => void) => {
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        const frame = frames[Number((entry.target as HTMLElement).dataset.page) - 1]!;
        if (entry.isIntersecting && !frame.work) enter(frame); else if (!entry.isIntersecting && frame.work) leave(frame);
      }
    }, { root: area, rootMargin: "100%" });
    for (const frame of frames) observer.observe(frame.box);
    return observer;
  };

  // Search reads page text in order and keeps it, so a second query costs no parsing.
  const texts = new Map<number, Promise<PageText>>();
  let matches: Match[] = []; let active = -1; let scanning = false;
  let search: AbortController | undefined; let typing: ReturnType<typeof setTimeout> | undefined;
  let revealing = false;
  const textOf = (number: number) => {
    let text = texts.get(number);
    if (!text) { text = pdf.getPage(number).then(readText); texts.set(number, text); }
    return text;
  };
  const mark = (frame: PageFrame) => {
    if (!frame.text) return;
    const { layer, marked } = frame.text;
    const { textDivs, textContentItemsStr: strings } = layer;
    for (const index of marked) textDivs[index]!.textContent = strings[index]!;
    marked.clear();
    const found = matches.filter(match => match.page === frame.number);
    if (!found.length) return;
    void textOf(frame.number).then(({ starts }) => {
      if (frame.text?.layer !== layer || found[0] !== matches.find(match => match.page === frame.number)) return;
      for (let index = 0; index < textDivs.length; index++) {
        const from = starts[index]!; const string = strings[index]!;
        const inside = found.filter(match => match.start < from + string.length && match.end > from);
        if (!inside.length) continue;
        const parts: Array<string | HTMLElement> = []; let at = 0;
        for (const match of inside) {
          const begin = Math.max(0, match.start - from); const end = Math.min(string.length, match.end - from);
          const hit = element(document, "mark", "", string.slice(begin, end));
          if (match === matches[active]) hit.dataset.active = "";
          parts.push(string.slice(at, begin), hit); at = end;
        }
        textDivs[index]!.replaceChildren(...parts, string.slice(at)); marked.add(index);
      }
      reveal();
    });
  };
  const count = () => {
    const more = scanning ? "…" : "";
    tally.textContent = !field.value.trim() ? "" : matches.length ? `${active + 1} / ${matches.length}${more}` : scanning ? "Searching…" : "No matches";
    previous.disabled = next.disabled = !matches.length;
  };
  /** Bring the current match into view once its page has drawn its text. */
  const reveal = () => {
    const hit = revealing && matches[active] ? pages[matches[active]!.page - 1]!.box.querySelector<HTMLElement>("mark[data-active]") : null;
    if (!hit) return;
    revealing = false;
    const area = scroll.getBoundingClientRect(); const spot = hit.getBoundingClientRect();
    scroll.scrollTop += spot.top - area.top - area.height / 3;
    if (spot.left < area.left || spot.right > area.right) scroll.scrollLeft += spot.left - area.left - area.width / 3;
    locate();
  };
  const choose = (index: number) => {
    active = (index + matches.length) % matches.length; revealing = true;
    const { page } = matches[active]!;
    if (!pages[page - 1]!.text) goTo(page);
    for (const frame of pages) mark(frame);
    count();
  };
  const find = async () => {
    search?.abort();
    const run = (search = new AbortController()).signal;
    const words = field.value.trim().split(/\s+/).filter(Boolean).map(word => word.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&"));
    matches = []; active = -1; revealing = false; scanning = words.length > 0; count();
    for (const frame of pages) mark(frame);
    if (!words.length) return;
    const pattern = new RegExp(words.join("\\s+"), "giu");
    const from = current;
    for (let number = 1; number <= total; number++) {
      let text = "";
      try { ({ text } = await textOf(number)); } catch { /* An unreadable page has nothing to find. */ }
      if (run.aborted || signal.aborted) return;
      const before = matches.length;
      for (const hit of text.matchAll(pattern)) matches.push({ page: number, start: hit.index, end: hit.index + hit[0].length });
      if (matches.length === before) continue;
      if (active < 0 && number >= from) choose(before); else { mark(pages[number - 1]!); count(); }
    }
    scanning = false;
    if (active < 0 && matches.length) choose(0); else count();
  };

  const toggle = button("Pages", "Pages", () => { rail.hidden = !rail.hidden; toggle.setAttribute("aria-expanded", String(!rail.hidden)); });
  toggle.setAttribute("aria-controls", rail.id); toggle.hidden = total === 1;
  rail.hidden = total === 1 || viewport.clientWidth < RAIL_MIN_WIDTH; toggle.setAttribute("aria-expanded", String(!rail.hidden));
  const percent = element(document, "span", "pdf-count pdf-percent");
  const fit = button("Fit width", "Fit width", () => setZoom("fit"));
  const actual = button("1:1", "Actual size, 1:1", () => setZoom(ACTUAL_SIZE));
  const zooms = element(document, "div", "pdf-tools");
  zooms.append(button("−", "Zoom out", () => step(1 / 1.25)), percent, button("+", "Zoom in", () => step(1.25)), fit, actual);
  const field = element(document, "input"); field.type = "search"; field.placeholder = "Search"; field.setAttribute("aria-label", "Search this PDF"); field.autocomplete = "off";
  const tally = element(document, "output", "pdf-count");
  const previous = button("‹", "Previous match", () => choose(active - 1));
  const next = button("›", "Next match", () => choose(active + 1));
  const finder = element(document, "div", "pdf-tools pdf-find"); finder.append(field, tally, previous, next);
  toolbar.append(toggle, zooms, position, finder);
  root.append(toolbar, body);

  field.oninput = () => { clearTimeout(typing); typing = setTimeout(() => void find(), 200); };
  field.onkeydown = event => {
    if (event.key === "Enter" && matches.length) { event.preventDefault(); choose(active + (event.shiftKey ? -1 : 1)); }
    // Escape empties a search first; the dialog around the viewer takes the next one.
    if (event.key === "Escape" && field.value) { event.preventDefault(); event.stopPropagation(); field.value = ""; void find(); }
  };
  // The browser's own find sees only the pages drawn so far.
  root.addEventListener("keydown", event => {
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "f") { event.preventDefault(); field.select(); }
  });
  rail.onkeydown = event => {
    const move = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[event.key];
    const target = move && (event.target as HTMLElement).closest<HTMLElement>("button");
    if (!target) return;
    event.preventDefault(); thumbs[Number(target.dataset.page) - 1 + move]?.box.focus();
  };
  scroll.onscroll = locate;
  scroll.addEventListener("wheel", event => {
    if (!event.ctrlKey) return;
    event.preventDefault(); setZoom(scaleOf(pages[current - 1]!) * Math.exp(-event.deltaY * 0.01), event.clientX, event.clientY);
  }, { passive: false });
  let pinch: { spread: number; scale: number } | undefined;
  const spread = ([a, b]: Touch[]) => Math.hypot(a!.clientX - b!.clientX, a!.clientY - b!.clientY);
  scroll.addEventListener("touchstart", event => {
    pinch = event.touches.length === 2 ? { spread: spread([...event.touches]), scale: scaleOf(pages[current - 1]!) } : undefined;
  }, { passive: true });
  scroll.addEventListener("touchmove", event => {
    if (!pinch || event.touches.length !== 2) return;
    if (event.cancelable) event.preventDefault();
    const [a, b] = event.touches;
    setZoom(pinch.scale * spread([a!, b!]) / pinch.spread, (a!.clientX + b!.clientX) / 2, (a!.clientY + b!.clientY) / 2);
  }, { passive: false });
  scroll.ontouchend = scroll.ontouchcancel = () => { pinch = undefined; };

  viewport.replaceChildren(root);
  if (scaleOf(pages[0]!) > OPENING_ZOOM) zoom = OPENING_ZOOM;
  const area = scroll.getBoundingClientRect(); layout(area.left, area.top);
  count();
  let room = scroll.clientWidth;
  const resized = new ResizeObserver(() => {
    if (scroll.clientWidth === room) return;
    room = scroll.clientWidth;
    if (zoom === "fit") { const top = scroll.getBoundingClientRect(); layout(top.left, top.top); }
  });
  resized.observe(scroll);
  const observers = [watch(scroll, pages, page => void start(page, paintPage), leavePage), watch(rail, thumbs, thumb => void start(thumb, paintThumb), stop)];
  signal.addEventListener("abort", () => {
    clearTimeout(repaint); clearTimeout(typing); search?.abort(); resized.disconnect();
    for (const observer of observers) observer.disconnect();
    for (const frame of [...pages, ...thumbs]) stop(frame);
    texts.clear(); root.remove(); TextLayer.cleanup();
  }, { once: true });
}

/** The reply card and file dialog's entry; a dialog frees the document when it closes. */
export async function pdfPreview(viewport: HTMLElement, url: string, name: string, fullDocument = false): Promise<void> {
  const viewer = mountPdfViewer(viewport, { url, name }, { density: fullDocument ? "stage" : "card" });
  if (fullDocument) viewport.closest("dialog")?.addEventListener("close", viewer.unmount, { once: true });
  await viewer.ready;
}
