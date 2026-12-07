// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mountScene, type SceneLayer } from "./scene-layer";

const root = document.documentElement;
const media = { reduced: false, phone: false };
const listeners = new Set<() => void>();
const hidden = { value: false };

let layer: SceneLayer | undefined;
let suspended: ReturnType<typeof vi.fn>;
let frame: HTMLIFrameElement;
let sent: Record<string, unknown>[];

function mount(still = false): void {
  layer = mountScene("https://hub.test/v1/scenes/t/id", { still, onSuspend: suspended });
  frame = document.querySelector<HTMLIFrameElement>("iframe.scene-frame")!;
  sent = [];
  vi.spyOn(frame.contentWindow!, "postMessage").mockImplementation(message => { sent.push(message as Record<string, unknown>); });
}
const loaded = () => frame.dispatchEvent(new Event("load"));
const answer = (work: number, frames = 60, source: MessageEventSource | null = frame.contentWindow) =>
  window.dispatchEvent(new MessageEvent("message", { data: { scene: "pong", frames, work }, source }));
const lastState = () => sent.filter(message => message.scene === "state").at(-1);
/** One heartbeat interval later, answered with `work` ms spent drawing. */
const beat = (work: number) => { vi.advanceTimersByTime(1000); answer(work); };

beforeEach(() => {
  vi.useFakeTimers();
  suspended = vi.fn();
  media.reduced = media.phone = false;
  hidden.value = false;
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() { return query.includes("prefers-reduced-motion") ? media.reduced : media.phone; },
    addEventListener: (_: string, listener: () => void) => listeners.add(listener),
    removeEventListener: (_: string, listener: () => void) => listeners.delete(listener),
  }));
  Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden.value });
});

afterEach(() => {
  layer?.remove();
  layer = undefined;
  listeners.clear();
  document.body.replaceChildren();
  delete root.dataset.scheme;
  vi.unstubAllGlobals();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("holds the scene in an inert script-only frame and tells it when to stand still, go light, pause or go dark", async () => {
  mount();
  expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
  expect(frame.getAttribute("aria-hidden")).toBe("true");
  expect(frame.tabIndex).toBe(-1);
  expect(root.hasAttribute("data-scene")).toBe(true);

  loaded();
  expect(lastState()).toEqual({ scene: "state", still: false, lite: false, paused: false, dark: false });
  const change = () => listeners.forEach(listener => listener());
  media.reduced = true; change();
  expect(lastState()).toMatchObject({ still: true });
  media.phone = true; change();
  expect(lastState()).toMatchObject({ lite: true });
  hidden.value = true; document.dispatchEvent(new Event("visibilitychange"));
  expect(lastState()).toMatchObject({ paused: true });
  root.dataset.scheme = "dark";
  await vi.advanceTimersByTimeAsync(0);
  expect(lastState()).toMatchObject({ dark: true });

  layer!.remove();
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
  expect(root.hasAttribute("data-scene")).toBe(false);
  expect(suspended).not.toHaveBeenCalled();
});

it("draws a still frame when the theme's own pace is still", () => {
  mount(true);
  loaded();
  expect(lastState()).toMatchObject({ still: true });
});

it("takes away a scene that stops answering, and does not judge a hidden tab", () => {
  mount();
  loaded();
  hidden.value = true;
  vi.advanceTimersByTime(20_000);
  expect(suspended).not.toHaveBeenCalled();

  hidden.value = false;
  document.dispatchEvent(new Event("visibilitychange"));
  vi.advanceTimersByTime(2000);
  expect(suspended).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1000);
  expect(suspended).toHaveBeenCalledTimes(1);
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
  expect(root.hasAttribute("data-scene")).toBe(false);
});

it("suspends a scene after three heartbeats over budget, and one good one starts the count again", () => {
  mount();
  loaded();
  beat(400); beat(400); beat(5); beat(400); beat(400);
  expect(suspended).not.toHaveBeenCalled();
  beat(400);
  expect(suspended).toHaveBeenCalledTimes(1);
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
});

it("suspends a scene that navigates itself, and hears no one but its own frame", () => {
  mount();
  loaded();
  for (let beats = 0; beats < 5; beats++) { vi.advanceTimersByTime(1000); answer(900, 60, window); answer(5); }
  expect(suspended).not.toHaveBeenCalled();
  loaded();
  expect(suspended).toHaveBeenCalledTimes(1);
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
});
