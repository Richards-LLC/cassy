import { field } from "./field";

/** Keep a fixed viewport while the two machine-backed images load or change layout. */
export function imageCompare(before: HTMLElement, after: HTMLElement): HTMLElement {
  const document = before.ownerDocument;
  const root = document.createElement("span"); root.className = "image-compare";
  root.setAttribute("role", "group"); root.setAttribute("aria-label", "Before and after screenshots");
  root.dataset.layout = "swipe";
  const toolbar = document.createElement("span"); toolbar.className = "image-compare-toolbar";
  const labels = document.createElement("span"); labels.textContent = "Before / After";
  const toggle = document.createElement("button"); toggle.type = "button"; toggle.className = "btn btn-secondary";
  toggle.textContent = "Side by side"; toggle.setAttribute("aria-pressed", "false");
  toolbar.append(labels, toggle);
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
    slider.setAttribute("aria-valuetext", `${afterPercent}% After, ${100 - afterPercent}% Before`);
  };
  slider.oninput = draw;
  toggle.onclick = () => {
    const side = root.dataset.layout !== "side";
    root.dataset.layout = side ? "side" : "swipe";
    toggle.setAttribute("aria-pressed", String(side)); slider.disabled = side;
  };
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
