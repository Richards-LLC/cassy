import "./rich-content.css";
import { artifactOpenFailure, type ArtifactViewResult } from "./artifact-open";
import { showNaturalAspect } from "./reply-images";
import type { ArtifactRef } from "./types";

/** Connection callbacks let cached conversation nodes leave and re-enter safely. */
export function installMediaPreviews(document: Document): void {
  const view = document.defaultView as (Window & typeof globalThis) | null;
  if (!view) return;
  const tag = "commander-media-preview";
  if (!view.customElements.get(tag)) view.customElements.define(tag, class extends view.HTMLElement {
    static get observedAttributes(): string[] { return ["data-preview-state"]; }
    declare previewStateChanged?: (state: string) => void;
    attributeChangedCallback(_name: string, _old: string | null, state: string): void { this.previewStateChanged?.(state); }
    declare loadPreview?: () => Promise<void>;
    declare machineId?: string;
    declare available?: () => boolean;
    declare loadEagerly?: boolean;
    /** When a framed page's ticket runs out; the frame loads again each time its cached card returns. */
    declare framedUntil?: number;
    private observer?: IntersectionObserver;
    private loading = false;
    private retryAfterLoad = false;
    private get complete(): boolean { return this.dataset.previewState === "ready" || this.dataset.previewState === "failed"; }
    retryPreview(): void {
      if (this.loading) { this.retryAfterLoad = true; return; }
      if (this.dataset.previewState !== "waiting") return;
      this.dataset.previewState = "pending";
      this.connectedCallback();
    }
    connectedCallback(): void {
      this.observer?.disconnect(); this.observer = undefined;
      if (this.framedUntil !== undefined && this.framedUntil <= Date.now()) { this.framedUntil = undefined; this.dataset.previewState = "pending"; }
      if (this.complete || this.loading) return;
      if (this.dataset.previewState === "waiting") {
        if (this.available?.() === false) return;
        // A cached failed preview is hidden. Restore its reserved box before
        // observing, so re-entry after an offscreen reconnect can intersect.
        this.dataset.previewState = "pending";
      }
      const load = async () => {
        this.observer?.disconnect(); this.observer = undefined;
        if (this.complete || this.loading || !this.isConnected) return;
        this.loading = true;
        this.dataset.previewState = "loading";
        try { await this.loadPreview?.(); }
        finally {
          this.loading = false;
          if (this.retryAfterLoad) { this.retryAfterLoad = false; this.retryPreview(); }
          else if (this.isConnected && this.dataset.previewState === "loading") this.connectedCallback();
        }
      };
      if (this.loadEagerly || !view.IntersectionObserver) { void load(); return; }
      this.observer = new view.IntersectionObserver((entries) => { if (entries.some((entry) => entry.isIntersecting)) void load(); });
      this.observer.observe(this);
    }
    /** A move that keeps the preview's page running (moveBefore) is neither a leave nor a return. */
    connectedMoveCallback(): void {}
    disconnectedCallback(): void { this.observer?.disconnect(); this.observer = undefined; }
  });
}

/** Why a preview is not showing, in the operator's words; `data-preview-reason` carries it to whoever draws the failure. */
const PREVIEW_REASONS = {
  noConnection: "No connection to the machine right now. This loads when it's back.",
  unreadable: "This file couldn't be loaded. It may be damaged or gone from the machine.",
  wrongFile: "The machine answered with a different file, so it wasn't shown.",
} as const;

/** A clip's card says how long it runs and how many chapters it names, until it plays. */
async function clipBadge(viewport: HTMLElement, player: HTMLVideoElement, file: ArtifactRef, fetchView: (sibling?: string) => Promise<ArtifactViewResult | undefined>): Promise<void> {
  const { loadChapters, timecode } = await import("./stage-video");
  const badge = viewport.ownerDocument.createElement("span"); badge.className = "media-badge";
  let chapters = 0;
  const say = () => {
    badge.textContent = [Number.isFinite(player.duration) ? timecode(player.duration) : "", chapters ? `${chapters} ${chapters === 1 ? "chapter" : "chapters"}` : ""].filter(Boolean).join(" · ");
    badge.hidden = !badge.textContent || !player.paused;
  };
  for (const change of ["loadedmetadata", "durationchange", "play", "pause"]) player.addEventListener(change, say);
  say();
  if (player.parentElement === viewport) viewport.append(badge);
  chapters = (await loadChapters(file, fetchView)).length; say();
}

/**
 * Tickets stay in ephemeral DOM and are never added to the reply journal.
 * `explain` words a machine refusal (its label and reach live with the caller).
 * `fetchView` given a reference answers for the file beside this one, where the caller can.
 */
export async function loadMedia(viewport: HTMLElement, file: ArtifactRef, fetchView: (sibling?: string) => Promise<ArtifactViewResult | undefined>, explain: (refusal: Extract<ArtifactViewResult, { ok: false }>) => string = (refusal) => artifactOpenFailure(refusal, "that machine")): Promise<void> {
  const document = viewport.ownerDocument;
  let refreshed = false;
  let resume: { time: number; playing: boolean } | undefined;
  const fallback = (reason: string, waiting = false) => {
    const text = document.createElement("p"); text.textContent = reason; viewport.replaceChildren(text);
    viewport.dataset.previewReason = reason;
    viewport.dataset.previewState = waiting ? "waiting" : "failed";
  };
  const attempt = async (): Promise<void> => {
    try {
      if (!viewport.isConnected) return;
      const result = await fetchView();
      if (!viewport.isConnected) return;
      if (!result) { fallback(PREVIEW_REASONS.noConnection, true); return; }
      if (!result.ok) { fallback(explain(result), result.status === 408 || result.status === 429 || result.status >= 500); return; }
      if (result.view.artifact_id !== file.artifact_id) { fallback(PREVIEW_REASONS.wrongFile); return; }
      const url = new URL(result.view.url);
      let media: HTMLImageElement | HTMLVideoElement | HTMLAudioElement | undefined;
      let restart: HTMLMediaElement | undefined;
      let wantedPlayback = false;
      const expired = () => Boolean(result.view.expires_at && Date.parse(result.view.expires_at) <= Date.now());
      const failed = async (status?: number): Promise<void> => {
        if (refreshed || !viewport.isConnected) { fallback(PREVIEW_REASONS.unreadable); return; }
        let unauthorized = status === 401;
        if (!expired() && status === undefined) {
          try {
            const probe = await fetch(url, { headers: { Range: "bytes=0-0" }, credentials: "omit", referrerPolicy: "no-referrer", cache: "no-store" });
            unauthorized = probe.status === 401;
            await probe.body?.cancel();
          } catch { fallback(PREVIEW_REASONS.noConnection, true); return; }
        }
        if (!viewport.isConnected) { fallback(PREVIEW_REASONS.unreadable); return; }
        if (expired() || unauthorized) {
          if (media instanceof HTMLMediaElement) resume = { time: media.currentTime, playing: wantedPlayback };
          refreshed = true; await attempt();
        }
        else fallback(PREVIEW_REASONS.unreadable);
      };
      if (expired()) { await failed(401); return; }
      const mime = file.mime.split(";")[0]!.trim().toLowerCase();
      if (mime === "text/html" || mime === "text/markdown") {
        try {
          const { documentPreview } = await import("./reply-documents");
          await documentPreview(viewport, file, url.href, fetchView);
          if (mime === "text/html") (viewport as HTMLElement & { framedUntil?: number }).framedUntil = Date.parse(result.view.expires_at ?? "");
          if (viewport.isConnected) viewport.dataset.previewState = "ready";
        } catch { await failed(0); }
        return;
      }
      if (mime === "application/pdf") {
        try {
          const { pdfPreview } = await import("./rich-pdf");
          await pdfPreview(viewport, url.href, file.name);
          if (viewport.isConnected) viewport.dataset.previewState = "ready";
        } catch (error) { await failed(typeof (error as { status?: unknown })?.status === "number" ? (error as { status: number }).status : 0); }
        return;
      }
      if (mime.startsWith("image/")) {
        const image = document.createElement("img"); image.alt = file.name; image.width = 640; image.height = 360; image.loading = file.artifact_id.startsWith("file-") ? "eager" : "lazy"; image.decoding = "async"; image.referrerPolicy = "no-referrer"; media = image;
        image.addEventListener("load", () => showNaturalAspect(viewport, image, mime === "image/svg+xml"));
      } else {
        const player = document.createElement(mime.startsWith("video/") ? "video" : "audio"); player.controls = true; player.preload = "metadata"; player.setAttribute("aria-label", file.name);
        player.addEventListener("play", () => { wantedPlayback = true; });
        player.addEventListener("pause", () => { if (!player.error) wantedPlayback = false; });
        const restore = resume; resume = undefined;
        if (restore) player.addEventListener("loadedmetadata", () => {
          if (!viewport.isConnected || player.parentElement !== viewport) return;
          try { if (Number.isFinite(restore.time) && restore.time > 0) player.currentTime = restore.time; } catch { /* A non-seekable clip can still resume. */ }
        }, { once: true });
        if (restore?.playing) restart = player;
        if (player instanceof HTMLVideoElement) { player.width = 640; player.height = 360; player.playsInline = true; }
        media = player;
      }
      media.addEventListener("error", () => { void failed(); }, { once: true });
      // A clip opens a moment in, so a phone draws that frame as its poster.
      media.src = media instanceof HTMLVideoElement ? `${url.href}#t=0.001` : url.href;
      viewport.replaceChildren(media);
      viewport.dataset.previewState = "ready";
      // Without its studio a clip keeps the browser's own controls.
      if (media instanceof HTMLVideoElement) void clipBadge(viewport, media, file, fetchView).catch(() => {});
      else if (media instanceof HTMLAudioElement) { const sound = media; void import("./stage-audio").then(({ audioStrip }) => { if (sound.parentElement === viewport) audioStrip(viewport, sound, url.href); }).catch(() => {}); }
      if (restart) void restart.play().catch(() => { /* Native controls remain available. */ });
    } catch { fallback(PREVIEW_REASONS.noConnection, true); }
  };
  await attempt();
}
