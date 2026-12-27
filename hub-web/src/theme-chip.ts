import { applePlatform } from "./conversation-shell";
import { setHtml, trustedHtml } from "./html";
import { authorLabel, choiceName, DEFAULT_LOOK, type AppliedTheme } from "./theme";

const TANK_GLYPH = '<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M3.5 5.5h13V15a1.5 1.5 0 0 1-1.5 1.5H5A1.5 1.5 0 0 1 3.5 15z"/><path d="M3.5 9.5c2.2-1.4 4.3 1.4 6.5 0s4.3-1.4 6.5 0"/></svg>';
const REVERT_GLYPH = '<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M7.5 4 4 7.5 7.5 11"/><path d="M4 7.5h7.5a4.5 4.5 0 0 1 0 9H8"/></svg>';

function span(className: string, text = ""): HTMLSpanElement {
  const node = document.createElement("span");
  node.className = className;
  node.textContent = text;
  return node;
}

/**
 * The list header's look control: a swatch of the look's action colour with its
 * name over who set it and why, which opens Appearance, and one step back when
 * there is a previous look. The name button still reads "Theme: …" aloud.
 * Tank Mode is in the group whenever the caller offers it and drawn only while
 * a scene shows (styles.css `html[data-scene]`), so a scene that mounts later
 * needs no repaint.
 * With no applied look it names the default colourway as "default", not as
 * something the operator set.
 */
export function paintThemeChip(chip: HTMLElement, applied: AppliedTheme | undefined, on: { open: () => void; tank?: () => void; revert?: () => void }, note?: string): void {
  const unset = !applied || applied === DEFAULT_LOOK;
  const look = applied ?? DEFAULT_LOOK;
  const name = document.createElement("button");
  name.type = "button";
  name.className = "theme-chip-name btn btn-quiet btn-row";
  name.onclick = on.open;
  const title = span("theme-chip-title");
  title.append(span("sr-only", "Theme: "), choiceName(look.choice));
  const text = span("theme-chip-text");
  const by = unset ? "default" : `${authorLabel(look)} · ${look.intent}`;
  text.append(title, span("theme-chip-by", note ? `${by} · ${note}` : by));
  const swatch = span("theme-chip-swatch");
  swatch.setAttribute("aria-hidden", "true");
  name.append(swatch, text);
  const controls: HTMLElement[] = [name];
  if (on.tank) {
    const tank = document.createElement("button");
    tank.type = "button";
    tank.className = "theme-chip-tank btn btn-quiet btn-icon";
    tank.setAttribute("aria-label", "Tank Mode");
    tank.title = `Tank Mode: hide Commander and show the scene (${applePlatform() ? "⌘⌥A" : "Ctrl+Alt+A"})`;
    tank.setAttribute("aria-description", tank.title);
    tank.setAttribute("aria-keyshortcuts", applePlatform() ? "Meta+Alt+A" : "Control+Alt+A");
    setHtml(tank, trustedHtml(TANK_GLYPH));
    tank.onclick = on.tank;
    controls.push(tank);
  }
  if (on.revert) {
    const revert = document.createElement("button");
    revert.type = "button";
    revert.className = "btn btn-quiet btn-icon";
    revert.setAttribute("aria-label", "Revert");
    revert.title = "Revert to the previous look";
    revert.setAttribute("aria-description", revert.title);
    setHtml(revert, trustedHtml(REVERT_GLYPH));
    revert.onclick = on.revert;
    controls.push(revert);
  }
  chip.hidden = false;
  chip.replaceChildren(...controls);
}
