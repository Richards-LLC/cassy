import { HubRequestError, type HubConnectionSupervisor } from "./connection";
import { html, setHtml } from "./html";
import { closeModal, dismissModal, openModal } from "./modal";
import "./firework-picker.css";

interface SavedShow {
  name: string;
  description: string;
  builtin: boolean;
}

export interface ShowCatalog {
  shows: SavedShow[];
  library_error?: unknown;
}

const RELEASE: SavedShow = { name: "release", description: "The built-in release celebration.", builtin: true };

export const fireworkButtonMarkup = () => `<button id="fireworks-toggle" class="icon-button" type="button" aria-label="Fireworks" title="Fireworks" aria-haspopup="dialog" aria-controls="fireworks-picker"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="m12 3-1 4m8-1-3 3m5 3-4 1m1 6-3-3m-3 5-1-4m-8-5 4-1M5 5l3 3m-5 13 6-6"/><circle cx="12" cy="12" r="1" fill="currentColor" stroke="none"/></svg><span aria-hidden="true" hidden></span></button>`;

type ShowHub = {
  id: string;
  label: string;
  connection: Pick<HubConnectionSupervisor, "savedShows" | "playSavedShow">;
};

export class FireworkPicker {
  private button?: HTMLButtonElement;
  private dialog?: HTMLDialogElement;
  private timer?: number;
  private readonly retryAt = new Map<string, number>();
  private readonly playing = new Set<string>();

  constructor(private readonly hub: () => ShowHub | undefined) {}

  bind(button: HTMLButtonElement | null): void {
    this.button = button ?? undefined;
    if (button) button.onclick = () => this.open(button);
    this.paintButton();
  }

  private remaining(id: string): number {
    const seconds = Math.max(0, Math.ceil(((this.retryAt.get(id) ?? 0) - Date.now()) / 1000));
    if (!seconds) this.retryAt.delete(id);
    return seconds;
  }

  private paintButton(): void {
    window.clearTimeout(this.timer);
    const button = this.button;
    if (!button) return;
    const hub = this.hub();
    const seconds = hub ? this.remaining(hub.id) : 0;
    const icon = button.querySelector("svg")!;
    const wait = button.querySelector("span")!;
    icon.toggleAttribute("data-waiting", seconds > 0);
    wait.textContent = seconds ? `${seconds}s` : "";
    wait.hidden = !seconds;
    const label = seconds ? `Fireworks, wait ${seconds} seconds` : "Fireworks";
    button.setAttribute("aria-label", label);
    button.setAttribute("aria-disabled", String(Boolean(seconds || (hub && this.playing.has(hub.id)))));
    button.title = label;
    if (seconds) this.timer = window.setTimeout(() => this.paintButton(), 1000);
  }

  private open(opener: HTMLButtonElement): void {
    const hub = this.hub();
    if (this.dialog || (hub && (this.remaining(hub.id) || this.playing.has(hub.id)))) return;

    const dialog = document.createElement("dialog");
    this.dialog = dialog;
    dialog.id = "fireworks-picker";
    dialog.className = "fireworks-picker";
    dialog.setAttribute("aria-labelledby", "fireworks-title");
    setHtml(dialog, html`
      <header class="fireworks-heading">
        <h2 id="fireworks-title">Fireworks</h2>
        <button type="button" class="btn btn-quiet" autofocus>Close</button>
      </header>
      <p>${hub ? `Plays on open Commander screens connected to ${hub.label}.` : "Connect to a paired machine to play fireworks."}</p>
      <p class="fireworks-motion" hidden>Reduced motion is on. Fireworks won’t animate on this screen.</p>
      <ul class="fireworks-list"></ul>
      <p class="fireworks-status" role="status"></p>
      <p class="fireworks-status" role="alert"></p>
    `);
    const list = dialog.querySelector("ul")!;
    const status = dialog.querySelector<HTMLElement>('[role="status"]')!;
    const error = dialog.querySelector<HTMLElement>('[role="alert"]')!;
    const motion = dialog.querySelector<HTMLElement>(".fireworks-motion")!;
    const preference = window.matchMedia("(prefers-reduced-motion: reduce)");
    const explainMotion = () => { motion.hidden = !preference.matches; };
    explainMotion();
    const load = new AbortController();
    preference.addEventListener("change", explainMotion, { signal: load.signal });
    dialog.querySelector("button")!.onclick = () => dismissModal(dialog);
    dialog.addEventListener("close", () => {
      load.abort();
      this.dialog = undefined;
      dialog.remove();
    }, { once: true });
    document.body.append(dialog);
    openModal(dialog, { opener, fallbackOpener: "#fireworks-toggle" });
    if (!hub) return;

    const play = async (show: SavedShow) => {
      if (this.playing.has(hub.id) || this.remaining(hub.id)) return;
      this.playing.add(hub.id);
      this.paintButton();
      list.setAttribute("aria-busy", "true");
      error.textContent = "";
      try {
        await hub.connection.playSavedShow(show.name);
        if (dialog.open) closeModal(dialog);
      } catch (cause) {
        const retry = cause instanceof HubRequestError && cause.body?.code === "show_rate_limited" && cause.body.retry_at;
        const waitUntil = typeof retry === "string" ? Date.parse(retry) : NaN;
        if (Number.isFinite(waitUntil)) {
          this.retryAt.set(hub.id, waitUntil);
          if (dialog.open) closeModal(dialog);
        } else if (dialog.open) {
          error.textContent = "Couldn’t confirm playback. Try again in a moment.";
        }
      } finally {
        this.playing.delete(hub.id);
        list.removeAttribute("aria-busy");
        this.paintButton();
      }
    };
    const add = (show: SavedShow) => {
      const row = document.createElement("li");
      const description = show.description ? html`<span>${show.description}</span>` : "";
      setHtml(row, html`<button class="fireworks-choice" type="button"><strong>${show.name}</strong>${description}</button>`);
      row.querySelector("button")!.onclick = () => { void play(show); };
      list.append(row);
    };
    add(RELEASE);
    status.textContent = "Loading saved shows…";
    void hub.connection.savedShows(load.signal).then(catalog => {
      if (!dialog.open) return;
      for (const show of catalog.shows) {
        if (!show.builtin && show.name !== RELEASE.name) add(show);
      }
      status.textContent = catalog.library_error ? "Saved shows are unavailable. Release is ready to play." : "";
    }).catch(() => {
      if (dialog.open) status.textContent = "Couldn’t load saved shows. You can still try Release.";
    });
  }
}
