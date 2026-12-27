import { colourwayPreference, COLOURWAYS, DEFAULT_COLOURWAY, isColourway, setColourway, setCustomTheme, type Colourway } from "./scheme";
import type { SceneLayer } from "./scene-layer";
import type { FleetTask } from "./fleet-ops";
import { paintThemeBackground, type ThemeLook } from "./theme-css";
import { allowedProperty, customActive, ROLES, type Role, type ThemeProperties } from "./theme-paint";
import { EASINGS, OVERLAYS, PACES, parseParts, parseSurface, partsCss, surfaceProperties, type PartsMap, type SurfaceMap } from "./theme-surface";

export type Intent = "manual" | "requested" | "mood";
export interface Author { name: string; role: string }
interface Background { id: string; media_type: string }
export interface SolvedTheme {
  solver: number;
  name: string;
  light: Record<Role, string>;
  dark: Record<Role, string>;
  radius: { container: number; control: number; tag: number };
  shadow: string;
  motion: { pace: string; easing: string; effects: string[] };
  surface?: SurfaceMap;
  parts?: PartsMap;
  css?: string;
  background?: Background | Record<"light" | "dark", Background>;
  scene?: string;
  hasSceneAssets?: boolean;
}
export type Choice = { colourway: Colourway } | { custom: SolvedTheme };
export type LibrarySave = { status: "pending" } | { status: "saved"; name: string } | { status: "refused"; message: string };
export interface AppliedTheme { id: string; choice: Choice; author: Author; intent: Intent; set_at: string; library_id?: string; library_save?: LibrarySave }
export interface ThemeState {
  revision: number;
  set_at: string | null;
  current: AppliedTheme | null;
  owner: "operator" | "open";
  mood_themes: boolean;
  history: AppliedTheme[];
}

const INTENTS: readonly Intent[] = ["manual", "requested", "mood"];

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const isKey = (table: object, value: unknown): value is string => typeof value === "string" && Object.hasOwn(table, value);
/** An RFC 3339 instant in ms; the hub writes nanoseconds, which not every engine parses. */
export const instant = (value: string): number => Date.parse(value.replace(/(\.\d{3})\d+/, "$1"));
const isTime = (value: unknown): value is string => typeof value === "string" && Number.isFinite(instant(value));

function parseRoles(value: unknown): Record<Role, string> | undefined {
  if (!isRecord(value)) return undefined;
  const roles = {} as Record<Role, string>;
  for (const role of ROLES) {
    const colour = value[role];
    if (!allowedProperty(`--light-${role}`, colour)) return undefined;
    roles[role] = colour;
  }
  return roles;
}

function parseBackground(value: unknown): Background | undefined {
  if (!isRecord(value) || typeof value.id !== "string" || !/^[0-9a-f]{16}$/.test(value.id) || typeof value.media_type !== "string") return undefined;
  return { id: value.id, media_type: value.media_type };
}

function parseBackgrounds(value: unknown): SolvedTheme["background"] {
  if (!isRecord(value) || !("light" in value || "dark" in value)) return parseBackground(value);
  const light = parseBackground(value.light), dark = parseBackground(value.dark);
  return light && dark && { light, dark };
}

function parseSolved(value: unknown): SolvedTheme | undefined {
  if (!isRecord(value) || !isRecord(value.radius) || !isRecord(value.motion)) return undefined;
  const { name, radius, shadow, motion } = value as { name: unknown; radius: Record<string, unknown>; shadow: unknown; motion: Record<string, unknown> };
  const light = parseRoles(value.light), dark = parseRoles(value.dark);
  const radii = [radius.container, radius.control, radius.tag];
  if (typeof value.solver !== "number" || typeof name !== "string" || !name || [...name].length > 40 || /\p{Cc}/u.test(name)) return undefined;
  if (!light || !dark || !isKey(OVERLAYS, shadow) || !isKey(PACES, motion.pace) || !isKey(EASINGS, motion.easing) || !Array.isArray(motion.effects)) return undefined;
  if (!radii.every(px => allowedProperty("--radius-tag", `${px}px`) && Number.isInteger(px))) return undefined;
  const { css, background, surface, parts, scene } = value;
  if (surface !== undefined && !parseSurface(surface)) return undefined;
  const readParts = parts === undefined ? undefined : parseParts(parts);
  if (parts !== undefined && !readParts) return undefined;
  if (css !== undefined && (typeof css !== "string" || css.length > 100_000)) return undefined;
  if (scene !== undefined && (typeof scene !== "string" || scene.length > 100_000)) return undefined;
  const readBackground = background === undefined ? undefined : parseBackgrounds(background);
  if (background !== undefined && !readBackground) return undefined;
  return {
    ...(surface === undefined ? {} : { surface: surface as SurfaceMap }),
    ...(readParts === undefined ? {} : { parts: readParts }),
    ...(css === undefined ? {} : { css }),
    ...(scene === undefined ? {} : { scene }),
    ...(isRecord(value.scene_assets) && Object.keys(value.scene_assets).length ? { hasSceneAssets: true } : {}),
    ...(readBackground === undefined ? {} : { background: readBackground }),
    solver: value.solver, name, light, dark, shadow,
    radius: { container: radii[0] as number, control: radii[1] as number, tag: radii[2] as number },
    motion: { pace: motion.pace, easing: motion.easing, effects: motion.effects.filter(effect => effect === "crossfade") },
  };
}

function parseApplied(value: unknown): AppliedTheme | undefined {
  if (!isRecord(value) || !isRecord(value.choice) || !isRecord(value.author)) return undefined;
  const { id, choice, author, intent, set_at, library_id } = value;
  const parsed: Choice | undefined = isColourway(choice.colourway) ? { colourway: choice.colourway } : parseSolvedChoice(choice.custom);
  if (typeof id !== "string" || !parsed || typeof author.name !== "string" || typeof author.role !== "string") return undefined;
  if (!INTENTS.includes(intent as Intent) || !isTime(set_at)) return undefined;
  const library_save = parseLibrarySave(value.library_save);
  return {
    id, choice: parsed, author: { name: author.name, role: author.role }, intent: intent as Intent, set_at,
    ...(typeof library_id === "string" && { library_id }), ...(library_save && { library_save }),
  };
}

function parseLibrarySave(value: unknown): LibrarySave | undefined {
  if (!isRecord(value)) return undefined;
  if (value.status === "pending") return { status: "pending" };
  if (value.status === "saved" && typeof value.name === "string") return { status: "saved", name: value.name };
  if (value.status === "refused" && typeof value.message === "string") return { status: "refused", message: value.message };
  return undefined;
}

function parseSolvedChoice(custom: unknown): Choice | undefined {
  const solved = parseSolved(custom);
  return solved && { custom: solved };
}

export function parseSolvedTheme(value: unknown): SolvedTheme {
  const solved = parseSolved(value);
  if (!solved) throw new Error("not a solved theme this build can apply");
  return solved;
}

export function parseThemeState(value: unknown): ThemeState | undefined {
  if (!isRecord(value) || !Number.isInteger(value.revision) || (value.revision as number) < 0) return undefined;
  if (value.set_at !== null && !isTime(value.set_at)) return undefined;
  if ((value.owner !== "operator" && value.owner !== "open") || typeof value.mood_themes !== "boolean" || !Array.isArray(value.history)) return undefined;
  const current = value.current === null ? null : parseApplied(value.current);
  if (current === undefined) return undefined;
  return {
    revision: value.revision as number, set_at: value.set_at, current, owner: value.owner, mood_themes: value.mood_themes,
    history: value.history.map(parseApplied).filter((entry): entry is AppliedTheme => entry !== undefined),
  };
}

export function themeProperties(theme: SolvedTheme): ThemeProperties {
  const { shadow, backdrop } = OVERLAYS[theme.shadow];
  const [chrome, reveal] = PACES[theme.motion.pace];
  const still = theme.motion.pace === "still";
  return {
    ...Object.fromEntries(ROLES.flatMap(role => [[`--light-${role}`, theme.light[role]], [`--dark-${role}`, theme.dark[role]]])),
    "--radius-container": `${theme.radius.container}px`, "--radius-control": `${theme.radius.control}px`, "--radius-tag": `${theme.radius.tag}px`,
    "--shadow-overlay": shadow, "--overlay-backdrop": backdrop,
    "--theme-motion-chrome": `${chrome}ms`, "--theme-motion-reveal": `${reveal}ms`, "--theme-motion-easing": EASINGS[theme.motion.easing],
    ...Object.fromEntries(surfaceProperties(theme.surface).filter(([name]) => !(still && name.startsWith("--theme-motion-")))),
  };
}

export function themeLook(theme: SolvedTheme): ThemeLook | undefined {
  const css = partsCss(theme.parts) + (theme.css ?? "");
  return css ? { css, still: theme.motion.pace === "still" } : undefined;
}

export const choiceName = (choice: Choice): string => "custom" in choice ? choice.custom.name : COLOURWAYS.find(({ key }) => key === choice.colourway)?.name ?? choice.colourway;
export const authorLabel = (applied: AppliedTheme): string => applied.author.name === "operator" ? "you" : applied.author.name;
export const themeVerdict = (applied: AppliedTheme | undefined): string =>
  applied ? `${choiceName(applied.choice)} · ${authorLabel(applied)} · ${applied.intent}` : `${COLOURWAYS[0].name} · default`;
const canRevert = (history: readonly AppliedTheme[]): boolean =>
  history.length > 1 || (history.length === 1 && !("colourway" in history[0]!.choice && history[0]!.choice.colourway === DEFAULT_COLOURWAY));
const choiceKey = (applied: AppliedTheme): string => "custom" in applied.choice ? `custom:${applied.id}` : `colourway:${applied.choice.colourway}`;

export interface ThemeHost {
  hubs(): string[];
  read(hub: string): Promise<unknown>;
  image(hub: string, id: string): Promise<Blob>;
  scene(hub: string, id: string): Promise<string | undefined>;
  write(hub: string, body: Record<string, unknown>): Promise<unknown>;
  revert(hub: string, to: "previous" | "default"): Promise<unknown>;
  library(hub: string, signal: AbortSignal): Promise<unknown>;
  libraryChoice(hub: string, request: LibraryRequest, signal?: AbortSignal): Promise<unknown>;
  libraryThumbnail(hub: string, picture: LibraryThumbnail, signal: AbortSignal): Promise<Blob | undefined>;
}

export type LibraryRequest =
  | { action: "preview"; name: string; scheme: "light" | "dark"; viewport: "phone" | "desktop" }
  | { action: "apply"; name: string; preview_id: string }
  | LibraryEdit;
export type LibraryEdit =
  | { action: "rename"; name: string; new_name: string }
  | { action: "delete"; name: string };
export interface LibraryEntry {
  name: string;
  description: string;
  palette: { light: string[]; dark: string[] } | null;
  thumbnail?: string;
}
export interface LibraryThumbnail { name: string; key: string; scheme: "light" | "dark" }
export interface LibraryCatalog { hub: string; themes: LibraryEntry[] }
export interface CapturesUnavailable { why: string; fix: string }
export interface LibraryPreview { preview_id: string; image: string | null; can_apply: boolean; unavailable: CapturesUnavailable | null }

const swatch = (value: unknown): value is string[] =>
  Array.isArray(value) && value.length === 5 && value.every(colour => allowedProperty("--light-canvas", colour));

function libraryEntry(value: unknown): LibraryEntry {
  if (!isRecord(value) || typeof value.name !== "string" || typeof value.description !== "string") throw new Error("Invalid theme library entry");
  const palette = value.palette;
  const entry = { name: value.name, description: value.description, ...(typeof value.thumbnail === "string" && /^[0-9a-f]{16}$/.test(value.thumbnail) && { thumbnail: value.thumbnail }) };
  if (palette === null) return { ...entry, palette };
  if (!isRecord(palette) || !swatch(palette.light) || !swatch(palette.dark)) throw new Error("Invalid theme library palette");
  return { ...entry, palette: { light: palette.light, dark: palette.dark } };
}

export interface ThemeSnapshot {
  look?: AppliedTheme;
  history: AppliedTheme[];
  owner: "operator" | "open";
  moodThemes: boolean;
  hubs: number;
  canRevert: boolean;
  scenePaused: boolean;
}

interface Pending { colourway: Colourway; viaRevert: boolean; at: number;  done: Map<string, string | null> }
export const DEFAULT_LOOK: AppliedTheme = { id: DEFAULT_COLOURWAY, choice: { colourway: DEFAULT_COLOURWAY }, author: { name: "operator", role: "operator" }, intent: "manual", set_at: new Date(0).toISOString() };

export class ThemeController {
  private readonly states = new Map<string, ThemeState>();
  private readonly listeners = new Set<() => void>();
  private pending?: Pending;
  private painted?: string;
  private shown?: AppliedTheme;
  private scene?: SceneLayer;
  private scenePaused = false;
  private lookRun = 0;
  private unloaded: Array<() => void> = [];
  private sceneNeedsYou = 0;
  private readonly sceneMerges = new Map<string, Map<string, { at: number; count: number }>>();
  constructor(private readonly host: ThemeHost) {}

  setSceneNeedsYou(count: number): void {
    this.sceneNeedsYou = count;
    this.scene?.setNeedsYou(count);
  }

  observeSceneMerges(hub: string, epics: readonly Pick<FleetTask, "id" | "progress">[], tasks: readonly Pick<FleetTask, "id" | "delivery_state" | "epic_id">[]): void {
    let landed = false;
    const receipts = this.sceneMerges.get(hub) ?? new Map<string, { at: number; count: number }>();
    const observe = (kind: "epic" | "task", id: string, at: number, count: number) => {
      const key = JSON.stringify([kind, id]), previous = receipts.get(key);
      if (previous !== undefined && (at > previous.at || count > previous.count)) landed = true;
      receipts.delete(key);
      receipts.set(key, { at: Math.max(previous?.at ?? 0, at), count: Math.max(previous?.count ?? 0, count) });
    };
    for (const epic of epics) {
      const receipt = epic.progress?.last_merged_at;
      if (receipt !== null && typeof receipt !== "string") continue;
      const at = receipt === null ? 0 : instant(receipt);
      if (!Number.isFinite(at)) continue;
      const count = epic.progress?.merged;
      if (typeof count !== "number" || !Number.isSafeInteger(count) || count < 0) continue;
      observe("epic", epic.id, at, count);
    }
    for (const task of tasks) if (!task.epic_id) observe("task", task.id, 0, task.delivery_state === "merged" ? 1 : 0);
    this.sceneMerges.set(hub, receipts);
    while (receipts.size > 512) receipts.delete(receipts.keys().next().value!);
    const liveHubs = new Set(this.host.hubs());
    for (const key of this.sceneMerges.keys()) if (!liveHubs.has(key)) this.sceneMerges.delete(key);
    if (landed) this.scene?.mergeLanded();
  }

  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  snapshot(): ThemeSnapshot {
    const reference = this.reference();
    return {
      look: this.shown, history: reference?.history ?? [], owner: reference?.owner ?? "open", moodThemes: reference?.mood_themes ?? false,
      hubs: this.host.hubs().length, canRevert: canRevert(reference?.history ?? []), scenePaused: this.scenePaused,
    };
  }

  async sync(hub: string, announced?: unknown): Promise<void> {
    const revision = isRecord(announced) ? announced.revision : undefined;
    if (typeof revision === "number" && revision <= (this.states.get(hub)?.revision ?? -1)) return;
    try { this.ingest(hub, parseThemeState(await this.host.read(hub))); } catch { return; }
    await Promise.all(this.host.hubs().map(target => this.flush(target)));
  }

  forget(hub: string): void {
    this.sceneMerges.delete(hub);
    if (this.states.delete(hub)) this.settle();
  }

  async chooseColourway(colourway: Colourway): Promise<void> {
    this.local({ colourway, viaRevert: false, at: Date.now(), done: new Map() });
    await this.fan(hub => this.host.write(hub, { colourway }));
  }

  async restoreDefault(): Promise<void> {
    this.local({ colourway: DEFAULT_COLOURWAY, viaRevert: true, at: Date.now(), done: new Map() });
    await this.fan(hub => this.host.revert(hub, "default"));
  }

  async applyHistory(id: string): Promise<void> {
    const entry = this.reference()?.history.find(item => item.id === id);
    if (!entry) return;
    this.pending = undefined;
    this.paint(entry);
    await this.fan(hub => this.host.write(hub, { history_id: id }));
    this.settle();
  }

  async revertPrevious(): Promise<void> {
    const hub = this.leader()?.hub;
    if (hub) await this.fan(target => this.host.revert(target, "previous"), [hub]);
  }

  async setMoodThemes(enabled: boolean): Promise<void> {
    await this.fan(hub => this.host.write(hub, { mood_themes: enabled }), undefined, false);
  }

  async handBack(): Promise<void> {
    await this.fan(hub => this.host.write(hub, { hand_back: true }), undefined, false);
  }

  async library(signal: AbortSignal): Promise<LibraryCatalog> {
    const hubs = this.host.hubs();
    const current = this.leader()?.hub;
    const ordered = current && hubs.includes(current) ? [current, ...hubs.filter(hub => hub !== current)] : hubs;
    for (const hub of ordered) {
      try {
        const value = await this.host.library(hub, signal);
        if (isRecord(value) && Array.isArray(value.themes)) return { hub, themes: value.themes.map(libraryEntry) };
      } catch { signal.throwIfAborted(); }
    }
    throw new Error("Theme library unavailable");
  }

  async previewLibrary(hub: string, request: Extract<LibraryRequest, { action: "preview" }>, signal: AbortSignal): Promise<LibraryPreview> {
    const value = await this.host.libraryChoice(hub, request, signal);
    if (!isRecord(value) || typeof value.preview_id !== "string" || typeof value.can_apply !== "boolean" ||
      (value.image !== null && !(typeof value.image === "string" && /^[A-Za-z0-9+/]+={0,2}$/.test(value.image)))) throw new Error("Invalid theme preview");
    const unavailable = value.captures_unavailable;
    if (unavailable === null) return { preview_id: value.preview_id, image: value.image, can_apply: value.can_apply, unavailable };
    if (!isRecord(unavailable) || typeof unavailable.why !== "string" || typeof unavailable.fix !== "string") throw new Error("Invalid theme preview");
    return { preview_id: value.preview_id, image: value.image, can_apply: value.can_apply, unavailable: { why: unavailable.why, fix: unavailable.fix } };
  }

  async libraryThumbnail(hub: string, picture: LibraryThumbnail, signal: AbortSignal): Promise<Blob | undefined> {
    const blob = await this.host.libraryThumbnail(hub, picture, signal);
    return blob && /^image\/(?:png|jpeg|webp)$/.test(blob.type) ? blob : undefined;
  }

  async applyLibrary(hub: string, name: string, preview_id: string): Promise<void> {
    const next = parseThemeState(await this.host.libraryChoice(hub, { action: "apply", name, preview_id }));
    if (!next) throw new Error("Invalid theme state");
    this.ingest(hub, next);
  }

  async editLibrary(hub: string, request: LibraryEdit): Promise<{ name?: string; warning?: string }> {
    const value = await this.host.libraryChoice(hub, request);
    if (!isRecord(value)) throw new Error("Invalid theme library update");
    const name = request.action === "rename" && isRecord(value.theme) ? value.theme.name : undefined;
    if (request.action === "delete" ? value.deleted !== true : typeof name !== "string") throw new Error("Invalid theme library update");
    this.ingest(hub, parseThemeState(value.state));
    return { name: typeof name === "string" ? name : undefined, warning: typeof value.warning === "string" ? value.warning : undefined };
  }

  private local(pending: Pending): void {
    this.pending = pending;
    this.paint(this.synthetic(pending));
  }

  private synthetic(pending: Pending): AppliedTheme {
    return { id: pending.colourway, choice: { colourway: pending.colourway }, author: { name: "operator", role: "operator" }, intent: "manual", set_at: new Date(pending.at).toISOString() };
  }

  private async fan(call: (hub: string) => Promise<unknown>, hubs = this.host.hubs(), acknowledge = true): Promise<void> {
    const pending = acknowledge ? this.pending : undefined;
    await Promise.all(hubs.map(async hub => {
      try {
        const next = parseThemeState(await call(hub));
        pending?.done.set(hub, next?.set_at ?? null);
        this.ingest(hub, next);
      } catch {  }
    }));
    this.emit();
  }

  private async flush(hub: string): Promise<void> {
    const pending = this.pending, state = this.states.get(hub);
    if (!pending || !state || pending.done.has(hub)) return;
    if (state.current && instant(state.current.set_at) >= pending.at) return;
    await this.fan(target => pending.viaRevert ? this.host.revert(target, "default") : this.host.write(target, { colourway: pending.colourway }), [hub]);
  }

  private ingest(hub: string, next: ThemeState | undefined): void {
    if (next) for (const again of this.unloaded.splice(0)) again();
    if (!next || next.revision <= (this.states.get(hub)?.revision ?? -1)) return;
    this.states.set(hub, next);
    this.settle();
  }

  private leader(): { hub?: string; applied: AppliedTheme; at: number } | undefined {
    let top: { hub?: string; applied: AppliedTheme; at: number } | undefined;
    for (const [hub, state] of this.states) {
      const at = state.current ? instant(state.current.set_at) : NaN;
      if (state.current && (!top || at > top.at)) top = { hub, applied: state.current, at };
    }
    return top;
  }

  private reference(): ThemeState | undefined {
    const hub = this.leader()?.hub;
    return hub ? this.states.get(hub) : this.states.values().next().value;
  }

  private settle(): void {
    const hubs = this.host.hubs();
    const pending = this.pending;
    if (pending && [...this.states].some(([hub, state]) => pending.done.has(hub) ? state.set_at !== pending.done.get(hub) : state.current && instant(state.current.set_at) > pending.at)) this.pending = undefined;
    const read = hubs.every(hub => this.states.has(hub));
    if (!this.pending && hubs.length > 0 && read && !customActive() && colourwayPreference() !== DEFAULT_COLOURWAY
      && hubs.every(hub => !this.states.get(hub)?.current)) this.pending = { colourway: colourwayPreference(), viaRevert: false, at: 0, done: new Map() };
    const leader = this.leader();
    const winner = this.pending && (!leader || this.pending.at >= leader.at) ? this.synthetic(this.pending) : leader?.applied;
    if (winner) this.paint(winner);
    else if (read && this.states.size > 0) this.paint(DEFAULT_LOOK);
    this.emit();
  }

  private paint(applied: AppliedTheme): void {
    this.shown = applied;
    const key = choiceKey(applied);
    if (key === this.painted) return;
    const crossfade = this.painted !== undefined && "custom" in applied.choice && applied.choice.custom.motion.effects.includes("crossfade");
    this.painted = key;
    paintThemeBackground(undefined);
    const run = ++this.lookRun;
    this.unloaded = [];
    this.scene?.remove();
    this.scene = undefined;
    this.scenePaused = false;
    if (!("custom" in applied.choice)) return setColourway(applied.choice.colourway);
    const { background, motion, scene, hasSceneAssets } = applied.choice.custom;
    setCustomTheme(themeProperties(applied.choice.custom), crossfade, themeLook(applied.choice.custom));
    if (scene !== undefined) {
      this.load(run, async hub => {
        const [url, { mountScene }] = await Promise.all([this.host.scene(hub, applied.id), import("./scene-layer")]);
        if (!url || this.lookRun !== run) return;
        this.scene = mountScene(url, { still: motion.pace === "still", bundled: hasSceneAssets, needsYou: this.sceneNeedsYou, onSuspend: () => { this.scene = undefined; this.scenePaused = true; this.emit(); } });
      });
    }
    if (!background) return;
    const { light, dark } = "light" in background ? background : { light: background, dark: background };
    this.load(run, async hub => {
      const lightImage = this.host.image(hub, light.id);
      const images = await Promise.all([lightImage, dark.id === light.id ? lightImage : this.host.image(hub, dark.id)]);
      if (this.lookRun === run) paintThemeBackground({ light: URL.createObjectURL(images[0]), dark: URL.createObjectURL(images[1]) });
    });
  }

  private load(run: number, part: (hub: string) => Promise<void>): void {
    const hub = this.leader()?.hub;
    if (!hub) return;
    part(hub).catch(() => { if (this.lookRun === run) this.unloaded.push(() => this.load(run, part)); });
  }

  private emit(): void {
    for (const listener of this.listeners) listener();
  }
}
