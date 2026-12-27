import { accountTime } from "./accounts-model";
import { HubRequestError } from "./connection";
import { fieldMarkup } from "./field";
import { colourway as BUILT_IN } from "../design-tokens.json";
import "./appearance-panel.css";
import { html, setHtml, type SafeHtml } from "./html";
import { dismissModal, openModal } from "./modal";
import { calmPreference, colourwayPreference, COLOURWAYS, setCalm, setScheme, schemePreference, type Colourway, type SchemePreference } from "./scheme";
import { setTankIdle, TANK_IDLE_MINUTES, tankIdlePreference } from "./tank-mode";
import { customActive } from "./theme-paint";
import { authorLabel, choiceName, instant, themeVerdict, type AppliedTheme, type Choice, type LibraryCatalog, type LibraryEdit, type LibraryEntry, type LibraryPreview, type LibrarySave, type ThemeController } from "./theme";
import { PHONE_MEDIA_QUERY } from "./viewport";

/** Everything the sheet needs from the theme controller; fixtures pass a still one. */
export type AppearanceSource = Pick<ThemeController, "snapshot" | "onChange" | "chooseColourway" | "restoreDefault" | "applyHistory" | "revertPrevious" | "setMoodThemes" | "handBack" | "library" | "libraryThumbnail" | "previewLibrary" | "applyLibrary" | "editLibrary">;

const SCHEMES: ReadonlyArray<readonly [SchemePreference, string]> = [["system", "System"], ["light", "Light"], ["dark", "Dark"]];
const CHIP_ROLES = ["canvas", "surface", "ink", "action", "link"] as const;

function chipColours(choice: Choice, scheme: "light" | "dark"): string[] {
  if ("custom" in choice) return CHIP_ROLES.map(role => choice.custom[scheme][role]);
  return CHIP_ROLES.map(role => BUILT_IN[choice.colourway][scheme][role].$value);
}

const chips = (colours: string[]): SafeHtml => html`<span class="appearance-chips" aria-hidden="true">${colours.map((hex, at) => html`<span class="appearance-chip" data-chip="${hex}" data-role="${CHIP_ROLES[at]}"></span>`)}</span>`;

/** How many gallery pictures are asked for at once: a first one can be a capture, and the hub makes those one at a time. */
const PICTURES_AT_ONCE = 2;
const pictureId = (key: string, scheme: "light" | "dark"): string => `${key}:${scheme}`;

/** A card's 16:9 frame: the picture once it has arrived, over a sketch of the page in the theme's own canvas, surface, ink and action. */
function frame(entry: LibraryEntry, scheme: "light" | "dark", picture?: string | null): SafeHtml {
  const [canvas, surface, ink, action] = entry.palette?.[scheme] ?? [];
  return html`<span class="appearance-thumb" aria-hidden="true" ${canvas ? html`data-chip="${canvas}"` : ""} ${entry.thumbnail ? html`data-picture="${entry.thumbnail}"` : ""}>
    ${canvas ? html`<span class="appearance-thumb-rail" data-chip="${surface}"></span><span class="appearance-thumb-line" data-chip="${ink}"></span><span class="appearance-thumb-action" data-chip="${action}"></span>` : ""}
    ${picture ? html`<img src="${picture}" alt="">` : ""}
  </span>`;
}

interface Selection {
  hub: string;
  entry: LibraryEntry;
  request: AbortController;
  result?: LibraryPreview;
  error?: string;
  applying?: boolean;
  edit?: { action: LibraryEdit["action"]; draft: string; busy?: boolean; error?: string };
}

/** What identifies a control across a rebuild: its marked name, or for a field's choice its group and value. */
const focusKey = (control: Element | null): string | undefined =>
  (control as HTMLElement | null)?.dataset?.focus ??
  (control instanceof HTMLInputElement && control.name ? `${control.name}=${control.value}` : undefined);

const savedThemes = (history: readonly AppliedTheme[]): string[] =>
  history.flatMap(item => item.library_save?.status === "saved" ? [item.library_save.name] : []);

/** The Appearance sheet: the one place a theme is both named and shown. Lazy, body-mounted, renders from the controller. */
export class AppearanceSheet {
  private dialog?: HTMLDialogElement;
  private release?: () => void;
  private catalog?: LibraryCatalog | null;
  private catalogStale = false;
  private loading?: AbortController;
  private selection?: Selection;
  private libraryNotice?: string;
  /** Gallery pictures settled while the sheet is open: an object URL, or null where the hub had none. */
  private readonly pictures = new Map<string, string | null>();
  private picturing?: { stop: AbortController; scheme: "light" | "dark"; catalog: LibraryCatalog };
  private readonly deletedWithWarning = new Set<string>();
  constructor(private readonly source: AppearanceSource, private readonly doc: Document = document) {}

  open(): void {
    const dialog = this.ensureDialog();
    this.catalog = undefined;
    this.catalogStale = false;
    this.libraryNotice = undefined;
    this.deletedWithWarning.clear();
    this.render();
    // A repaint from another browser, or another machine, updates the open sheet in place.
    let { history } = this.source.snapshot();
    this.release?.();
    this.release = this.source.onChange(() => {
      if (!dialog.open) return;
      const snapshot = this.source.snapshot();
      const previous = history;
      history = snapshot.history;
      const saves = savedThemes(previous), current = savedThemes(history);
      // A directly applied theme has a library link without an autosave label.
      const unlinked = history.some(item => !item.library_id && previous.some(old =>
        old.library_id && old.id === item.id && old.set_at === item.set_at));
      this.catalogStale ||= unlinked || current.some(entry => !saves.includes(entry)) || saves.some(entry => !current.includes(entry));
      if (this.selection?.edit) return;
      if (snapshot.hubs && (this.catalogStale || (this.catalog === undefined && !this.loading))) void this.loadLibrary();
      else this.render();
    });
    openModal(dialog, { fallbackOpener: "#command-palette-toggle" });
    if (this.source.snapshot().hubs) void this.loadLibrary();
  }

  private ensureDialog(): HTMLDialogElement {
    if (this.dialog?.isConnected) return this.dialog;
    const dialog = this.doc.createElement("dialog");
    dialog.className = "appearance-sheet";
    dialog.setAttribute("aria-labelledby", "appearance-title");
    dialog.addEventListener("click", event => this.click(event));
    dialog.addEventListener("change", event => this.change(event));
    dialog.addEventListener("submit", event => {
      event.preventDefault();
      if (this.selection?.edit) void this.editLibrary(this.selection);
    });
    dialog.addEventListener("close", () => {
      this.release?.();
      this.release = undefined;
      this.loading?.abort();
      this.loading = undefined;
      this.selection?.request.abort();
      this.selection = undefined;
      this.stopPictures();
      for (const url of this.pictures.values()) if (url) URL.revokeObjectURL(url);
      this.pictures.clear();
    });
    this.doc.body.append(dialog);
    this.dialog = dialog;
    return dialog;
  }

  private click(event: Event): void {
    const button = (event.target as Element).closest<HTMLButtonElement>("button[data-act]");
    if (!button || button.disabled) return;
    const act = button.dataset.act;
    if (act === "close") dismissModal(this.dialog!);
    else if (act === "revert") void this.source.revertPrevious();
    else if (act === "default") void this.source.restoreDefault();
    else if (act === "hand-back") void this.source.handBack();
    else if (act === "apply" && button.dataset.id) void this.source.applyHistory(button.dataset.id);
    else if (act === "library-retry") void this.loadLibrary();
    else if (act === "preview" && button.dataset.id) void this.previewLibrary(button.dataset.id);
    else if (act === "preview-retry" && this.selection) void this.previewLibrary(this.selection.entry.name);
    else if (act === "preview-back" && this.selection) this.backToLibrary(this.selection);
    else if (act === "library-apply" && this.selection) void this.applyLibrary(this.selection);
    else if ((act === "rename" || act === "delete") && this.selection) {
      this.selection.edit = { action: act, draft: this.selection.entry.name };
      this.render();
      this.focus(act === "rename" ? "theme-name" : "edit-cancel");
      this.dialog!.querySelector<HTMLInputElement>("#appearance-theme-name")?.select();
    } else if (act === "edit-cancel" && this.selection?.edit) {
      const { action } = this.selection.edit;
      this.selection.edit = undefined;
      this.render();
      this.focus(action);
    }
  }

  private change(event: Event): void {
    const input = event.target as HTMLInputElement;
    if (input.name === "appearance-scheme") { setScheme(input.value as SchemePreference); this.render(); }
    else if (input.name === "appearance-colour") void this.source.chooseColourway(input.value as Colourway);
    else if (input.name === "appearance-calm") setCalm(input.checked);
    else if (input.name === "appearance-tank") setTankIdle(Number(input.value));
    else if (input.name === "appearance-mood") void this.source.setMoodThemes(input.checked);
  }

  private async loadLibrary(): Promise<void> {
    this.catalogStale = false;
    this.loading?.abort();
    const request = this.loading = new AbortController();
    this.render();
    const catalog = await this.source.library(request.signal).catch(() => null);
    if (this.loading !== request) return;
    this.catalog = catalog;
    this.loading = undefined;
    if (this.dialog?.open && !this.selection?.edit) this.render();
  }

  private async previewLibrary(name: string): Promise<void> {
    const dialog = this.dialog!;
    const catalog = this.catalog;
    const entry = catalog?.themes.find(theme => theme.name === name);
    if (!catalog || !entry) return;
    const selection: Selection = { hub: catalog.hub, entry, request: new AbortController() };
    this.selection = selection;
    // The hub photographs one theme at a time: the preview the operator asked for goes first.
    this.stopPictures();
    const scheme = this.doc.documentElement.dataset.scheme === "dark" ? "dark" : "light";
    const viewport = this.doc.defaultView?.matchMedia(PHONE_MEDIA_QUERY).matches ? "phone" : "desktop";
    this.render();
    dialog.scrollTop = 0;
    dialog.querySelector<HTMLElement>('[data-focus="preview-back"]')?.focus();
    try {
      selection.result = await this.source.previewLibrary(selection.hub, { action: "preview", name, viewport, scheme }, selection.request.signal);
    } catch {
      selection.error = "Couldn’t prepare this theme’s preview.";
    }
    if (this.selection === selection && dialog.open && !selection.edit) this.render();
  }

  private stopPictures(): void {
    this.picturing?.stop.abort();
    this.picturing = undefined;
  }

  /** Fetches the pictures the gallery on screen still lacks, and puts each in its card as it arrives. */
  private loadPictures(catalog: LibraryCatalog, scheme: "light" | "dark"): void {
    if (this.picturing?.catalog === catalog && this.picturing.scheme === scheme) return;
    this.stopPictures();
    const run = this.picturing = { stop: new AbortController(), scheme, catalog };
    const queue = catalog.themes.flatMap(({ name, thumbnail: key }) => key && !this.pictures.has(pictureId(key, scheme)) ? [{ name, key, scheme }] : []);
    const fetchNext = async (): Promise<void> => {
      for (let picture = queue.shift(); picture; picture = queue.shift()) {
        const blob = await this.source.libraryThumbnail(catalog.hub, picture, run.stop.signal).catch(() => undefined);
        // A stopped fetch settles nothing, so the next gallery asks again.
        if (run.stop.signal.aborted) return;
        const url = blob ? URL.createObjectURL(blob) : null;
        this.pictures.set(pictureId(picture.key, scheme), url);
        const card = this.picturing === run && this.dialog?.querySelector(`[data-picture="${picture.key}"]`);
        if (url && card && !card.querySelector("img")) {
          const image = this.doc.createElement("img");
          image.alt = "";
          image.src = url;
          card.append(image);
        }
      }
    };
    for (let worker = 0; worker < PICTURES_AT_ONCE; worker++) void fetchNext();
  }

  private backToLibrary(selection: Selection): void {
    selection.request.abort();
    this.selection = undefined;
    if (this.catalogStale && this.source.snapshot().hubs) void this.loadLibrary();
    else this.render();
    this.focus(`swatch-${selection.entry.name}`);
  }

  private focus(key: string): boolean {
    const control = [...this.dialog!.querySelectorAll<HTMLElement>("[data-focus], input")].find(control => focusKey(control) === key);
    control?.focus();
    return !!control;
  }

  private async editLibrary(selection: Selection): Promise<void> {
    const edit = selection.edit!;
    if (edit.busy) return;
    const name = selection.entry.name;
    const input = this.dialog!.querySelector<HTMLInputElement>("#appearance-theme-name");
    if (input) edit.draft = input.value;
    const request: LibraryEdit = edit.action === "rename" ? { action: "rename", name, new_name: edit.draft } : { action: "delete", name };
    edit.busy = true;
    edit.error = undefined;
    this.render();
    this.focus("edit-status");
    try {
      const updated = await this.source.editLibrary(selection.hub, request);
      if (this.selection !== selection || !this.dialog?.open) return;
      const catalog = this.catalog!;
      const themes = catalog.themes.flatMap(entry =>
        entry.name !== name ? [entry] : updated.name ? [{ ...entry, name: updated.name }] : []);
      this.catalog = { ...catalog, themes };
      if (request.action === "delete" && updated.warning) this.deletedWithWarning.add(name);
      this.libraryNotice = updated.warning ?? (updated.name ? `Renamed to ${updated.name}.` : `Deleted ${name} from the team library.`);
      this.backToLibrary(selection);
      if (!updated.name || !this.focus(`swatch-${updated.name}`)) this.focus("library-notice");
    } catch (error) {
      edit.busy = false;
      const code = error instanceof HubRequestError ? error.body?.code : undefined;
      edit.error = code === "library_name_taken" ? "A saved theme already uses that name."
        : code === "library_not_found" ? "This theme is no longer in the team library."
        : code === "out_of_bounds" ? "Enter a name of 1 to 40 characters on one line, other than . or .."
        : "Couldn’t confirm the change. Reopen Appearance to check the team library.";
      if (this.selection === selection && this.dialog?.open) {
        this.render();
        this.focus(input ? "theme-name" : "edit-cancel");
      }
    }
  }

  private async applyLibrary(selection: Selection): Promise<void> {
    if (!selection.result?.can_apply || selection.applying) return;
    selection.applying = true;
    this.render();
    this.dialog!.querySelector<HTMLElement>('[data-focus="preview-back"]')?.focus();
    try {
      await this.source.applyLibrary(selection.hub, selection.entry.name, selection.result.preview_id);
      if (this.selection === selection && this.dialog?.open) this.backToLibrary(selection);
    } catch {
      selection.applying = false;
      selection.result = undefined;
      selection.error = "Couldn’t confirm the theme change. Preview it again to retry.";
      if (this.selection === selection && this.dialog?.open) this.render();
    }
  }

  private libraryMarkup(scheme: "light" | "dark", reachable: boolean): SafeHtml {
    const entries = this.catalog?.themes;
    const status = this.loading ? "Loading team themes…" : !reachable ? "Connect to a paired machine to see team themes." : !entries ? "Team themes are unavailable." : "No themes saved to the team library yet.";
    return html`<section aria-labelledby="appearance-library"><h3 id="appearance-library">Team theme library</h3>
      ${this.libraryNotice ? html`<p class="appearance-reason" role="status" tabindex="-1" data-focus="library-notice">${this.libraryNotice}</p>` : ""}
      ${entries?.length ? html`<ul class="appearance-library" role="list">${entries.map((entry, index) => html`<li>
        <button class="appearance-card" type="button" data-act="preview" data-id="${entry.name}" data-focus="swatch-${entry.name}" aria-label="${entry.name}" ${entry.description ? html`aria-describedby="appearance-description-${index}"` : ""}>
          ${frame(entry, scheme, entry.thumbnail ? this.pictures.get(pictureId(entry.thumbnail, scheme)) : undefined)}
          ${entry.palette ? chips(entry.palette[scheme]) : ""}
          <strong>${entry.name}</strong>${entry.description ? html`<span id="appearance-description-${index}" class="appearance-description">${entry.description}</span>` : ""}
        </button>
      </li>`)}</ul>` : html`<p class="appearance-reason" role="status">${status}</p>
        ${reachable && !this.loading && !entries ? html`<div class="appearance-actions"><button type="button" data-act="library-retry" data-focus="library-retry">Retry</button></div>` : ""}`}
    </section>`;
  }

  private previewMarkup(selection: Selection): SafeHtml {
    const { entry, result, error, applying } = selection;
    const scheme = this.doc.documentElement.dataset.scheme === "dark" ? "dark" : "light";
    const missing = result?.unavailable ? `A screenshot is unavailable: ${result.unavailable.why}. To fix it, ${result.unavailable.fix}.` : !result?.image ? "A screenshot is unavailable." : "";
    const status = applying ? "Applying theme…" : error ?? (!result ? "Preparing preview…" : missing);
    return html`<header class="appearance-heading"><h2 id="appearance-title">Preview ${entry.name}</h2>
      <button type="button" data-act="preview-back" data-focus="preview-back">Back</button></header>
      ${result?.image ? html`<img class="appearance-preview-image" src="data:image/png;base64,${result.image}" alt="Commander in ${entry.name}">` : entry.palette ? chips(entry.palette[scheme]) : ""}
      ${entry.description ? html`<p class="appearance-preview-description">${entry.description}</p>` : ""}
      ${status ? html`<p class="appearance-reason" role="status">${status}</p>` : ""}
      <div class="appearance-actions">
        ${result?.can_apply ? html`<button class="primary" type="button" data-act="library-apply" data-focus="library-apply" ${applying ? "disabled" : ""}>Apply theme</button>` :
          result || error ? html`<button type="button" data-act="preview-retry" data-focus="preview-retry">Retry preview</button>` : ""}
        ${applying ? "" : html`<button type="button" data-act="rename" data-focus="rename">Rename</button>
          <button type="button" data-act="delete" data-focus="delete">Delete</button>`}
      </div>`;
  }

  private editMarkup(selection: Selection): SafeHtml {
    const { action, draft, busy, error } = selection.edit!;
    const rename = action === "rename";
    return html`<header class="appearance-heading"><h2 id="appearance-title">${rename ? "Rename" : "Delete"} ${selection.entry.name}</h2></header>
      <form class="appearance-edit">
        ${rename ? fieldMarkup({ kind: "identifier", enter: "done", id: "appearance-theme-name", name: "theme-name", label: "New name", hint: "1 to 40 characters on one line.", value: draft, required: true, attrs: { "data-focus": "theme-name", disabled: busy }, describedBy: error ? "appearance-edit-error" : undefined })
          : html`<p>Remove this theme from the team library? Any applied copy stays in use.</p>`}
        ${error ? html`<p class="appearance-reason" id="appearance-edit-error" role="alert">${error}</p>` : ""}
        ${busy ? html`<p class="appearance-reason" role="status" tabindex="-1" data-focus="edit-status">${rename ? "Renaming theme…" : "Deleting theme…"}</p>` : ""}
        <div class="appearance-actions">
          <button type="button" data-act="edit-cancel" data-focus="edit-cancel" ${busy ? "disabled" : ""}>Cancel</button>
          <button type="submit" ${busy ? "disabled" : ""}>${rename ? "Save name" : "Delete theme"}</button>
        </div>
      </form>`;
  }

  private librarySaveText(save?: LibrarySave): string | undefined {
    switch (save?.status) {
      case "pending": return "Team library save queued.";
      case "saved": return this.deletedWithWarning.has(save.name) ? undefined : `Saved to the team library as ${save.name}.`;
      case "refused": return `Couldn’t save to the team library. ${save.message}`;
    }
  }

  /** Rebuild in place and put focus back on the same control. */
  private render(): void {
    const dialog = this.dialog!;
    const focused = focusKey(this.doc.activeElement);
    const snapshot = this.source.snapshot();
    const scheme = this.doc.documentElement.dataset.scheme === "dark" ? "dark" : "light";
    const schemeChoice = schemePreference(), colour = customActive() ? undefined : colourwayPreference();
    const reachable = snapshot.hubs > 0;
    const reason = !reachable ? "No machine is reachable." : !snapshot.canRevert ? "Nothing to go back to." : "";
    const saved = this.librarySaveText(snapshot.look?.library_save);
    const entry = (item: AppliedTheme): SafeHtml => {
      const now = snapshot.look?.id === item.id;
      const saved = this.librarySaveText(item.library_save);
      return html`<li class="appearance-entry" data-testid="appearance-entry"${now ? html` aria-current="true"` : ""}>
        ${chips(chipColours(item.choice, scheme))}
        <span class="appearance-entry-text"><strong>${choiceName(item.choice)}</strong><span>${authorLabel(item)} · ${item.intent} · ${accountTime(new Date(instant(item.set_at)).toISOString())}</span>${!now && saved ? html`<span class="appearance-reason">${saved}</span>` : ""}</span>
        ${now ? html`<span class="appearance-now">Now</span>` : html`<button type="button" data-act="apply" data-id="${item.id}" data-focus="apply-${item.id}" aria-label="Apply ${choiceName(item.choice)}">Apply</button>`}
      </li>`;
    };
    setHtml(dialog, this.selection ? (this.selection.edit ? this.editMarkup(this.selection) : this.previewMarkup(this.selection)) : html`
      <header class="appearance-heading"><h2 id="appearance-title">Appearance</h2><button type="button" data-act="close" data-focus="close" autofocus aria-label="Close appearance">Close</button></header>
      <div class="appearance-verdict" role="status" aria-label="Current theme">
        <p data-testid="appearance-verdict">Theme: ${themeVerdict(snapshot.look)}</p>
        <button type="button" data-act="revert" data-focus="revert" ${reason ? html`disabled aria-describedby="appearance-revert-reason"` : ""}>Revert</button>
        ${reason ? html`<span id="appearance-revert-reason" class="appearance-reason">${reason}</span>` : ""}
        ${saved ? html`<p class="appearance-reason">${saved}</p>` : ""}
      </div>
      ${reachable ? "" : html`<p class="appearance-local" role="status">Choices apply on this device only.</p>`}
      ${this.libraryMarkup(scheme, reachable)}
      <div class="appearance-pickers">
        ${fieldMarkup({ kind: "radios", id: "appearance-scheme-field", label: "Scheme", name: "appearance-scheme", options: SCHEMES, value: schemeChoice })}
        ${fieldMarkup({ kind: "radios", id: "appearance-colour-field", label: "Colour", name: "appearance-colour", options: COLOURWAYS.map(({ key, name }) => [key, name] as const), value: colour })}
        ${fieldMarkup({ kind: "checkboxes", id: "appearance-calm-field", label: "Motion", name: "appearance-calm", options: [["on", "Calm: a theme's motion becomes a fade on this device"]], value: calmPreference() ? "on" : undefined })}
        ${fieldMarkup({ kind: "radios", id: "appearance-tank-field", label: "Tank Mode when idle", name: "appearance-tank", hint: "Hides Commander on this device to show a theme’s scene. Any key or click brings it back.", options: TANK_IDLE_MINUTES.map(minutes => [String(minutes), minutes === 0 ? "Off" : minutes === 1 ? "1 minute" : `${minutes} minutes`] as const), value: String(tankIdlePreference()) })}
      </div>
      <section aria-labelledby="appearance-history"><h3 id="appearance-history">History</h3>
        ${snapshot.history.length ? html`<ol class="appearance-timeline" data-testid="appearance-history">${snapshot.history.map(entry)}</ol>` : html`<p class="appearance-reason">No themes applied yet.</p>`}
      </section>
      <div class="appearance-footer">
        ${fieldMarkup({ kind: "checkboxes", id: "appearance-mood-field", label: "Supervisor themes", name: "appearance-mood", options: [["on", "Let supervisors theme Commander to their mood"]], value: snapshot.moodThemes ? "on" : undefined, attrs: { disabled: !reachable } })}
        <p class="appearance-reason" data-testid="appearance-holder">${snapshot.moodThemes ? (snapshot.owner === "operator" ? "You hold the theme now." : "The theme is open to supervisors.") : "Supervisors can only apply a theme you ask for."}</p>
        <div class="appearance-actions">
          <button type="button" data-act="default" data-focus="default">Default</button>
          ${snapshot.owner === "operator" && reachable ? html`<button type="button" data-act="hand-back" data-focus="hand-back">Hand back to supervisors</button>` : ""}
        </div>
      </div>`);
    // Chip colours are set through the CSSOM: an inline style attribute would not pass the hosted CSP.
    for (const chip of dialog.querySelectorAll<HTMLElement>("[data-chip]")) chip.style.setProperty("--chip", chip.dataset.chip!);
    if (focused) this.focus(focused);
    if (!this.selection && this.catalog) this.loadPictures(this.catalog, scheme);
  }
}
