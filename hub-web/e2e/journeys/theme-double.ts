import { createHash } from "node:crypto";
import { journeyNow } from "./clock";
import type { AppliedTheme, Author, Intent, LibraryEntry, LibrarySave, SolvedTheme, ThemeState } from "../../src/theme";

/**
 * One machine's theme store as the journeys see it (cas-cli/src/theme/store.rs,
 * routes in cas-cli/src/hub/theme_routes.rs). Every browser context that pairs
 * the machine shares one instance, so a choice made in one is read by the other;
 * `watch` is the hub's ThemeChanged announcement. Mood gating is not doubled.
 */
const COLOURWAYS = ["slate", "petrol", "graphite", "midnight", "moss"];
const HISTORY_LIMIT = 10;
const OPERATOR: Author = { name: "operator", role: "operator" };

/** A solved agent theme whose light canvas (#eef2ea) is easy to read back from the page. */
export const roles = (canvas: string, surface: string, ink: string, action: string, link: string) =>
  ({ canvas, mark: surface, surface, sunken: canvas, line: ink, edge: ink, ink, ink2: ink, off: canvas, action, "on-action": canvas, link, select: surface, you: action, "on-you": canvas });
export const FOREST: SolvedTheme = {
  solver: 1, name: "Forest night", light: roles("#eef2ea", "#f8faf5", "#1b2a22", "#2f6b4a", "#1f5f7a"), dark: roles("#101a15", "#17251d", "#e4efe6", "#6fcf97", "#7cc4e6"),
  radius: { container: 12, control: 8, tag: 4 }, shadow: "soft", motion: { pace: "standard", easing: "gentle", effects: [] },
};
export const SUPERVISOR: Author = { name: "agile-hawk-33", role: "supervisor" };

type Answer = { status: number; json: unknown };
export type ThemeAnnouncement = { revision: number; set_at: string | null };
type State = ThemeState & { last_mood_set_at: string | null };
type SavedEntry = LibraryEntry & { id: string };

const refused = (message: string): Answer => ({ status: 422, json: { code: "out_of_bounds", message } });
const savedEntry = (entry: LibraryEntry): SavedEntry => ({ ...entry, id: `cloud:${entry.name}` });
/** Names one version of an entry's pictures, as the hub does: a rename makes a new key. */
const pictureKey = (entry: SavedEntry): string => createHash("sha256").update(`${entry.id}\0${entry.name}`).digest("hex").slice(0, 16);
type Pictures = Record<"light" | "dark", Buffer>;
const PREVIEW_ID = "ef055a60c84f7244";
/** The dark half of a background pair: one opaque navy pixel. */
const DARK_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGPgkDAAAAB8AFF9da37AAAAAElFTkSuQmCC";
const PREVIEW_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGNgAAIAAAUAAen63NgAAAAASUVORK5CYII=";

export class ThemeDouble {
  private state: State = { revision: 0, set_at: null, current: null, owner: "open", mood_themes: false, last_mood_set_at: null, history: [] };
  private readonly listeners = new Set<(announcement: ThemeAnnouncement) => void>();
  private lastMs = 0;
  private libraryPreviewed = false;
  private libraryUnavailable?: { why: string; fix: string };
  private deleteHistoryWarning?: string;
  private libraryEntries: SavedEntry[];
  private libraryCandidate?: SolvedTheme;
  private readonly pictures = new Map<string, Pictures>();
  /** Every gallery picture a window asked for, as `name:scheme`. */
  readonly picturesAsked: string[] = [];

  /** `noBrowserFirst`: the first library preview has no screenshot, as on a machine without a headless browser. */
  constructor(readonly machine: string, library?: { entries: LibraryEntry[]; candidate: SolvedTheme; noBrowserFirst?: { why: string; fix: string } }) {
    this.libraryUnavailable = library?.noBrowserFirst;
    this.libraryEntries = library?.entries.map(savedEntry) ?? [];
    this.libraryCandidate = library?.candidate;
  }

  /** Calls `listener` with `{revision, set_at}` after every change, as the hub's event stream does. */
  watch(listener: (announcement: ThemeAnnouncement) => void): void {
    this.listeners.add(listener);
  }

  get current(): AppliedTheme | null { return this.state.current; }

  image(id: string): Buffer | undefined {
    const choice = this.state.current?.choice;
    const background = choice && "custom" in choice ? choice.custom.background : undefined;
    if (!background) return undefined;
    if (!("light" in background)) return background.id === id ? Buffer.from(PREVIEW_PNG, "base64") : undefined;
    return background.light.id === id ? Buffer.from(PREVIEW_PNG, "base64") : background.dark.id === id ? Buffer.from(DARK_PNG, "base64") : undefined;
  }

  /** This hub holds `pictures` of the team theme saved as `name`; it has none of an entry never given any. */
  photographed(name: string, pictures: Pictures): void {
    this.pictures.set(`cloud:${name}`, pictures);
  }

  /** The hub's `GET /v1/theme/library/thumbnail`: nothing under a key the entry has outgrown. */
  picture(query: URLSearchParams): Buffer | undefined {
    const entry = this.libraryEntries.find(theme => theme.name === query.get("name"));
    const scheme = query.get("scheme");
    if (!entry || pictureKey(entry) !== query.get("key") || (scheme !== "light" && scheme !== "dark")) return undefined;
    this.picturesAsked.push(`${entry.name}:${scheme}`);
    return this.pictures.get(entry.id)?.[scheme];
  }

  /** The scene stored with the theme `id` (the hub's ThemeStore::scene). */
  scene(id: string): string | undefined {
    const choice = this.state.history.find(item => item.id === id)?.choice;
    return choice && "custom" in choice ? choice.custom.scene : undefined;
  }

  /** An agent's `theme set`: a solved custom theme, applied under `author`. */
  agentSets(theme: SolvedTheme, author: Author, intent: Intent = "requested"): void {
    this.set({ custom: theme }, `custom:${theme.name}`, author, intent);
  }

  changeLibrarySave(status: LibrarySave): void {
    const current = this.state.current;
    if (!current || !("custom" in current.choice)) throw new Error("No custom theme applied");
    const entry = status.status === "saved" ? savedEntry({ name: status.name, description: "", palette: null }) : undefined;
    if (entry) this.libraryEntries.push(entry);
    this.change(() => this.apply({ ...current, ...(entry && { library_id: entry.id }), library_save: status }));
  }

  failNextDeleteHistory(warning: string): void { this.deleteHistoryWarning = warning; }

  answer(method: string, path: string, body: unknown): Answer {
    if (method === "GET" && path === "/v1/theme") return { status: 200, json: this.state };
    if (path === "/v1/theme/library") return this.libraryAnswer(method, (body ?? {}) as Record<string, unknown>);
    if (method === "POST" && path === "/v1/theme/revert") return this.revert((body as { to?: string } | undefined)?.to === "default" ? "default" : "previous");
    if (method === "PUT" && path === "/v1/theme") return this.write((body ?? {}) as Record<string, unknown>);
    return { status: 404, json: {} };
  }

  private libraryAnswer(method: string, body: Record<string, unknown>): Answer {
    if (method === "GET") return { status: 200, json: { themes: this.libraryEntries.map(entry => ({ name: entry.name, description: entry.description, palette: entry.palette, thumbnail: pictureKey(entry) })) } };
    const entry = this.libraryEntries.find(theme => theme.name === body.name);
    if (method !== "POST" || !entry) return { status: 404, json: { code: "library_not_found" } };
    if (body.action === "delete") {
      this.libraryEntries = this.libraryEntries.filter(theme => theme !== entry);
      const warning = this.deleteHistoryWarning;
      this.deleteHistoryWarning = undefined;
      if (warning) return { status: 200, json: { deleted: true, warning } };
      const unlink = (applied: AppliedTheme): AppliedTheme => applied.library_id === entry.id
        ? { ...applied, library_id: undefined, library_save: undefined } : applied;
      const history = this.state.history.map(unlink);
      if (history.some((applied, index) => applied !== this.state.history[index])) {
        this.change(() => {
          if (this.state.current) this.state.current = unlink(this.state.current);
          this.state.history = history;
        });
        return { status: 200, json: { deleted: true, state: this.state } };
      }
      return { status: 200, json: { deleted: true } };
    }
    if (body.action === "rename") {
      const name = String(body.new_name ?? "").trim();
      if (!name || name === "." || name === ".." || [...name].length > 40 || /[\p{Cc}\u2028\u2029]/u.test(String(body.new_name))) return refused("Enter a name of 1 to 40 characters on one line.");
      if (this.libraryEntries.some(theme => theme !== entry && theme.name === name)) return { status: 409, json: { code: "library_name_taken" } };
      this.libraryEntries = this.libraryEntries.map(theme => theme === entry ? { ...entry, name } : theme);
      if (this.libraryCandidate?.name === entry.name) {
        this.libraryCandidate = { ...this.libraryCandidate, name };
        const rename = (applied: AppliedTheme): AppliedTheme => "custom" in applied.choice && applied.choice.custom.name === entry.name
          ? { ...applied, choice: { custom: { ...applied.choice.custom, name } } } : applied;
        this.change(() => {
          if (this.state.current) this.state.current = rename(this.state.current);
          this.state.history = this.state.history.map(rename);
        });
        return { status: 200, json: { theme: { ...entry, name }, state: this.state } };
      }
      return { status: 200, json: { theme: { ...entry, name }, state: null } };
    }
    if (this.libraryCandidate?.name !== entry.name) return { status: 404, json: { code: "library_not_found" } };
    if (body.action === "preview" && (body.viewport === "desktop" || body.viewport === "phone") && (body.scheme === "light" || body.scheme === "dark")) {
      const unavailable = this.libraryUnavailable;
      this.libraryUnavailable = undefined;
      if (unavailable) return { status: 200, json: { preview_id: PREVIEW_ID, can_apply: false, image: null, captures_unavailable: unavailable } };
      this.libraryPreviewed = true;
      return { status: 200, json: { preview_id: PREVIEW_ID, can_apply: true, image: PREVIEW_PNG, captures_unavailable: null } };
    }
    if (body.action !== "apply" || body.preview_id !== PREVIEW_ID || !this.libraryPreviewed) return { status: 422, json: { code: "preview_required" } };
    this.set({ custom: this.libraryCandidate }, PREVIEW_ID, OPERATOR, "requested", entry.id);
    return { status: 200, json: this.state };
  }

  private write(body: Record<string, unknown>): Answer {
    const keys = Object.keys(body);
    const [key] = keys;
    if (keys.length !== 1 || !["colourway", "history_id", "mood_themes", "hand_back"].includes(key!)) return refused("send exactly one of colourway, history_id, mood_themes or hand_back: true");
    const value = body[key!];
    if (key === "colourway") {
      if (typeof value !== "string" || !COLOURWAYS.includes(value)) return refused(`\`${String(value)}\` is not a built-in colourway`);
      this.set({ colourway: value } as AppliedTheme["choice"], `colourway:${value}`, OPERATOR, "manual");
    } else if (key === "history_id") {
      const entry = this.state.history.find(item => item.id === value);
      if (!entry) return refused(`no theme \`${String(value)}\` in history`);
      this.set(entry.choice, entry.id, OPERATOR, "manual");
    } else if (key === "mood_themes" && typeof value === "boolean") {
      this.change(() => { this.state.mood_themes = value; });
    } else if (key === "hand_back" && value === true) {
      this.change(() => { this.state.owner = "open"; });
    } else return refused("send exactly one of colourway, history_id, mood_themes or hand_back: true");
    return { status: 200, json: this.state };
  }

  private revert(to: "previous" | "default"): Answer {
    const previous = this.state.history[1];
    if (to === "previous" && previous) this.change(() => this.apply({ ...previous, set_at: this.stamp() }));
    else this.set({ colourway: COLOURWAYS[0]! } as AppliedTheme["choice"], `colourway:${COLOURWAYS[0]}`, OPERATOR, "manual");
    return { status: 200, json: this.state };
  }

  private set(choice: AppliedTheme["choice"], id: string, author: Author, intent: Intent, library_id?: string): void {
    this.change(() => {
      if (intent !== "mood") this.state.owner = "operator";
      this.apply({ id, choice, author, intent, set_at: this.stamp(), ...(library_id && { library_id }) });
    });
  }

  private apply(entry: AppliedTheme): void {
    this.state.history = [entry, ...this.state.history.filter(old => old.id !== entry.id)].slice(0, HISTORY_LIMIT);
    this.state.set_at = entry.set_at;
    this.state.current = entry;
  }

  private change(mutate: () => void): void {
    mutate();
    this.state.revision += 1;
    for (const listener of this.listeners) listener({ revision: this.state.revision, set_at: this.state.set_at });
  }

  /** The hub's nanosecond RFC 3339 stamp, strictly newer than the last one. */
  private stamp(): string {
    this.lastMs = Math.max(Math.floor(journeyNow()), this.lastMs + 1);
    return `${new Date(this.lastMs).toISOString().slice(0, -1)}${String(this.state.revision + 1).padStart(6, "0").slice(-6)}Z`;
  }
}
