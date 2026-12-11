import "./reply-fold.css";

/** Message disclosure belongs to the conversation, outside the markdown renderer. */
export function syncReplyFold(bubble: HTMLElement, key: string, eligible: boolean, holdPlace: () => () => void): void {
  let content = bubble.querySelector<HTMLElement>(":scope > .reply-fold-content");
  let toggle = bubble.querySelector<HTMLButtonElement>(":scope > .reply-fold-toggle");
  if (!eligible) {
    if (content) {
      for (const block of content.children) { block.removeAttribute("inert"); block.removeAttribute("aria-hidden"); }
      content.replaceWith(...content.childNodes);
      toggle?.remove();
    }
    return;
  }
  const first = (content ?? bubble).firstElementChild as HTMLElement | null;
  if (!first) return;
  // Keep the complete answer even when its first block exceeds a phone screen.
  const limit = limitFor(content ?? bubble);
  if (!content && bubble.scrollHeight <= limit + 1) return;
  if (!content) {
    content = bubble.ownerDocument.createElement("div"); content.className = "reply-fold-content";
    content.id = `reply-fold-${++foldId}`;
    content.append(...bubble.childNodes);
    toggle = bubble.ownerDocument.createElement("button"); toggle.type = "button"; toggle.className = "reply-fold-toggle";
    toggle.setAttribute("aria-controls", content.id);
    let expanded = false;
    try { expanded = bubble.ownerDocument.defaultView?.localStorage.getItem(key) === "true"; } catch { /* Disclosure still works without device storage. */ }
    toggle.setAttribute("aria-expanded", String(expanded));
    const body = content;
    const button = toggle;
    button.onclick = () => {
      const restore = holdPlace();
      const open = button.getAttribute("aria-expanded") !== "true";
      button.setAttribute("aria-expanded", String(open));
      try { bubble.ownerDocument.defaultView?.localStorage.setItem(key, String(open)); } catch { /* Keep the current view usable. */ }
      present(body, button, limitFor(body));
      restore();
    };
    bubble.append(content, toggle);
  }
  present(content, toggle!, limitFor(content));
}

let foldId = 0;

function limitFor(content: HTMLElement): number {
  const first = content.firstElementChild;
  const available = content.closest<HTMLElement>(".thread")?.clientHeight || content.ownerDocument.defaultView?.innerHeight || 844;
  return Math.max(first ? first.getBoundingClientRect().bottom - content.getBoundingClientRect().top : 0, Math.min(560, Math.max(160, available - 88)));
}

function present(content: HTMLElement, button: HTMLButtonElement, limit: number): void {
  const open = button.getAttribute("aria-expanded") === "true";
  const folded = !open && content.scrollHeight > limit + 1;
  const height = folded ? `${limit}px` : "";
  if (content.style.maxHeight !== height) content.style.maxHeight = height;
  if (content.dataset.folded !== String(folded)) content.dataset.folded = String(folded);
  const firstBottom = content.firstElementChild?.getBoundingClientRect().bottom ?? 0;
  const fade = String(folded && firstBottom - content.getBoundingClientRect().top < limit - 32);
  if (content.dataset.fade !== fade) content.dataset.fade = fade;
  button.hidden = !open && !folded;
  const label = open ? "Show less" : "Show all";
  if (button.textContent !== label) button.textContent = label;
  const top = content.getBoundingClientRect().top;
  for (const [index, block] of [...content.children].entries()) {
    const clipped = folded && index > 0 && block.getBoundingClientRect().bottom - top > limit;
    // A clipped link must not receive invisible keyboard focus. Expanding
    // restores the original DOM for both keyboard and screen-reader users.
    if (clipped) {
      if (!block.hasAttribute("inert")) block.setAttribute("inert", "");
      if (block.getAttribute("aria-hidden") !== "true") block.setAttribute("aria-hidden", "true");
    } else { block.removeAttribute("inert"); block.removeAttribute("aria-hidden"); }
  }
}
