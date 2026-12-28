export type WorkEventKind = "thinking" | "tool" | "todo" | "task" | "worker" | "notice";

export interface WorkTool {
  readonly name: string;
  readonly operation: string;
  readonly targets: readonly string[];
  readonly command?: string;
  readonly cwd?: string;
  readonly exit_code?: number;
  readonly counts?: { readonly files?: number; readonly matches?: number };
}
export interface WorkLifecycle {
  readonly id: string;
  readonly stage: string;
  readonly phase?: string;
  readonly outcome?: string;
  readonly started_at?: string;
  readonly ended_at?: string;
}
export interface WorkReasoning { readonly summary: string; readonly source: string }
export interface WorkChangedFile {
  readonly path: string;
  readonly operation: string;
  readonly source_event_id: string;
  readonly line_counts?: { readonly added: number; readonly removed: number };
}
export interface WorkChangedFiles {
  readonly files: readonly WorkChangedFile[];
  readonly provenance: string;
  readonly complete: boolean;
}

export interface WorkEvent {
  readonly id: string;
  readonly kind: WorkEventKind;
  readonly session: string;
  readonly agent?: string;
  readonly turn?: string;
  readonly at: number;
  readonly label: string;
  readonly hasDetail: boolean;
  readonly error: boolean;
  readonly tool?: WorkTool;
  readonly lifecycle?: WorkLifecycle;
  readonly reasoning?: WorkReasoning;
  readonly changed_files?: WorkChangedFiles;
}

export interface WorkEventsPage {
  readonly schema_version?: number;
  readonly request_id: string;
  readonly events: WorkEvent[];
  readonly has_earlier: boolean;
  readonly next_before?: string;
}

export interface WorkEventDetail {
  readonly request_id: string;
  readonly event_id: string;
  readonly detail?: string;
  readonly truncated: boolean;
}

export type WorkEventSupport = "none" | "pull" | "live";

const KINDS: readonly WorkEventKind[] = ["thinking", "tool", "todo", "task", "worker", "notice"];

export function workEventSupport(capabilities: unknown): WorkEventSupport {
  if (!Array.isArray(capabilities) || !capabilities.includes("work_events")) return "none";
  return capabilities.includes("work_events_live") ? "live" : "pull";
}

function record(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
}
function integer(value: unknown): value is number { return typeof value === "number" && Number.isSafeInteger(value); }
function workTool(value: unknown): WorkTool | undefined {
  const row = record(value);
  if (!row || typeof row.name !== "string" || typeof row.operation !== "string" || !Array.isArray(row.targets) || !row.targets.every((target) => typeof target === "string")) return undefined;
  const counts = record(row.counts);
  return {
    name: row.name, operation: row.operation, targets: row.targets as string[],
    ...(typeof row.command === "string" ? { command: row.command } : {}),
    ...(typeof row.cwd === "string" ? { cwd: row.cwd } : {}),
    ...(integer(row.exit_code) ? { exit_code: row.exit_code } : {}),
    ...(counts ? { counts: {
      ...(integer(counts.files) && counts.files >= 0 ? { files: counts.files } : {}),
      ...(integer(counts.matches) && counts.matches >= 0 ? { matches: counts.matches } : {}),
    } } : {}),
  };
}
function workLifecycle(value: unknown): WorkLifecycle | undefined {
  const row = record(value);
  if (!row || typeof row.id !== "string" || typeof row.stage !== "string") return undefined;
  return {
    id: row.id, stage: row.stage,
    ...(typeof row.phase === "string" ? { phase: row.phase } : {}),
    ...(typeof row.outcome === "string" ? { outcome: row.outcome } : {}),
    ...(typeof row.started_at === "string" && Number.isFinite(Date.parse(row.started_at)) ? { started_at: row.started_at } : {}),
    ...(typeof row.ended_at === "string" && Number.isFinite(Date.parse(row.ended_at)) ? { ended_at: row.ended_at } : {}),
  };
}
function workReasoning(value: unknown): WorkReasoning | undefined {
  const row = record(value);
  return row && typeof row.summary === "string" && typeof row.source === "string" ? { summary: row.summary, source: row.source } : undefined;
}
function workChangedFiles(value: unknown): WorkChangedFiles | undefined {
  const row = record(value);
  if (!row || typeof row.provenance !== "string" || typeof row.complete !== "boolean" || !Array.isArray(row.files)) return undefined;
  const files: WorkChangedFile[] = [];
  for (const file of row.files) {
    const item = record(file);
    if (!item || typeof item.path !== "string" || typeof item.operation !== "string" || typeof item.source_event_id !== "string") return undefined;
    const counts = record(item.line_counts);
    files.push({
      path: item.path, operation: item.operation, source_event_id: item.source_event_id,
      ...(counts && integer(counts.added) && counts.added >= 0 && integer(counts.removed) && counts.removed >= 0
        ? { line_counts: { added: counts.added, removed: counts.removed } } : {}),
    });
  }
  return { files, provenance: row.provenance, complete: row.complete };
}

function workEvent(value: unknown): WorkEvent | undefined {
  if (!value || typeof value !== "object") return undefined;
  const row = value as Record<string, unknown>;
  const at = typeof row.at === "string" ? Date.parse(row.at) : NaN;
  if (typeof row.id !== "string" || !row.id || !Number.isFinite(at) || typeof row.label !== "string") return undefined;
  const kind = KINDS.includes(row.kind as WorkEventKind) ? row.kind as WorkEventKind : "notice";
  const tool = workTool(row.tool), lifecycle = workLifecycle(row.lifecycle);
  const reasoning = workReasoning(row.reasoning), changedFiles = workChangedFiles(row.changed_files);
  return {
    ...(tool ? { tool } : {}),
    ...(lifecycle ? { lifecycle } : {}),
    ...(reasoning ? { reasoning } : {}),
    ...(changedFiles ? { changed_files: changedFiles } : {}),
    id: row.id,
    kind,
    session: typeof row.session === "string" ? row.session : "",
    ...(typeof row.agent === "string" && row.agent ? { agent: row.agent } : {}),
    ...(typeof row.turn === "string" && row.turn ? { turn: row.turn } : {}),
    at,
    label: row.label,
    hasDetail: row.has_detail === true,
    error: row.error === true,
  };
}

export function workEventsPage(value: unknown): WorkEventsPage | undefined {
  if (!value || typeof value !== "object") return undefined;
  const page = value as Record<string, unknown>;
  if (typeof page.request_id !== "string" || !Array.isArray(page.events)) return undefined;
  return {
    request_id: page.request_id,
    ...(integer(page.schema_version) && page.schema_version > 0 ? { schema_version: page.schema_version } : {}),
    events: page.events.map(workEvent).filter((event): event is WorkEvent => event !== undefined),
    has_earlier: page.has_earlier === true,
    ...(typeof page.next_before === "string" ? { next_before: page.next_before } : {}),
  };
}

export function workEventDetail(value: unknown): WorkEventDetail | undefined {
  if (!value || typeof value !== "object") return undefined;
  const detail = value as Record<string, unknown>;
  if (typeof detail.request_id !== "string" || typeof detail.event_id !== "string") return undefined;
  return {
    request_id: detail.request_id,
    event_id: detail.event_id,
    ...(typeof detail.detail === "string" ? { detail: detail.detail } : {}),
    truncated: detail.truncated === true,
  };
}

export type DetailState =
  | { readonly state: "loading" }
  | { readonly state: "offline" }
  | { readonly state: "ready"; readonly text: string; readonly truncated: boolean }
  | { readonly state: "gone" }
  | { readonly state: "failed"; readonly reason: string };

const GAP_PAGES = 3;

export class WorkEventStream {
  private readonly byId = new Map<string, WorkEvent>();
  private sorted: WorkEvent[] | undefined;
  private readonly details = new Map<string, DetailState>();
  private readonly inFlight = new Map<string, "newest" | "older" | "gap" | { detail: string }>();
  private gapPages = 0;
  private oldestCursor: string | undefined;
  private earlier = false;
  private loadedOnce = false;
  version = 0;

  constructor(readonly agent?: string) {}

  get events(): readonly WorkEvent[] {
    this.sorted ??= [...this.byId.values()].sort((left, right) => left.at - right.at || (left.id < right.id ? -1 : left.id > right.id ? 1 : 0));
    return this.sorted;
  }

  get loaded(): boolean { return this.loadedOnce; }
  get hasEarlier(): boolean { return this.earlier; }
  get cursor(): string | undefined { return this.oldestCursor; }
  get oldestAt(): number | undefined { return this.events[0]?.at; }

  get loading(): boolean {
    for (const kind of this.inFlight.values()) if (typeof kind === "string") return true;
    return false;
  }

  owns(requestId: string): boolean { return this.inFlight.has(requestId); }

  requested(requestId: string | undefined, kind: "newest" | "older" | "gap" | { detail: string }): void {
    if (requestId === undefined) {
      if (typeof kind === "object") { this.details.set(kind.detail, { state: "offline" }); this.version += 1; }
      return;
    }
    this.inFlight.set(requestId, kind);
    if (typeof kind === "object") { this.details.set(kind.detail, { state: "loading" }); this.version += 1; }
  }

  pending(kind: "newest" | "older"): boolean {
    for (const value of this.inFlight.values()) if (value === kind || (kind === "newest" && value === "gap")) return true;
    return false;
  }

  accept(page: WorkEventsPage): string | undefined {
    const kind = this.inFlight.get(page.request_id);
    if (kind === undefined || typeof kind === "object") return undefined;
    this.inFlight.delete(page.request_id);
    const known = this.byId.size > 0;
    const newestKnown = this.events.at(-1)?.at;
    let overlapped = !known;
    for (const event of page.events) {
      if (this.byId.has(event.id)) overlapped = true;
      this.byId.set(event.id, event);
    }
    if (known && newestKnown !== undefined && page.events.some((event) => event.at <= newestKnown)) overlapped = true;
    this.sorted = undefined;
    this.version += 1;
    if (!this.loadedOnce || kind === "older") {
      this.loadedOnce = true;
      this.oldestCursor = page.next_before;
      this.earlier = page.has_earlier;
      return undefined;
    }
    if (!overlapped && page.has_earlier && page.next_before !== undefined) {
      this.gapPages = kind === "gap" ? this.gapPages + 1 : 1;
      if (this.gapPages <= GAP_PAGES) return page.next_before;
      const fresh = new Set(page.events.map((event) => event.id));
      for (const id of [...this.byId.keys()]) if (!fresh.has(id)) this.byId.delete(id);
      this.sorted = undefined;
      this.oldestCursor = page.next_before;
      this.earlier = page.has_earlier;
    }
    this.gapPages = 0;
    return undefined;
  }

  acceptDetail(detail: WorkEventDetail): boolean {
    const kind = this.inFlight.get(detail.request_id);
    if (kind === undefined || typeof kind !== "object") return false;
    this.inFlight.delete(detail.request_id);
    this.details.set(kind.detail, detail.detail === undefined ? { state: "gone" } : { state: "ready", text: detail.detail, truncated: detail.truncated });
    this.version += 1;
    return true;
  }

  failed(requestId: string, reason: string): boolean {
    const kind = this.inFlight.get(requestId);
    if (kind === undefined) return false;
    this.inFlight.delete(requestId);
    if (typeof kind === "object") this.details.set(kind.detail, { state: "failed", reason });
    this.version += 1;
    return true;
  }

  detail(eventId: string): DetailState | undefined { return this.details.get(eventId); }

  abandon(): void {
    for (const [id, kind] of this.inFlight) {
      if (typeof kind === "object") this.details.set(kind.detail, { state: "offline" });
      this.inFlight.delete(id);
    }
    this.version += 1;
  }

  reconnected(): void {
    for (const [id, detail] of this.details) {
      if (detail.state === "offline") this.details.delete(id);
    }
    this.version += 1;
  }
}


const CHIP_VERBS: ReadonlyArray<[RegExp, ChipTone, string]> = [
  [/\bmerged\b/i, "ok", "merged"],
  [/\bparked for merge\b/i, "idle", "parked"],
  [/\bblocked\b/i, "crit", "blocked"],
  [/\bclose rejected\b/i, "crit", "close rejected"],
  [/\bclosed\b/i, "ok", "closed"],
  [/\breopened\b/i, "warn", "reopened"],
  [/\bstarted\b/i, "idle", "started"],
];

export type ChipTone = "ok" | "warn" | "crit" | "idle";

export interface TaskChip { readonly id: string; readonly subject: string; readonly verb: string; readonly tone: ChipTone; readonly label: string }

export function workFailed(event: WorkEvent): boolean {
  return event.error || event.lifecycle?.outcome === "error" || (event.tool?.exit_code !== undefined && event.tool.exit_code !== 0);
}

export function turnNotice(event: WorkEvent): boolean {
  return event.kind === "notice" && !workFailed(event) && event.lifecycle?.phase === undefined
    && (event.lifecycle?.stage === "start" || event.lifecycle?.stage === "end");
}

export function taskChip(event: WorkEvent): TaskChip | undefined {
  if (event.kind !== "task") return undefined;
  const separator = event.label.indexOf(":");
  const transition = separator < 0 ? event.label : event.label.slice(0, separator);
  const match = CHIP_VERBS.find(([pattern]) => pattern.test(transition));
  if (!match) return undefined;
  const subject = (separator < 0 ? event.label.trim() : event.label.slice(separator + 1).trim()) || "Task title not reported";
  return { id: event.id, subject, verb: match[2], tone: match[1], label: event.label };
}

export function workSummary(events: readonly WorkEvent[]): string {
  const count = (kind: WorkEventKind): number => events.filter((event) => event.kind === kind).length;
  const tools = count("tool"), thinking = count("thinking"), todos = count("todo");
  const failed = events.filter((event) => event.kind === "tool" && workFailed(event)).length;
  const others = events.filter((event) => !["tool", "thinking", "todo"].includes(event.kind) && !taskChip(event) && !turnNotice(event)).length;
  const parts: string[] = [];
  if (thinking > 0) parts.push(events.filter(event => event.kind === "thinking").every(event => event.lifecycle?.stage === "end") ? "Thought" : "Reasoning");
  if (tools > 0) parts.push(`ran ${tools} tool${tools === 1 ? "" : "s"}${failed > 0 ? ` (${failed} failed)` : ""}`);
  if (todos > 0) parts.push(`updated todos`);
  if (others > 0) parts.push(`${others} event${others === 1 ? "" : "s"}`);
  if (parts.length === 0) return events.some((event) => taskChip(event)) ? "Task updates" : "Turn activity";
  const text = parts.join(", ");
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export function reasoningLabel(event: WorkEvent): string {
  const stage = event.lifecycle?.stage;
  return stage === "end" ? "Thought" : stage === "start" || stage === "phase" ? "Thinking" : "Reasoning summary";
}

export function rowText(event: WorkEvent): string {
  if (event.kind === "thinking") return event.label ? `${reasoningLabel(event)}: ${event.label}` : reasoningLabel(event);
  const tool = event.kind === "tool" ? event.tool : undefined;
  if (tool) {
    const files = tool.counts?.files;
    const fileScope = files === undefined ? tool.targets.join(", ") : `${files} file${files === 1 ? "" : "s"}`;
    const scope = (verb: string, value: string): string => value ? `${verb} · ${value}` : verb;
    const running = event.lifecycle?.stage === "start" || event.lifecycle?.stage === "phase";
    if (tool.operation === "read") return scope("Read", fileScope);
    if (tool.operation === "search") {
      const matches = tool.counts?.matches;
      return scope("Search", matches === undefined ? tool.targets.join(", ") : `${matches} match${matches === 1 ? "" : "es"}`);
    }
    if (tool.operation === "command") return tool.exit_code === undefined
      ? (running ? "Running command" : "Command") : `Ran command · exit ${tool.exit_code}`;
    if (tool.operation === "edit") {
      const verb = running ? "Editing" : event.lifecycle?.outcome === "success" ? "Edited" : "Edit";
      return files === undefined ? scope(verb, fileScope) : `${verb} ${files} file${files === 1 ? "" : "s"}`;
    }
    return event.label || tool.name;
  }
  return event.label || event.kind;
}
