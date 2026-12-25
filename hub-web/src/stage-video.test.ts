// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { addressOf, answer, clip, fakeClips } from "../test/fake-clips";
import { pairClips } from "./rich-attachment";
import { installMediaPreviews, loadMedia } from "./rich-media";
import { openStage } from "./stage";
import "./stage-video";

// A chapter file as a recorder writes it: a header, a note, cues with and without an identifier, hours, markup.
const CHAPTERS = `WEBVTT - walkthrough

NOTE written by the recorder

00:00.000 --> 00:20.000
Sign in

checkout
00:20.000 --> 00:45.500 align:start
<v Dana>Checkout</v>
with a saved card

00:00:45.500 --> 00:01:00.000
Receipt
`;

beforeAll(fakeClips);
afterEach(() => { document.querySelector<HTMLDialogElement>("dialog.stage")?.close(); document.body.replaceChildren(); vi.unstubAllGlobals(); });

const stage = () => document.querySelector<HTMLDialogElement>("dialog.stage")!;
const ready = () => vi.waitFor(() => expect(stage().dataset.state).toBe("ready"));
const key = (name: string, from: Element = stage()) => from.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true }));
const press = (name: string) => [...stage().querySelectorAll("button")].find(button => (button.getAttribute("aria-label") ?? button.textContent) === name)!.click();
const slider = () => stage().querySelector<HTMLInputElement>(".media-seek")!;
const choose = (control: HTMLInputElement | HTMLSelectElement, value: string, event: string) => { control.value = value; control.dispatchEvent(new Event(event, { bubbles: true })); };
/** Open the Stage on `items` and let each clip's bytes arrive with its length. */
async function show(items: Parameters<typeof openStage>[1], lengths: readonly number[], prepare?: (player: HTMLVideoElement) => void): Promise<HTMLVideoElement[]> {
  const opener = document.createElement("button"); document.body.append(opener);
  openStage(opener, items, 0);
  const players = await vi.waitFor(() => { const found = [...stage().querySelectorAll("video")]; expect(found.map(player => player.hasAttribute("src"))).toEqual(lengths.map(() => true)); return found; });
  players.forEach((player, at) => { prepare?.(player); answer(player, lengths[at]!); });
  await ready();
  return players;
}

it("plays a clip from the chapters beside it: a chapter seeks, , and . step one frame, and speed and loop reach the clip", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response(CHAPTERS)));
  let frameCallback: VideoFrameRequestCallback;
  const present = (mediaTime: number) => frameCallback(0, { mediaTime } as VideoFrameCallbackMetadata);
  const [player] = await show([clip("/work/walk.mp4", "video/mp4", ["/work/walk.vtt"])], [60], player => {
    player.requestVideoFrameCallback = callback => { frameCallback = callback; return 1; };
    player.cancelVideoFrameCallback = vi.fn();
  });
  expect(player!.getAttribute("src")).toBe(addressOf("/work/walk.mp4"));
  expect(vi.mocked(fetch).mock.calls[0]![0]).toBe(addressOf("/work/walk.vtt"));

  // Every named cue is a chapter, in order, with its start; the one playing is marked.
  const stops = [...stage().querySelectorAll<HTMLButtonElement>(".media-chapter")];
  expect(stops.map(stop => [...stop.children].map(part => part.textContent))).toEqual([["0:00", "Sign in"], ["0:20", "Checkout with a saved card"], ["0:45", "Receipt"]]);
  expect(stops.map(stop => stop.getAttribute("aria-current"))).toEqual(["true", null, null]);
  expect([...stage().querySelectorAll<HTMLElement>(".media-mark")].map(mark => mark.style.left)).toEqual([`${20 / 60 * 100}%`, `${45.5 / 60 * 100}%`]);
  present(0);
  stops[1]!.click();
  present(20);
  expect(player!.currentTime).toBe(20);
  expect(stops.map(stop => stop.getAttribute("aria-current"))).toEqual([null, "true", null]);
  expect(slider().getAttribute("aria-valuetext")).toBe("0:20 of 1:00");

  // A chapter or scrub presents a distant frame even though the clip has never played.
  for (const [jump, target] of [[() => stops[1]!.click(), 20], [() => choose(slider(), "30", "input"), 30]] as const) {
    for (const [direction, sign] of [["Forward", 1], ["Back", -1]] as const) {
      jump();
      present(target);
      press(`${direction} one frame`);
      expect(player!.currentTime).toBeCloseTo(target + sign / 30, 5);
      present(target + sign / 30);
    }
  }
  expect(player!.paused).toBe(true);
  stops[1]!.click();
  present(20);

  // One frame forward and back, from the Stage's keys, the slider's own and the buttons; a step holds the clip still.
  press("Play");
  expect(stage().querySelector(".media-play")!.textContent).toBe("Pause");
  key(".");
  expect(player!.paused).toBe(true);
  expect(player!.currentTime).toBeCloseTo(20 + 1 / 30, 5);
  expect(stage().querySelector(".media-controls > .media-time")!.textContent).toBe("0:20.03 / 1:00");
  key(".", slider()); press("Forward one frame");
  expect(player!.currentTime).toBeCloseTo(20 + 3 / 30, 5);
  key(","); key(","); press("Back one frame");
  expect(player!.currentTime).toBeCloseTo(20, 5);

  // A seek while playing also breaks the sample pair. Consecutive playback
  // frames after it give this 25 fps clip its own step size.
  press("Play");
  present(20);
  choose(slider(), "30", "input");
  player!.dispatchEvent(new Event("seeking"));
  present(30);
  key(".");
  expect(player!.currentTime).toBeCloseTo(30 + 1 / 30, 5);
  press("Play");
  present(30.04);
  player!.currentTime = 30.08;
  present(30.08);
  key(".");
  expect(player!.currentTime).toBeCloseTo(30.12, 5);

  // Half to twice the speed, and round again.
  const speed = stage().querySelector<HTMLSelectElement>(".media-speed select")!;
  expect([...speed.options].map(option => option.textContent)).toEqual(["0.5×", "0.75×", "1×", "1.25×", "1.5×", "2×"]);
  choose(speed, "2", "change");
  expect(player!.playbackRate).toBe(2);
  press("Loop");
  expect(player!.loop).toBe(true);
  expect([...stage().querySelectorAll("button")].find(button => button.textContent === "Loop")!.getAttribute("aria-pressed")).toBe("true");

  // K plays; leaving stops the clip and gives up its connection.
  key("k");
  expect(player!.paused).toBe(false);
  stage().close();
  expect(player!.paused).toBe(true);
  expect(player!.hasAttribute("src")).toBe(false);
});

it("plays a Before and After pair level from one set of controls", async () => {
  const items = pairClips([clip("/work/cart-before.webm", "video/webm"), clip("/work/cart-after.webm", "video/webm"), clip("/work/other.webm", "video/webm")]);
  expect(items.map(item => [item.kind, item.before?.file.name, item.file.name])).toEqual([["video", "cart-before.webm", "cart-after.webm"], [undefined, undefined, "other.webm"]]);
  const [before, after] = await show(items, [30, 40]);
  expect([...stage().querySelectorAll(".media-tag")].map(tag => tag.textContent)).toEqual(["Before", "After"]);
  // The longer clip leads and is the one heard.
  expect([before!.muted, after!.muted]).toEqual([true, false]);

  press("Play");
  expect([before!.paused, after!.paused]).toEqual([false, false]);
  choose(slider(), "12", "input");
  expect([before!.currentTime, after!.currentTime]).toEqual([12, 12]);
  choose(stage().querySelector<HTMLSelectElement>(".media-speed select")!, "0.5", "change");
  expect([before!.playbackRate, after!.playbackRate]).toEqual([0.5, 0.5]);
  // A clip that ran ahead while the other buffered is set level again.
  before!.currentTime = 13; after!.dispatchEvent(new Event("timeupdate"));
  expect(before!.currentTime).toBe(12);
  // Past the shorter clip's end it holds its last frame while the longer runs on.
  choose(slider(), "35", "input"); after!.dispatchEvent(new Event("seeked"));
  expect([before!.currentTime, before!.paused, after!.currentTime, after!.paused]).toEqual([30, true, 35, false]);
  key(",");
  expect([before!.paused, after!.paused]).toEqual([true, true]);
  expect(after!.currentTime).toBeCloseTo(35 - 1 / 30, 5);
});

it("says on a clip's card how long it runs and how many chapters it names", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response(CHAPTERS)));
  installMediaPreviews(document);
  const { file, fetchView } = clip("/work/walk.mp4", "video/mp4", ["/work/walk.vtt"]);
  const card = document.createElement("commander-media-preview"); document.body.append(card);
  await loadMedia(card, file, fetchView);
  const player = card.querySelector("video")!;
  // The card asks for a frame a moment in, which a phone draws as the poster.
  expect([player.getAttribute("src"), player.preload, player.controls]).toEqual([`${addressOf("/work/walk.mp4")}#t=0.001`, "metadata", true]);
  answer(player, 94);
  await vi.waitFor(() => expect(card.querySelector(".media-badge")?.textContent).toBe("1:34 · 3 chapters"));
  void player.play();
  expect(card.querySelector<HTMLElement>(".media-badge")!.hidden).toBe(true);
});
