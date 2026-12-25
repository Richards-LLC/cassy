import { vi } from "vitest";
import type { ArtifactViewResult } from "../src/artifact-open";
import { base64Url } from "../src/reply-images";
import type { StageItem } from "../src/stage";

const running = new WeakSet<HTMLMediaElement>();

/**
 * jsdom neither loads nor plays a clip. Here one runs when told to and stops
 * when told to, and `answer` gives it the length its bytes would. A dialog
 * opens and closes as a browser's does.
 */
export function fakeClips(): void {
  Object.defineProperty(HTMLMediaElement.prototype, "paused", { configurable: true, get(this: HTMLMediaElement) { return !running.has(this); } });
  HTMLMediaElement.prototype.play = function () { running.add(this); this.dispatchEvent(new Event("play")); return Promise.resolve(); };
  HTMLMediaElement.prototype.pause = function () { if (running.delete(this)) this.dispatchEvent(new Event("pause")); };
  HTMLMediaElement.prototype.load = () => {};
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { if (!this.open) return; this.open = false; this.dispatchEvent(new Event("close")); };
}

/** The clip's bytes arrive: it knows how long it runs. */
export function answer(player: HTMLMediaElement, seconds: number): void {
  Object.defineProperty(player, "duration", { configurable: true, value: seconds });
  player.dispatchEvent(new Event("loadedmetadata"));
}

const reference = (path: string) => `file-${base64Url(path)}`;

/**
 * A clip at `path` on the machine's disk, as a reply's file card hands it to
 * the Stage. The machine answers for the clip, and for the file beside it
 * only when `beside` names that file.
 */
export function clip(path: string, mime: string, beside: readonly string[] = []): StageItem {
  const id = reference(path);
  const fetchView = vi.fn(async (sibling?: string): Promise<ArtifactViewResult> => {
    const asked = sibling ?? id;
    return asked === id || beside.some(other => reference(other) === asked)
      ? { ok: true, view: { artifact_id: asked, url: `https://machine.test/${asked}` } }
      : { ok: false, status: 404 };
  });
  return { file: { artifact_id: id, name: path.slice(path.lastIndexOf("/") + 1), mime, size_bytes: 0, sha256: "" }, fetchView };
}

/** The address the machine gives for the file at `path`. */
export const addressOf = (path: string) => `https://machine.test/${reference(path)}`;
