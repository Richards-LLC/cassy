type TankWake = "input" | "attention" | "scene";

interface TankHost {
  restored(reason: TankWake, previous: Element | null, conversation?: string): void;
}

export const TANK_IDLE_MINUTES = [0, 1, 5, 15] as const;
type TankIdle = typeof TANK_IDLE_MINUTES[number];

const IDLE_KEY = "commander.tank-idle";
const PEEK_MS = 2500;
const MODIFIERS = new Set(["Control", "Alt", "AltGraph", "Shift", "Meta"]);

const root = document.documentElement;
let host: TankHost | undefined;
let cover: HTMLElement | undefined;
let previous: Element | null = null;
let asks: ReadonlyMap<string, string> = new Map();
const spentKeys = new Set<string>();
let loneModifier: string | undefined;
let spentClick = false;
let press: { pointerId: number; pointerType: string; target: EventTarget | null; spent: boolean } | undefined;
let idle: TankIdle = 0;
let lastInput = Date.now();
let idleTimer: number | undefined;
let peekTimer: number | undefined;

const sceneShowing = (): boolean => root.hasAttribute("data-scene") && !matchMedia("(forced-colors: active)").matches;

export function tankIdlePreference(): TankIdle { return idle; }

export function setTankIdle(minutes: number): void {
  idle = TANK_IDLE_MINUTES.find(choice => choice === minutes) ?? 0;
  try { localStorage.setItem(IDLE_KEY, String(idle)); } catch {  }
  lastInput = Date.now();
  arm();
}

const tankModeActive = (): boolean => cover !== undefined;

function arm(): void {
  window.clearTimeout(idleTimer);
  idleTimer = undefined;
  if (!idle || tankModeActive() || !sceneShowing()) return;
  const wait = Math.max(idle * 60_000 - (Date.now() - lastInput), 0);
  idleTimer = window.setTimeout(() => {
    idleTimer = undefined;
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
  cover.addEventListener("click", () => { exitTankMode("input"); spentClick = true; });
  cover.addEventListener("pointermove", peek, { passive: true });
  root.setAttribute("data-ambient", "");
  document.querySelector("#app")?.toggleAttribute("inert", true);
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

export function tankKeydown(event: KeyboardEvent): boolean {
  const key = event.code || event.key;
  if (MODIFIERS.has(event.key)) {
    if (!event.repeat) loneModifier = key;
    return tankModeActive();
  }
  if (!event.repeat) spentKeys.delete(key);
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

// Only mousedown and click carry the double-click count. Pointerdown arrives first,
// so cancel anything that armed itself before the second press was identified.
function tankPress(event: MouseEvent): void {
  const counted = event.detail > 0 && (event.type === "mousedown" || event.type === "click");
  if (counted && event.detail === 1) spentClick = false;
  if (counted && event.detail > 1 && spentClick && press && !press.spent) {
    press.spent = true;
    const armed = press.target instanceof Node && press.target.isConnected ? press.target : document;
    armed.dispatchEvent(new PointerEvent("pointercancel", { pointerId: press.pointerId, pointerType: press.pointerType, isPrimary: true, bubbles: true }));
  }
  if (!press?.spent || (event.type === "click" && event.detail === 0)) return;
  spend(event);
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
  const scene = (): void => { if (!sceneShowing()) exitTankMode("scene"); arm(); };
  new MutationObserver(scene).observe(root, { attributes: true, attributeFilter: ["data-scene"] });
  matchMedia("(forced-colors: active)").addEventListener("change", scene);
  arm();
}
