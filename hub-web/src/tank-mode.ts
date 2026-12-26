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
 * tap, a new request waiting on the operator, or the scene going away. A
 * request already waiting stays on the exit button for as long as it waits.
 */

/** Why the chrome came back: the operator's own input, a new waiting request, or the scene was lost. */
type TankWake = "input" | "attention" | "scene";

interface TankHost {
  /** The chrome is back: land focus where the operator left it, or on what woke Commander. */
  restored(reason: TankWake, previous: Element | null): void;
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
let waiting = 0;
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
    if (Date.now() - lastInput >= idle * 60_000 && (waiting > 0 || document.hidden || !enterTankMode())) lastInput = Date.now();
    arm();
  }, wait);
}

function paintExit(button: HTMLButtonElement): void {
  const label = document.createElement("span");
  label.textContent = "Exit Tank Mode";
  if (waiting === 0) { button.removeAttribute("data-waiting"); button.replaceChildren(label); return; }
  const count = document.createElement("span");
  count.className = "needs-you-count";
  count.textContent = String(waiting);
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
  previous = document.activeElement;
  cover = document.createElement("div");
  cover.className = "tank-mode";
  const exit = document.createElement("button");
  exit.type = "button";
  exit.className = "tank-exit btn btn-secondary btn-sm";
  paintExit(exit);
  cover.append(exit);
  // The whole gesture lands on the cover, so the click that wakes Commander presses nothing under it.
  cover.addEventListener("click", () => exitTankMode("input"));
  cover.addEventListener("pointermove", peek, { passive: true });
  root.setAttribute("data-ambient", "");
  document.querySelector("#app")?.toggleAttribute("inert", true);
  // An open menu sits in the top layer, above the fade: close it. The toast is a notice and stays.
  for (const open of document.querySelectorAll<HTMLElement>(":popover-open:not(#toast)")) open.hidePopover();
  document.body.append(cover);
  peek();
  exit.focus({ preventScroll: true });
  return true;
}

function exitTankMode(reason: TankWake): void {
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
  host?.restored(reason, was);
}

/** Requests waiting on the operator. One more than before wakes Commander; the rest stay on the exit button. */
export function setTankWaiting(count: number): void {
  const rose = count > waiting;
  waiting = count;
  if (!cover) return;
  if (rose) exitTankMode("attention");
  else paintExit(cover.querySelector<HTMLButtonElement>(".tank-exit")!);
}

/**
 * The page's first look at every key. True when Tank Mode took it: the key
 * that wakes Commander does nothing else, and a modifier alone wakes nothing.
 */
export function tankKeydown(event: KeyboardEvent): boolean {
  // AltGr reads as Ctrl+Alt on Windows, and AltGr+A is a letter on some keyboards: that is typing, not the shortcut.
  const toggle = (event.ctrlKey || event.metaKey) && event.altKey && event.code === "KeyA" && !event.getModifierState("AltGraph");
  if (!tankModeActive() && !toggle) return false;
  if (MODIFIERS.has(event.key)) return tankModeActive();
  event.preventDefault();
  event.stopPropagation();
  if (tankModeActive()) exitTankMode("input"); else enterTankMode();
  return true;
}

export function initTankMode(owner: TankHost): void {
  host = owner;
  try { idle = TANK_IDLE_MINUTES.find(choice => choice === Number(localStorage.getItem(IDLE_KEY))) ?? 0; } catch { idle = 0; }
  const input = (): void => { lastInput = Date.now(); };
  for (const type of ["pointerdown", "pointermove", "keydown", "wheel"]) window.addEventListener(type, input, { capture: true, passive: true });
  // The scene layer owns `data-scene`: gone means the scene was reverted, replaced or taken away.
  new MutationObserver(() => { if (!root.hasAttribute("data-scene")) exitTankMode("scene"); arm(); }).observe(root, { attributes: true, attributeFilter: ["data-scene"] });
  arm();
}
