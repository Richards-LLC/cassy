import "./media-window.css";

const choices = new WeakMap<HTMLElement, { hidden: Set<string>; key: string }>();
const redraw = new WeakMap<HTMLElement, () => void>();
// Waiting file cards and offline source fences must stay readable until Show is available.
const deferred = new WeakSet<HTMLElement>();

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
    const choice = choices.get(root);
    if (choice) {
      if (root.hasAttribute("data-collapsed")) choice.hidden.add(choice.key);
      else choice.hidden.delete(choice.key);
    }
    draw();
  });
  if (deferred.delete(root)) root.setAttribute("data-collapsed", "");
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

/** Remember only hidden occurrences for this conversation, without retaining evicted nodes. */
export function rememberMedia(container: HTMLElement, hidden: Set<string>, owner: string): void {
  const counts = new Map<string, number>();
  for (const root of container.querySelectorAll<HTMLElement>(".media-window, .code-frame, .reply-file-pending, .reply-file-card")) {
    if (root.closest(".reply-markdown-document") && !container.matches(".reply-markdown-document")) continue;
    const source = root.dataset.mediaKey ?? root.dataset.filePath ?? root.closest<HTMLElement>("[data-attachment-signature]")?.dataset.attachmentSignature ?? "code";
    const index = counts.get(source) ?? 0;
    counts.set(source, index + 1);
    const key = JSON.stringify([owner, source, index]);
    choices.set(root, { hidden, key });
    setCollapsed(root, hidden.has(key));
  }
}

export function rememberDocumentMedia(body: HTMLElement): void {
  const parent = body.closest<HTMLElement>(".media-window");
  const choice = parent && choices.get(parent);
  if (choice) rememberMedia(body, choice.hidden, choice.key);
}

/** Carry the reader's choice through a redraw or a waiting placeholder without sending a scroll-changing click. */
export function copyCollapsed(previous: HTMLElement, fresh: HTMLElement): void {
  const choice = choices.get(previous);
  if (choice) choices.set(fresh, choice);
  setCollapsed(fresh, deferred.has(previous) || previous.hasAttribute("data-collapsed"));
}

function setCollapsed(fresh: HTMLElement, collapsed: boolean): void {
  if (collapsed && !redraw.has(fresh)) { deferred.add(fresh); return; }
  deferred.delete(fresh);
  if (collapsed === fresh.hasAttribute("data-collapsed")) return;
  fresh.toggleAttribute("data-collapsed", collapsed);
  redraw.get(fresh)?.();
}
