import { PHONE_MEDIA_QUERY } from "./viewport";

export interface SceneOptions {
  still: boolean;
  bundled?: boolean;
  onSuspend: () => void;
  needsYou?: number;
}

type SceneSignal =
  | { scene: "signal"; version: 1; type: "time-of-day"; bucket: "morning" | "afternoon" | "evening" | "night" }
  | { scene: "signal"; version: 1; type: "merge-landed" }
  | { scene: "signal"; version: 1; type: "needs-you"; count: number };

export interface SceneLayer { remove(): void; setNeedsYou(count: number): void; mergeLanded(): void }

const PING_MS = 1000;
const SILENCE_MS = 3000;
const BUNDLE_LOAD_MS = 30_000;
const OVERRUNS = 3;
const FRAME_BUDGET_MS = 8;
const WORK_SHARE = 0.25;

function pong(data: unknown): { frames: number; work: number } | undefined {
  if (typeof data !== "object" || data === null || Array.isArray(data) || Object.keys(data).length !== 3) return undefined;
  const { scene, frames, work } = data as Record<string, unknown>;
  const counted = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value >= 0;
  return scene === "pong" && counted(frames) && Number.isSafeInteger(frames) && counted(work) ? { frames, work } : undefined;
}

export function mountScene(url: string, { still, bundled, onSuspend, needsYou = 0 }: SceneOptions): SceneLayer {
  const root = document.documentElement;
  const frame = document.createElement("iframe");
  frame.className = "scene-frame";
  // Only the fixed, hashed hub wrapper has same-origin. Its inner agent frame
  // retains allow-scripts alone and an independent deny-network response CSP.
  frame.setAttribute("sandbox", "allow-scripts allow-same-origin");
  frame.setAttribute("referrerpolicy", "no-referrer");
  frame.setAttribute("allow", "");
  frame.setAttribute("aria-hidden", "true");
  frame.tabIndex = -1;
  frame.title = "";
  frame.src = url;

  const motion = matchMedia("(prefers-reduced-motion: reduce)");
  const phone = matchMedia(PHONE_MEDIA_QUERY);
  let port: MessagePort | undefined;
  const send = (message: object) => port?.postMessage(message);
  const sendState = () => send({ scene: "state", still: still || motion.matches, lite: phone.matches, paused: document.hidden, dark: root.dataset.scheme === "dark", ambient: root.hasAttribute("data-ambient") });
  const signal = (message: SceneSignal) => { if (!removed && loads === 1) send(message); };
  let bucket: SceneSignal & { type: "time-of-day" } | undefined;
  const sendTime = () => {
    if (removed || loads !== 1) return;
    const hour = new Date().getHours();
    const next = hour < 6 || hour >= 22 ? "night" : hour < 12 ? "morning" : hour < 18 ? "afternoon" : "evening";
    if (next === bucket?.bucket) return;
    bucket = { scene: "signal", version: 1, type: "time-of-day", bucket: next };
    signal(bucket);
  };
  const count = (value: number) => Number.isSafeInteger(value) && value >= 0 ? value : 0;
  let waiting = count(needsYou);
  const sendNeedsYou = () => signal({ scene: "signal", version: 1, type: "needs-you", count: waiting });

  let loads = 0, overruns = 0, heardAt = Date.now();
  let removed = false;
  const remove = () => {
    if (removed) return;
    removed = true;
    clearInterval(timer);
    if (port) { port.onmessage = null; port.close(); port = undefined; }
    document.removeEventListener("visibilitychange", onVisibility);
    motion.removeEventListener("change", sendState);
    phone.removeEventListener("change", sendState);
    scheme.disconnect();
    frame.remove();
    root.removeAttribute("data-scene");
  };
  const suspend = () => {
    if (removed) return;
    remove();
    onSuspend();
  };

  function onMessage(event: MessageEvent): void {
    const answer = pong(event.data);
    if (!answer) return;
    const now = Date.now(), elapsed = Math.max(now - heardAt, 1);
    heardAt = now;
    const over = answer.work > WORK_SHARE * elapsed || (answer.frames > 0 && answer.work / answer.frames > FRAME_BUDGET_MS);
    overruns = over ? overruns + 1 : 0;
    if (overruns >= OVERRUNS) suspend();
  }
  function onVisibility(): void {
    heardAt = Date.now();
    sendState();
    sendTime();
  }
  const timer = setInterval(() => {
    if (document.hidden) { heardAt = Date.now(); return; }
    sendTime();
    const limit = bundled && loads === 0 ? BUNDLE_LOAD_MS : SILENCE_MS;
    if (Date.now() - heardAt >= limit) { suspend(); return; }
    send({ scene: "ping" });
  }, PING_MS);
  const scheme = new MutationObserver(sendState);
  scheme.observe(root, { attributes: true, attributeFilter: ["data-scheme", "data-ambient"] });

  document.addEventListener("visibilitychange", onVisibility);
  motion.addEventListener("change", sendState);
  phone.addEventListener("change", sendState);
  frame.addEventListener("load", () => {
    if (removed) return;
    if (++loads > 1) { suspend(); return; }
    heardAt = Date.now();
    root.setAttribute("data-scene", "");
    const channel = new MessageChannel();
    port = channel.port1;
    port.onmessage = onMessage;
    port.start();
    frame.contentWindow?.postMessage({ scene: "hello", version: 1 }, new URL(url, location.href).origin, [channel.port2]);
    sendState();
    sendTime();
    sendNeedsYou();
  });
  document.body.prepend(frame);
  return {
    remove,
    setNeedsYou(value) {
      const next = count(value);
      if (waiting === next) return;
      waiting = next;
      sendNeedsYou();
    },
    mergeLanded() { signal({ scene: "signal", version: 1, type: "merge-landed" }); },
  };
}
