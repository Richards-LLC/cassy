import "./image-compare.css";
import { field } from "./field";

/** Swipe is the layout with nothing pressed; each button is one other way to compare. */
const LAYOUTS = [["side", "2-up"], ["onion", "Onion skin"], ["difference", "Difference"]] as const;

/** Three or more pictures in a row share one grid; each stays its own button. */
export function contactSheet(images: readonly HTMLElement[]): HTMLElement {
  const root = images[0]!.ownerDocument.createElement("span"); root.className = "contact-sheet";
  root.setAttribute("role", "group"); root.setAttribute("aria-label", `${images.length} images`);
  root.append(...images);
  return root;
}

/** Keep a fixed viewport while the two machine-backed images load or change layout. */
export function imageCompare(before: HTMLElement, after: HTMLElement): HTMLElement {
  const document = before.ownerDocument;
  const root = document.createElement("span"); root.className = "image-compare";
  root.setAttribute("role", "group"); root.setAttribute("aria-label", "Before and after screenshots");
  root.dataset.layout = "swipe";
  const toolbar = document.createElement("span"); toolbar.className = "image-compare-toolbar";
  const labels = document.createElement("span"); labels.textContent = "Before / After";
  const modes = document.createElement("span"); modes.className = "image-compare-modes";
  modes.setAttribute("role", "group"); modes.setAttribute("aria-label", "Compare mode");
  const toggles = LAYOUTS.map(([layout, text]) => {
    const toggle = document.createElement("button"); toggle.type = "button"; toggle.className = "btn btn-secondary";
    toggle.textContent = text; toggle.setAttribute("aria-pressed", "false");
    toggle.onclick = () => {
      const next = root.dataset.layout === layout ? "swipe" : layout;
      root.dataset.layout = next;
      toggles.forEach((other, at) => other.setAttribute("aria-pressed", String(LAYOUTS[at]![0] === next)));
      // Swipe moves the divider and onion skin fades After; the other two show both whole.
      slider.disabled = next === "side" || next === "difference"; draw();
    };
    return toggle;
  });
  modes.append(...toggles); toolbar.append(labels, modes);
  const stage = document.createElement("span"); stage.className = "image-compare-stage";
  const pane = (side: "before" | "after", image: HTMLElement, label: string) => {
    const layer = document.createElement("span"); layer.className = "image-compare-pane"; layer.dataset.side = side;
    const badge = document.createElement("span"); badge.className = "image-compare-badge";
    badge.setAttribute("aria-hidden", "true"); badge.textContent = label;
    layer.append(image, badge);
    return layer;
  };
  const handle = document.createElement("span"); handle.className = "image-compare-handle";
  handle.setAttribute("aria-hidden", "true"); handle.textContent = "↔";
  stage.append(pane("before", before, "Before"), pane("after", after, "After"), handle);
  const divider = field(document, {
    kind: "range", label: "Before and after divider", name: "compare-position", hideLabel: true,
    controlClass: "image-compare-slider", value: "50", attrs: { min: "0", max: "100" },
  });
  const slider = divider.control;
  const draw = () => {
    const afterPercent = Number(slider.value);
    stage.style.setProperty("--compare-position", `${afterPercent}%`);
    slider.setAttribute("aria-valuetext", root.dataset.layout === "onion" ? `After at ${afterPercent}% over Before` : `${afterPercent}% After, ${100 - afterPercent}% Before`);
  };
  slider.oninput = draw;
  let pointer: number | undefined;
  const move = (event: PointerEvent) => {
    const bounds = stage.getBoundingClientRect();
    if (bounds.width) slider.value = String(Math.round(Math.max(0, Math.min(100, (event.clientX - bounds.left) / bounds.width * 100))));
    draw();
  };
  handle.onpointerdown = event => {
    if (event.button !== 0 || pointer !== undefined) return;
    event.preventDefault(); pointer = event.pointerId;
    handle.setPointerCapture(pointer); slider.focus({ preventScroll: true }); move(event);
  };
  handle.onpointermove = event => { if (event.pointerId === pointer) move(event); };
  const release = () => { pointer = undefined; };
  handle.onpointerup = release; handle.onpointercancel = release; handle.onlostpointercapture = release;
  root.append(toolbar, stage, divider.root); draw();
  return root;
}
