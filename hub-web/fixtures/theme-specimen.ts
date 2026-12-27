import "../src/styles.css";
import { COLOURWAYS } from "../src/scheme";
import { applyTheme, parseSolvedTheme } from "../src/theme-apply";
import type { SolvedTheme } from "../src/theme";
import { mountScene } from "../src/scene-layer";
import { paintThemeChip } from "../src/theme-chip";
import { paintThemeBackground } from "../src/theme-css";
import { renderConversationFixture } from "./conversations";

/** The look a capture asks for in the query, on any fixture; resolves to the served theme, if one was asked for. Throws when it is refused. */
export async function applyFixtureLook(root: HTMLElement, params: URLSearchParams): Promise<SolvedTheme | undefined> {
  const scheme = params.get("scheme");
  if (scheme === "light" || scheme === "dark") root.dataset.scheme = scheme;
  if (params.get("calm") === "on") root.setAttribute("data-calm", "");
  const colourway = params.get("colourway");
  if (COLOURWAYS.some(({ key }) => key === colourway) && colourway !== COLOURWAYS[0].key) root.dataset.colourway = colourway!;
  if (params.get("theme") !== "served") return undefined;
  const served = await (await fetch("preview-theme.json", { cache: "no-store" })).json();
  const solved = parseSolvedTheme(served);
  const plain = params.get("look") === "plain";
  applyTheme(root, solved, plain);
  if (!plain && served.background) paintThemeBackground({ light: new URL("preview-background-light", window.location.href).href, dark: new URL("preview-background-dark", window.location.href).href });
  if (!plain && typeof served.scene === "string") await paintSceneStill(!!solved.hasSceneAssets);
  return solved;
}

/** The scene as Commander mounts it, told to hold still; the page waits for its first frame so the photograph has it. */
function paintSceneStill(bundled: boolean): Promise<void> {
  return new Promise<void>(resolve => {
    mountScene(new URL("preview-scene/wrapper", window.location.href).href, { still: true, bundled, onSuspend: resolve });
    document.querySelector("iframe.scene-frame")?.addEventListener("load", () => resolve(), { once: true });
  });
}

/**
 * The page an agent's preview is photographed from (cas-5c55): the real
 * conversation list, thread, ask, composer and paired-machines dialog, composed
 * by the existing fixture renderer so it cannot drift from the app.
 *
 * Query: `scheme=light|dark` (the capture sets the scheme here, so no media
 * emulation is needed), `calm=on` for the device's Calm switch, `colourway=<key>` for a built-in colourway, and
 * `theme=served` for the solved theme the capture serves beside this page as
 * `preview-theme.json` (its images as `preview-background-light` and `-dark`, its scene as `preview-scene`), re-checked by
 * theme-apply before any property is written. A bad theme paints nothing: the
 * page says so and the capture fails loudly instead of showing Slate as if it
 * were the theme.
 */
export async function renderThemeSpecimen(app: HTMLElement, search = window.location.search): Promise<void> {
  const params = new URLSearchParams(search);
  const root = document.documentElement;
  let served: SolvedTheme | undefined;
  try {
    served = await applyFixtureLook(root, params);
  } catch (error) {
    app.textContent = `Theme refused: ${error instanceof Error ? error.message : String(error)}`;
    root.dataset.themeSpecimen = "refused";
    return;
  }
  renderConversationFixture(app, "theme-specimen");
  // An agent's look is named in the list header, with the way back; `chip=1` shows it on a built-in look.
  const chip = app.querySelector<HTMLElement>("#theme-chip");
  if (chip && (served || params.has("chip"))) {
    paintThemeChip(chip, { id: "specimen", choice: served ? { custom: served } : { colourway: COLOURWAYS[0].key }, author: { name: "agile-hawk-33", role: "supervisor" }, intent: "mood", set_at: "2026-12-06T23:00:00Z" }, { open: () => {}, revert: () => {} });
  }
  const dialog = app.querySelector<HTMLDialogElement>("#paired-machines-dialog");
  // A short dialog leaves the thread's bubbles and code frame visible above and
  // below it, so one capture shows every role instead of a dialog hiding them.
  dialog?.style.setProperty("max-height", "min(46dvh, 340px)");
  if (params.get("check")) dialog?.close();
  await markProbes(root, params, app);
  root.dataset.themeSpecimen = "ready";
}

/**
 * The rendered contrast check's mark on any view (`check=ink|ground`): where each
 * line of text under `scope` sits, once the page has stopped moving, and for
 * `ground` the ink hidden. A view with a toast or a sheet outside `#app` passes
 * the body as its scope.
 */
export async function markProbes(root: HTMLElement, params: URLSearchParams, scope: Element): Promise<void> {
  const check = params.get("check");
  if (!check) return;
  await document.fonts.ready;
  root.dataset.themeProbes = await settledProbes(scope);
  if (check === "ground") root.dataset.themeInk = "hidden";
}

/**
 * A frame or two after it renders, the thread pins itself to its newest
 * message, which moves every line, and a skin's entering card fades in from
 * nothing. A heavy scene can hold those frames back until the photograph, so
 * each read first puts the page where they leave it. The capture's listener
 * answers `preview-settle` after a tenth of a second; the probes are the first
 * two rounds that agree.
 */
async function settledProbes(scope: Element): Promise<string> {
  const read = () => {
    for (const animation of document.getAnimations()) if (animation.effect?.getComputedTiming().endTime !== Infinity) animation.finish();
    for (const thread of scope.querySelectorAll(".conversation-reading")) thread.scrollTop = thread.scrollHeight;
    return textProbes(scope);
  };
  let probes = read();
  for (let rounds = 0; rounds < 20; rounds++) {
    await fetch("preview-settle", { cache: "no-store" }).catch(() => undefined);
    const next = read();
    if (next === probes) break;
    probes = next;
  }
  return probes;
}

function textProbes(scope: Element): string {
  // The space left hanging where a line wraps has a box of its own, a few pixels wide and empty.
  const MIN_PROBE_WIDTH = 8;
  const probes = [`${window.innerWidth} ${window.innerHeight}`];
  const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  let index = -1;
  for (let node = walker.nextNode(); node && probes.length <= 400; node = walker.nextNode()) {
    index++;
    const text = node.nodeValue ?? "", parent = node.parentElement;
    if (!parent || !/[\p{L}\p{N}]{2}/u.test(text) || parent.closest(":disabled, [aria-disabled='true'], [inert]")) continue;
    if (!parent.checkVisibility({ opacityProperty: true, visibilityProperty: true })) continue;
    const style = getComputedStyle(parent), size = parseFloat(style.fontSize);
    const floor = size >= 24 || (size >= 18.66 && Number(style.fontWeight) >= 700) ? 3 : 4.5;
    const label = `${parent.tagName.toLowerCase()}${parent.classList[0] ? `.${parent.classList[0]}` : ""} ${text.trim().slice(0, 24)}`.replace(/[^A-Za-z0-9._ -]/g, "").replace(/ +/g, " ").trim();
    range.selectNodeContents(node);
    // Hit testing passes over an element that takes no pointer events (the toast, the release show), so its text's own element takes them while it is asked.
    const inert = style.pointerEvents === "none", inline = parent.style.pointerEvents;
    if (inert) parent.style.pointerEvents = "auto";
    for (const rect of range.getClientRects()) {
      const left = Math.max(0, Math.floor(rect.left)), top = Math.max(0, Math.floor(rect.top));
      const width = Math.min(window.innerWidth, Math.ceil(rect.right)) - left, height = Math.min(window.innerHeight, Math.ceil(rect.bottom)) - top;
      if (width < MIN_PROBE_WIDTH || height < 4 || document.elementFromPoint(left + width / 2, top + height / 2) !== parent) continue;
      probes.push(`${left} ${top} ${width} ${height} ${floor} ${index} ${label}`);
    }
    if (inert) parent.style.pointerEvents = inline;
  }
  return probes.join("|");
}
