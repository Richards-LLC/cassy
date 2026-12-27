export const SWIPE_ENGAGE_PX = 12;
export const SWIPE_MIN_PX = 72;
export const SWIPE_FRACTION = 1 / 3;
const EXIT_MS = 160;

export interface SwipeDismissOptions {
  onDismiss: () => void;
  reducedMotion?: () => boolean;
}

export function swipeThreshold(width: number): number {
  return Math.max(SWIPE_MIN_PX, width * SWIPE_FRACTION);
}

export function prefersReducedMotion(view: Window | null | undefined): boolean {
  return view?.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true;
}

export function bindSwipeDismiss(element: HTMLElement, options: SwipeDismissOptions): () => void {
  let start: { id: number; x: number; y: number } | undefined;
  let engaged = false;
  let dx = 0;
  let suppressedClick: ((event: Event) => void) | undefined;
  let clickDeadline: ReturnType<typeof setTimeout> | undefined;
  const reduced = () => options.reducedMotion?.() ?? prefersReducedMotion(element.ownerDocument.defaultView);
  const reset = (animate: boolean) => {
    element.style.transition = animate && !reduced() ? `transform ${EXIT_MS}ms ease-out, opacity ${EXIT_MS}ms ease-out` : "";
    element.style.transform = "";
    element.style.opacity = "";
    delete element.dataset.swiping;
  };
  const clearClickSuppression = () => {
    if (suppressedClick) element.removeEventListener("click", suppressedClick, { capture: true });
    if (clickDeadline !== undefined) clearTimeout(clickDeadline);
    suppressedClick = undefined; clickDeadline = undefined;
  };
  const swallowClick = () => {
    clearClickSuppression();
    suppressedClick = (event: Event) => {
      clearClickSuppression();
      event.preventDefault(); event.stopPropagation();
    };
    element.addEventListener("click", suppressedClick, { capture: true });
    clickDeadline = setTimeout(clearClickSuppression, 400);
  };
  const down = (event: PointerEvent) => {
    clearClickSuppression();
    if (event.pointerType !== "touch" && event.pointerType !== "pen") return;
    if (!event.isPrimary || start) return;
    start = { id: event.pointerId, x: event.clientX, y: event.clientY };
    engaged = false; dx = 0;
  };
  const move = (event: PointerEvent) => {
    if (!start || event.pointerId !== start.id) return;
    const x = event.clientX - start.x;
    const y = event.clientY - start.y;
    if (!engaged) {
      if (Math.abs(x) < SWIPE_ENGAGE_PX) return;
      if (Math.abs(x) < Math.abs(y) * 1.5) { start = undefined; return; }
      engaged = true;
      element.dataset.swiping = "true";
      try { element.setPointerCapture(event.pointerId); } catch { /* synthetic or already released pointer */ }
    }
    dx = x;
    if (reduced()) return;
    const width = element.getBoundingClientRect().width || 1;
    element.style.transition = "";
    element.style.transform = `translateX(${dx}px)`;
    element.style.opacity = String(Math.max(0.25, 1 - Math.abs(dx) / width));
  };
  const up = (event: PointerEvent) => {
    if (!start || event.pointerId !== start.id) return;
    start = undefined;
    if (!engaged) return;
    engaged = false;
    swallowClick();
    const width = element.getBoundingClientRect().width || 0;
    if (Math.abs(dx) < swipeThreshold(width)) { reset(true); return; }
    if (reduced()) { reset(false); options.onDismiss(); return; }
    element.style.transition = `transform ${EXIT_MS}ms ease-in, opacity ${EXIT_MS}ms ease-in`;
    element.style.transform = `translateX(${Math.sign(dx) * (width + 24)}px)`;
    element.style.opacity = "0";
    setTimeout(() => { reset(false); options.onDismiss(); }, EXIT_MS);
  };
  const cancel = (event: PointerEvent) => {
    if (!start || event.pointerId !== start.id) return;
    start = undefined;
    if (engaged) { engaged = false; reset(true); }
  };
  element.addEventListener("pointerdown", down);
  element.addEventListener("pointermove", move);
  element.addEventListener("pointerup", up);
  element.addEventListener("pointercancel", cancel);
  element.addEventListener("keydown", clearClickSuppression);
  return () => {
    clearClickSuppression();
    element.removeEventListener("pointerdown", down);
    element.removeEventListener("pointermove", move);
    element.removeEventListener("pointerup", up);
    element.removeEventListener("pointercancel", cancel);
    element.removeEventListener("keydown", clearClickSuppression);
  };
}
