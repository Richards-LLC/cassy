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
  source: string;
  windows: import("./accounts-model").AccountWindow[];
  read_at?: string;
  reason?: string;
}

export interface HubSession {
  worker_host?: { machine: string; session: string; name: string };
  ended?: SessionEndOutcome;
  dismissed?: boolean;
  name: string;
  project_dir?: string;
  supervisor: string;
  workers: string[];
  epic_id?: string;
  ws_port?: number;
  liveness: "live" | "stale_metadata" | "missing_endpoint";
  dormant?: boolean;
  standby?: boolean;
  unreachable?: boolean;
  stale?: boolean;
  last_activity_at?: string;
  last_activity?: string;
  started_at?: string;
  database_id?: string;
  notification_head?: number;
  feed_project_id?: string;
  cloud_project_id?: string;
  /** Additive session-read metadata; omitted by older hubs. */
  harness?: "claude" | "codex" | "grok" | "agy" | "opencode";
  model?: string;
  effort?: string;
  account_email?: string;
  supervisor_route?: "gateway";
  account?: string;
  usage?: SessionUsage;
  project?: string;
  project_name?: string;
  machine_online?: boolean;
  /** This supervisor's observed MCP binary, never the hub's running version. */
  mcp_version?: string;
  mcp_loaded_at?: string;
  installed_version?: string;
  installed_at?: string;
  mcp_reload_needed?: boolean;
  supervisor_build?: SupervisorBuildBadge;
  /** The project crown as this session's machine last saw it; older hubs omit it. */
  crown?: ProjectCrown;
}

export interface ProjectCrown {
  holder: string;
  machine: string;
  renewed_at: string;
  passes_at: string;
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
  queued_reload_reason?: string;
  queued_reload_requires_restart?: boolean;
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

export interface OperatorReply {
  task_id?: string;
  device_persisted?: boolean;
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
  options?: string[];
  notice?: OperatorNotice | null;
  /**
   * The session of the turn `reply_to` answers, when it is another session's.
   * The reply belongs to this thread and only quotes that one.
   */
  reply_to_session?: string | null;
}

export interface OperatorNotice {
  source: string;
  subject?: number;
  resolved?: boolean;
}

export interface OperatorNoticeResolved {
  notification_id: number;
  subject?: number;
}

export interface ConversationHistoryMessage {
  notification_id: number;
  client_ref?: string | null;
  target: string;
  text: string;
  /** acknowledged = durable queue acceptance; delivered = actual supervisor transport proof. */
  state: "sending" | "acknowledged" | "delivered" | "replied";
  pane_hold?: string;
  stamped: boolean;
  reply_to?: number;
  device_id: string;
  operator_label?: string;
  session?: string;
  at: string;
}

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
  earlier_messages?: ConversationHistoryMessage[];
  earlier_replies?: ConversationHistoryReply[];
}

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
  firstSeenAt?: string;
  repeatCount?: number;
  seenAt?: string;
  acknowledgedAt?: string;
}
