import DOMPurify from "dompurify";
import { renderAsync } from "pele/lazy";

let nextDiagram = 0;
const presentation = new Set(["fill", "fill-opacity", "stroke", "stroke-width", "stroke-opacity", "stroke-dasharray", "stroke-linecap", "stroke-linejoin", "font-size", "font-weight", "font-style", "text-anchor", "opacity", "rx", "ry"]);
const labelHtml = new Set(["a", "b", "br", "code", "div", "em", "i", "li", "ol", "p", "s", "small", "span", "strong", "sub", "sup", "u", "ul"]);

/** Convert only the renderer's quoted style attributes before DOM parsing.
 * CSP applies even to inert parsing. DOMPurify still sanitizes the whole SVG.
 */
function presentationSvg(source: string): string {
  const escape = (value: string) => value.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  return source.replace(/<[^>]+>/g, (tag) => tag.replace(/\sstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi, (_attribute, double: string | undefined, single: string | undefined) => {
    const attributes: string[] = [];
    for (const declaration of (double ?? single ?? "").split(";")) {
      const separator = declaration.indexOf(":");
      const name = declaration.slice(0, separator).trim();
      if (presentation.has(name)) attributes.push(` ${name}="${escape(declaration.slice(separator + 1).trim())}"`);
    }
    return attributes.join("");
  }));
}

function sanitized(source: string): DocumentFragment {
  const fragment = DOMPurify.sanitize(presentationSvg(source), {
    USE_PROFILES: { svg: true, svgFilters: true, html: true },
    ADD_TAGS: ["foreignObject", "animate"],
    HTML_INTEGRATION_POINTS: { foreignobject: true },
    RETURN_DOM_FRAGMENT: true,
    FORBID_ATTR: ["style"],
    FORBID_TAGS: ["script", "style", "image", "use"],
  });
  for (const node of fragment.querySelectorAll("*")) {
    const html = node.namespaceURI === "http://www.w3.org/1999/xhtml";
    if (html && !labelHtml.has(node.localName) || /^(?:on|(?:xlink:)?href$)/i.test(node.getAttribute("attributeName") ?? "")) { node.remove(); continue; }
    let leaves = false;
    for (const attr of [...node.attributes]) {
      const web = node.localName === "a" && /^(?:xlink:)?href$/i.test(attr.name) && /^(?:https?:\/\/|mailto:)/i.test(attr.value);
      if (/href$/i.test(attr.name) && !attr.value.startsWith("#") && !web || (/url\(/i.test(attr.value) && !/^url\(\s*(['"]?)#[\w:.-]+\1\s*\)$/i.test(attr.value)) || /@import/i.test(attr.value)) node.removeAttribute(attr.name);
      else leaves ||= web;
    }
    if (leaves) { node.setAttribute("target", "_blank"); node.setAttribute("rel", "noopener noreferrer"); }
  }
  return fragment;
}

function zoomable(figure: HTMLElement, svg: SVGSVGElement): void {
  const fit = svg.getAttribute("viewBox") ?? "";
  const [left = 0, top = 0, width = 0, height = 0] = fit.split(/[\s,]+/).map(Number);
  if (!(width > 0 && height > 0)) return;
  let scale = 1, cx = left + width / 2, cy = top + height / 2;
  const frame = () => {
    const rect = svg.getBoundingClientRect();
    const box = rect.width > 0 && rect.height > 0 ? rect : { left: 0, top: 0, width, height };
    const whole = Math.max(width / box.width, height / box.height);
    return { box, whole, unit: whole / scale, w: box.width * whole / scale, h: box.height * whole / scale };
  };
  const apply = () => {
    const { w, h } = frame();
    const within = (value: number, start: number, size: number, view: number) => Math.min(Math.max(value, start + Math.min(view, size) / 2), start + size - Math.min(view, size) / 2);
    cx = within(cx, left, width, w); cy = within(cy, top, height, h);
    svg.setAttribute("viewBox", scale === 1 ? fit : [cx - w / 2, cy - h / 2, w, h].map(value => Math.round(value * 100) / 100).join(" "));
    figure.toggleAttribute("data-zoomed", scale > 1);
  };
  const zoom = (factor: number, clientX?: number, clientY?: number) => {
    const { box, whole, unit, w, h } = frame();
    const px = cx - w / 2 + ((clientX ?? box.left + box.width / 2) - box.left) * unit;
    const py = cy - h / 2 + ((clientY ?? box.top + box.height / 2) - box.top) * unit;
    const next = Math.min(Math.max(8, whole * 4), Math.max(1, scale * factor));
    if (next === scale) return false;
    cx = px + (cx - px) * scale / next; cy = py + (cy - py) * scale / next;
    scale = next;
    apply();
    return true;
  };
  const pan = (dx: number, dy: number) => { const { unit } = frame(); cx -= dx * unit; cy -= dy * unit; apply(); };
  const reset = () => { scale = 1; cx = left + width / 2; cy = top + height / 2; apply(); };

  const pointers = new Map<number, { x: number; y: number }>();
  let dragged = false;
  const page = svg.ownerDocument;
  const release = (id: number) => {
    if (!pointers.delete(id) || pointers.size > 0) return;
    for (const type of ["pointerup", "pointercancel"]) page.removeEventListener(type, lifted, true);
    setTimeout(() => { if (pointers.size === 0) dragged = false; });
  };
  const lifted = (event: Event) => release((event as PointerEvent).pointerId);
  svg.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    if (pointers.size === 0) dragged = false;
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
    // Until it drags, the press is not captured and may lift anywhere, so the page listens while a pointer is held.
    for (const type of ["pointerup", "pointercancel"]) page.addEventListener(type, lifted, true);
  });
  svg.addEventListener("pointermove", (event) => {
    const last = pointers.get(event.pointerId);
    if (!last) return;
    if (event.pointerType !== "touch" && (event.buttons & 1) === 0) { release(event.pointerId); return; }
    const [other] = [...pointers].filter(([id]) => id !== event.pointerId).map(([, point]) => point);
    if (other) {
      const before = Math.hypot(last.x - other.x, last.y - other.y), after = Math.hypot(event.clientX - other.x, event.clientY - other.y);
      if (before > 0 && after > 0) zoom(after / before, (last.x + other.x) / 2, (last.y + other.y) / 2);
    } else if (!dragged && Math.hypot(event.clientX - last.x, event.clientY - last.y) < 4) return;
    if (!dragged) { dragged = true; svg.setPointerCapture?.(event.pointerId); }
    pan((event.clientX - last.x) / pointers.size, (event.clientY - last.y) / pointers.size);
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
  });
  svg.addEventListener("lostpointercapture", (event) => { if (event.target === svg) release(event.pointerId); });
  // Enter on a link is a click no pointer made (detail 0); it is never the end of a drag.
  svg.addEventListener("click", (event) => { if (dragged && event.detail > 0) { dragged = false; event.preventDefault(); event.stopPropagation(); } }, true);
  figure.addEventListener("wheel", (event) => {
    if (!event.ctrlKey && !event.metaKey && !figure.contains(figure.ownerDocument.activeElement)) return;
    if (zoom(Math.exp(-event.deltaY * (event.deltaMode === 1 ? 16 : 1) * (event.ctrlKey ? 0.01 : 0.002)), event.clientX, event.clientY)) event.preventDefault();
  }, { passive: false });
  figure.addEventListener("keydown", (event) => {
    const step = 48;
    const action: Record<string, () => void> = {
      "+": () => zoom(1.5), "=": () => zoom(1.5), "-": () => zoom(1 / 1.5), "0": reset,
      ArrowLeft: () => pan(step, 0), ArrowRight: () => pan(-step, 0), ArrowUp: () => pan(0, step), ArrowDown: () => pan(0, -step),
    };
    if (event.ctrlKey || event.metaKey || event.altKey || !Object.hasOwn(action, event.key) || scale === 1 && event.key.startsWith("Arrow")) return;
    event.preventDefault();
    action[event.key]!();
  });

  const controls = figure.ownerDocument.createElement("div");
  controls.className = "diagram-controls";
  controls.setAttribute("role", "group");
  controls.setAttribute("aria-label", "Diagram zoom");
  for (const [text, name, run] of [["−", "Zoom out", () => zoom(1 / 1.5)], ["+", "Zoom in", () => zoom(1.5)], ["Fit", "Fit diagram", reset]] as const) {
    const button = figure.ownerDocument.createElement("button");
    button.type = "button";
    button.className = text === "Fit" ? "btn btn-secondary btn-sm" : "btn btn-secondary btn-sm btn-icon";
    button.textContent = text;
    button.setAttribute("aria-label", name);
    button.addEventListener("click", run);
    controls.append(button);
  }
  figure.append(controls);
}

export async function diagram(document: Document, source: string): Promise<HTMLElement> {
  const result = await renderAsync(source, { links: true, linkSchemes: ["http", "https", "mailto"], images: false, idPrefix: `commander-diagram-${++nextDiagram}-`, limit: 100_000, maxEdges: 2_000, outputLimit: 4_000_000 });
  const svg = sanitized(result.svg).querySelector("svg");
  if (!svg) throw new Error("Diagram has no SVG");
  const figure = document.createElement("figure"); figure.className = "rich-diagram";
  figure.dataset.stageKind = "diagram";
  figure.tabIndex = 0;
  figure.setAttribute("aria-label", "Zoomable diagram");
  svg.setAttribute("role", "img"); svg.setAttribute("aria-label", "Mermaid diagram");
  const mounted = document.importNode(svg, true);
  figure.append(mounted);
  zoomable(figure, mounted);
  return figure;
}
