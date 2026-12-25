import type { StageHost, StageItem, StageViewer } from "./stage";
import { registerStageViewer } from "./stage";
import { loadChapters, opened, transport } from "./stage-video";

/** A file past this is not fetched whole to be drawn: its timeline stays a plain track. */
const WAVEFORM_MAX_BYTES = 16 * 1024 * 1024;
/** The lowest rate every browser decodes at: the picture needs the loudness, not the pitch. */
const DECODE_RATE = 8000;
const CARD_BARS = 96, STAGE_BARS = 240;
const SVG = "http://www.w3.org/2000/svg";

/** The loudest sample in each of `count` equal stretches, as a share of the loudest of all. */
export function peaks(samples: Float32Array, count: number): number[] {
  const levels = new Array<number>(count).fill(0), size = samples.length / count;
  for (let at = 0; at < count; at++) {
    const end = Math.min(samples.length, Math.floor((at + 1) * size));
    for (let index = Math.floor(at * size); index < end; index++) levels[at] = Math.max(levels[at]!, Math.abs(samples[index]!));
  }
  const loudest = Math.max(...levels);
  return loudest ? levels.map(level => level / loudest) : levels;
}

/** A clip's loudness in `count` bars; nothing when it is too large to fetch whole or this browser cannot decode it. */
async function waveform(document: Document, url: string, count: number, left?: AbortSignal): Promise<number[] | undefined> {
  const Decoder = document.defaultView?.OfflineAudioContext;
  if (!Decoder) return undefined;
  try {
    const response = await fetch(url, { credentials: "omit", referrerPolicy: "no-referrer", cache: "no-store", signal: left });
    const size = Number(response.headers.get("content-length"));
    if (!response.ok || !(size > 0 && size <= WAVEFORM_MAX_BYTES)) { await response.body?.cancel(); return undefined; }
    const sound = await new Decoder(1, 1, DECODE_RATE).decodeAudioData(await response.arrayBuffer());
    return peaks(sound.getChannelData(0), count);
  } catch { return undefined; }
}

/** Draw a clip's loudness into its timeline: every bar twice, the played ones in full ink over the rest. */
function drawWaveform(scrub: HTMLElement, levels: readonly number[]): void {
  const document = scrub.ownerDocument;
  const bars = levels.map((level, at) => { const half = Math.max(1, Math.round(level * 48)); return `M${at} ${50 - half}v${half * 2}h.6v${-half * 2}z`; }).join("");
  scrub.prepend(...["media-wave", "media-wave media-wave-played"].map(name => {
    const wave = document.createElementNS(SVG, "svg");
    wave.setAttribute("class", name); wave.setAttribute("viewBox", `0 0 ${levels.length} 100`); wave.setAttribute("preserveAspectRatio", "none"); wave.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(SVG, "path"); path.setAttribute("d", bars);
    wave.append(path);
    return wave;
  }));
  scrub.dataset.wave = "true";
}

/** A sound clip's card: Play, its waveform as the timeline, and the time. `player` stays in the card, unseen. */
export function audioStrip(viewport: HTMLElement, player: HTMLAudioElement, url: string): void {
  const document = viewport.ownerDocument;
  const controls = transport(document, [player], []);
  const strip = document.createElement("div"); strip.className = "media-strip";
  strip.append(controls.play, controls.scrub, controls.time);
  player.controls = false; viewport.append(strip);
  void waveform(document, url, CARD_BARS).then(levels => { if (levels) drawWaveform(controls.scrub, levels); });
}

/** A sound clip at full size: its waveform to scrub, a mark and a stop for each chapter, speed and loop. */
export async function audioViewer(viewport: HTMLElement, item: StageItem, host: StageHost): Promise<StageViewer> {
  const document = viewport.ownerDocument;
  const url = await host.url();
  const player = document.createElement("audio"); player.preload = "auto";
  const well = document.createElement("div"); well.className = "media-stage media-sound";
  well.append(player); viewport.replaceChildren(well);
  const [chapters] = await Promise.all([loadChapters(item.file, item.fetchView, host.signal), opened([player], [url], host.signal)]);
  const controls = transport(document, [player], chapters, host.signal);
  well.append(controls.scrub);
  const row = document.createElement("div"); row.className = "media-controls";
  row.append(controls.play, controls.time, controls.speed, controls.loop);
  const bar = document.createElement("div"); bar.className = "media-bar";
  bar.append(row, controls.rail);
  host.tools.replaceChildren(bar);
  void waveform(document, url, STAGE_BARS, host.signal).then(levels => { if (levels) drawWaveform(controls.scrub, levels); });
  return { key: controls.key, help: "K play or pause" };
}

registerStageViewer("audio", audioViewer);
