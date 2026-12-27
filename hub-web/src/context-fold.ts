import { html, setHtml } from "./html";

/**
 * A desktop window too narrow or too short for three columns (the fold query
 * in styles.css) folds the open context rail to its 48px track. This button is
 * drawn only there: it opens the rail over the thread and folds it again, as
 * does Escape. The choice outlives a shell redraw, which rebuilds the rail.
 */
const ICON = html`<svg viewBox="0 0 20 20" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><rect x="2.5" y="3.5" width="15" height="13" rx="2"/><path d="M12.5 3.5v13"/></svg>`;
const bindings = new WeakMap<HTMLElement, () => void>();
let unfolded = false;

export function syncContextFold(shell: HTMLElement): void {
  const bound = bindings.get(shell);
  if (bound) { bound(); return; }
  const button = shell.ownerDocument.createElement("button");
  button.type = "button"; button.className = "context-fold btn btn-secondary btn-icon";
  button.title = "Tasks & progress"; button.setAttribute("aria-label", button.title);
  setHtml(button, ICON);
  const sync = () => {
    // A shell redraw around the open thread keeps the shell and drops the button.
    // It sits before the rail, so Tab goes from the button into what it opened.
    if (button.parentElement !== shell) shell.querySelector(":scope > .conversation-main")?.after(button);
    shell.classList.toggle("context-unfolded", unfolded);
    button.setAttribute("aria-expanded", String(unfolded));
  };
  button.onclick = () => { unfolded = !unfolded; sync(); };
  shell.addEventListener("keydown", event => {
    // A menu or confirmation inside the rail takes its own Escape first.
    if (event.key !== "Escape" || !unfolded || event.defaultPrevented || !(event.target as Element).closest(".conversation-context, .context-fold")) return;
    unfolded = false; sync(); button.focus();
  });
  bindings.set(shell, sync); sync();
}
