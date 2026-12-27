import { FRAME_BUDGET_MS, PRESETS, checkedShow, durationOf, type Show } from "./firework-pattern";
import { lookOf, paint, prepare, type Look } from "./firework-paint";
import "./firework-show.css";

export type Host = {
  reducedMotion(): boolean;
  hidden(): boolean;
  look(): Look;
  mount(): { ctx: CanvasRenderingContext2D; width: number; height: number; scale: number; remove(): void } | undefined;
  requestFrame(callback: (now: number) => void): number;
  cancelFrame(id: number): void;
};

const BUDGET_FRAMES = 10;
const LONGEST_GAP_MS = 1000;
const MOST_PIXELS_PER_CSS_PIXEL = 2;

const browser: Host = {
  reducedMotion: () => matchMedia("(prefers-reduced-motion: reduce)").matches,
  hidden: () => document.visibilityState === "hidden",
  look() {
    const root = document.documentElement;
    const styles = getComputedStyle(root);
    const scheme = root.dataset.scheme ?? (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light");
    return lookOf(property => styles.getPropertyValue(property), scheme === "dark" ? "dark" : "light");
  },
  mount() {
    const canvas = document.createElement("canvas");
    canvas.className = "firework-show";
    canvas.dataset.testid = "firework-show";
    canvas.setAttribute("aria-hidden", "true");
    const width = innerWidth;
    const height = innerHeight;
    const scale = Math.min(devicePixelRatio || 1, MOST_PIXELS_PER_CSS_PIXEL);
    canvas.width = Math.round(width * scale);
    canvas.height = Math.round(height * scale);
    const ctx = canvas.getContext("2d");
    if (!ctx) return undefined;
    document.body.append(canvas);
    return { ctx, width, height, scale, remove: () => canvas.remove() };
  },
  requestFrame: callback => requestAnimationFrame(callback),
  cancelFrame: id => cancelAnimationFrame(id),
};

export class FireworkShows {
  private stopCurrent: (() => void) | undefined;

  constructor(private readonly host: Host = browser) {}

  announced(record: unknown): boolean {
    const show = checkedShow((record as { show?: unknown } | null)?.show);
    return show !== undefined && this.play(show);
  }

  play(show: Show = PRESETS.release!): boolean {
    this.stopCurrent?.();
    if (this.host.reducedMotion() || this.host.hidden()) return false;
    const surface = this.host.mount();
    if (!surface) return false;

    const prepared = prepare(show, this.host.look(), surface.width, surface.height);
    const total = durationOf(show);
    const gaps: number[] = [];
    let started: number | undefined;
    let last: number | undefined;
    let frame = 0;
    const stop = () => {
      this.host.cancelFrame(frame);
      surface.remove();
      if (this.stopCurrent === stop) this.stopCurrent = undefined;
    };
    const next = (now: number) => {
      started ??= now;
      if (last !== undefined) {
        const gap = now - last;
        gaps.push(gap);
        if (gaps.length > BUDGET_FRAMES) gaps.shift();
        const slow = gaps.length === BUDGET_FRAMES && gaps.reduce((sum, each) => sum + each, 0) / BUDGET_FRAMES > FRAME_BUDGET_MS;
        if (gap > LONGEST_GAP_MS || slow) return stop();
      }
      last = now;
      if (now - started >= total || this.host.reducedMotion() || this.host.hidden()) return stop();
      paint(surface.ctx, prepared, now - started, surface.scale);
      frame = this.host.requestFrame(next);
    };
    this.stopCurrent = stop;
    frame = this.host.requestFrame(next);
    return true;
  }
}
