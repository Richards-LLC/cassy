import type { CauseEvidence } from "./connection-diagnostics";
export type ConnectionStage = "idle" | "resolving" | "dialing" | "auth" | "attaching" | "live";
export type ConnectionPhase = ConnectionStage | "failed" | "backoff";

export interface ConnectionSnapshot {
  phase: ConnectionPhase;
  stage: ConnectionStage;
  since: number;
  connectingSince?: number;
  fatal?: boolean;
  attempt: number;
  reason?: string;
  cause?: CauseEvidence;
  nextRetryAt?: number;
  lastSuccessAt?: number;
  networkAccessHelp?: string;
  retryInMs?: number;
  latencyMs?: number;
  missedHeartbeats: number;
  degraded: boolean;
  authFailure?: "expired" | "revoked" | "scope-mismatch" | "needs-pairing";
}

export const CANT_REACH_RETRYING = "Can't reach · retrying";
export const NEEDS_PAIRING = "Needs pairing";
export const UNREACHABLE = "Unreachable";
export const UNSTEADY = "Unsteady";
export const UNSTEADY_SENTENCE = "Connection unsteady — checking…";
export const BROWSER_BLOCKED = "Blocked by browser";
export const BROWSER_UNSUPPORTED = "Browser can't connect";
export type MachineConnectionLabelState = Pick<ConnectionSnapshot, "phase" | "degraded" | "fatal" | "authFailure" | "networkAccessHelp">;

export function machineConnectionLabel(state: MachineConnectionLabelState | undefined, everConnected = true): string {
  if (!state) return "Idle";
  if (state.phase === "live") return state.degraded ? UNSTEADY : "Live";
  if (state.phase === "failed" && state.fatal === true && !state.authFailure) return BROWSER_UNSUPPORTED;
  if (state.networkAccessHelp && !state.authFailure && (state.phase === "failed" || state.phase === "backoff")) return BROWSER_BLOCKED;
  const retrying = state.phase === "backoff" || (state.phase === "failed" && state.fatal !== true && !state.authFailure);
  if (retrying && !everConnected) return CANT_REACH_RETRYING;
  if (state.phase === "backoff") return "Reconnecting";
  if (state.phase === "failed") return state.authFailure ? NEEDS_PAIRING : UNREACHABLE;
  return "Connecting";
}

export interface AttachSnapshot extends ConnectionSnapshot {
  session: string;
  attachSince?: number;
  sessionOnly?: boolean;
}

export const STAGE_TIMEOUT_MS: Readonly<Record<Exclude<ConnectionStage, "idle" | "live">, number>> = {
  resolving: 3_000,
  dialing: 5_000,
  auth: 5_000,
  attaching: 3_000,
};

export const HEARTBEAT_INTERVAL_MS = 5_000;
export const DEGRADED_AFTER_MISSED_HEARTBEATS = 2;
export const RECONNECT_AFTER_MISSED_HEARTBEATS = 4;

export const MACHINE_RETRY_CEILING_MS = 3_000;

export const SESSION_RETRY_CEILING_MS = 10_000;

export const SOCKET_PROBE_TIMEOUT_MS = 3_000;

export function backoffDelay(attempt: number, random = Math.random): number {
  const base = Math.min(30_000, 1_000 * 2 ** Math.max(0, attempt));
  const jitter = 0.8 + random() * 0.4;
  return Math.round(base * jitter);
}

export function stageFailureDetail(stage: ConnectionStage, target: string, reason: string): string {
  const prefix = stage === "dialing"
    ? `Stuck dialing ${target} — node may be offline`
    : stage === "resolving"
      ? `Stuck resolving ${target}`
      : stage === "auth"
        ? `Authentication failed for ${target}`
        : stage === "attaching"
          ? `Terminal attach failed for ${target}`
          : `Connection failed for ${target}`;
  return `${prefix}: ${reason}`;
}

export function elapsedSeconds(snapshot: ConnectionSnapshot, now = Date.now()): number {
  return Math.max(0, Math.floor((now - (snapshot.connectingSince ?? snapshot.since)) / 1_000));
}

export function connectingAnchor(previous: ConnectionSnapshot | undefined, phase: ConnectionPhase, now: number): number | undefined {
  if (phase === "live" || phase === "idle") return undefined;
  const continuing = previous && previous.phase !== "live" && previous.phase !== "idle";
  return continuing ? (previous.connectingSince ?? previous.since) : now;
}

export function attachElapsedSeconds(snapshot: AttachSnapshot, now = Date.now()): number {
  return Math.max(0, Math.floor((now - (snapshot.attachSince ?? snapshot.since)) / 1_000));
}
