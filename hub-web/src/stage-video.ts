import "./stage-media.css";
import type { ArtifactViewResult } from "./artifact-open";
import { field } from "./field";
import { base64Url, referencePath } from "./reply-images";
import { registerStageViewer, type StageHost, type StageItem, type StageViewer } from "./stage";
import type { ArtifactRef } from "./types";

export interface Chapter { start: number; end: number; title: string }

const CUE = /^\s*((?:\d+:)?\d{2}:\d{2}[.,]\d{3})\s+-->\s+((?:\d+:)?\d{2}:\d{2}[.,]\d{3})/;
const SPEEDS = ["0.5", "0.75", "1", "1.25", "1.5", "2"] as const;
const FRAME = 1 / 30;
const DRIFT = 0.2;

const seconds = (stamp: string) => stamp.replace(",", ".").split(":").reduce((total, part) => total * 60 + Number(part), 0);
const lengthOf = (player: HTMLMediaElement) => Number.isFinite(player.duration) ? player.duration : 0;

function parseChapters(source: string): Chapter[] {
  const chapters: Chapter[] = [];
  for (const block of source.replace(/^\uFEFF/, "").split(/\r?\n(?:[ \t]*\r?\n)+/)) {
    const lines = block.split(/\r?\n/);
    const at = lines.findIndex(line => CUE.test(line));
    if (at < 0 || at > 1) continue;
    const [, start, end] = CUE.exec(lines[at]!)!;
    const title = lines.slice(at + 1).join(" ").replace(/<[^>]*>/g, "").replace(/\s+/g, " ").trim();
    if (title) chapters.push({ start: seconds(start!), end: seconds(end!), title });
  }
  return chapters.sort((a, b) => a.start - b.start);
}

export function timecode(time: number, precise = false): string {
  const hundredths = Math.floor((Number.isFinite(time) && time > 0 ? time : 0) * 100 + 1e-6);
  const whole = Math.floor(hundredths / 100), pad = (value: number) => String(value).padStart(2, "0");
  const clock = whole >= 3600 ? `${Math.floor(whole / 3600)}:${pad(Math.floor(whole / 60) % 60)}:${pad(whole % 60)}` : `${Math.floor(whole / 60)}:${pad(whole % 60)}`;
  return precise ? `${clock}.${pad(hundredths % 100)}` : clock;
}

export async function loadChapters(file: ArtifactRef, fetchView: (sibling?: string) => Promise<ArtifactViewResult | undefined>, left?: AbortSignal): Promise<Chapter[]> {
  const path = file.artifact_id.startsWith("file-") ? referencePath(file.artifact_id) : undefined;
  if (!path) return [];
  const reference = `file-${base64Url(path.replace(/\.[^./]+$/, ".vtt"))}`;
  try {
    const result = await fetchView(reference);
    if (left?.aborted || !result?.ok || result.view.artifact_id !== reference) return [];
    const response = await fetch(result.view.url, { credentials: "omit", referrerPolicy: "no-referrer", cache: "no-store", signal: left });
    return response.ok ? parseChapters(await response.text()) : [];
  } catch { return []; }
}

interface Transport {
  play: HTMLButtonElement;
  back: HTMLButtonElement;
  forward: HTMLButtonElement;
  time: HTMLElement;
  speed: HTMLElement;
  loop: HTMLButtonElement;
  scrub: HTMLElement;
  rail: HTMLElement;
  toggle(): void;
  key(event: KeyboardEvent): boolean;
}

export function transport(document: Document, players: readonly HTMLMediaElement[], chapters: readonly Chapter[], left?: AbortSignal): Transport {
  const lead = players[0]!, view = document.defaultView;
  const video = lead instanceof HTMLVideoElement ? lead : undefined;
  const element = <K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text = ""): HTMLElementTagNameMap[K] => {
    const node = document.createElement(tag); node.className = className; node.textContent = text;
    return node;
  };
  const button = (className: string, text: string, name?: string) => {
    const node = element("button", className, text); node.type = "button";
    if (name) node.setAttribute("aria-label", name);
    return node;
  };
  const play = button("btn btn-secondary media-play", "Play");
  const back = button("btn btn-secondary btn-icon", "‹", "Back one frame");
  const forward = button("btn btn-secondary btn-icon", "›", "Forward one frame");
  const now = element("span", "media-now"), whole = element("span", ""), time = element("span", "media-time");
  time.append(now, whole);
  const rate = field(document, { kind: "select", label: "Speed", name: "media-speed", fieldClass: "media-speed", value: "1", options: SPEEDS.map(speed => [speed, `${speed}×`] as const) });
  const loop = button("btn btn-secondary", "Loop"); loop.setAttribute("aria-pressed", "false");
  const seek = field(document, { kind: "range", label: "Seek", name: "media-seek", hideLabel: true, controlClass: "media-seek", value: "0", attrs: { min: "0", step: "any" } });
  const marks = element("div", "media-marks"); marks.setAttribute("aria-hidden", "true");
  const scrub = element("div", "media-scrub"); scrub.append(marks, seek.root);
  const rail = element("div", "media-chapters"); rail.setAttribute("role", "group"); rail.setAttribute("aria-label", "Chapters"); rail.hidden = !chapters.length;
  const stops = chapters.map(chapter => {
    const stop = button("media-chapter", "");
    stop.append(element("span", "media-time", timecode(chapter.start)), element("span", "", chapter.title));
    stop.onclick = () => seekTo(chapter.start);
    return stop;
  });
  rail.append(...stops);

  const length = () => Math.max(...players.map(lengthOf));
  let stalled = false, shown = -1, loopFrame = 0;
  const follow = () => {
    for (const player of players.slice(1)) {
      const to = Math.min(lead.currentTime, lengthOf(player));
      if (Math.abs(player.currentTime - to) > (lead.paused || lead.seeking ? 0 : DRIFT)) player.currentTime = to;
      player.playbackRate = lead.playbackRate;
      const run = !lead.paused && !stalled && to < lengthOf(player);
      if (run && player.paused) void player.play().catch(() => {  });
      else if (!run && !player.paused) player.pause();
    }
  };
  const draw = () => {
    const total = length(), at = Math.min(lead.currentTime, total || lead.currentTime);
    play.textContent = lead.paused ? "Play" : "Pause";
    now.textContent = `${timecode(at, Boolean(video))} / `; whole.textContent = timecode(total);
    seek.control.max = String(total); seek.control.value = String(at);
    seek.control.setAttribute("aria-valuetext", `${timecode(at)} of ${timecode(total)}`);
    scrub.style.setProperty("--played", `${total ? at / total * 100 : 0}%`);
    const current = chapters.reduce((found, chapter, index) => chapter.start <= at + 0.01 ? index : found, -1);
    if (current === shown) return;
    stops[shown]?.removeAttribute("aria-current"); shown = current;
    stops[current]?.setAttribute("aria-current", "true");
    stops[current]?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  };
  const place = () => {
    const total = length();
    marks.replaceChildren(...chapters.filter(chapter => chapter.start > 0 && chapter.start < total).map(chapter => {
      const mark = element("i", "media-mark"); mark.style.left = `${chapter.start / total * 100}%`;
      return mark;
    }));
    draw();
  };
  const seekTo = (to: number) => {
    const at = Math.max(0, Math.min(length() || to, to));
    for (const player of players) player.currentTime = Math.min(at, lengthOf(player) || at);
    draw();
  };
  const toggle = () => {
    if (lead.paused) void lead.play().catch(() => {  });
    else lead.pause();
  };
  // Measure frame duration from uninterrupted playback. A paused seek can present a distant frame.
  let frame = Infinity, last: number | undefined, timing = 0;
  const timed = (_now: number, presented: { mediaTime: number }) => {
    if (lead.paused || lead.seeking) last = undefined;
    else {
      const gap = presented.mediaTime - (last ?? presented.mediaTime);
      if (gap > 0.001) frame = Math.min(frame, gap);
      last = presented.mediaTime;
    }
    timing = video!.requestVideoFrameCallback(timed);
  };
  if (video && "requestVideoFrameCallback" in video) timing = video.requestVideoFrameCallback(timed);
  const step = (by: number) => {
    lead.pause();
    seekTo(lead.currentTime + by * (Number.isFinite(frame) ? frame : FRAME));
  };
  // The playhead moves every frame while the clip runs; `timeupdate` alone comes four times a second.
  const run = () => { draw(); loopFrame = lead.paused ? 0 : view?.requestAnimationFrame?.(run) ?? 0; };

  const on = (names: string, act: () => void) => { for (const name of names.split(" ")) lead.addEventListener(name, act, { signal: left }); };
  on("pause seeking", () => { last = undefined; });
  on("play pause seeking seeked ratechange timeupdate ended", () => { follow(); draw(); });
  on("waiting", () => { stalled = true; follow(); });
  on("playing", () => { stalled = false; follow(); });
  on("play", () => { if (!loopFrame) run(); });
  on("loadedmetadata durationchange", place);
  left?.addEventListener("abort", () => {
    if (loopFrame) view?.cancelAnimationFrame?.(loopFrame);
    if (timing) video?.cancelVideoFrameCallback(timing);
  }, { once: true });

  play.onclick = toggle;
  back.onclick = () => step(-1);
  forward.onclick = () => step(1);
  loop.onclick = () => {
    lead.loop = loop.getAttribute("aria-pressed") !== "true";
    loop.setAttribute("aria-pressed", String(lead.loop));
  };
  rate.control.onchange = () => { lead.playbackRate = Number(rate.control.value); follow(); };
  seek.control.oninput = () => seekTo(Number(seek.control.value));
  const key = (event: KeyboardEvent) => {
    if (event.key === "k" || event.key === "K") { toggle(); return true; }
    if (!video || event.key !== "," && event.key !== ".") return false;
    step(event.key === "," ? -1 : 1);
    return true;
  };
  seek.control.addEventListener("keydown", event => { if (key(event)) event.preventDefault(); });
  place();
  return { play, back, forward, time, speed: rate.root, loop, scrub, rail, toggle, key };
}

export async function opened(players: readonly HTMLMediaElement[], urls: readonly string[], left: AbortSignal): Promise<void> {
  const stop = () => { for (const player of players) { player.pause(); player.removeAttribute("src"); player.load(); } };
  left.addEventListener("abort", stop, { once: true });
  try {
    await Promise.all(players.map((player, at) => new Promise<void>((resolve, reject) => {
      player.addEventListener("loadedmetadata", () => resolve(), { once: true });
      player.addEventListener("error", () => reject(new Error("Clip unavailable")), { once: true });
      left.addEventListener("abort", () => reject(new Error("Clip left")), { once: true });
      player.src = urls[at]!;
    })));
  } catch (error) { stop(); throw error; }
}

async function videoViewer(viewport: HTMLElement, item: StageItem, host: StageHost): Promise<StageViewer> {
  const document = viewport.ownerDocument;
  const sides = item.before ? [item.before, item] : [item];
  const urls = await Promise.all(sides.map(side => host.url(side)));
  const well = document.createElement("div"); well.className = "media-stage"; well.dataset.pair = String(sides.length > 1);
  const players = sides.map((side, at) => {
    const player = document.createElement("video");
    player.preload = "auto"; player.playsInline = true; player.setAttribute("aria-label", side.file.name);
    if (sides.length === 1) { well.append(player); return player; }
    const pane = document.createElement("figure"); pane.className = "media-side";
    const tag = document.createElement("figcaption"); tag.className = "media-tag"; tag.textContent = at ? "After" : "Before";
    pane.append(player, tag); well.append(pane);
    return player;
  });
  viewport.replaceChildren(well);
  const [chapters] = await Promise.all([loadChapters(item.file, item.fetchView, host.signal), opened(players, urls, host.signal)]);
  const order = [...players].sort((a, b) => lengthOf(b) - lengthOf(a));
  for (const follower of order.slice(1)) follower.muted = true;
  const controls = transport(document, order, chapters, host.signal);
  well.addEventListener("click", controls.toggle, { signal: host.signal });
  const row = document.createElement("div"); row.className = "media-controls";
  row.append(controls.play, controls.back, controls.forward, controls.time, controls.speed, controls.loop);
  const bar = document.createElement("div"); bar.className = "media-bar";
  bar.append(controls.scrub, row, controls.rail);
  host.tools.replaceChildren(bar);
  return { key: controls.key, help: ", . frame · K play or pause" };
}

registerStageViewer("video", videoViewer);
