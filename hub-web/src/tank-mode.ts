/**
 * Tank Mode (cas-38fff165): while a theme's scene is on screen, Commander's
 * chrome steps aside so the whole scene shows. `html[data-ambient]` fades the
 * app out (styles.css) and tells the scene (scene-layer.ts `ambient`); the app
 * is inert meanwhile, out of the tab order and the accessibility tree, and one
 * cover over the page takes every pointer, so a wake never reaches the control
 * under it.
 *
 * In: Ctrl/Cmd+Alt+A, the look control's Tank Mode button, or this device's
 * idle time from Appearance (off unless chosen). Out: any key, any click or
 * tap, a new request waiting on the operator, or the scene going out of
 * sight. A request already waiting stays on the exit button for as long as it
 * waits. The key or double-click that starts or ends the mode does nothing
 * else: each such key is spent until its own release, and the second press of
 * the double-click is spent whole, from the press it armed to its click.
 */

/** Why the chrome came back: the operator's own input, a new waiting request, or the scene was lost. */
type TankWake = "input" | "attention" | "scene";

interface TankHost {
  /** The chrome is back: land focus where the operator left it, or on the conversation whose request woke Commander. */
  restored(reason: TankWake, previous: Element | null, conversation?: string): void;
}

export const TANK_IDLE_MINUTES = [0, 1, 5, 15] as const;
type TankIdle = typeof TANK_IDLE_MINUTES[number];

const IDLE_KEY = "commander.tank-idle";
/** The exit button shows itself this long after the mode starts and after the pointer moves. */
const PEEK_MS = 2500;
const MODIFIERS = new Set(["Control", "Alt", "AltGraph", "Shift", "Meta"]);

const root = document.documentElement;
let host: TankHost | undefined;
let cover: HTMLElement | undefined;
let previous: Element | null = null;
let asks: ReadonlyMap<string, string> = new Map();
/** The keys that started or ended the mode, by `code`, each until its own release. */
const spentKeys = new Set<string>();
/** The modifier last pressed while the chrome is hidden: released with no other key pressed, it wakes Commander. */
let loneModifier: string | undefined;
/** Set by the click that started or ended the mode, for the rest of that double-click. */
let spentClick = false;
/** The press in flight, and whether it is the rest of that double-click. */
let press: { pointerId: number; pointerType: string; target: EventTarget | null; spent: boolean } | undefined;
let idle: TankIdle = 0;
let lastInput = Date.now();
let idleTimer: number | undefined;
let peekTimer: number | undefined;

const sceneShowing = (): boolean => root.hasAttribute("data-scene") && !matchMedia("(forced-colors: active)").matches;

export function tankIdlePreference(): TankIdle { return idle; }

/** This device's idle time before Tank Mode starts by itself; 0 is off. */
export function setTankIdle(minutes: number): void {
  idle = TANK_IDLE_MINUTES.find(choice => choice === minutes) ?? 0;
  try { localStorage.setItem(IDLE_KEY, String(idle)); } catch { /* The choice lasts for this page. */ }
  lastInput = Date.now();
  arm();
}

const tankModeActive = (): boolean => cover !== undefined;

/** One timer, and only while it could act: an idle time is chosen, a scene shows and the chrome is up. */
function arm(): void {
  window.clearTimeout(idleTimer);
  idleTimer = undefined;
  if (!idle || tankModeActive() || !sceneShowing()) return;
  const wait = Math.max(idle * 60_000 - (Date.now() - lastInput), 0);
  idleTimer = window.setTimeout(() => {
    idleTimer = undefined;
    // Idle never hides a waiting request, a dialog or a tab nobody is looking at: it measures again from now.
    if (Date.now() - lastInput >= idle * 60_000 && (asks.size > 0 || document.hidden || !enterTankMode())) lastInput = Date.now();
    arm();
  }, wait);
}

function paintExit(button: HTMLButtonElement): void {
  const label = document.createElement("span");
  label.textContent = "Exit Tank Mode";
  if (asks.size === 0) { button.removeAttribute("data-waiting"); button.replaceChildren(label); return; }
  const count = document.createElement("span");
  count.className = "needs-you-count";
  count.textContent = String(asks.size);
  const words = document.createElement("span");
  // The spaces are for the spoken name; the button's own gap draws them.
  words.textContent = " waiting on you · ";
  button.setAttribute("data-waiting", "");
  button.replaceChildren(count, words, label);
}

function peek(): void {
  if (!cover) return;
  cover.setAttribute("data-peek", "");
  window.clearTimeout(peekTimer);
  peekTimer = window.setTimeout(() => cover?.removeAttribute("data-peek"), PEEK_MS);
}

/** Hide the chrome. False when there is no scene to show or a dialog holds the page. */
export function enterTankMode(): boolean {
  if (tankModeActive() || !sceneShowing() || document.querySelector(":modal")) return false;
  window.clearTimeout(idleTimer);
  idleTimer = undefined;
  loneModifier = undefined;
  previous = document.activeElement;
  cover = document.createElement("div");
  cover.className = "tank-mode";
  const exit = document.createElement("button");
  exit.type = "button";
  exit.className = "tank-exit btn btn-secondary btn-sm";
  paintExit(exit);
  cover.append(exit);
  // The whole gesture lands on the cover, so the click that wakes Commander presses nothing under it.
  cover.addEventListener("click", () => { exitTankMode("input"); spentClick = true; });
  cover.addEventListener("pointermove", peek, { passive: true });
  root.setAttribute("data-ambient", "");
  document.querySelector("#app")?.toggleAttribute("inert", true);
  // An open menu sits in the top layer, above the fade: close it. The toast is a notice and stays.
  for (const open of document.querySelectorAll<HTMLElement>(":popover-open:not(#toast)")) open.hidePopover();
  document.body.append(cover);
  peek();
  exit.focus({ preventScroll: true });
  spentClick = true;
  return true;
}

function exitTankMode(reason: TankWake, conversation?: string): void {
  if (!cover) return;
  window.clearTimeout(peekTimer);
  cover.remove();
  cover = undefined;
  root.removeAttribute("data-ambient");
  document.querySelector("#app")?.toggleAttribute("inert", false);
  const was = previous;
  previous = null;
  lastInput = Date.now();
  arm();
  host?.restored(reason, was, conversation);
}

/**
 * The requests waiting on the operator: each one's identity, and the
 * conversation it waits in. One that was not waiting before wakes Commander
 * onto its conversation, whatever the total; the rest stay on the exit button.
 */
export function setTankWaiting(waiting: ReadonlyMap<string, string>): void {
  const fresh = [...waiting].find(([ask]) => !asks.has(ask));
  asks = waiting;
  if (!cover) return;
  if (fresh) exitTankMode("attention", fresh[1]);
  else paintExit(cover.querySelector<HTMLButtonElement>(".tank-exit")!);
}

function spend(event: Event): void {
  event.preventDefault();
  event.stopPropagation();
}

/**
 * The page's first look at every key. True when Tank Mode took it: the key
 * that starts or ends the mode does nothing else until its own release, a
 * held key does neither, and a modifier waits for its release, since it may
 * be the start of the shortcut.
 */
export function tankKeydown(event: KeyboardEvent): boolean {
  const key = event.code || event.key;
  if (MODIFIERS.has(event.key)) {
    if (!event.repeat) loneModifier = key;
    return tankModeActive();
  }
  // Only the key itself frees it: pressed afresh, its release was missed. No other key does.
  if (!event.repeat) spentKeys.delete(key);
  // AltGr reads as Ctrl+Alt on Windows, and AltGr+A is a letter on some keyboards: that is typing, not the shortcut.
  const toggle = (event.ctrlKey || event.metaKey) && event.altKey && event.code === "KeyA" && !event.getModifierState("AltGraph");
  if (!tankModeActive() && !toggle && !spentKeys.has(key)) return false;
  spend(event);
  spentKeys.add(key);
  if (event.repeat) return true;
  if (tankModeActive()) exitTankMode("input"); else enterTankMode();
  return true;
}

function tankKeyup(event: KeyboardEvent): void {
  const key = event.code || event.key;
  if (spentKeys.delete(key)) spend(event);
  else if (tankModeActive() && loneModifier === key) { spend(event); exitTankMode("input"); }
}

/**
 * After the click that started or ended the mode, the second press of a
 * double-click presses, focuses and opens nothing. Only `mousedown` and
 * `click` say a press is the second one, and `pointerdown` comes before both,
 * so whatever armed itself on it (a conversation row opens on the press alone)
 * is told the press is off, as the browser tells it: `pointercancel`.
 */
function tankPress(event: MouseEvent): void {
  const counted = event.detail > 0 && (event.type === "mousedown" || event.type === "click");
  if (counted && event.detail === 1) spentClick = false;
  if (counted && event.detail > 1 && spentClick && press && !press.spent) {
    press.spent = true;
    const armed = press.target instanceof Node && press.target.isConnected ? press.target : document;
    armed.dispatchEvent(new PointerEvent("pointercancel", { pointerId: press.pointerId, pointerType: press.pointerType, isPrimary: true, bubbles: true }));
  }
  // A click from the keyboard belongs to no press.
  if (!press?.spent || (event.type === "click" && event.detail === 0)) return;
  spend(event);
  // One press only while the chrome is hidden, so clicking on in the same place still wakes Commander.
  if (event.type === "click" && tankModeActive()) spentClick = false;
}

export function initTankMode(owner: TankHost): void {
  host = owner;
  try { idle = TANK_IDLE_MINUTES.find(choice => choice === Number(localStorage.getItem(IDLE_KEY))) ?? 0; } catch { idle = 0; }
  const input = (): void => { lastInput = Date.now(); };
  for (const type of ["pointerdown", "pointermove", "keydown", "wheel"]) window.addEventListener(type, input, { capture: true, passive: true });
  window.addEventListener("keyup", tankKeyup, true);
  window.addEventListener("pointerdown", event => { press = { pointerId: event.pointerId, pointerType: event.pointerType, target: event.target, spent: false }; }, true);
  for (const type of ["mousedown", "pointerup", "mouseup", "click", "dblclick"] as const) window.addEventListener(type, tankPress, true);
  // The scene layer owns `data-scene`, and forced colours draws no scene (styles.css): either way it is out of sight.
  const scene = (): void => { if (!sceneShowing()) exitTankMode("scene"); arm(); };
  new MutationObserver(scene).observe(root, { attributes: true, attributeFilter: ["data-scene"] });
  matchMedia("(forced-colors: active)").addEventListener("change", scene);
  arm();
}
