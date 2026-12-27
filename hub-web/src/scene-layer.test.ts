// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mountScene, type SceneLayer } from "./scene-layer";
import { stubSceneChannels } from "../test/scene-channel";

const root = document.documentElement;
const media = { reduced: false, phone: false };
const listeners = new Set<() => void>();
const hidden = { value: false };

let layer: SceneLayer | undefined;
let suspended: ReturnType<typeof vi.fn>;
let frame: HTMLIFrameElement;
let sent: Record<string, unknown>[];
let channels: ReturnType<typeof stubSceneChannels>;

function mount(still = false, bundled = false): void {
  channels = stubSceneChannels();
  layer = mountScene("https://hub.test/v1/scenes/t/id/wrapper", { still, bundled, onSuspend: suspended });
  frame = document.querySelector<HTMLIFrameElement>("iframe.scene-frame")!;
  sent = [];
  vi.spyOn(frame.contentWindow!, "postMessage").mockImplementation(() => {
    channels[0]!.port2.onmessage = event => { sent.push(event.data as Record<string, unknown>); };
  });
}
const loaded = () => frame.dispatchEvent(new Event("load"));
const answer = (work: number, frames = 60) => channels[0]!.port2.postMessage({ scene: "pong", frames, work });
const lastState = () => sent.filter(message => message.scene === "state").at(-1);
const signals = () => sent.filter(message => message.scene === "signal");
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
  expect(frame.getAttribute("sandbox")).toBe("allow-scripts allow-same-origin");
  expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer");
  expect(frame.getAttribute("allow")).toBe("");
  expect(frame.getAttribute("aria-hidden")).toBe("true");
  expect(frame.tabIndex).toBe(-1);
  expect(root.hasAttribute("data-scene")).toBe(false);

  loaded();
  expect(root.hasAttribute("data-scene")).toBe(true);
  expect(frame.contentWindow!.postMessage).toHaveBeenCalledExactlyOnceWith({ scene: "hello", version: 1 }, "https://hub.test", [channels[0]!.port2]);
  expect(lastState()).toEqual({ scene: "state", still: false, lite: false, paused: false, dark: false, ambient: false });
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
  // Tank Mode hides the panels: the scene is told it has the whole page, and told again when they return.
  root.toggleAttribute("data-ambient", true);
  await vi.advanceTimersByTimeAsync(0);
  expect(lastState()).toMatchObject({ ambient: true });
  root.removeAttribute("data-ambient");
  await vi.advanceTimersByTimeAsync(0);
  expect(lastState()).toMatchObject({ ambient: false });

  layer!.remove();
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
  expect(root.hasAttribute("data-scene")).toBe(false);
  expect(suspended).not.toHaveBeenCalled();
  expect(channels[0]!.port1.close).toHaveBeenCalledOnce();
});

it("draws a still frame when the theme's own pace is still", () => {
  mount(true);
  loaded();
  expect(lastState()).toMatchObject({ still: true });
});

it("sends only the three fixed v1 signals, with local time buckets and an anonymous nonnegative count", () => {
  vi.setSystemTime(new Date(2026, 11, 7, 5));
  mount();
  loaded();
  expect(signals()).toEqual([
    { scene: "signal", version: 1, type: "time-of-day", bucket: "night" },
    { scene: "signal", version: 1, type: "needs-you", count: 0 },
  ]);
  layer!.setNeedsYou(3);
  layer!.setNeedsYou(3);
  layer!.mergeLanded();
  expect(signals().slice(2)).toEqual([
    { scene: "signal", version: 1, type: "needs-you", count: 3 },
    { scene: "signal", version: 1, type: "merge-landed" },
  ]);
  for (const [hour, bucket] of [[6, "morning"], [12, "afternoon"], [18, "evening"], [22, "night"]] as const) {
    vi.setSystemTime(new Date(2026, 11, 7, hour));
    document.dispatchEvent(new Event("visibilitychange"));
    expect(signals().at(-1)).toEqual({ scene: "signal", version: 1, type: "time-of-day", bucket });
  }
  for (const invalid of [-1, NaN, Infinity, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
    layer!.setNeedsYou(1);
    layer!.setNeedsYou(invalid);
    expect(signals().at(-1)).toEqual({ scene: "signal", version: 1, type: "needs-you", count: 0 });
  }
  layer!.remove();
  const before = [...sent];
  layer!.mergeLanded(); layer!.setNeedsYou(4);
  vi.advanceTimersByTime(1000);
  expect(sent).toEqual(before);
});

it("ignores a scene trying to drive Commander with messages to its parent", async () => {
  mount();
  loaded();
  const before = document.documentElement.outerHTML;
  const messages = [...sent];
  const stored = vi.spyOn(Storage.prototype, "setItem");
  for (const data of [
    { scene: "state", still: true, paused: true, dark: true },
    { scene: "signal", version: 1, type: "merge-landed" },
    { scene: "signal", version: 1, type: "needs-you", count: 99 },
    { action: "theme_changed", revision: 99, colourway: "moss" },
    { action: "request_merge", task_id: "cas-untrusted" },
    { scene: "pong", frames: 60, work: 0 },
    { scene: "pong", frames: 1, work: 999, command: "request_merge" },
    { scene: "pong", frames: 0.5, work: 999 },
    "changed", null,
  ]) for (let attempt = 0; attempt < 3; attempt++) window.dispatchEvent(new MessageEvent("message", { source: frame.contentWindow, origin: "null", data }));
  await vi.advanceTimersByTimeAsync(0);
  expect(document.documentElement.outerHTML).toBe(before);
  expect(sent).toEqual(messages);
  expect(stored).not.toHaveBeenCalled();
  expect(suspended).not.toHaveBeenCalled();
});

it("allows a 16 MiB bundle to load over a paired link, then enforces the normal heartbeat", () => {
  mount(false, true);
  // 16 MiB as base64 over 20 Mbit/s takes about nine seconds.
  vi.advanceTimersByTime(10_000);
  expect(suspended).not.toHaveBeenCalled();
  loaded();
  beat(5);
  vi.advanceTimersByTime(2_000);
  expect(suspended).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1_000);
  expect(suspended).toHaveBeenCalledOnce();
});

it("takes down a bundled scene that never loads", () => {
  mount(false, true);
  vi.advanceTimersByTime(30_000);
  expect(suspended).toHaveBeenCalledOnce();
  expect(channels).toHaveLength(0);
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
  for (const data of [
    { scene: "pong", frames: 1, work: 999, extra: true },
    { scene: "pong", frames: 0.5, work: 999 },
  ]) for (let i = 0; i < 3; i++) channels[0]!.port2.postMessage(data);
  expect(suspended).not.toHaveBeenCalled();
  beat(400); beat(400); beat(5); beat(400); beat(400);
  expect(suspended).not.toHaveBeenCalled();
  beat(400);
  expect(suspended).toHaveBeenCalledTimes(1);
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
});

it("transfers once, ignores window pongs even before another load, and removes a silent navigated document", () => {
  mount();
  loaded();
  beat(5);
  const windowMessages = vi.mocked(frame.contentWindow!.postMessage);
  // The WindowProxy survives navigation; a document that never finishes loading has no port.
  for (let i = 0; i < 3; i++) {
    window.dispatchEvent(new MessageEvent("message", { source: frame.contentWindow, origin: "null", data: { scene: "pong", frames: 60, work: 0 } }));
    layer!.setNeedsYou(i + 1);
    vi.advanceTimersByTime(1000);
  }
  expect(suspended).toHaveBeenCalledOnce();
  expect(windowMessages).toHaveBeenCalledExactlyOnceWith({ scene: "hello", version: 1 }, "https://hub.test", [channels[0]!.port2]);
  expect(channels[0]!.port1.close).toHaveBeenCalledOnce();
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
  loaded();
  expect(channels).toHaveLength(1);
});
