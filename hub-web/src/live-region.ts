export interface AnnounceOptions {
  readonly repeat?: boolean;
}

export function announceTo(
  region: HTMLElement,
  text: string,
  options: AnnounceOptions = {},
  nextFrame: (run: () => void) => void = nextPaint,
): void {
  if (region.textContent !== text) {
    region.textContent = text;
    return;
  }
  if (!options.repeat || !text) return;
  region.textContent = "";
  nextFrame(() => { if (region.textContent === "") region.textContent = text; });
}

function nextPaint(run: () => void): void {
  if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => run());
  else setTimeout(run, 0);
}

/**
 * The modal dialog that makes the rest of the page inert, if one is open. A
 * message written anywhere else is not read while it is, and on a phone the
 * dialog covers it as well. Every Commander dialog opens with
 * showModal, so an open dialog is a modal one.
 */
export function openModalDialog(doc: Document = document): HTMLDialogElement | undefined {
  return [...doc.querySelectorAll<HTMLDialogElement>("dialog[open]")].at(-1);
}

type Tone = "polite" | "assertive";

function announcerIn(host: HTMLElement, tone: Tone): HTMLElement | undefined {
  return [...host.children].find((child): child is HTMLElement => (child as HTMLElement).dataset?.announcer === tone);
}

const settling = new WeakMap<HTMLElement, string>();

export function announce(
  text: string,
  options: AnnounceOptions & { readonly assertive?: boolean } = {},
  nextFrame: (run: () => void) => void = nextPaint,
): void {
  const host: HTMLElement = openModalDialog() ?? document.body;
  const other = announcerIn(host, options.assertive ? "polite" : "assertive");
  if (other) { other.textContent = ""; settling.delete(other); }
  const existing = announcerIn(host, options.assertive ? "assertive" : "polite");
  if (!existing && !text) return;
  if (existing) {
    if (settling.has(existing)) settling.set(existing, text);
    else announceTo(existing, text, options, nextFrame);
    return;
  }
  const region = host.ownerDocument.createElement("div");
  region.className = "sr-only";
  region.dataset.announcer = options.assertive ? "assertive" : "polite";
  if (options.assertive) region.setAttribute("role", "alert");
  else { region.setAttribute("aria-live", "polite"); region.setAttribute("aria-atomic", "true"); }
  host.append(region);
  settling.set(region, text);
  nextFrame(() => {
    const latest = settling.get(region);
    settling.delete(region);
    if (latest !== undefined) announceTo(region, latest, options, nextFrame);
  });
}
