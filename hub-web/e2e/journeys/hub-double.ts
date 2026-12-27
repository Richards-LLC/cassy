// Hub protocol double for the user-journey suite.
//
// The page under test is the production bundle (hub-web/dist). Everything the
// bundle says to a machine's hub (HTTPS on https://<id>.test, WebSockets) and
// to the pairing relay is answered here, at the network boundary. Payload
// shapes follow the hub wire types in src/types.ts and the relay contract in
// src/pairing-relay.ts. Evidence label: "real-bundle, protocol-double".
import type { Page, Route, WebSocketRoute } from "@playwright/test";
import { runtime } from "./hub-double-runtime";
import { journeyStamp } from "./clock";
import { assertHubWire } from "./hub-wire";
import type { ThemeDouble } from "./theme-double";
import { sceneCsp, sceneWrapperCsp } from "./scene-csp";
import { commandList, modelCatalog, modelReceipt } from "./controls-world";
export const LATEST_RELEASE_URL = "https://api.github.com/repos/Richards-LLC/cassy/releases/latest";

export const RELAY = "https://petra-stella-cloud.vercel.app";
/** The hub's visual page policy, the very file it embeds (cas-3aff). */
const VISUAL_PAGE_CSP = runtime.visualPageCsp;
/** What the hub lets a page do; Commander's frame must grant exactly the same. */
export const PAGE_SANDBOX = /^sandbox ([^;]+);/.exec(VISUAL_PAGE_CSP)?.[1] ?? "";
export const SCOPES = ["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt"];

export type Session = {
  worker_host?: { machine: string; name: string; session: string };
  name: string;
  supervisor: string;
  project_dir: string;
  workers: string[];
  epic_id?: string | null;
  ws_port?: number | null;
  liveness: "live" | "stale_metadata";
  ended?: Required<import("../../src/types").SessionEndOutcome> & { worker_states: string[] };
  started_at?: string;
  dismissed?: boolean;
  dormant?: boolean;
  /** Parked by /standby: set when the daemon observes the standby command, cleared by the operator's next message (cas-0699). */
  standby?: boolean;
  /** The session's newest queue row (cas-55a4), as the hub catalog reports it. */
  last_activity_at?: string;
  last_activity?: string;
  /** The project's Cassy Cloud identity (cas-eaa3), as the hub reports it. */
  cloud_project_id?: string;
  /** Additive catalog identity; older hubs omit these fields. */
  harness?: "claude" | "codex" | "grok" | "agy" | "opencode";
  /** The supervisor's model and effort, as the header labels them. */
  model?: string;
  effort?: string;
  /** The supervisor's account and its usage windows (cas-2d35). */
  account?: string;
  usage?: import("../../src/types").SessionUsage;
  account_email?: string;
  project?: string;
  /** The project's human name (cas-6f79); older hubs omit it. */
  project_name?: string;
  machine_online?: boolean;
  mcp_version?: string;
  /** When the supervisor loaded that build (cas-8c4f). */
  mcp_loaded_at?: string;
  installed_version?: string;
  /** When that binary was put in place (cas-b01a). */
  installed_at?: string;
  mcp_reload_needed?: boolean;
  /** The hub's reading of the supervisor's build; "updating" while an install reloads it (cas-bacf). */
  supervisor_build?: import("../../src/types").SupervisorBuildBadge;
  /** The project crown as this machine last saw it; bestow_crown moves it. */
  crown?: import("../../src/types").ProjectCrown;
};

export type Machine = { id: string; label: string; sessions: Session[] };

export type SentMessage = {
  machine: string;
  session: string;
  client_ref: string;
  target: string;
  text: string;
  in_reply_to?: number;
};

export type HistoryPage = {
  open_attention?: Array<Record<string, unknown>>;
  messages: Array<Record<string, unknown>>;
  replies: Array<Record<string, unknown>>;
  has_earlier: boolean;
  next_before?: number;
  /** Other sessions' turns beside the newest page (cas-55a4). */
  earlier_messages?: Array<Record<string, unknown>>;
  earlier_replies?: Array<Record<string, unknown>>;
};

export type ProtocolTime = {
  now(): number;
  delay(callback: () => void, ms: number): void;
};

type ComposerUpload = { machine: string; session: string; id: string; mime: string; body: Buffer };

export type DoubleOptions = {
  /** Sessions whose hub and daemon both advertise structured supervisor commands. */
  commands?: string[];
  /** Actual /v1/machine reports for the version-badge journey. */
  versions?: Record<string, string>;
  /** The binary each /v1/machine reports as installed beside its hub (cas-d786). */
  installedVersions?: Record<string, string>;
  /** Durable local uploads, shared with a separately paired device's hub double. */
  composerUploads?: Map<string, ComposerUpload>;
  /** Unreceipted daemon replies, independent of the bounded history page. */
  pendingReplies?: Record<string, Array<Record<string, unknown>>>;
  /** Controlled journeys own the browser and protocol reply clock together. */
  time?: ProtocolTime;
  machines: Machine[];
  /** A registered hub can serve the bundle while its protocol is doubled on that same origin. */
  baseUrls?: Record<string, string>;
  /** Seed these machine ids as already paired (IndexedDB), as a returning user. */
  paired?: string[];
  /** Conversation history pages served in order for each session, newest first. */
  history?: Record<string, HistoryPage[]>;
  /**
   * What the machine's page route serves (cas-3aff): an HTML page by its id,
   * and each file it names by its path beside the page. Served under the real
   * hub's sandbox policy, read from the same file the hub embeds.
   */
  visualPages?: Record<string, { mime: string; body: string | Buffer }>;
  /** Relay pairing: which machine the relay authorizes, and after how many polls. */
  relay?: { machine: string; claimAfter: number; authorizeAfter: number };
  /** How far each session's machine clock runs ahead of this browser (ms): the
   * stamps its replayed history carries, as a skewed daemon's would. */
  clockAheadMs?: Record<string, number>;
  /** Advertise machine protocol v2 and serve /v1/attach as the real hub does
   * (one socket per machine, `pty:<session>` channels, health ping/pong). */
  multiplex?: boolean;
  /** Scopes each seeded machine's credential carries; default SCOPES. */
  scopes?: Record<string, string[]>;
  /** New session (cas-0f51): what each machine's /v1/projects, /v1/projects/browse and POST /v1/sessions answer. */
  launch?: Record<string, LaunchWorld>;
  /** cas-a474: each session's fleet, as GET /v1/sessions/<s>/status serves it, mutated by POST /v1/sessions/<s>/operations. */
  fleet?: Record<string, FleetWorld>;
  /** cas-ff22: each session's work-event stream, as the daemon serves it (docs/guides/commander-work-events.md). */
  work?: Record<string, WorkWorld>;
  /** cas-6a6f: one machine's theme store, shared by every context that pairs it; GET/PUT /v1/theme, POST /v1/theme/revert and ThemeChanged. */
  theme?: ThemeDouble;
  /** cas-42fc: each session's supervisor pane as its daemon holds it now; a journey changes it in place. */
  panes?: Record<string, PaneWorld>;
};

/** A supervisor pane as its daemon holds it, apart from what the hub's cached Welcome says of it. */
export type PaneWorld = {
  /** The pane's rendered rows, oldest first. */
  rows: string[];
  /** The end row the Welcome announces: the hub replays the one from when the session's upstream connected. */
  announcedEndRow?: number;
  /** The daemon's generation: a read at any other is refused, and the next Welcome announces it. */
  epoch?: number;
  /** Page requests get no answer, as when a page is dropped on the way. */
  silent?: boolean;
};

/** One work event on the wire (schema v1). */
export type WorkEventWire = { id: string; kind: string; session: string; agent?: string; turn?: string; at: string; label: string; has_detail: boolean; error?: boolean };

/**
 * A session's work events in the double (cas-ff22), oldest first. Without an
 * `agent`, a page is the session stream: every event whose agent is the
 * supervisor or none, plus task rows. With one, that agent's own events.
 */
export type WorkWorld = {
  events: WorkEventWire[];
  details?: Record<string, string>;
  supervisor: string;
  /** Advertise `work_events_live` (change notices and per-agent timelines). Default true. */
  live?: boolean;
};

/** A session's fleet in the double: agents with a spawn generation, tasks, epics and the focused one (cas-a474). */
export type FleetWorld = {
  supervisor_phase?: { event_id: string; kind: string; lifecycle: { id: string; stage: string; phase?: string; started_at?: string; ended_at?: string; outcome?: string }; step?: string; last_activity_at?: string; observed_at: string; stale: boolean };
  /** The session's daemon as status reports it; absent reads as an older daemon. */
  session?: { is_running: boolean };
  agents: Array<{ harness?: string; model?: string; task_started_at?: string; recent_trail?: readonly { step: string; reference: string; at?: string }[]; id?: string; name: string; status: string; current_task?: string | null; generation: number; role?: string; liveness?: string; latest_activity?: { summary: string; created_at_rfc3339?: string } }>;
  tasks: Array<{ id: string; title: string; status: string; assignee?: string | null; updated_at: string; tip?: string; branch?: string; epic_id?: string | null; delivery_state?: string | null }>;
  epics: Array<{ id: string; title?: string; status?: string; assignee?: string | null; epic_verification_owner?: string | null; progress?: { total: number; merged: number; merges_per_hour: number; last_merged_at?: string | null }; counts?: { open: number; in_progress: number; merged: number } }>;
  focused_epic: string | null;
  /** Names new workers get, in order. */
  spawnNames: string[];
};

/** The scope each operation needs, as the brief's S1-S3 hub checks it. */
const OPERATION_SCOPE: Record<string, string> = {
  request_merge: "message-send", focus_epic: "factory-operate", spawn_workers: "factory-operate", set_worker_hold: "factory-operate",
  assign_task: "factory-operate", recycle_worker: "factory-manage", shutdown_workers: "factory-manage", bestow_crown: "factory-manage",
};

/** GET /v1/projects rows as the real hub serves them (hub/projects.rs). */
export type LaunchProject = {
  id: string; name: string; path: string; last_touched_at: string; touch_count: number;
  running_session: string | null; target: Record<string, unknown>;
};

export type LaunchWorld = {
  projects: LaunchProject[];
  browse_roots?: Array<{ id: string; name: string; path: string }>;
  /** Folder listings keyed `<root id>:<path>`. */
  browse?: Record<string, { path: string; entries: Array<Record<string, unknown>>; truncated?: boolean }>;
  /** Refusals keyed by project id or browse path: the real hub's {error, detail} and status. */
  refuse?: Record<string, { status: number; error: string; detail: string }>;
  /** The machine's default supervisor CLI, advertised on /v1/machine. */
  defaultCli?: string;
  /** Session names the machine gives new sessions, in order. */
  names: string[];
  /** GET /v1/launch/profiles per CLI (cas-7b52); absent lists nothing. */
  profiles?: Record<string, { installed: boolean; profiles: Array<{ name: string; logged_in: boolean; is_default: boolean }>; error?: string }>;
  /** Project/browse-specific projections keyed by the opaque target id or path. */
  targetProfiles?: Record<string, NonNullable<LaunchWorld["profiles"]>>;
  /** Session-list fetches after a start before the new session is listed (it is booting). */
  bootPolls?: number;
};

export type LaunchCall = { machine: string; body: Record<string, unknown>; scopes: string[] };

/** A machine the browser cannot reach: how the outage looks from the page. */
export type Outage = {
  /** Established sockets stop carrying frames either way without closing, as
   * a half-open TCP connection does after an interface change (default), or
   * close as a reset would. */
  sockets?: "stall" | "close";
  /** HTTP fails at the network (default), or the hub answers every
   * authenticated request with its retryable 503 auth_store_unavailable, as an
   * EMFILE hub does (cas-cb94). */
  http?: "abort" | "auth_store_unavailable";
};

/** The supervisor pane's rendered rows, as the daemon pages them to Raw output (cas-f285). */
const PANE_ROWS = ["The supervisor is ready."];
/** The daemon generation every journey pane is read at. */
const PANE_EPOCH = 1_788_970_165_000;
/** The real hub's operator text for `upstream_unavailable` (hub/server.rs). */
const UPSTREAM_UNAVAILABLE_MESSAGE = "The session's daemon connection is reconnecting, so the message was not sent. Retry once the session is live again.";
type InstallationRow = { machine: string; device_id: string; credential_id: string; credential_generation: number; credential: string; scopes: string[]; device_label: string; operator_label: string; controller_origin: string; public_key_jwk: JsonWebKey; revoked_at: string | null };
type LeaseHolder = { id: string; label: string; expiresAt: string };
const { hash, verifyInstallation } = runtime;
const fingerprint = (key: JsonWebKey) => hash(JSON.stringify({ crv: key.crv, kty: key.kty, x: key.x, y: key.y }));

function fulfillWire(route: Route, schema: Parameters<typeof assertHubWire>[0], response: NonNullable<Parameters<Route["fulfill"]>[0]> & { json: unknown }): Promise<void> {
  const json = JSON.parse(JSON.stringify(response.json));
  assertHubWire(schema, json);
  return route.fulfill({ ...response, json });
}

function sendSessionFrame(socket: WebSocketRoute, message: Record<string, unknown>): void {
  const frame = JSON.stringify(message);
  if ("Welcome" in message) assertHubWire("DaemonWelcome", JSON.parse(frame));
  if ("SupervisorCommandReceipt" in message) assertHubWire("SupervisorCommandReceiptFrame", JSON.parse(frame));
  socket.send(frame);
}

type MachineEventFixture = Record<string, unknown> & { kind: string };

export class HubDouble {
  readonly sends: SentMessage[] = [];
  readonly exchanges: Array<Record<string, unknown>> = [];
  readonly installations = new Map<string, InstallationRow>();
  /** cas-4634: account enrollments the hub verified, by device ID (absent = unenrolled). */
  readonly accountEnrollments = new Map<string, Record<string, unknown>>();
  readonly staleInstallationRefusals: string[] = [];
  installationRefreshes = 0;
  private readonly installationSecrets = new Set<string>();
  private readonly expiredInstallationSecrets = new Set<string>();
  expireInstallation(deviceId: string): void {
    const device = this.installations.get(deviceId);
    if (!device) throw new Error("unknown installation");
    this.expiredInstallationSecrets.add(device.credential);
  }
  private readonly installationOperations = new Map<string, { candidate: InstallationRow; prior?: InstallationRow; phase: "prepared" | "committed" | "aborted" }>();
  private readonly installationHighwater = new Map<string, number>();
  /** The hub origin each pairing exchange was posted to, in order. */
  readonly exchangeOrigins: string[] = [];
  readonly historyRequests: Array<Record<string, unknown>> = [];
  /** Model a hub that accepts history reads without a daemon answer. */
  readonly pausedHistory = new Set<string>();
  /** Browser application ACKs, separate from socket forwarding. */
  readonly persistedReplies: Array<{ session: string; notification_id: number }> = [];
  readonly pendingReplies = new Map<string, Array<Record<string, unknown>>>();
  readonly pendingReplyForwards: number[] = [];
  private readonly pendingReplyFlights = new Map<string, Set<number>>();
  /** Artifact ids Commander asked a signed view URL for (cassy#910). */
  readonly artifactRequests: string[] = [];
  /** Visual page tickets minted (cas-3aff), with the origin that asked. */
  readonly pageTickets = new Map<string, { session: string; page: string; origin: string }>();
  /** Every `/v1/pages/...` path the browser fetched, in order. */
  readonly pageRequests: string[] = [];
  /** Theme scene tickets minted (cas-a4b12), with the origin that asked; a scene is served under its own policy. */
  readonly sceneTickets = new Map<string, { id: string; origin: string }>();
  readonly previewTicketRequests: string[] = [];
  readonly composerUploads: Map<string, ComposerUpload>;
  private readonly mediaTickets = new Map<string, { machine: string; session: string; id: string }>();

  storeComposerUpload(machine: string, session: string, id: string, mime: string, body: Buffer): void {
    this.composerUploads.set(`${machine}/${session}/${id}`, { machine, session, id, mime, body });
  }
  private readonly sockets = new Map<string, WebSocketRoute>();
  private readonly waiters: Array<() => void> = [];
  private readonly protocolWaiters = new Set<() => void>();
  /** Actual legacy connects / multiplex subscriptions, not inferred UI readiness. */
  readonly attaches: string[] = [];
  private readonly held = new Set<string>();
  private readonly attachDelays = new Map<string, number>();
  /** Session welcomes held across concurrent/retry attaches until release (cas-54ed). */
  private readonly attachGates = new Map<string, Promise<void>>();
  private polls = 0;
  /** Relay polls answered so far: the pairing's own clock (cas-03b7). */
  get relayPolls(): number { return this.polls; }
  private relayHeld = false;
  /** No machine has run the command yet: polls stay pending and uncounted until the returned release. */
  holdRelay(): () => void { this.relayHeld = true; return () => { this.relayHeld = false; }; }
  /** The current relay request's deadline: set when it is created, repeated by its polls (cas-fa56). */
  private relayExpiresAt: string | undefined;
  private requestedScopes: string[] = [];
  private nextId = 1000;
  /** Machines currently unreachable (network down, Tailscale off), and how. */
  private readonly outages = new Map<string, Outage>();
  /** Every machine socket, by machine, open or stalled. */
  private readonly machineSockets = new Map<string, Set<WebSocketRoute>>();
  /** Session sockets by machine, for outages. */
  private readonly sessionSocketsByMachine = new Map<string, Set<WebSocketRoute>>();
  /** Health pings the double answered, per machine. */
  readonly pongs = new Map<string, number>();
  /** Delay real health responses using the journey's protocol clock. */
  healthPongDelayMs = 0;
  /**
   * GET /v1/sessions answered, per machine (cas-9772). Every catalog the page
   * renders arrives through one of these, so a journey bounds "the page shows
   * the new catalog" by catalog fetches, not by wall-clock time.
   */
  readonly catalogFetches = new Map<string, number>();
  /** Catalog bodies drawn, and the latest of them the page has, per machine. */
  private readonly catalogDraws = new Map<string, number>();
  private readonly catalogDrawsAnswered = new Map<string, number>();
  /** GET /v1/machine answered, per machine: heartbeats and dial probes (cas-9772). */
  readonly machineProbes = new Map<string, number>();
  /** Sockets that were open when their machine went down: half-open for good. */
  private readonly stalledSockets = new WeakSet<WebSocketRoute>();
  /** Machine sockets opened, per machine (multiplex). */
  readonly machineSocketOpens = new Map<string, number>();
  /** Legacy per-session sockets opened, per session (cas-2036). */
  readonly legacySocketOpens = new Map<string, number>();
  /** Sessions whose daemon upstream is gone while the hub stays up (cas-0653). */
  private readonly upstreamDown = new Set<string>();
  /** How long a legacy-socket refusal takes to reach the page, per session (cas-2036). */
  private readonly upstreamRefusalDelays = new Map<string, number>();
  /** Legacy session sockets the hub stopped reading after a refusal (cas-2036). */
  private readonly unreadLegacySockets = new WeakSet<WebSocketRoute>();
  /** client_refs the double refused with `upstream_unavailable`, in order. */
  readonly upstreamRefusals: string[] = [];
  /** Refusal frames actually delivered, distinct from sends received/refused. */
  readonly deliveredRefusals: string[] = [];
  /** POST /v1/sessions/<s>/write-grants calls, in order, with what the double answered (cas-ab04). */
  readonly writeGrants: Array<{ machine: string; session: string; body: Record<string, unknown>; status: number }> = [];
  /** POST /v1/operator/pairings calls, in order, with what the double answered (cas-b5c8). */
  readonly operatorPairings: Array<{ machine: string; body: Record<string, unknown>; status: number }> = [];
  /** POST /v1/sessions/<s>/secrets/<id> calls, in order, with what the double answered (cas-1996). */
  readonly secrets: Array<{ machine: string; session: string; notification_id: number; body: Record<string, unknown>; status: number }> = [];
  /** POST /v1/sessions/<s>/operations calls, in order, with what the double answered (cas-a474). */
  readonly operations: Array<{ machine: string; session: string; body: Record<string, unknown>; status: number }> = [];
  private readonly operationOutcomes = new Map<string, Record<string, unknown>>();
  /** DELETE /v1/sessions/<name> calls, in order, with the scopes they carried (cas-55a4). */
  readonly ends: Array<{ machine: string; session: string; scopes: string[] }> = [];
  /** Every Restart hub request, with the scopes its pairing held (cas-b01a). */
  readonly hubRestarts: Array<{ machine: string; scopes: string[] }> = [];
  /** POST /v1/sessions bodies, in order (cas-0f51). */
  readonly launches: LaunchCall[] = [];
  /** POST /v1/launch/timings bodies, in order: what the page reported about how long a launch took (cas-64fb9). */
  readonly launchTimings: Array<{ machine: string; body: Record<string, unknown> }> = [];
  /** Sessions started but still booting: listed after this many more session fetches. */
  private readonly booting = new Map<string, { machine: string; session: Session; polls: number }>();
  /** Every session frame the page sent (SendMessage, InterruptPane, ...), in order (cas-0546). */
  readonly frames: Array<{ machine: string; session: string; kind: string; body: unknown }> = [];
  private readonly leaseHolders = new Map<string, LeaseHolder>();
  private readonly eventSequences = new Map<string, number>();
  /** One lease read can be held at the wire boundary to exercise stale-cache races. */
  private readonly leaseReadGates = new Map<string, { wait: Promise<void>; started: () => void }>();
  private readonly leaseTakeGates = new Map<string, { wait: Promise<void>; started: () => void }>();
  /** POST /v1/sessions/<s>/lease calls, in order, with whether they forced. */
  readonly leaseTakes: Array<{ machine: string; session: string; force: boolean; status: number }> = [];
  /** Turns pushed live, replayed in history like a real hub after a reload. */
  private readonly live = new Map<string, { messages: Array<Record<string, unknown>>; replies: Array<Record<string, unknown>> }>();

  constructor(private readonly page: Page, private readonly options: DoubleOptions) {
    // Current hubs identify each daemon birth. Keep it stable across reads;
    // a replacement fixture changes started_at explicitly, just as the hub does.
    for (const machine of options.machines) for (const session of machine.sessions) {
      session.started_at ??= this.stamp(-60_000);
      this.grantLease(session.name, "journey-device", "Journey browser");
    }
    this.composerUploads = options.composerUploads ?? new Map();
    for (const [session, rows] of Object.entries(options.pendingReplies ?? {})) this.pendingReplies.set(session, [...rows]);
  }

  private forwardPendingReplies(session: string, ws: WebSocketRoute): void {
    const flights = this.pendingReplyFlights.get(session) ?? new Set<number>();
    this.pendingReplyFlights.set(session, flights);
    for (const reply of this.pendingReplies.get(session) ?? []) {
      if (flights.size >= 10) break;
      const id = Number(reply.notification_id);
      if (flights.has(id)) continue;
      flights.add(id);
      this.pendingReplyForwards.push(id);
      ws.send(JSON.stringify({ OperatorReply: reply }));
    }
  }

  private machineIdFor(url: URL): string {
    return Object.entries(this.options.baseUrls ?? {}).find(([, base]) => new URL(base).host === url.host)?.[0] ?? url.hostname.replace(/\.test$/, "");
  }

  private now(): number { return this.options.time?.now() ?? runtime.now(); }
  private stamp(offset = 0): string { return new Date(this.now() + offset).toISOString(); }
  private grantLease(session: string, id: string, label: string): void {
    this.leaseHolders.set(session, { id, label, expiresAt: this.stamp(30_000) });
  }

  private activeLease(session: string): LeaseHolder | undefined {
    const holder = this.leaseHolders.get(session);
    return holder && Date.parse(holder.expiresAt) >= this.now() ? holder : undefined;
  }

  private leaseSummary(callerDeviceId: string, session: string) {
    const controller = this.activeLease(session);
    return {
      controller_device_id: controller?.id ?? null,
      controller_label: controller?.label ?? null,
      expires_at: controller?.expiresAt ?? null,
      held_by_me: controller?.id === callerDeviceId,
    };
  }

  private delay(callback: () => void, ms: number): void {
    if (this.options.time) this.options.time.delay(callback, ms);
    else setTimeout(callback, ms);
  }

  /** Catalog fetches answered for one machine, or for every machine. */
  catalogFetchCount(machineId?: string): number {
    if (machineId !== undefined) return this.catalogFetches.get(machineId) ?? 0;
    return [...this.catalogFetches.values()].reduce((sum, count) => sum + count, 0);
  }

  /**
   * Resolves once the page has a catalog drawn after this call. An answer
   * already on its way carries the old sessions, and the page may not ask
   * again for a whole poll interval (cas-a647).
   */
  async announceCatalog(machineId: string, change: { added?: string[]; removed?: string[] } = {}): Promise<void> {
    const drawn = this.catalogDraws.get(machineId) ?? 0;
    for (const session of change.added ?? []) if (session) await this.emitMachineEvent(machineId, "session_added", session);
    for (const session of change.removed ?? []) if (session) await this.emitMachineEvent(machineId, "session_removed", session);
    await this.waitFor(() => (this.catalogDrawsAnswered.get(machineId) ?? 0) > drawn);
  }

  emitMachineEvent(machineId: string, kind: "session_added" | "session_removed" | "fleet_changed" | "pane_added", session: string, paneId: string | null = null): Promise<number> {
    const sequence = (this.eventSequences.get(machineId) ?? 0) + 1;
    return this.sendMachineEvents(machineId, [{ sequence, revision: 0, kind, session, pane_id: paneId, at: this.stamp() }]);
  }

  sendMachineEvents(machineId: string, events: readonly MachineEventFixture[]): Promise<number> {
    let sequence = this.eventSequences.get(machineId) ?? 0;
    const frames = events.map(event => {
      const data = JSON.stringify(event);
      const wire = JSON.parse(data);
      if (wire.kind === "stream_metadata" || wire.kind === "replay_complete") {
        assertHubWire(wire.kind === "stream_metadata" ? "StreamMetadata" : "ReplayComplete", wire);
        return `event: ${wire.kind}\ndata: ${data}\n\n`;
      }
      assertHubWire("MachineEvent", wire);
      sequence = Math.max(sequence, wire.sequence);
      return `id: ${wire.sequence}.${wire.revision}\nevent: ${wire.kind.replaceAll("_", "")}\ndata: ${data}\n\n`;
    });
    this.eventSequences.set(machineId, sequence);
    return this.page.evaluate(
      ([host, frames]) => (window as unknown as { __journeyMachineEvent: (host: string, frames: string[]) => number }).__journeyMachineEvent(host, frames),
      [`${machineId}.test`, frames] as const,
    );
  }

  /** Another device (named `label`) holds control of the session until a take overrides it. */
  holdLease(session: string, label: string): void { this.grantLease(session, "other-journey-device", label); }
  releaseOwnLease(session: string): void {
    if (this.leaseHolders.get(session)?.id === "journey-device") this.leaseHolders.delete(session);
  }

  /**
   * The session's stream gains a work event (cas-ff22). A live daemon then
   * pushes `WorkEventsAppended`; it carries no content, so Commander asks for
   * the newest page.
   */
  appendWork(session: string, event: WorkEventWire, detail?: string): void {
    const work = this.options.work?.[session];
    if (!work) throw new Error(`no work world for ${session}`);
    work.events.push(event);
    if (detail !== undefined) (work.details ??= {})[event.id] = detail;
    if (work.live !== false) this.sockets.get(session)?.send(JSON.stringify({ WorkEventsAppended: { schema_version: 1 } }));
  }

  /** Hold the next GET lease response until released, and expose when it reaches the hub. */
  holdNextLeaseRead(session: string): { started: Promise<void>; release: () => void } {
    return this.holdLeaseResponse(this.leaseReadGates, session);
  }

  holdNextLeaseTake(session: string): { started: Promise<void>; release: () => void } {
    return this.holdLeaseResponse(this.leaseTakeGates, session);
  }

  private holdLeaseResponse(gates: typeof this.leaseReadGates, session: string): { started: Promise<void>; release: () => void } {
    let begin!: () => void;
    let release!: () => void;
    const started = new Promise<void>((resolve) => { begin = resolve; });
    const wait = new Promise<void>((resolve) => { release = resolve; });
    gates.set(session, { wait, started: begin });
    return { started, release };
  }

  /** Resolve on the next matching wire observation, with no polling sleeps. */
  waitFor(observed: () => boolean): Promise<void> {
    if (observed()) return Promise.resolve();
    return new Promise(resolve => {
      const check = () => {
        if (observed()) { this.protocolWaiters.delete(check); resolve(); }
      };
      this.protocolWaiters.add(check);
    });
  }

  private observed(): void { for (const check of this.protocolWaiters) check(); }

  machine(id: string): Machine {
    const found = this.options.machines.find((m) => m.id === id);
    if (!found) throw new Error(`hub double: unknown machine ${id}`);
    return found;
  }

  /**
   * Resolves once the page has received the hub frame that carries
   * `notificationId` (a turn, receipt or notice), with every listener the app
   * attached to that socket already run (cas-c4b2). A step that must prove
   * nothing more happened after a frame waits on its arrival, not on a fixed
   * pause a loaded host can outrun.
   */
  async received(notificationId: number, page = this.page): Promise<void> {
    try {
      await page.waitForFunction((id) => (window as unknown as { __hubNotifications?: Set<number> }).__hubNotifications?.has(id) ?? false, notificationId, { timeout: 5_000 });
    } catch (error) {
      if (error instanceof Error && error.name === "TimeoutError") {
        throw new Error(`hub double: timed out waiting for hub frame ${notificationId}`, { cause: error });
      }
      throw error;
    }
  }

  /** Install routes; call before the first navigation. */
  async install(page = this.page): Promise<void> {
    await page.context().route(LATEST_RELEASE_URL, route => route.fulfill({ json: { tag_name: "v3.87.0" } }));
    // /v1/events is a long-lived event stream the bundle reads with fetch.
    await page.addInitScript((bases) => {
      const localHosts = new Set(bases.map((base) => new URL(base).host));
      const original = window.fetch;
      // Outages (journey network cells): a machine the page cannot reach
      // refuses new event streams, and an outage that resets connections
      // errors the open ones; a stalled one just goes quiet.
      const down = new Set<string>();
      const streams = new Map<string, Set<ReadableStreamDefaultController<Uint8Array>>>();
      const w = window as unknown as {
        __journeyOutage: (host: string, isDown: boolean, reset: boolean) => void;
        __journeyMachineEvent: (host: string, frames: string[]) => number;
        __journeyResetEvents: (host: string) => void;
        __journeyEventStreamOpens: Record<string, number>;
      };
      w.__journeyEventStreamOpens = {};
      // Event delivery can flap while HTTP and terminal transports keep working.
      w.__journeyResetEvents = (host) => {
        for (const controller of streams.get(host) ?? []) {
          try { controller.close(); } catch { /* already closed */ }
        }
        streams.delete(host);
      };
      // The hub opens each stream with one stream_metadata, then one replay_complete (server.rs `events`).
      const markers = new WeakMap<ReadableStreamDefaultController<Uint8Array>, Set<string>>();
      // cas-9772: a machine event on the open streams, as the hub announces
      // a session list change. Returns how many streams carried it.
      w.__journeyMachineEvent = (host, frames) => {
        const encoder = new TextEncoder();
        const carried = [...(streams.get(host) ?? [])].map((controller) => {
          const seen = new Set(markers.get(controller));
          for (const frame of frames) {
            const marker = /^event: (stream_metadata|replay_complete)$/m.exec(frame)?.[1];
            if (!marker) continue;
            if (seen.has(marker)) throw new Error(`hub double: a second ${marker} on one event stream`);
            seen.add(marker);
          }
          return [controller, seen] as const;
        });
        for (const [controller, seen] of carried) markers.set(controller, seen);
        let delivered = 0;
        for (const frame of frames) {
          const bytes = encoder.encode(frame);
          for (const controller of streams.get(host) ?? []) {
            try { controller.enqueue(bytes); delivered += 1; } catch { /* closed */ }
          }
        }
        return delivered;
      };
      w.__journeyOutage = (host, isDown, reset) => {
        if (isDown) down.add(host); else down.delete(host);
        if (isDown && reset) {
          for (const controller of streams.get(host) ?? []) { try { controller.error(new TypeError("network changed")); } catch { /* closed */ } }
          streams.delete(host);
        }
      };
      window.fetch = (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input instanceof Request ? input.url : input), location.href);
        if ((url.hostname.endsWith(".test") || localHosts.has(url.host)) && url.pathname === "/v1/events") {
          if (down.has(url.hostname) || !navigator.onLine) return Promise.reject(new TypeError("Failed to fetch"));
          if (init?.signal?.aborted) return Promise.reject(new DOMException("The operation was aborted.", "AbortError"));
          w.__journeyEventStreamOpens[url.hostname] = (w.__journeyEventStreamOpens[url.hostname] ?? 0) + 1;
          let registered: ReadableStreamDefaultController<Uint8Array> | undefined;
          const body = new ReadableStream<Uint8Array>({
            start(c) {
              registered = c;
              let set = streams.get(url.hostname);
              if (!set) streams.set(url.hostname, (set = new Set()));
              set.add(c);
              c.enqueue(new TextEncoder().encode(": double connected\n\n"));
            },
            cancel() { if (registered) streams.get(url.hostname)?.delete(registered); },
          });
          // As a real fetch does, aborting the request errors its body stream.
          init?.signal?.addEventListener("abort", () => {
            if (!registered) return;
            streams.get(url.hostname)?.delete(registered);
            try { registered.error(new DOMException("The operation was aborted.", "AbortError")); } catch { /* already closed */ }
          });
          return Promise.resolve(new Response(body, { headers: { "content-type": "text/event-stream" } }));
        }
        return original(input, init);
      };
    }, Object.values(this.options.baseUrls ?? {}));
    await page.route("https://*.test/**", (route) => this.hub(route));
    const theme = this.options.theme;
    theme?.watch(({ revision, set_at }) => {
      const sequence = (this.eventSequences.get(theme.machine) ?? 0) + 1;
      this.sendMachineEvents(theme.machine, [{ sequence, revision: 0, kind: "theme_changed", session: null, pane_id: null, at: this.stamp(), payload: { revision, set_at } }]).catch(() => { /* This context's page is gone or not loaded yet; it reads the store on connect. */ });
    });
    // cas-3aff: a visual page opened in its own tab is a new page; its
    // ticketed route is answered there too.
    await page.context().route(/^https:\/\/[^/]+\.test\/v1\/pages\//, (route) => this.visualPage(route, new URL(route.request().url()).pathname));
    // The first navigation of a preview popup bypasses page routes. It must use
    // the same scoped storage and capability checks as in-page image requests.
    await page.context().route("https://*.test/v1/sessions/*/artifacts/*/content?*", route => this.hub(route));
    for (const base of Object.values(this.options.baseUrls ?? {})) await page.route(`${new URL(base).origin}/v1/**`, (route) => this.hub(route));
    await page.route(`${RELAY}/api/hub/pairing/**`, (route) => this.relay(route));
    await page.routeWebSocket((url) => url.pathname.startsWith("/v1/") && (url.hostname.endsWith(".test") || Object.values(this.options.baseUrls ?? {}).some((base) => new URL(base).host === url.host)), (ws) => (new URL(ws.url()).pathname === "/v1/attach" ? this.machineSocket(ws) : this.socket(ws)));
    // Every notification id the page's hub sockets deliver (received()). The
    // listener is attached in the constructor, so it runs before the app's
    // own: by the time a later evaluation sees an id, the app has handled it.
    // Registered after routeWebSocket, whose init script replaces
    // window.WebSocket with Playwright's mock: this extends the mock.
    await page.addInitScript(() => {
      const seen = new Set<number>();
      (window as unknown as { __hubNotifications: Set<number> }).__hubNotifications = seen;
      const Socket = window.WebSocket;
      window.WebSocket = class extends Socket {
        constructor(url: string | URL, protocols?: string | string[]) {
          super(url, protocols);
          this.addEventListener("message", (event: MessageEvent) => {
            if (typeof event.data !== "string") return;
            for (const match of event.data.matchAll(/"notification_id":(\d+)/g)) seen.add(Number(match[1]));
          });
        }
      };
    });
  }

  private fleetStatus(fleet: FleetWorld): Record<string, unknown> {
    return {
      supervisor_phase: fleet.supervisor_phase ?? null,
      ...(fleet.session ? { session: fleet.session } : {}),
      agents: fleet.agents,
      tasks_in_progress: fleet.tasks.filter((task) => task.status !== "open"),
      tasks_ready: fleet.tasks.filter((task) => task.status === "open"),
      epics: fleet.epics.map((epic) => ({ ...epic, status: epic.status ?? "open", focused: epic.id === fleet.focused_epic })),
      focused_epic: fleet.focused_epic,
    };
  }

  /**
   * cas-ab04: the hub's write-grant endpoint. factory:manage, a reason and an
   * absolute or ~/ path are required; the double answers like the hub.
   */
  private async writeGrant(route: Route, machineId: string, session: string): Promise<void> {
    const body = route.request().postDataJSON() as Record<string, unknown>;
    const answer = async (status: number, json: Record<string, unknown>) => {
      this.writeGrants.push({ machine: machineId, session, body, status });
      this.observed();
      await route.fulfill({ status, json });
    };
    if (!this.scopesFor(machineId).includes("factory-manage")) return answer(403, { error: "scope_denied", required_scope: "factory:manage" });
    const task = String(body.task ?? "");
    if (body.action === "revoke") {
      const removed = this.writeGrants.filter((call) => call.status === 200 && call.body.action === "grant" && call.body.task === task).length;
      return answer(200, { removed });
    }
    const path = String(body.path ?? "");
    if (!String(body.reason ?? "").trim()) return answer(400, { error: "invalid_write_grant", detail: "a reason is required: it is recorded on the task" });
    if (!(path.startsWith("/") || path.startsWith("~/"))) return answer(400, { error: "invalid_write_grant", detail: `write root \`${path}\` must be an absolute path (or start with ~/)` });
    const resolved = path.startsWith("~/") ? `/home/operator/${path.slice(2)}` : path;
    return answer(200, { grant: { task, path: resolved, modes: String(body.mode ?? "create+edit").split("+"), reason: body.reason, granted_by: "commander-device:journey-device" } });
  }

  /**
   * cas-b5c8: the hub's operator pairing route. pane:input, the read-only scopes
   * and a valid origin are required; the answer carries the link and its QR for
   * this device only. The QR here is a stand-in with the real shape (finder
   * squares and noise); the Rust hub tests own the encoding.
   */
  private async operatorPairing(route: Route, machineId: string): Promise<void> {
    const body = route.request().postDataJSON() as { origin?: string; scopes?: string[] };
    const answer = async (status: number, json: Record<string, unknown>) => {
      this.operatorPairings.push({ machine: machineId, body: body as Record<string, unknown>, status });
      this.observed();
      await route.fulfill({ status, json, headers: { "cache-control": "no-store" } });
    };
    if (!this.scopesFor(machineId).includes("pane-input")) return answer(403, { error: "scope_denied", required_scope: "pane:input" });
    if ([...(body.scopes ?? [])].sort().join() !== ["machine-read", "pane-read", "session-read"].join()) return answer(400, { error: "scope_not_allowed", detail: "Commander can only create a read-only pairing link" });
    const origin = String(body.origin ?? "").trim().replace(/\/+$/, "");
    if (!/^https?:\/\/[^/\s]+$/.test(origin)) return answer(400, { error: "invalid_origin", detail: "Enter the address the other device opens Commander at, such as https://machine.tailnet.ts.net" });
    const size = 29;
    const finder = (x: number, y: number) => {
      const near = (cx: number, cy: number) => x >= cx && x < cx + 7 && y >= cy && y < cy + 7;
      for (const [cx, cy] of [[0, 0], [size - 7, 0], [0, size - 7]] as const) {
        if (near(cx, cy)) { const dx = x - cx, dy = y - cy, ring = Math.max(Math.abs(dx - 3), Math.abs(dy - 3)); return ring !== 2; }
        if (x >= cx - 1 && x < cx + 8 && y >= cy - 1 && y < cy + 8) return false;
      }
      return undefined;
    };
    let modules = "";
    for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) modules += (finder(x, y) ?? (((x * 7 + y * 13 + x * y) % 5) < 2)) ? "1" : "0";
    const expiresAt = journeyStamp(10 * 60_000);
    return answer(200, {
      url: `${origin}/commander/#pair=journey-token-${this.operatorPairings.length + 1}&hub=https%3A%2F%2F${machineId}.test&machine=${machineId}`,
      expires_at: expiresAt, scopes: ["machine-read", "session-read", "pane-read"], origin, qr: { size, modules },
    });
  }

  /**
   * As the hub's secrets route answers (cas-1996): factory:manage only, one
   * answer per request, the path of a mode-600 file, never the value.
   */
  private async answerSecret(route: Route, machineId: string, session: string, notificationId: number): Promise<void> {
    const body = route.request().postDataJSON() as Record<string, unknown>;
    const answer = async (status: number, json: Record<string, unknown>) => {
      this.secrets.push({ machine: machineId, session, notification_id: notificationId, body, status });
      this.observed();
      await route.fulfill({ status, json });
    };
    if (!this.scopesFor(machineId).includes("factory-manage")) return answer(403, { error: "scope_denied", required_scope: "factory:manage" });
    const request = this.live.get(session)?.replies.find((reply) => reply.notification_id === notificationId && (reply as { kind?: string }).kind === "secret");
    if (!request || this.secrets.some((call) => call.notification_id === notificationId && call.status === 200)) {
      return answer(409, { error: "secret_not_open", detail: "This secret request is not waiting in this session. It may already be answered." });
    }
    const name = String((request as { summary?: string }).summary ?? "").trim();
    if (body.decline === true) return answer(200, { name, declined: true });
    return answer(200, { name, path: `/home/operator/.cas/private/creds/cassy/${name}`, saved: true });
  }

  /** The brief's operations endpoint: scope, op_id dedupe, `expected` preconditions (409 stale), effects, FleetChanged. */
  private async operation(route: Route, machineId: string, session: string): Promise<void> {
    const body = route.request().postDataJSON() as { op_id: string; op: Record<string, unknown>; expected: Record<string, unknown> };
    const answer = async (status: number, json: Record<string, unknown>) => {
      this.operations.push({ machine: machineId, session, body, status });
      this.observed();
      await route.fulfill({ status, json });
    };
    const kind = String(body.op?.kind ?? "");
    if (kind === "bestow_crown") return this.bestowCrown(machineId, session, body.op_id, answer);
    const fleet = this.options.fleet?.[session];
    if (!fleet) return answer(404, { error: "unknown_session" });
    const scope = OPERATION_SCOPE[kind];
    if (!scope) return answer(400, { error: "invalid_operation", detail: `unknown operation ${kind}` });
    if (!this.scopesFor(machineId).includes(scope)) return answer(403, { error: "scope_denied", required_scope: scope.replace("-", ":") });
    const previous = this.operationOutcomes.get(body.op_id);
    if (previous) return answer(200, { op_id: body.op_id, outcome: previous });
    const worker = typeof body.op.worker === "string" ? body.op.worker : Array.isArray(body.op.workers) ? String(body.op.workers[0]) : undefined;
    const agent = worker ? fleet.agents.find((item) => item.name === worker) : undefined;
    const stale = (current: Record<string, unknown>, detail: string) => answer(409, { error: "stale", detail, current });
    if (worker) {
      // As ops::fleet::check_worker_generation answers: {worker, generation}, null when gone.
      if (!agent) return stale({ worker, generation: null }, `${worker} is gone`);
      if (body.expected.generation !== undefined && body.expected.generation !== agent.generation) return stale({ worker, generation: agent.generation }, `${worker} restarted`);
      if (kind === "set_worker_hold" && (agent.status === "held") === Boolean(body.op.hold)) return stale({ held: agent.status === "held" }, `${worker} already ${agent.status}`);
    }
    const task = typeof body.op.task_id === "string" ? fleet.tasks.find((item) => item.id === body.op.task_id) : undefined;
    if (kind === "assign_task") {
      if (!task) return answer(404, { error: "unknown_task" });
      if ((task.assignee ?? null) !== (body.expected.assignee ?? null)) return stale({ assignee: task.assignee ?? null, updated_at: task.updated_at }, "assignee changed");
    }
    if (kind === "request_merge" && task?.status !== "awaiting_merge") return stale({ status: task?.status ?? null }, "no longer awaiting merge");
    if (kind === "focus_epic" && (body.expected.epic_id ?? null) !== fleet.focused_epic) return stale({ epic_id: fleet.focused_epic }, "focus changed");
    let outcome: Record<string, unknown> = { kind };
    if (kind === "set_worker_hold" && agent) agent.status = body.op.hold ? "held" : "active";
    if (kind === "recycle_worker" && agent) { agent.generation += 1; agent.status = "active"; }
    if (kind === "shutdown_workers" && agent) {
      fleet.agents.splice(fleet.agents.indexOf(agent), 1);
      const catalog = this.options.machines.find(machine => machine.id === machineId)?.sessions.find(item => item.name === session);
      if (catalog) catalog.workers = catalog.workers.filter(name => name !== agent.name);
      // Its work in progress goes back to ready; a delivery waiting for merge stays where it is.
      for (const owned of fleet.tasks) if (owned.assignee === agent.name && owned.status === "in_progress") { owned.assignee = null; owned.status = "open"; }
    }
    if (kind === "assign_task" && task) {
      task.assignee = (body.op.assignee as string | null) ?? null;
      task.status = task.assignee ? "in_progress" : "open";
      task.updated_at = this.stamp(0);
      const assignee = fleet.agents.find((item) => item.name === task.assignee);
      if (assignee) assignee.current_task = task.id;
      for (const other of fleet.agents) if (other.name !== task.assignee && other.current_task === task.id) other.current_task = null;
    }
    if (kind === "focus_epic") fleet.focused_epic = String(body.op.epic_id);
    if (kind === "spawn_workers") {
      const names = fleet.spawnNames.splice(0, Number(body.op.count ?? 1));
      for (const name of names) fleet.agents.push({ name, status: "active", generation: 1, current_task: (body.op.task_id as string | undefined) ?? null });
      const catalog = this.options.machines.find(machine => machine.id === machineId)?.sessions.find(item => item.name === session);
      if (catalog) catalog.workers = [...new Set([...catalog.workers, ...names])];
      outcome = { kind, workers: names };
    }
    if (kind === "request_merge") outcome = { kind, notification_id: 7000 + this.operations.length };
    this.operationOutcomes.set(body.op_id, outcome);
    await answer(200, { op_id: body.op_id, outcome });
    // FleetChanged: every connected device refetches status.
    await this.emitMachineEvent(machineId, "fleet_changed", session).catch(() => undefined);
  }

  /**
   * bestow_crown as ops/fleet.rs answers it: the crown moves to this session's
   * supervisor, and every machine's sessions of that project report the move.
   */
  private async bestowCrown(machineId: string, session: string, opId: string, answer: (status: number, json: Record<string, unknown>) => Promise<void>): Promise<void> {
    if (!this.scopesFor(machineId).includes("factory-manage")) return answer(403, { error: "scope_denied", required_scope: "factory:manage" });
    const target = this.machine(machineId).sessions.find((item) => item.name === session);
    if (!target) return answer(404, { error: "not_found" });
    const machine = this.machine(machineId).label.split(" · ")[0]!;
    const unchanged = target.crown?.held_by_session === true;
    const moved = { holder: target.supervisor, machine, renewed_at: this.stamp(0), passes_at: this.stamp(15 * 60_000) };
    if (!unchanged) {
      for (const each of this.options.machines) {
        for (const row of each.sessions) if (row.project_dir === target.project_dir) row.crown = { ...moved, held_by_session: row === target };
      }
    }
    await answer(200, { op_id: opId, outcome: { kind: "bestow_crown", holder: target.supervisor, machine, unchanged } });
  }

  /**
   * Take a machine off the network, as losing Wi-Fi or turning Tailscale off
   * does for that address: HTTP requests fail, new sockets fail, and open
   * sockets stall (half-open, the default) or close.
   */
  async down(machineId: string, outage: Outage = {}): Promise<void> {
    this.outages.set(machineId, outage);
    const reset = outage.sockets === "close";
    if (!reset) {
      for (const ws of [...(this.machineSockets.get(machineId) ?? []), ...(this.sessionSocketsByMachine.get(machineId) ?? [])]) this.stalledSockets.add(ws);
    }
    await this.page.evaluate(({ host, reset }) => (window as unknown as { __journeyOutage: (h: string, d: boolean, r: boolean) => void }).__journeyOutage(host, true, reset), { host: `${machineId}.test`, reset });
    if (!reset) return;
    for (const ws of [...(this.machineSockets.get(machineId) ?? []), ...(this.sessionSocketsByMachine.get(machineId) ?? [])]) {
      void ws.close({ code: 1011, reason: "journey: network reset" });
    }
    this.machineSockets.delete(machineId);
    this.sessionSocketsByMachine.delete(machineId);
  }

  /** Bring a machine back. Stalled sockets stay dead, as half-open ones do. */
  async up(machineId: string): Promise<void> {
    this.outages.delete(machineId);
    await this.page.evaluate((host) => (window as unknown as { __journeyOutage: (h: string, d: boolean, r: boolean) => void }).__journeyOutage(host, false, false), `${machineId}.test`);
  }

  private reachable(machineId: string): boolean { return !this.outages.has(machineId); }

  private readonly proofRefusals = new Map<string, { count: number; reason: string; retryable: boolean }>();
  /** Authenticated HTTP requests the double refused with a reasoned 401 (cas-d636). */
  readonly refusedProofs: Array<{ machine: string; path: string; reason: string }> = [];
  /** Usage counts each machine accepted from the browser (cas-0b3d). */
  readonly usagePosts: Array<{ machine: string; entries: Array<{ day: string; action: string; journey: string; count: number }> }> = [];

  /**
   * Refuse a machine's next `count` authenticated HTTP requests with the real
   * hub's reasoned 401 (cas-d636): by default `stale_proof`, a proof signed
   * before the phone slept and sent when it woke.
   */
  refuseProofs(machineId: string, count: number, reason = "stale_proof", retryable = true): void {
    this.proofRefusals.set(machineId, { count, reason, retryable });
  }

  proofRefusalsLeft(machineId: string): number { return this.proofRefusals.get(machineId)?.count ?? 0; }

  /** The scopes a seeded machine's credential carries. */
  scopesFor(machineId: string): string[] { return this.options.scopes?.[machineId] ?? SCOPES; }

  /** Pair a machine again with other scopes (a new `cas hub pair --scopes` link); call seedPaired and reload after. */
  setScopes(machineId: string, scopes: string[]): void { this.options.scopes = { ...this.options.scopes, [machineId]: scopes }; }

  /** Seed paired machines in IndexedDB exactly as a completed pairing stores them. */
  async seedPaired(): Promise<void> {
    const machines = (this.options.paired ?? []).map((id) => ({ id, label: this.machine(id).label, baseUrl: this.options.baseUrls?.[id] ?? `https://${id}.test`, scopes: this.scopesFor(id) }));
    await this.page.evaluate(async ({ machines }) => {
      localStorage.clear();
      const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]);
      const publicKey = await crypto.subtle.exportKey("jwk", pair.publicKey);
      // Wait for the app to create its database (cas-00ad). Opening it first
      // created an empty version-1 database with no object stores; the app's
      // own open at version 1 then had no upgrade to run, so every later
      // transaction failed with "object store not found". On a loaded machine
      // the app boots late enough for this seed to win the race.
      const deadline = performance.now() + 15_000;
      while (!(await indexedDB.databases()).some((db) => db.name === "cas-commander-v1")) {
        if (performance.now() > deadline) throw new Error("hub double: the app never opened cas-commander-v1; call seedPaired after the page has booted");
        await new Promise((ok) => setTimeout(ok, 50));
      }
      // No version: join the app's database as it is, after any upgrade it runs.
      const db: IDBDatabase = await new Promise((ok, fail) => {
        const req = indexedDB.open("cas-commander-v1");
        req.onsuccess = () => ok(req.result);
        req.onerror = () => fail(req.error);
      });
      if (!db.objectStoreNames.contains("machines")) {
        db.close();
        throw new Error("hub double: cas-commander-v1 has no machines store; the app's schema did not run");
      }
      await new Promise<void>((ok, fail) => {
        const tx = db.transaction("machines", "readwrite");
        for (const m of machines) {
          tx.objectStore("machines").put({
            id: m.id, label: m.label, baseUrl: m.baseUrl, deviceId: "journey-device",
            credentialId: "journey-credential", credential: "journey-only", expiresAt: "2099-01-01T00:00:00Z",
            scopes: m.scopes, privateKey: pair.privateKey, publicKey,
          });
        }
        tx.oncomplete = () => ok();
        tx.onerror = () => fail(tx.error);
      });
      db.close();
    }, { machines });
  }

  /** Push a hub message onto a session's open socket. */
  send(session: string, message: Record<string, unknown>): void {
    const ws = this.sockets.get(session);
    if (!ws) throw new Error(`hub double: no socket open for ${session}`);
    if (this.stalledSockets.has(ws)) return;
    sendSessionFrame(ws, message);
  }

  /** Acknowledge the latest send and answer it as the supervisor. */
  answerLatest(session: string, message: string, extra: Record<string, unknown> = {}): { queued: number; reply: number } {
    const sent = this.sends.at(-1);
    if (!sent) throw new Error("hub double: nothing was sent");
    const queued = this.nextId++;
    const reply = this.nextId++;
    this.send(session, { MessageQueued: { client_ref: sent.client_ref, notification_id: queued, target: sent.target, stamped: true } });
    this.send(session, { OperatorReply: { notification_id: reply, reply_to: queued, message, summary: "", device_id: "journey-device", ...extra } });
    const now = this.machineNow(session);
    this.remember(session).messages.push({ notification_id: queued, target: sent.target, text: sent.text, state: "acknowledged", stamped: true, device_id: "journey-device", session, ...(sent.in_reply_to === undefined || sent.in_reply_to === null ? {} : { reply_to: sent.in_reply_to }), at: now });
    this.remember(session).replies.push({ notification_id: reply, reply_to: queued, message, summary: "", device_id: "journey-device", attachments: [], session, at: now, ...extra });
    return { queued, reply };
  }

  /**
   * The session's daemon link drops while the hub and the machine stay
   * reachable (cas-0653). A SendMessage is then refused the way the real hub
   * refuses it (hub/server.rs): `upstream_unavailable`, retryable, with its
   * client_ref, and the session's stream is closed so the page attaches again.
   */
  upstreamLost(session: string, options: { refusalDelayMs?: number } = {}): void {
    this.upstreamDown.add(session);
    // The round trip a refusal takes on a real network: a message written
    // meanwhile is already on the legacy socket the hub stops reading (cas-2036).
    if (options.refusalDelayMs) this.upstreamRefusalDelays.set(session, options.refusalDelayMs);
    else this.upstreamRefusalDelays.delete(session);
  }

  /**
   * Stop advertising the machine protocol, as a hub that predates it would:
   * after its next reload the page attaches one legacy socket per session
   * (cas-2036).
   */
  useLegacySockets(): void { this.options.multiplex = false; }

  /** The daemon link is back: the next attach carries sends again. */
  upstreamBack(session: string): void { this.upstreamDown.delete(session); }

  /** Refuse a send while the session's upstream is down; its client_ref when refused. */
  private refuseWithoutUpstream(session: string, message: Record<string, Record<string, unknown>>): string | undefined {
    if (!message.SendMessage || !this.upstreamDown.has(session)) return undefined;
    const clientRef = String(message.SendMessage.client_ref);
    this.upstreamRefusals.push(clientRef);
    this.observed();
    return clientRef;
  }

  /** Accept into the durable queue; this is not a supervisor handoff. */
  queueLatest(session: string): number {
    const sent = this.sends.at(-1);
    if (!sent) throw new Error("hub double: nothing was sent");
    const queued = this.nextId++;
    this.send(session, { MessageQueued: { client_ref: sent.client_ref, notification_id: queued, target: sent.target, stamped: true } });
    this.remember(session).messages.push({ notification_id: queued, target: sent.target, text: sent.text, state: "acknowledged", stamped: true, device_id: "journey-device", session, ...(sent.in_reply_to === undefined || sent.in_reply_to === null ? {} : { reply_to: sent.in_reply_to }), at: this.machineNow(session) });
    return queued;
  }

  /** Model an actual supervisor transport receipt, independently of queue acceptance. */
  deliverQueued(session: string, notificationId: number): void {
    const message = this.remember(session).messages.find((row) => row.notification_id === notificationId);
    if (!message) throw new Error("hub double: queued message missing");
    message.state = "delivered";
    this.send(session, { OperatorMessage: message });
  }

  /** Queue the latest send and then prove its supervisor transport handoff. */
  deliverLatest(session: string): number {
    const id = this.queueLatest(session);
    this.deliverQueued(session, id);
    return id;
  }

  /** Answer an already-acknowledged send as the supervisor. */
  answerQueued(session: string, queued: number, message: string, extra: Record<string, unknown> = {}): number {
    const reply = this.nextId++;
    this.send(session, { OperatorReply: { notification_id: reply, reply_to: queued, message, summary: "", device_id: "journey-device", ...extra } });
    this.remember(session).replies.push({ notification_id: reply, reply_to: queued, message, summary: "", device_id: "journey-device", attachments: [], session, at: this.machineNow(session), ...extra });
    return reply;
  }

  /** A supervisor message that is not a reply to anything (status, ask, blocker). */
  supervisorSays(session: string, message: string, extra: Record<string, unknown> = {}): number {
    const id = this.nextId++;
    this.send(session, { OperatorReply: { notification_id: id, reply_to: null, message, summary: "", device_id: "journey-device", ...extra } });
    this.remember(session).replies.push({ notification_id: id, reply_to: null, message, summary: "", device_id: "journey-device", attachments: [], session, at: this.machineNow(session), ...extra });
    return id;
  }

  /** The session's machine clock, for the stamps its history replays. */
  private machineNow(session: string): string {
    return this.stamp(this.options.clockAheadMs?.[session] ?? 0);
  }

  /** Replayed like the daemon's history page: every row names its session, and a message its in_reply_to (protocol.rs ConversationHistoryMessage). */
  private remember(session: string) {
    let turns = this.live.get(session);
    if (!turns) this.live.set(session, (turns = { messages: [], replies: [] }));
    return turns;
  }

  /** Drop a session's socket as a network failure would. */
  drop(session: string): void {
    const ws = this.sockets.get(session);
    if (!ws) throw new Error(`hub double: no socket open for ${session}`);
    this.sockets.delete(session);
    void ws.close({ code: 1011, reason: "journey: network dropped" });
  }

  /** Refuse reconnects for a session until `release`: an outage that lasts. */
  hold(session: string): void {
    this.held.add(session);
  }

  release(session: string): void {
    this.held.delete(session);
  }

  /** Answer a session's next attach only after `ms`: a relay that takes its time. */
  delayAttach(session: string, ms: number): void {
    this.attachDelays.set(session, ms);
  }

  /**
   * Hold every attach for this session until the returned release is called
   * (cas-54ed): concurrent/retry sockets cannot bypass the opening state.
   * A step waits on the page, not on a delay a loaded host can outrun.
   */
  holdAttach(session: string): () => void {
    let release!: () => void;
    const gate = new Promise<void>((ok) => { release = ok; });
    this.attachGates.set(session, gate);
    return () => {
      if (this.attachGates.get(session) === gate) this.attachGates.delete(session);
      release();
    };
  }

  /** Send the welcome now, after a held attach is released, or after a set delay. */
  private welcomeWhenReady(session: string, welcome: () => void): void {
    const gate = this.attachGates.get(session);
    const delay = this.attachDelays.get(session);
    this.attachDelays.delete(session);
    if (gate) void gate.then(welcome);
    else if (delay === undefined) welcome();
    else this.delay(welcome, delay);
  }

  hasSocket(session: string): boolean {
    return this.sockets.has(session);
  }

  /**
   * Resolves when the double holds the socket a reply to `session` rides. The
   * header turns Live before a multiplexed page subscribes its session, so a
   * send right after Live can find no socket (cas-9d2c). Event-driven, no polling.
   */
  socketOpen(session: string): Promise<void> {
    return this.waitFor(() => this.sockets.has(session));
  }

  /** Resolves when the next SendMessage arrives. */
  nextSend(): Promise<SentMessage> {
    const count = this.sends.length;
    return new Promise((ok) => {
      const check = () => (this.sends.length > count ? ok(this.sends[count]) : this.waiters.push(check));
      check();
    });
  }

  private sessionsFor(machineId: string): Session[] {
    return this.machine(machineId).sessions;
  }

  /**
   * The hub's page route (`visual_page`), `/v1/pages/{ticket}/{*path}`: the
   * page must be HTML and carries the stage bridge, a published page and a
   * reply's local file (`file-…`, GH #2987) alike; the files beside it answer
   * its opaque origin; every refusal is one plain 404. A `stage-live` ticket
   * opens the empty document a reply's live HTML is written into.
   */
  private visualPage(route: Route, path: string): Promise<void> {
    this.pageRequests.push(path);
    const [, , , ticket, ...rest] = path.split("/");
    const name = decodeURIComponent(rest.join("/"));
    const held = this.pageTickets.get(ticket ?? "");
    // A reply's live HTML opens the hub's empty page and nothing beside it (`LIVE_PAGE` in visual_pages.rs).
    const live = held?.page === "stage-live";
    const found = live ? (name === held.page ? { mime: "text/html", body: "<!doctype html>" } : undefined) : this.options.visualPages?.[name];
    const html = found?.mime.split(";")[0]!.trim().toLowerCase() === "text/html";
    if (!held || !found || (name === held.page && !html)) return route.fulfill({ status: 404, headers: { "x-frame-options": "DENY" } });
    return route.fulfill({
      status: 200,
      headers: {
        "content-type": found.mime,
        "content-security-policy": VISUAL_PAGE_CSP.replace("{frame_ancestor}", held.origin),
        "x-content-type-options": "nosniff",
        "referrer-policy": "no-referrer",
        "cache-control": "no-store",
        // The page is navigated to; only the files beside it are read by its opaque origin.
        ...(name === held.page ? {} : { "access-control-allow-origin": "*" }),
      },
      body: html ? String(found.body).replace(/^\s*(?:<!doctype[^>]*>)?/i, (start) => `${start}<script>${runtime.stageBridge}</script>`) : found.body,
    });
  }

  /** The hub's scene route (hub/theme_routes.rs `scene`): the stored scene under the scene policy, framed only by the asking origin; every refusal one plain 404. */
  private scenePage(route: Route, machineId: string, path: string): Promise<void> {
    const [, , , ticket, id, document] = path.split("/");
    const held = this.sceneTickets.get(ticket ?? "");
    const html = this.options.theme && machineId === this.options.theme.machine && held && held.id === decodeURIComponent(id ?? "") ? this.options.theme.scene(held.id) : undefined;
    if (html === undefined || !held || !["scene", "wrapper"].includes(document ?? "") ||
      // Playwright intercepts before Chromium adds Fetch Metadata headers.
      // Model Sec-Fetch-Dest: iframe from the actual navigation/frame context;
      // real HTTP coverage in scene-sandbox.spec.ts checks the browser header.
      (document === "wrapper" && !(route.request().isNavigationRequest() && route.request().frame().parentFrame()))) return route.fulfill({ status: 404, headers: { "x-frame-options": "DENY" } });
    return route.fulfill({
      status: 200,
      headers: {
        "content-type": "text/html; charset=utf-8",
        "content-security-policy": document === "wrapper" ? sceneWrapperCsp(held.origin, runtime.hash(runtime.sceneWrapperScript)) : sceneCsp(`${held.origin} 'self'`),
        "content-disposition": "inline",
        "x-content-type-options": "nosniff",
        "referrer-policy": "no-referrer",
        "cache-control": "no-store",
      },
      body: document === "wrapper" ? runtime.sceneWrapperTemplate.replace("{bootstrap}", runtime.sceneWrapperScript) : html,
    });
  }

  private async hub(route: Route): Promise<void> {
    const url = new URL(route.request().url());
    const machineId = this.machineIdFor(url);
    const path = url.pathname;
    const method = route.request().method();
    if (!this.reachable(machineId)) {
      if (this.outages.get(machineId)?.http !== "auth_store_unavailable") return route.abort("internetdisconnected");
      if (path === "/v1/health") return route.fulfill({ json: { ok: true, installation_protocol: 1 } });
      const reason = "auth_store_unavailable";
      return fulfillWire(route, "LeaseRefusal", { status: 503, headers: { "retry-after": "2", "x-cas-refusal": reason }, json: { error: reason, reason, retryable: true, server_time: Math.floor(this.now() / 1000) } });
    }
    if (path === "/v1/auth/pairing/protocol") return route.fulfill({ json: { installation_protocol: 1 } });
    if (path === "/v1/health") return route.fulfill({ json: { ok: true, installation_protocol: 1 } });
    if (path.startsWith("/v1/pages/")) return this.visualPage(route, path);
    if (path.startsWith("/v1/scenes/")) return this.scenePage(route, machineId, path);
    if (path === "/v1/auth/pairing/commit" || path === "/v1/auth/pairing/abort") return this.installationAction(route, machineId, path.endsWith("commit"));
    const active = [...this.installations.values()].find((d) => route.request().headers()["authorization"] === `DPoP ${d.credential}` && d.machine === machineId && !d.revoked_at);
    const secret = route.request().headers()["authorization"]?.replace(/^DPoP /, "");
    if (secret && this.installationSecrets.has(secret) && !active) {
      this.staleInstallationRefusals.push(path);
      return this.unauthorizedFor(route, "unknown_credential", false);
    }
    if (active && this.expiredInstallationSecrets.has(active.credential) && path !== "/v1/auth/refresh") {
      return this.unauthorizedFor(route, "expired", false);
    }
    if (path === "/v1/auth/refresh" && active) {
      this.installationRefreshes++;
      const generation = (this.installationHighwater.get(active.device_id) ?? active.credential_generation) + 1;
      active.credential_generation = generation; active.credential_id = `refresh-${generation}`;
      active.credential = `journey-refreshed-${generation}`;
      this.installationHighwater.set(active.device_id, generation); this.installationSecrets.add(active.credential);
      return route.fulfill({ json: { ...active, expires_at: "2099-01-01T00:00:00Z", account_enrollment: this.accountEnrollments.get(active.device_id) ?? { state: "unenrolled" } } });
    }
    if (path === "/v1/auth/devices") {
      if (!active) return route.fulfill({ status: 401 });
      const devices = [...this.installations.values()].filter((d) => d.machine === machineId && (active.scopes.includes("hub-admin") || d.device_id === active.device_id));
      return route.fulfill({ json: devices.map((d) => ({ device_id: d.device_id, device_label: d.device_label, operator_label: d.operator_label, controller_origin: d.controller_origin, credential_generation: d.credential_generation, key_fingerprint: fingerprint(d.public_key_jwk), revoked_at: d.revoked_at, issued_at: "2026-10-05T12:00:00Z", last_used_at: "2026-10-05T14:00:00Z", account_enrollment: this.accountEnrollments.get(d.device_id) ?? { state: "unenrolled" } })) });
    }
    const revoke = /^\/v1\/auth\/devices\/([^/]+)\/revoke$/.exec(path);
    if (revoke) {
      if (!active || (!active.scopes.includes("hub-admin") && active.device_id !== revoke[1])) return route.fulfill({ status: 401 });
      const row = this.installations.get(revoke[1]!);
      if (!row || row.machine !== machineId) return route.fulfill({ status: 404 });
      row.revoked_at = "2026-10-05T14:00:00Z";
      return route.fulfill({ status: 204 });
    }
    const refusal = this.proofRefusals.get(machineId);
    if (refusal && refusal.count > 0 && route.request().headers()["dpop"]) {
      refusal.count -= 1;
      this.refusedProofs.push({ machine: machineId, path, reason: refusal.reason });
      this.observed();
      return this.unauthorizedFor(route, refusal.reason, refusal.retryable);
    }
    if (path === "/v1/usage" && method === "POST") {
      this.usagePosts.push({ machine: machineId, entries: (route.request().postDataJSON() as { entries: HubDouble["usagePosts"][number]["entries"] }).entries });
      this.observed();
      return route.fulfill({ json: { recorded: 1 } });
    }
    if (path === "/v1/launch/timings" && method === "POST") {
      this.launchTimings.push({ machine: machineId, body: route.request().postDataJSON() as Record<string, unknown> });
      this.observed();
      return route.fulfill({ json: { recorded: true } });
    }
    if (path === "/v1/machine") {
      this.machineProbes.set(machineId, (this.machineProbes.get(machineId) ?? 0) + 1);
      this.observed();
      const capabilities = ["session_index", "daemon_attach", "machine_events", "operator_pairing", ...(this.options.commands?.length ? ["supervisor_commands"] : []), ...(this.options.multiplex ? ["machine_multiplex_v2"] : [])];
      const defaultCli = this.options.launch?.[machineId]?.defaultCli;
      return route.fulfill({ json: { schema_version: 1, factory_machine: machineId, version: this.options.versions?.[machineId] ?? "journey-double", ...(this.options.installedVersions?.[machineId] ? { installed_version: this.options.installedVersions[machineId] } : {}), capabilities, ...(defaultCli ? { default_supervisor_cli: defaultCli } : {}) } });
    }
    if (path === "/v1/machine/restart" && method === "POST") {
      const scopes = this.scopesFor(machineId);
      this.hubRestarts.push({ machine: machineId, scopes });
      if (!scopes.includes("factory-manage")) return route.fulfill({ status: 403, json: { error: "scope_denied", required_scope: "factory:manage" } });
      // The restarted hub runs the binary installed on its machine.
      const installed = this.options.installedVersions?.[machineId];
      if (installed) this.options.versions = { ...this.options.versions, [machineId]: installed };
      return route.fulfill({ status: 202, json: { restarting: true } });
    }
    if (path === "/v1/auth/scopes" && method === "POST") {
      const add = (route.request().postDataJSON() as { add?: string[] }).add;
      const scopes = this.options.scopes?.[machineId] ?? SCOPES;
      // Session launch, and factory:operate as the fleet-operations brief's S2
      // allows it (cas-d382): one self-grantable scope per request, never
      // factory:manage.
      const grant = add?.length === 1 && ["session-launch", "factory-operate"].includes(add[0]!) ? add[0]! : undefined;
      if (!grant) return route.fulfill({ status: 400, json: { error: "invalid_scope" } });
      if (!["pane-input", "message-send", "pane-interrupt"].every((scope) => scopes.includes(scope))) return route.fulfill({ status: 403, json: { error: "scope_denied" } });
      this.setScopes(machineId, [...new Set([...scopes, grant])]);
      return route.fulfill({ json: { scopes: this.options.scopes![machineId] } });
    }
    if (path === "/v1/sessions" && method === "POST") return this.launch(route, machineId);
    // cas-55a4: End session, as hub/server.rs `end_session` answers it.
    const dismissing = /^\/v1\/sessions\/([^/]+)\/(dismiss|restore)$/.exec(path);
    if (dismissing && method === "POST") {
      if (!this.scopesFor(machineId).includes("session-read")) return route.fulfill({ status: 403 });
      const session = this.sessionsFor(machineId).find(row => row.name === decodeURIComponent(dismissing[1]!));
      if (!session) return route.fulfill({ status: 404 });
      if (!session.ended || session.started_at !== route.request().postDataJSON().started_at) return route.fulfill({ status: 409 });
      session.dismissed = dismissing[2] === "dismiss";
      return route.fulfill({ status: 204 });
    }
    const ending = /^\/v1\/sessions\/([^/]+)$/.exec(path);
    if (ending && method === "DELETE") {
      const session = decodeURIComponent(ending[1]!);
      const scopes = this.scopesFor(machineId);
      this.ends.push({ machine: machineId, session, scopes });
      if (!scopes.includes("factory-manage")) return route.fulfill({ status: 403, json: { error: "scope_denied", required_scope: "factory:manage" } });
      const sessions = this.machine(machineId).sessions;
      const index = sessions.findIndex((candidate) => candidate.name === session);
      if (index < 0) return route.fulfill({ status: 404 });
      const target = sessions[index]!;
      const birth = url.searchParams.get("started_at");
      if (target.worker_host || (birth !== null && birth !== target.started_at)) return route.fulfill({ status: 500, json: { error: "end_failed" } });
      const [row] = sessions.splice(index, 1);
      // Only a running daemon is ended; with none, end_session just cleans up its metadata (EndSessionOutcome).
      return fulfillWire(route, "EndSessionReceipt", { json: { session, outcome: row!.liveness === "live" && !row!.ended ? "ended" : "cleaned_stale" } });
    }
    if (path === "/v1/sessions") {
      this.tickBooting(machineId);
      const draw = (this.catalogDraws.get(machineId) ?? 0) + 1;
      this.catalogDraws.set(machineId, draw);
      const catalog = this.sessionsFor(machineId).map((session, index) => ({
        ...session,
        epic_id: session.epic_id ?? null,
        ws_port: session.ws_port === undefined && !session.ended && session.liveness === "live" ? 48100 + index : session.ws_port ?? null,
        dormant: session.dormant ?? false,
        standby: session.standby ?? false,
        dismissed: session.dismissed ?? false,
        mcp_reload_needed: session.mcp_reload_needed ?? false,
      }));
      const worker_hosts = catalog.filter(session => session.worker_host);
      const sessions = catalog.filter(session => !session.worker_host && !session.ended && session.liveness === "live" && session.ws_port !== null && session.supervisor.trim());
      const stopped_sessions = catalog.filter(session => !session.worker_host && (session.ended || session.liveness === "stale_metadata"));
      await fulfillWire(route, "SessionsResponse", { json: { schema_version: 1, freshness_threshold_secs: 30, sessions, stopped_sessions, ...(worker_hosts.length ? { worker_hosts } : {}) } });
      // Counted once the page has the answer, so a waiter that resumes on it
      // never races the response it is waiting for.
      this.catalogFetches.set(machineId, (this.catalogFetches.get(machineId) ?? 0) + 1);
      this.catalogDrawsAnswered.set(machineId, Math.max(draw, this.catalogDrawsAnswered.get(machineId) ?? 0));
      this.observed();
      return;
    }
    if (path === "/v1/launch/profiles") {
      const world = this.options.launch?.[machineId];
      const target = JSON.parse(url.searchParams.get("target") ?? "null") as { id?: string; path?: string } | null;
      return route.fulfill({ json: world?.targetProfiles?.[target?.id ?? target?.path ?? ""] ?? world?.profiles ?? {} });
    }
    if (path === "/v1/projects") {
      const world = this.options.launch?.[machineId];
      return route.fulfill({ json: { projects: world?.projects ?? [], browse_roots: world?.browse_roots ?? [] } });
    }
    if (path === "/v1/projects/browse") {
      const world = this.options.launch?.[machineId];
      const rootId = url.searchParams.get("root") ?? "";
      const root = world?.browse_roots?.find((candidate) => candidate.id === rootId);
      const listing = world?.browse?.[`${rootId}:${url.searchParams.get("path") ?? ""}`];
      if (!root || !listing) return route.fulfill({ status: 400 });
      return route.fulfill({ json: { root, path: listing.path, entries: listing.entries, truncated: listing.truncated ?? false } });
    }
    if (path === "/v1/auth/pairing/exchange" && method === "POST") {
      const body = route.request().postDataJSON() as Record<string, unknown>;
      this.exchanges.push(body);
      this.exchangeOrigins.push(url.origin);
      if (body.installation) return this.installationExchange(route, machineId, body);
      const requested = (body.requested_scopes as string[]) ?? [];
      return route.fulfill({
        status: 201,
        json: { device_id: "journey-device", credential_id: "journey-credential", credential: "journey-only", expires_at: "2099-01-01T00:00:00Z", scopes: requested },
      });
    }
    if (path === "/v1/auth/websocket-ticket") return route.fulfill({ json: { ticket: "journey-ticket" } });
    // Match real hub eligibility: a bounded media ref published in this thread,
    // or this session's own stored composer upload. Unknown ids never get tickets.
    const previewTicket = /^\/v1\/sessions\/([^/]+)\/artifacts\/([^/]+)\/ticket$/.exec(path);
    if (previewTicket && method === "POST") {
      const session = decodeURIComponent(previewTicket[1]!);
      const id = decodeURIComponent(previewTicket[2]!);
      this.previewTicketRequests.push(id);
      if (!this.scopesFor(machineId).includes("session-read")) return route.fulfill({ status: 403 });
      const upload = this.composerUploads.get(`${machineId}/${session}/${id}`);
      const replies = [...(this.live.get(session)?.replies ?? []),
        ...(this.options.history?.[session] ?? []).flatMap(page => page.replies)];
      const published = replies.flatMap(reply => (reply.attachments ?? []) as Array<{ artifact_id: string; mime: string; size_bytes: number }>)
        .find(ref => ref.artifact_id === id && !id.startsWith("art-local"));
      const mime = upload?.mime ?? published?.mime ?? "";
      const size = upload?.body.length ?? published?.size_bytes ?? 0;
      if (!this.sessionsFor(machineId).some(row => row.name === session)
          || !/^(image|video|audio)\/[a-zA-Z0-9.+-]+$|^application\/pdf$/.test(mime)
          || size <= 0 || size > 25 * 1024 * 1024) return route.fulfill({ status: 404 });
      const count = this.previewTicketRequests.filter((value) => value === id).length;
      const ticket = `fixture-${id}-${count}`;
      this.mediaTickets.set(ticket, { machine: machineId, session, id });
      return route.fulfill({ json: { ticket, expires_at: this.stamp(60_000) } });
    }
    const mediaContent = /^\/v1\/sessions\/([^/]+)\/artifacts\/([^/]+)\/content$/.exec(path);
    if (mediaContent && method === "GET") {
      const session = decodeURIComponent(mediaContent[1]!);
      const id = decodeURIComponent(mediaContent[2]!);
      const ticket = this.mediaTickets.get(url.searchParams.get("t") ?? "");
      if (!ticket || ticket.machine !== machineId || ticket.session !== session || ticket.id !== id) return route.fulfill({ status: 401 });
      const upload = this.composerUploads.get(`${machineId}/${session}/${id}`);
      if (!upload) return route.fulfill({ status: 404 });
      return route.fulfill({ contentType: upload.mime, body: upload.body, headers: { "cache-control": "private, no-store" } });
    }
    const artifactView = /^\/v1\/sessions\/[^/]+\/artifacts\/([^/]+)\/url$/.exec(path);
    if (artifactView) {
      const id = decodeURIComponent(artifactView[1]!);
      this.artifactRequests.push(id);
      if (id.startsWith("art-local")) return route.fulfill({ status: 409, json: { error: "artifact_not_in_cloud", status: "local" } });
      // cas-e503: Cloud down behind a reachable machine, and a machine that
      // never answers.
      if (id.startsWith("art-cloud-down")) return route.fulfill({ status: 502, json: { error: "cloud_failed", status: null } });
      if (id.startsWith("art-offline")) return route.abort("connectionrefused");
      return route.fulfill({ json: { artifact_id: id, cloud_artifact_id: `cloud-${id}`, url: `https://store.test/view/${encodeURIComponent(id)}?sig=journey`, expires_at: this.stamp(600_000), name: `${id}.pdf`, mime: "application/pdf", size_bytes: 1024 } });
    }
    // cas-3aff: a ticket for one HTML page, framed only by the asking origin.
    const pageTicket = /^\/v1\/sessions\/([^/]+)\/artifacts\/([^/]+)\/page$/.exec(path);
    if (pageTicket && method === "POST") {
      const ticket = `ticket-${this.pageTickets.size + 1}-${"x".repeat(32)}`;
      const page = decodeURIComponent(pageTicket[2]!);
      this.pageTickets.set(ticket, { session: decodeURIComponent(pageTicket[1]!), page, origin: route.request().headers()["origin"] ?? "" });
      return route.fulfill({ headers: { "cache-control": "no-store" }, json: { artifact_id: page, url: `/v1/pages/${ticket}/${encodeURIComponent(page)}`, expires_at: this.stamp(600_000), mime: "text/html" } });
    }
    const leased = /^\/v1\/sessions\/([^/]+)\/lease$/.exec(path);
    if (leased) {
      const session = decodeURIComponent(leased[1]!);
      const callerDeviceId = active?.device_id ?? "journey-device";
      const scopes = active?.scopes ?? this.scopesFor(machineId);
      // lease_status needs session:read and release_lease pane:input; either refusal is the hub's bare 401.
      const needed = method === "GET" ? "session-read" : method === "DELETE" ? "pane-input" : undefined;
      if (needed && !scopes.includes(needed)) return fulfillWire(route, "LeaseRefusal", { status: 401, json: { error: "unauthorized" } });
      if (method === "POST") {
        const force = (route.request().postDataJSON() as { force?: boolean } | null)?.force === true;
        if (!scopes.includes(force ? "hub-admin" : "pane-input")) {
          const status = force ? 401 : 403;
          this.leaseTakes.push({ machine: machineId, session, force, status });
          this.observed();
          const json = force ? { error: "unauthorized" } : { error: "scope_denied", required_scope: "pane:input", message: "This device was paired without terminal typing. Pair this device again with pane:input to type in the terminal." };
          return fulfillWire(route, "LeaseRefusal", { status, json });
        }
        const holder = this.activeLease(session);
        const heldElsewhere = holder && holder.id !== callerDeviceId;
        const status = heldElsewhere && !force ? 409 : 200;
        this.leaseTakes.push({ machine: machineId, session, force, status });
        this.observed();
        const gate = this.leaseTakeGates.get(session);
        if (gate) {
          this.leaseTakeGates.delete(session);
          gate.started();
          await gate.wait;
        }
        if (status === 409) return fulfillWire(route, "LeaseRefusal", { status, json: { error: "lease_unavailable" } });
        this.grantLease(session, callerDeviceId, active?.device_label ?? "Journey browser");
      } else if (method === "DELETE") {
        // Match the authenticated hub's idempotent cleanup contract, including
        // its empty 204 response; never release another device's control.
        if (this.leaseHolders.get(session)?.id === callerDeviceId) this.leaseHolders.delete(session);
        return route.fulfill({ status: 204, body: "" });
      } else if (method === "GET") {
        const gate = this.leaseReadGates.get(session);
        if (gate) {
          this.leaseReadGates.delete(session);
          gate.started();
          await gate.wait;
        }
      }
      return fulfillWire(route, "LeaseSummary", { json: this.leaseSummary(callerDeviceId, session) });
    }
    if (path.endsWith("/models") && method === "GET") {
      const session = decodeURIComponent(path.split("/")[3] ?? "");
      const catalog = modelCatalog(session, this.sessionsFor(machineId).find(row => row.name === session)?.harness);
      return catalog ? route.fulfill({ json: catalog }) : route.fulfill({ status: 404, json: { error: "no_model_list" } });
    }
    if (path.endsWith("/status")) {
      const session = decodeURIComponent(path.split("/")[3] ?? "");
      const fleet = this.options.fleet?.[session];
      if (fleet) return route.fulfill({ json: this.fleetStatus(fleet) });
      return route.fulfill({ json: { tasks_in_progress: [{ id: "task-journey", title: "Journey suite", status: "in_progress" }], tasks_ready: [], agents: [] } });
    }
    if (path.endsWith("/operations") && method === "POST") return this.operation(route, machineId, decodeURIComponent(path.split("/")[3] ?? ""));
    if (path === "/v1/operator/pairings" && method === "POST") return this.operatorPairing(route, machineId);
    if (path.endsWith("/write-grants") && method === "POST") return this.writeGrant(route, machineId, decodeURIComponent(path.split("/")[3] ?? ""));
    const secretRoute = /^\/v1\/sessions\/([^/]+)\/secrets\/(\d+)$/.exec(path);
    if (secretRoute && method === "POST") return this.answerSecret(route, machineId, decodeURIComponent(secretRoute[1]!), Number(secretRoute[2]));
    const theme = this.options.theme;
    const themeImage = /^\/v1\/theme\/image\/([a-f0-9]{16})$/.exec(path);
    if (theme && machineId === theme.machine && themeImage && method === "GET") {
      const image = theme.image(themeImage[1]!);
      return image ? route.fulfill({ contentType: "image/png", body: image }) : route.fulfill({ status: 404 });
    }
    if (theme && machineId === theme.machine && path === "/v1/theme/library/thumbnail" && method === "GET") {
      const picture = theme.picture(url.searchParams);
      return picture ? route.fulfill({ contentType: "image/jpeg", body: picture }) : route.fulfill({ status: 204 });
    }
    const sceneTicket = /^\/v1\/theme\/scene\/(.+)$/.exec(path);
    if (theme && machineId === theme.machine && sceneTicket && method === "POST") {
      const id = decodeURIComponent(sceneTicket[1]!);
      if (theme.scene(id) === undefined) return route.fulfill({ status: 404, json: {} });
      const ticket = `scene-${this.sceneTickets.size + 1}-${"x".repeat(32)}`;
      this.sceneTickets.set(ticket, { id, origin: route.request().headers()["origin"] ?? "" });
      return route.fulfill({ headers: { "cache-control": "no-store" }, json: { url: `/v1/scenes/${ticket}/${encodeURIComponent(id)}/wrapper`, expires_at: this.stamp(600_000) } });
    }
    if (theme && machineId === theme.machine && ["/v1/theme", "/v1/theme/revert", "/v1/theme/library"].includes(path)) {
      const { status, json } = theme.answer(method, path, route.request().postDataJSON());
      return route.fulfill({ status, json });
    }
    return route.fulfill({ json: {} });
  }

  private async installationExchange(route: Route, machine: string, body: Record<string, unknown>): Promise<void> {
    const proof = body.installation as { operation_id: string; credential: string; device_id: string | null; expected_generation: number; proof: string; previous_proof: string | null };
    const key = body.public_key_jwk as JsonWebKey;
    const order = ["machine-read", "session-read", "session-launch", "pane-read", "pane-input", "message-send", "pane-interrupt", "factory-operate", "factory-manage", "hub-admin"];
    const scopes = body.requested_scopes as string[];
    const transcript = ["cassy-installation-v1", machine, body.controller_origin, hash(String(body.token)), proof.operation_id, proof.device_id, proof.expected_generation, fingerprint(key), hash(proof.credential), order.filter((s) => scopes.includes(s)), body.device_label, body.operator_label];
    const previous = proof.device_id ? this.installations.get(proof.device_id) : [...this.installations.values()].find((d) => d.machine === machine && d.controller_origin === body.controller_origin && fingerprint(d.public_key_jwk) === fingerprint(key) && !d.revoked_at);
    if (!await verifyInstallation(key, proof.proof, transcript) || (previous && (previous.machine !== machine || previous.controller_origin !== body.controller_origin || previous.revoked_at || (fingerprint(previous.public_key_jwk) !== fingerprint(key) && !await verifyInstallation(previous.public_key_jwk, proof.previous_proof ?? "", transcript))))) return route.fulfill({ status: 401 });
    if ((previous?.credential_generation ?? 0) !== proof.expected_generation) return route.fulfill({ status: 409 });
    const id = previous?.device_id ?? `installation-${this.installations.size + 1}`;
    const generation = (this.installationHighwater.get(id) ?? previous?.credential_generation ?? 0) + 1;
    this.installationHighwater.set(id, generation);
    const candidate: InstallationRow = { machine, device_id: id, credential_id: `generation-${generation}`, credential_generation: generation, credential: proof.credential, scopes, device_label: String(body.device_label), operator_label: String(body.operator_label), controller_origin: String(body.controller_origin), public_key_jwk: key, revoked_at: null };
    this.installationSecrets.add(candidate.credential);
    this.installationOperations.set(proof.operation_id, { candidate, prior: previous && { ...previous }, phase: "prepared" });
    return route.fulfill({ status: 201, json: { ...candidate, expires_at: "2099-01-01T00:00:00Z", account_enrollment: { state: "unenrolled" } } });
  }

  private async installationAction(route: Route, machine: string, commit: boolean): Promise<void> {
    const body = route.request().postDataJSON() as { operation_id: string; controller_origin: string; public_key_jwk: JsonWebKey; pairing_token_hash: string; proof: string };
    const operation = this.installationOperations.get(body.operation_id);
    if (!await verifyInstallation(body.public_key_jwk, body.proof, [`cassy-installation-${commit ? "commit" : "abort"}-v1`, machine, body.controller_origin, body.operation_id, body.pairing_token_hash])) return route.fulfill({ status: 401 });
    if (!operation) return route.fulfill({ status: commit ? 409 : 204 });
    const { candidate, prior } = operation;
    if (candidate.machine !== machine || candidate.controller_origin !== body.controller_origin || fingerprint(candidate.public_key_jwk) !== fingerprint(body.public_key_jwk)) return route.fulfill({ status: 401 });
    const active = this.installations.get(candidate.device_id);
    if (commit) {
      if (operation.phase === "aborted" || (active?.credential_id !== prior?.credential_id && active?.credential_id !== candidate.credential_id)) return route.fulfill({ status: 409 });
      this.installations.set(candidate.device_id, { ...candidate }); operation.phase = "committed";
    } else if (operation.phase !== "aborted") {
      if (operation.phase === "committed") {
        if (active?.credential_id !== candidate.credential_id || active.revoked_at) return route.fulfill({ status: 409 });
        if (prior) this.installations.set(candidate.device_id, prior); else this.installations.delete(candidate.device_id);
      }
      operation.phase = "aborted";
    }
    return route.fulfill({ status: 204 });
  }

  /**
   * POST /v1/sessions as cas-cli hub/server.rs answers it: 403 scope_denied
   * without session-launch; attached for a project that is already running;
   * a refusal the world names; else 202 with a fresh name, and the session is
   * listed once it has booted.
   */
  private async launch(route: Route, machineId: string): Promise<void> {
    const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
    const scopes = this.scopesFor(machineId);
    this.launches.push({ machine: machineId, body, scopes });
    if (!scopes.includes("session-launch")) return route.fulfill({ status: 403, json: { error: "scope_denied", required_scope: "session:launch" } });
    const world = this.options.launch?.[machineId];
    if (!world) return route.fulfill({ status: 404 });
    const target = (body.target ?? {}) as Record<string, unknown>;
    const key = target.kind === "project" ? String(target.id) : String(target.path);
    const refusal = world.refuse?.[key];
    if (refusal) return route.fulfill({ status: refusal.status, json: { error: refusal.error, detail: refusal.detail } });
    const known = world.projects.find((project) => target.kind === "project" && project.id === target.id);
    if (known?.running_session) return route.fulfill({ status: 200, json: { session: known.running_session, attached: true } });
    // hub/server.rs selected_profile: unknown → 400 invalid_profile, logged out → 422 not_logged_in
    // unless the ready gateway carries the supervisor (journeys offer it only for supported ones).
    const cliProfiles = world.profiles?.[String(body.supervisor_cli)]?.profiles ?? [];
    let profile: string | undefined;
    if (typeof body.profile === "string") {
      const row = cliProfiles.find((candidate) => candidate.name === body.profile);
      if (!row) return route.fulfill({ status: 400, json: { error: "invalid_profile", detail: "selected profile is unavailable for this CLI" } });
      if (!row.logged_in && body.routing !== "gateway") return route.fulfill({ status: 422, json: { error: "not_logged_in", detail: "selected profile is unavailable for this CLI" } });
      profile = row.name;
    } else profile = cliProfiles.find((candidate) => candidate.is_default)?.name ?? "main";
    const name = world.names.shift();
    if (!name) return route.fulfill({ status: 500, json: { error: "launch_failed", detail: "journey: no session names left" } });
    const projectDir = known?.path ?? `${world.browse_roots?.find((root) => root.id === target.root_id)?.path ?? "/projects"}/${String(target.path)}`;
    const session: Session = { name, supervisor: name, project_dir: projectDir, workers: [], liveness: "live" };
    if (known) known.running_session = name;
    this.booting.set(name, { machine: machineId, session, polls: world.bootPolls ?? 2 });
    return route.fulfill({ status: 202, json: { session: name, attached: false, placement: "systemd_user_scope", profile } });
  }

  /** A booting session is listed after its polls run out, as its daemon comes up. */
  private tickBooting(machineId: string): void {
    for (const [name, entry] of this.booting) {
      if (entry.machine !== machineId) continue;
      entry.polls -= 1;
      if (entry.polls > 0) continue;
      this.booting.delete(name);
      this.machine(machineId).sessions.push(entry.session);
    }
  }

  private async relay(route: Route): Promise<void> {
    const url = new URL(route.request().url());
    const relay = this.options.relay;
    if (!relay) return route.fulfill({ status: 503, json: { error: "relay not configured for this journey" } });
    const body = (route.request().postDataJSON() ?? {}) as Record<string, unknown>;
    // A request keeps the deadline it was created with while it is polled; only
    // a new request gets a fresh one. A deadline moving on every poll reads as
    // a new pairing step to the page and resets its view (cas-fa56).
    if (url.pathname.endsWith("/requests")) this.relayExpiresAt = this.stamp(600_000);
    const expiresAt = this.relayExpiresAt ?? this.stamp(600_000);
    if (url.pathname.endsWith("/requests")) {
      this.requestedScopes = (body.requested_scopes as string[]) ?? [];
      return route.fulfill({
        status: 201,
        json: {
          wire_version: 1, expires_in: 600, controller_origin: body.controller_origin, user_code: "KQ7M-4XTR",
          requested_scopes: body.requested_scopes, expires_at: expiresAt, pairing_request_id: "journey-request",
          poll_secret: "journey-secret", interval: 0.2,
        },
      });
    }
    if (url.pathname.endsWith("/requests/poll")) {
      if (!this.relayHeld) this.polls += 1;
      this.observed();
      if (this.relayHeld || this.polls < relay.claimAfter) return route.fulfill({ status: 202, json: { wire_version: 1, status: "authorization_pending", interval: 0.2, expires_at: expiresAt } });
      if (this.polls < relay.authorizeAfter) return route.fulfill({ status: 202, json: { wire_version: 1, status: "machine_claimed", interval: 0.2, expires_at: expiresAt } });
      const machine = this.machine(relay.machine);
      const origin = new URL(route.request().headers()["origin"] ?? route.request().frame().url()).origin;
      return route.fulfill({
        status: 200,
        json: {
          wire_version: 1, status: "authorized", delivery_id: "journey-delivery",
          invitation: {
            controller_origin: origin, hub_url: `https://${machine.id}.test`, scopes: this.requestedScopes,
            token: "journey-invitation", hub_id: machine.id, machine_label: machine.label, expires_at: expiresAt,
          },
        },
      });
    }
    if (url.pathname.endsWith("/requests/acknowledge")) return route.fulfill({ status: 204 });
    return route.fulfill({ status: 404, json: { error: "unknown relay path" } });
  }

  private unauthorizedFor(route: Route, reason: string, retryable: boolean): Promise<void> {
    return fulfillWire(route, "LeaseRefusal", {
      status: 401,
      headers: { "www-authenticate": `DPoP error="${retryable ? "invalid_dpop_proof" : "invalid_token"}", error_description="${reason}"` },
      json: { error: "unauthorized", reason, retryable, server_time: Math.floor(this.now() / 1000) },
    });
  }

  private socket(ws: WebSocketRoute): void {
    const session = decodeURIComponent(new URL(ws.url()).pathname.split("/")[3] ?? "");
    const machineId = this.machineIdFor(new URL(ws.url()));
    if (this.held.has(session) || !this.reachable(machineId)) { void ws.close({ code: 1011, reason: "journey: still offline" }); return; }
    this.legacySocketOpens.set(session, (this.legacySocketOpens.get(session) ?? 0) + 1);
    this.sockets.set(session, ws);
    this.observed();
    let bucket = this.sessionSocketsByMachine.get(machineId);
    if (!bucket) this.sessionSocketsByMachine.set(machineId, (bucket = new Set()));
    bucket.add(ws);
    // A socket open when its machine went down is half-open: nothing it
    // carries arrives, even after the machine is reachable again.
    const pages = [...(this.options.history?.[session] ?? [])];
    ws.onMessage((data) => {
      if (this.stalledSockets.has(ws) || !this.reachable(machineId)) { this.stalledSockets.add(ws); return; }
      // The real hub stops reading a legacy socket once it refused a send on
      // it (hub/server.rs `proxy_socket` breaks out of its loop): anything the
      // page wrote after the refused message is never read (cas-2036).
      if (this.unreadLegacySockets.has(ws)) return;
      const message = JSON.parse(String(data)) as Record<string, Record<string, unknown>>;
      const refused = this.refuseWithoutUpstream(session, message);
      if (refused !== undefined) {
        this.unreadLegacySockets.add(ws);
        // The real hub's legacy socket: the refusal, then a close (cas-0653).
        const refuse = () => {
          ws.send(JSON.stringify({ error: "upstream_unavailable", retryable: true, message: UPSTREAM_UNAVAILABLE_MESSAGE, client_ref: refused }));
          this.deliveredRefusals.push(refused);
          void ws.close({ code: 1011, reason: "journey: session daemon link is reconnecting" });
        };
        const delay = this.upstreamRefusalDelays.get(session);
        if (delay) this.delay(refuse, delay); else refuse();
        return;
      }
      this.handleSessionFrame(machineId, session, ws, message, pages);
    });
    const welcome = () => sendSessionFrame(ws, this.welcomeFor(session));
    this.welcomeWhenReady(session, welcome);
    this.attaches.push(session);
    this.observed();
  }

  private welcomeFor(session: string): Record<string, unknown> {
    return {
      Welcome: {
        session_name: session,
        state: {
          focused_pane: "supervisor",
          panes: [{ id: "supervisor", kind: "Supervisor", title: session, focused: true, exited: false, input_bytes_received: 0, input_bytes_written: 0 }],
          epic_id: null, epic_title: null, cols: 100, rows: 28,
        },
        scrollback: null,
        protocol_version: 3,
        ...(this.options.commands?.includes(session) ? { supervisor_commands: commandList(this.options.machines.flatMap(machine => machine.sessions).find(row => row.name === session)?.harness) } : {}),
        capabilities: ["conversation_history", "paged_scrollback", ...(this.options.commands?.includes(session) ? ["supervisor_commands"] : []), ...(this.options.work?.[session] ? ["work_events", ...(this.options.work[session]!.live === false ? [] : ["work_events_live"])] : [])],
        // cas-f285: the pane's rows are paged, not replayed as bytes.
        pane_bootstrap: [{ pane_id: "supervisor", epoch: this.options.panes?.[session]?.epoch ?? PANE_EPOCH, cols: 100, rows: 28, scrollback_start_row: 0, scrollback_end_row: this.options.panes?.[session]?.announcedEndRow ?? (this.options.panes?.[session]?.rows ?? PANE_ROWS).length }],
      },
    };
  }

  /** The daemon announces the session again, as on a reattach to a restarted daemon. */
  announce(session: string): void { this.send(session, this.welcomeFor(session)); }

  /**
   * The real hub's machine socket (protocol v2, cas-cli hub/server.rs): a
   * `{proto:2}` handshake, `events` and `pty:<session>` subscriptions, frames
   * wrapped as `{channel, message}`, and health ping/pong.
   */
  private machineSocket(ws: WebSocketRoute): void {
    const machineId = this.machineIdFor(new URL(ws.url()));
    if (!this.reachable(machineId)) { void ws.close({ code: 1011, reason: "journey: unreachable" }); return; }
    this.machineSocketOpens.set(machineId, (this.machineSocketOpens.get(machineId) ?? 0) + 1);
    this.observed();
    let bucket = this.machineSockets.get(machineId);
    if (!bucket) this.machineSockets.set(machineId, (bucket = new Set()));
    bucket.add(ws);
    const subscribed = new Set<string>();
    const channel = (session: string): WebSocketRoute => ({
      send: (text: string) => { if (!this.stalledSockets.has(ws)) ws.send(JSON.stringify({ channel: `pty:${session}`, message: JSON.parse(text) })); },
      close: () => { subscribed.delete(session); ws.send(JSON.stringify({ channel: `pty:${session}`, closed: true })); },
    }) as unknown as WebSocketRoute;
    ws.onMessage((data) => {
      if (this.stalledSockets.has(ws) || !this.reachable(machineId)) { this.stalledSockets.add(ws); return; }
      const frame = JSON.parse(String(data)) as Record<string, any>;
      if (frame.proto === 2) { ws.send(JSON.stringify({ proto: 2 })); return; }
      if (frame.channel === "health" && typeof frame.ping === "number") {
        this.pongs.set(machineId, (this.pongs.get(machineId) ?? 0) + 1);
        this.observed();
        const reply = () => ws.send(JSON.stringify({ channel: "health", pong: frame.ping }));
        if (this.healthPongDelayMs > 0) this.delay(reply, this.healthPongDelayMs);
        else reply();
        return;
      }
      if (frame.channel === "events") return;
      if (typeof frame.channel !== "string" || !frame.channel.startsWith("pty:")) return;
      const session = frame.channel.slice(4);
      if (frame.subscribe) {
        if (subscribed.has(session)) return;
        subscribed.add(session);
        // The session's frames go to this socket from now on, as the hub's
        // per-session viewer does.
        this.sockets.set(session, channel(session));
        const welcome = () => sendSessionFrame(channel(session), this.welcomeFor(session));
        this.welcomeWhenReady(session, welcome);
        this.attaches.push(session);
        this.observed();
        return;
      }
      if (!frame.message) return;
      const refused = this.refuseWithoutUpstream(session, frame.message as Record<string, Record<string, unknown>>);
      if (refused !== undefined) {
        // The real hub's machine channel: the refusal, then the session's
        // stream closes so a new subscribe restarts the upstream (cas-0653).
        ws.send(JSON.stringify({ channel: `pty:${session}`, error: { code: "upstream_unavailable", retryable: true, message: UPSTREAM_UNAVAILABLE_MESSAGE, client_ref: refused } }));
        this.deliveredRefusals.push(refused);
        subscribed.delete(session);
        ws.send(JSON.stringify({ channel: `pty:${session}`, closed: true }));
        return;
      }
      this.handleSessionFrame(machineId, session, channel(session), frame.message as Record<string, Record<string, unknown>>, [...(this.options.history?.[session] ?? [])]);
    });
  }

  private handleSessionFrame(machineId: string, session: string, ws: WebSocketRoute, message: Record<string, Record<string, unknown>>, pages: HistoryPage[]): void {
    const kind = typeof message === "string" ? message : Object.keys(message)[0] ?? "";
    this.frames.push({ machine: machineId, session, kind, body: typeof message === "string" ? message : message[kind] });
    this.observed();
    if (message.OperatorReplyPersisted || message.OperatorNoticePersisted) {
      const noticeReceipt = Boolean(message.OperatorNoticePersisted);
      const id = Number((message.OperatorNoticePersisted ?? message.OperatorReplyPersisted)!.notification_id);
      if (!noticeReceipt) this.persistedReplies.push({ session, notification_id: id });
      if (this.pendingReplies.has(session)) {
        this.pendingReplies.set(session, this.pendingReplies.get(session)!.filter(reply => reply.notification_id !== id || Boolean(reply.notice) !== noticeReceipt));
        this.pendingReplyFlights.get(session)?.delete(id);
        this.forwardPendingReplies(session, ws);
      }
    }
    if (message.SupervisorCommand) {
      // The daemon's side of /standby: once the supervisor has run it, the session is parked and the catalog says so.
      const request = message.SupervisorCommand as { client_ref: string; command: string; confirmed?: boolean; model?: { id?: string; effort?: string; speed?: string } };
      const row = this.sessionsFor(machineId).find((candidate) => candidate.name === session);
      if (request.command === "model" && request.model) {
        sendSessionFrame(ws, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "model", ...modelReceipt(row?.harness, request.model), output: "", interactive: false } } });
      }
      if (request.command === "standby" && request.confirmed && row) {
        row.standby = true;
        sendSessionFrame(ws, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "standby", phase: "observed", detail: "Standby", output: "", interactive: false } } });
      }
    }
    if (message.SendMessage) {
      const m = message.SendMessage;
      // The supervisor's prompt hook: the operator's first message brings a standby session back.
      const parked = this.sessionsFor(machineId).find((candidate) => candidate.name === session);
      if (parked?.standby) parked.standby = false;
      this.sends.push({
        machine: machineId, session, client_ref: String(m.client_ref), target: String(m.target), text: String(m.text),
        ...(typeof m.in_reply_to === "number" ? { in_reply_to: m.in_reply_to } : {}),
      });
      this.waiters.splice(0).forEach((wake) => wake());
    }
    if (message.ScrollbackRequest) {
      // The daemon's bounded page of rendered rows (ws_client.rs ScrollbackRequest).
      const request = message.ScrollbackRequest as { pane_id: string; generation: number; start_row: number; count: number };
      const pane = this.options.panes?.[session];
      const rows = (pane?.rows ?? PANE_ROWS).slice(request.start_row, request.start_row + Math.min(request.count, 200))
        .map((text, index) => ({ screen_row: request.start_row + index, text, style_runs: [{ text, fg: [0, 0, 0], bg: [0, 0, 0], flags: 0 }] }));
      if (!pane?.silent) ws.send(JSON.stringify(request.generation === (pane?.epoch ?? PANE_EPOCH) && request.pane_id === "supervisor"
        ? { ScrollbackPage: { pane_id: request.pane_id, generation: request.generation, start_row: request.start_row, next_row: rows.length > 0 ? request.start_row + rows.length : null, rows } }
        : { Error: { message: `scrollback generation expired for pane '${request.pane_id}'` } }));
    }
    const work = this.options.work?.[session];
    if (message.WorkEventsRequest && work) {
      // ws_client.rs WorkEventsRequest: the newest `limit` before the opaque cursor, oldest first.
      const request = message.WorkEventsRequest as { request_id: string; before?: string; limit?: number; agent?: string };
      const stream = work.events.filter((event) => request.agent === undefined
        ? event.kind === "task" || event.agent === undefined || event.agent === work.supervisor
        : event.agent === request.agent);
      const end = request.before === undefined ? stream.length : Number(request.before.replace(/^cursor-/, ""));
      const start = Math.max(0, end - Math.min(100, request.limit || 100));
      ws.send(JSON.stringify({ WorkEvents: { request_id: request.request_id, schema_version: 1, events: stream.slice(start, end), has_earlier: start > 0, ...(start > 0 ? { next_before: `cursor-${start}` } : {}) } }));
    }
    if (message.WorkEventDetailRequest && work) {
      const request = message.WorkEventDetailRequest as { request_id: string; event_id: string };
      const detail = work.details?.[request.event_id];
      ws.send(JSON.stringify({ WorkEventDetail: { request_id: request.request_id, event_id: request.event_id, ...(detail === undefined ? {} : { detail }), truncated: false } }));
    }
    if (message.ConversationHistoryRequest) {
      const request = message.ConversationHistoryRequest;
      this.historyRequests.push({ session, ...request });
      if (this.pausedHistory.has(session)) return;
      const page = request.before === undefined ? pages[0] : pages.find((p, i) => i > 0 && pages[i - 1].next_before === request.before);
      let reply: HistoryPage = page ?? { messages: [], replies: [], has_earlier: false };
      const live = this.live.get(session);
      if (request.before === undefined && live) {
        reply = { ...reply, messages: [...reply.messages, ...live.messages], replies: [...reply.replies, ...live.replies] };
      }
      ws.send(JSON.stringify({ ConversationHistory: { request_id: request.request_id, ...reply } }));
      if (request.before === undefined && this.pendingReplies.has(session)) {
        this.pendingReplyFlights.delete(session);
        this.forwardPendingReplies(session, ws);
      }
    }
  }
}

/** Stub the Web Speech API the composer's voice input uses (src/speech-input.ts). */
export async function installSpeechStub(page: Page): Promise<void> {
  await page.addInitScript(() => {
    type Handler = ((event: unknown) => void) | null;
    class JourneyRecognition {
      continuous = false;
      interimResults = false;
      lang = "en-US";
      onresult: Handler = null;
      onerror: Handler = null;
      onend: Handler = null;
      onstart: Handler = null;
      start() {
        (window as unknown as { __journeySpeech: JourneyRecognition }).__journeySpeech = this;
        this.onstart?.({});
      }
      stop() { this.onend?.({}); }
      abort() { this.onend?.({}); }
    }
    (window as unknown as Record<string, unknown>).SpeechRecognition = undefined;
    (window as unknown as Record<string, unknown>).webkitSpeechRecognition = JourneyRecognition;
  });
}

/** Speak into the stubbed recognizer: one final result, then end. */
export async function speak(page: Page, transcript: string): Promise<void> {
  await page.evaluate((text) => {
    const rec = (window as unknown as { __journeySpeech?: { onresult: ((e: unknown) => void) | null; onend: ((e: unknown) => void) | null } }).__journeySpeech;
    if (!rec) throw new Error("speech stub: recognition was never started");
    const alternative = { transcript: text, confidence: 0.94 };
    const result = Object.assign([alternative], { isFinal: true });
    const results = Object.assign([result], { item: (i: number) => [result][i] });
    rec.onresult?.({ resultIndex: 0, results });
    rec.onend?.({});
  }, transcript);
}
