// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { addressOf, answer, clip, fakeClips } from "../test/fake-clips";
import { installMediaPreviews, loadMedia } from "./rich-media";
import { openStage } from "./stage";
import "./stage-audio";

// Two seconds of sound at the rate it is decoded: quiet, then loud, then half as loud.
const SOUND = Float32Array.from({ length: 16_000 }, (_, at) => (at % 2 ? 1 : -1) * (at < 4_000 ? 0.01 : at < 8_000 ? 0.8 : 0.4));
const decoded = vi.fn();

beforeAll(() => {
  fakeClips();
  // jsdom decodes no sound; a browser's decoder hands back the samples.
  (window as unknown as { OfflineAudioContext: unknown }).OfflineAudioContext = class {
    constructor(_channels: number, _length: number, rate: number) { decoded(rate); }
    async decodeAudioData() { return { getChannelData: () => SOUND }; }
  };
});
afterEach(() => { document.querySelector<HTMLDialogElement>("dialog.stage")?.close(); document.body.replaceChildren(); vi.unstubAllGlobals(); decoded.mockClear(); });

const sound = (bytes: number) => vi.stubGlobal("fetch", vi.fn(async (url: string) => url === addressOf("/work/standup.vtt") ? new Response("WEBVTT\n\n00:30.000 --> 01:00.000\nQuestions\n") : new Response(new Uint8Array(8), { headers: { "content-length": String(bytes) } })));
/** How tall each bar of a drawn waveform is, out of 100. */
const bars = (wave: Element) => [...wave.querySelector("path")!.getAttribute("d")!.matchAll(/M(\d+) (\d+)v(\d+)/g)].map(bar => Number(bar[3]));

it("draws a sound clip's card as Play, its waveform and the time", async () => {
  sound(4_096);
  installMediaPreviews(document);
  const { file, fetchView } = clip("/work/standup.wav", "audio/wav");
  const card = document.createElement("commander-media-preview"); document.body.append(card);
  await loadMedia(card, file, fetchView);
  const player = card.querySelector("audio")!;
  const waves = await vi.waitFor(() => { const drawn = [...card.querySelectorAll(".media-wave")]; expect(drawn).toHaveLength(2); return drawn; });
  // The strip replaces the browser's own controls.
  expect(player.controls).toBe(false);
  // One bar per stretch of the clip, each as tall as that stretch is loud beside the loudest.
  const heights = bars(waves[0]!);
  expect(heights).toHaveLength(96);
  expect([heights[0], heights[30], heights[60], heights[95]]).toEqual([2, 96, 48, 48]);
  // The played bars are the same bars, drawn again in full ink up to the playhead.
  expect(bars(waves[1]!)).toEqual(heights);
  expect(decoded).toHaveBeenCalledWith(8_000);

  answer(player, 2);
  const play = card.querySelector<HTMLButtonElement>(".media-strip button")!;
  expect([play.textContent, card.querySelector(".media-strip .media-time")!.textContent]).toEqual(["Play", "0:00 / 0:02"]);
  play.click();
  expect([player.paused, play.textContent]).toEqual([false, "Pause"]);
  player.currentTime = 1; player.dispatchEvent(new Event("timeupdate"));
  expect(card.querySelector<HTMLElement>(".media-scrub")!.style.getPropertyValue("--played")).toBe("50%");
  play.click();
  expect(player.paused).toBe(true);

  // A file too large to fetch whole keeps a plain timeline, and is not read.
  sound(64 * 1024 * 1024);
  const large = document.createElement("commander-media-preview"); document.body.append(large);
  await loadMedia(large, file, fetchView);
  await vi.waitFor(() => expect(large.querySelector(".media-strip")).not.toBeNull());
  await vi.waitFor(() => expect(fetch).toHaveBeenCalled());
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(large.querySelector(".media-wave")).toBeNull();
  expect(decoded).toHaveBeenCalledTimes(1);
});

it("scrubs a sound clip in the Stage over its waveform, with a mark and a stop for each chapter", async () => {
  sound(4_096);
  const opener = document.createElement("button"); document.body.append(opener);
  openStage(opener, [clip("/work/standup.wav", "audio/wav", ["/work/standup.vtt"])], 0);
  const stage = document.querySelector<HTMLDialogElement>("dialog.stage")!;
  const player = await vi.waitFor(() => { const found = stage.querySelector("audio")!; expect(found.hasAttribute("src")).toBe(true); return found; });
  answer(player, 120);
  await vi.waitFor(() => expect(stage.dataset.state).toBe("ready"));
  await vi.waitFor(() => expect(bars(stage.querySelector(".stage-viewport .media-wave")!)).toHaveLength(240));

  expect([...stage.querySelectorAll<HTMLElement>(".media-mark")].map(mark => mark.style.left)).toEqual(["25%"]);
  const stop = stage.querySelector<HTMLButtonElement>(".stage-tools .media-chapter")!;
  expect([...stop.children].map(part => part.textContent)).toEqual(["0:30", "Questions"]);
  stop.click();
  expect(player.currentTime).toBe(30);
  const slider = stage.querySelector<HTMLInputElement>(".stage-viewport .media-seek")!;
  slider.value = "90"; slider.dispatchEvent(new Event("input", { bubbles: true }));
  expect([player.currentTime, slider.getAttribute("aria-valuetext"), stage.querySelector(".media-controls > .media-time")!.textContent]).toEqual([90, "1:30 of 2:00", "1:30 / 2:00"]);
  // Sound has no frames to step; K still plays it.
  stage.dispatchEvent(new KeyboardEvent("keydown", { key: ".", bubbles: true, cancelable: true }));
  expect(player.currentTime).toBe(90);
  stage.dispatchEvent(new KeyboardEvent("keydown", { key: "k", bubbles: true, cancelable: true }));
  expect(player.paused).toBe(false);
  stage.close();
  expect([player.paused, player.hasAttribute("src")]).toEqual([true, false]);
});
