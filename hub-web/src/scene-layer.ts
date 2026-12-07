/**
 * A theme's scene: agent-written script running in a sandboxed frame behind
 * Commander's panels (cas-0625). The hub serves it under a policy with no
 * network and no same origin (cas-cli/src/hub/visual_pages.rs `scene_csp`);
 * this layer is the other half. It keeps the frame inert, tells the scene
 * whether to stand still, go light or pause, and takes the frame away when
 * the scene stops answering, overruns its budget or navigates itself.
 *
 * Commander <-> scene, by postMessage (the frame's origin is opaque, so the
 * target is "*" and the source window is the only identity):
 *   Commander: { scene: "state", still, lite, paused, dark } on load and on any change
 *   Commander: { scene: "ping" } every second while the tab is visible
 *   scene:     { scene: "pong", frames, work } frames drawn and ms of draw work since the last pong
 */
import { PHONE_MEDIA_QUERY } from "./viewport";

export interface SceneOptions {
  /** The theme's own pace is still: the scene draws one still frame. */
  still: boolean;
  /** The scene was taken away; the theme says "scene paused". */
  onSuspend: () => void;
}

export interface SceneLayer { remove(): void }

const PING_MS = 1000;
/** A scene that has not answered for this long is stuck, not slow. */
const SILENCE_MS = 3000;
/** Consecutive heartbeats over budget before the scene is suspended. */
const OVERRUNS = 3;
/** A frame may spend this long drawing, and the scene this share of the time between heartbeats. */
const FRAME_BUDGET_MS = 8;
const WORK_SHARE = 0.25;

/** A heartbeat answer's measures, or undefined when the message is anything else. */
function pong(data: unknown): { frames: number; work: number } | undefined {
  if (typeof data !== "object" || data === null) return undefined;
  const { scene, frames, work } = data as Record<string, unknown>;
  const counted = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value >= 0;
  return scene === "pong" && counted(frames) && counted(work) ? { frames, work } : undefined;
}

export function mountScene(url: string, { still, onSuspend }: SceneOptions): SceneLayer {
  const root = document.documentElement;
  const frame = document.createElement("iframe");
  frame.className = "scene-frame";
  // Down twice, as for a visual reply: the attribute here and the hub's CSP sandbox on the response.
  // No allow-same-origin, popups or top navigation, and the attribute outlives any navigation of the frame.
  frame.setAttribute("sandbox", "allow-scripts");
  frame.setAttribute("referrerpolicy", "no-referrer");
  frame.setAttribute("allow", "");
  frame.setAttribute("aria-hidden", "true");
  frame.tabIndex = -1;
  frame.title = "";
  frame.src = url;

  const motion = matchMedia("(prefers-reduced-motion: reduce)");
  const phone = matchMedia(PHONE_MEDIA_QUERY);
  const send = (message: object) => frame.contentWindow?.postMessage(message, "*");
  const sendState = () => send({ scene: "state", still: still || motion.matches, lite: phone.matches, paused: document.hidden, dark: root.dataset.scheme === "dark" });

  let loads = 0, overruns = 0, heardAt = Date.now();
  let removed = false;
  const remove = () => {
    if (removed) return;
    removed = true;
    clearInterval(timer);
    window.removeEventListener("message", onMessage);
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
    if (event.source !== frame.contentWindow) return;
    const answer = pong(event.data);
    if (!answer) return;
    const now = Date.now(), elapsed = Math.max(now - heardAt, 1);
    heardAt = now;
    const over = answer.work > WORK_SHARE * elapsed || (answer.frames > 0 && answer.work / answer.frames > FRAME_BUDGET_MS);
    overruns = over ? overruns + 1 : 0;
    if (overruns >= OVERRUNS) suspend();
  }
  function onVisibility(): void {
    // A hidden tab is not judged: the scene is paused and its clock restarts on return.
    heardAt = Date.now();
    sendState();
  }
  const timer = setInterval(() => {
    if (document.hidden) { heardAt = Date.now(); return; }
    if (Date.now() - heardAt >= SILENCE_MS) { suspend(); return; }
    send({ scene: "ping" });
  }, PING_MS);
  const scheme = new MutationObserver(sendState);
  scheme.observe(root, { attributes: true, attributeFilter: ["data-scheme"] });

  window.addEventListener("message", onMessage);
  document.addEventListener("visibilitychange", onVisibility);
  motion.addEventListener("change", sendState);
  phone.addEventListener("change", sendState);
  // A second load means the scene navigated itself somewhere else.
  frame.addEventListener("load", () => {
    if (++loads > 1) { suspend(); return; }
    heardAt = Date.now();
    sendState();
  });
  root.setAttribute("data-scene", "");
  document.body.prepend(frame);
  return { remove };
}
