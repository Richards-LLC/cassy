export type Scope =
  | "machine-read"
  | "session-read"
  | "pane-read"
  | "pane-input"
  | "message-send"
  | "pane-interrupt"
  | "session-launch"
  | "factory-operate"
  | "factory-manage"
  | "hub-admin";

export interface StoredMachine {
  credentialGeneration?: number;
  accountEnrollment?: import("./installation-access").AccountEnrollment;
  id: string;
  label: string;
  baseUrl: string;
  deviceId: string;
  credentialId: string;
  credential: string;
  expiresAt: string;
  scopes: Scope[];
  publicKey: JsonWebKey;
  privateKey: CryptoKey;
}

export interface PairingInstallIdentity {
  machineId: string;
  credentialId: string;
  generation: number;
}

export interface SessionEndOutcome {
  at: string;
  reason: string;
  workers_stopped: string[];
  orphans: string[];
  unverified?: string[];
}

export interface SessionUsage {
  /** Where the windows were read, in the words the card prints after "from". */
  source: string;
  windows: import("./accounts-model").AccountWindow[];
  read_at?: string;
  /** Why there are no windows, when the reader knows. */
  reason?: string;
}

export interface HubSession {
  /** A worker-only daemon carries its remote supervisor's identity. */
  worker_host?: { machine: string; session: string; name: string };
  ended?: SessionEndOutcome;
  /** Hub-persisted dismissal for this session generation, shared by paired devices. */
  dismissed?: boolean;
  name: string;
  project_dir?: string;
  supervisor: string;
  workers: string[];
  epic_id?: string;
  ws_port?: number;
  liveness: "live" | "stale_metadata" | "missing_endpoint";
  /** Metadata survived after its registered supervisor stopped being live. */
  dormant?: boolean;
  /** The supervisor finished its wrap-up, stopped its workers and went quiet (cas-94a0). */
  standby?: boolean;
  /** Browser-only retention of a destination with an in-flight message. */
  unreachable?: boolean;
  /** Browser-only: listed from a catalog past its freshness while the machine
   * can't send a fresh one, as last known (cas-6c7a). */
  stale?: boolean;
  /** When the session last did anything: its newest queue row (cas-55a4). */
  last_activity_at?: string;
  /** Who that row was between, e.g. "supervisor → worker-1"; never its content. */
  last_activity?: string;
  /** When the session started; ranks Most recent when no session of a project has activity (cas-6acf). */
  started_at?: string;
  /** The project's Cassy Cloud identity (cas-eaa3), so the app switcher opens Explorer on it. */
  cloud_project_id?: string;
  /** Additive session-read metadata; omitted by older hubs. */
  harness?: "claude" | "codex" | "grok" | "agy" | "opencode";
  /** The supervisor's model and effort (cas-2dcc); older hubs omit them. */
  model?: string;
  effort?: string;
  account_email?: string;
  /** `gateway` when the supervisor's model traffic goes through the home gateway (cas-8604); omitted when direct and by older hubs. */
  supervisor_route?: "gateway";
  /** The supervisor's account and its usage windows as Cassy last read them; older hubs omit both. */
  account?: string;
  usage?: SessionUsage;
  project?: string;
  /** The project's human name (cas-6f79): its configured display name, else its
   * folder; never the canonical id. Older hubs omit it. */
  project_name?: string;
  machine_online?: boolean;
  /** This supervisor's observed MCP binary, never the hub's running version. */
  mcp_version?: string;
  /** When that MCP process started: the moment its build loaded (cas-8c4f). */
  mcp_loaded_at?: string;
  /** The Cassy binary installed on this supervisor's machine. */
  installed_version?: string;
  /** When that binary was put in place: the start of an update's settling window (cas-b01a). */
  installed_at?: string;
  mcp_reload_needed?: boolean;
  supervisor_build?: SupervisorBuildBadge;
  /** The project crown as this session's machine last saw it; older hubs omit it. */
  crown?: ProjectCrown;
}

/** Which supervisor leads a project. An unrenewed crown passes on at `passes_at`. */
export interface ProjectCrown {
  holder: string;
  machine: string;
  renewed_at: string;
  passes_at: string;
  /** The holder is this session's own supervisor. */
  held_by_session: boolean;
}

export interface SupervisorBuildBadge {
  state: "current" | "restart_needed" | "unverified" | "updating";
  version?: string;
}

export interface PaneInfo {
  id: string;
  kind: "Worker" | "Supervisor" | "Director" | "Shell";
  focused: boolean;
  title: string;
  exited: boolean;
}

export interface SessionState {
  focused_pane?: string;
  panes: PaneInfo[];
  epic_id?: string;
  epic_title?: string;
  cols: number;
  rows: number;
}

export type OperatorTurnKind = "answer" | "status" | "receipt" | "ask" | "blocker" | "secret" | "progress";

export interface ArtifactRef {
  artifact_id: string;
  name: string;
  mime: string;
  size_bytes: number;
  sha256: string;
}

/** Supervisor turn routed to this paired Commander device. */
export interface OperatorReply {
  /** Task named by this explicit operator request; notification_id is its request ID. */
  task_id?: string;
  /** Local application receipt, never shared operator-read state. */
  device_persisted?: boolean;
  /** cas-97d58 F05: storing this reply on this device failed (not just pending). */
  device_store_failed?: boolean;
  notification_id: number;
  reply_to: number | null;
  answered_ids?: number[];
  message: string;
  summary: string;
  device_id: string;
  operator_label?: string;
  kind?: OperatorTurnKind;
  attachments?: ArtifactRef[];
  /** Quick-reply choices for an `ask`. Not yet in OperatorReplyPayload
   * (protocol.rs); consumed when a payload carries it, else the defaults. */
  options?: string[];
  /**
   * Set when the row is a daemon notice about the session's plumbing, not a
   * supervisor turn (cas-e829): it belongs in attention, never the thread.
   */
  notice?: OperatorNotice | null;
  /**
   * The session of the turn `reply_to` answers, when it is another session's
   * (cas-e829). The reply belongs to this thread and only quotes that one.
   */
  reply_to_session?: string | null;
}

/** protocol.rs OperatorNotice (cas-e829). */
export interface OperatorNotice {
  /** The queue source that raised it, e.g. "relay-watchdog". */
  source: string;
  /** The queue row it is about (the unseen relay), when it is about one. */
  subject?: number;
  /** The problem it reports is over. */
  resolved?: boolean;
}

/** protocol.rs DaemonMessage::OperatorNoticeResolved (cas-e829). */
export interface OperatorNoticeResolved {
  notification_id: number;
  subject?: number;
}

/** Durable operator message projected by the daemon's history page. */
export interface ConversationHistoryMessage {
  notification_id: number;
  /** Original send identity, so history can settle a send whose live ACK was lost. */
  client_ref?: string | null;
  target: string;
  text: string;
  /** acknowledged = durable queue acceptance; delivered = actual supervisor transport proof. */
  state: "sending" | "acknowledged" | "delivered" | "replied";
  /** Why an acknowledged turn is held on the machine, e.g. behind the
   * operator's own unsent pane draft (cas-062b). Absent on older daemons. */
  pane_hold?: string;
  stamped: boolean;
  reply_to?: number;
  device_id: string;
  operator_label?: string;
  session?: string;
  at: string;
}

/** Durable supervisor reply with its queue timestamp for ordered hydration. */
export interface ConversationHistoryReply extends OperatorReply {
  session?: string;
  at: string;
}

export interface ConversationHistoryPage {
  /** Complete open decisions, independent of the tail cursor. Absent on older daemons/pages. */
  open_attention?: ConversationHistoryReply[];
  request_id: string;
  messages: ConversationHistoryMessage[];
  replies: ConversationHistoryReply[];
  has_earlier: boolean;
  next_before?: number;
  /** Other sessions' recent turns, with the newest page only (cas-55a4). Not this session's thread. */
  earlier_messages?: ConversationHistoryMessage[];
  earlier_replies?: ConversationHistoryReply[];
}

/** Durable acknowledgment for a Commander SendMessage submission. */
export interface MessageQueued {
  client_ref: string | null;
  notification_id: number;
  target: string;
  stamped: boolean;
  device_label?: string;
  operator_label?: string;
}

export type SessionPhase = "planning" | "editing" | "testing" | "building" | "blocked" | "reviewing" | "idle";

export interface SessionCardSummary {
  title: string;
  description: string;
  phase: SessionPhase;
  blocked_on?: string;
  generated_at: string;
}

export interface LeaseState {
  controller_device_id?: string;
  controller_label?: string;
  expires_at?: string;
  held_by_me: boolean;
  local_preempted?: boolean;
}

export interface AttentionItem {
  id: string;
  machineId: string;
  machineLabel: string;
  session?: string;
  kind: string;
  message: string;
  headline?: string;
  detail?: string;
  cause?: string;
  severity?: "critical" | "warning" | "info" | "incident" | "notice";
  action?: "repair" | "view_pane" | "retry" | "open_pr" | "none";
  ticketId?: string;
  payload?: unknown;
  fingerprint?: string;
  enrichmentPending?: boolean;
  enrichedAt?: string;
  createdAt: string;
  /** Set when repeats collapse into this entry: when it was first seen. */
  firstSeenAt?: string;
  /** Occurrences collapsed into this entry; absent means one. */
  repeatCount?: number;
  seenAt?: string;
  acknowledgedAt?: string;
}
