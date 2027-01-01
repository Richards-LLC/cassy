import "./media-window.css";

const redraw = new WeakMap<HTMLElement, () => void>();

/**
 * The Hide/Show button of a media window. `root` carries the state and CSS takes
 * the media out of view, so Show brings back the nodes already there and nothing
 * loads again.
 */
export function collapseToggle(root: HTMLElement, name: string): HTMLButtonElement {
  const toggle = root.ownerDocument.createElement("button");
  toggle.type = "button"; toggle.className = "media-window-toggle";
  const draw = () => {
    const verb = root.hasAttribute("data-collapsed") ? "Show" : "Hide";
    toggle.textContent = verb;
    toggle.setAttribute("aria-expanded", String(verb === "Hide"));
    toggle.setAttribute("aria-label", `${verb} ${name}`);
  };
  toggle.addEventListener("click", () => {
    if (root.toggleAttribute("data-collapsed")) for (const player of root.querySelectorAll<HTMLMediaElement>("video, audio")) player.pause();
    draw();
  });
  redraw.set(root, draw); draw();
  return toggle;
}

/** The top row of a media window: its `title`, or its name when it has no heading of its own, then Hide. */
export function mediaBar(root: HTMLElement, name: string, title?: HTMLElement): HTMLElement {
  const document = root.ownerDocument;
  const bar = document.createElement("span"); bar.className = "media-window-bar";
  if (!title) { title = document.createElement("span"); title.className = "media-window-label"; title.textContent = name; }
  const toggle = collapseToggle(root, name); toggle.classList.add("btn");
  bar.append(title, toggle);
  root.classList.add("media-window");
  return bar;
}

/** Puts a reply's picture, comparison or contact sheet in a window. `key` is how a redrawn turn finds it again. */
export function mediaWindow(media: HTMLElement, name: string, key: string): HTMLElement {
  const root = media.ownerDocument.createElement("span"); root.dataset.mediaKey = key;
  media.replaceWith(root);
  root.append(mediaBar(root, name), media);
  return root;
}

/** A redrawn turn keeps what its reader hid. No click is sent: the thread reads one as the reader's own. */
export function keepCollapsed(previous: ParentNode, fresh: ParentNode): void {
  const hidden = [...previous.querySelectorAll<HTMLElement>(".media-window[data-collapsed][data-media-key]")].map(window => window.dataset.mediaKey);
  for (const window of fresh.querySelectorAll<HTMLElement>(".media-window[data-media-key]:not([data-collapsed])")) {
    const at = hidden.indexOf(window.dataset.mediaKey);
    if (at < 0) continue;
    hidden.splice(at, 1);
    window.setAttribute("data-collapsed", ""); redraw.get(window)!();
  }
}
