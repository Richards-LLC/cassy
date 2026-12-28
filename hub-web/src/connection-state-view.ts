import { clockLabel } from "./thread-model";
import { CAUSE_COPY } from "./connection-diagnostics";
import {
  attachElapsedSeconds,
  elapsedSeconds as stageElapsedSeconds,
  type AttachSnapshot,
  type ConnectionSnapshot,
} from "./connection-state";

export type ConnectionSnapshotView = ConnectionSnapshot | AttachSnapshot;

export interface ConnectingView {
  readonly elapsedSeconds: number;
  readonly elapsedLabel: string;
  readonly step?: string;
  readonly actionsAvailable: boolean;
}

export interface DisconnectedView {
  readonly elapsedSeconds: number;
  readonly attempt: number;
  readonly retryLabel: string;
}

export interface ConnectionTimelineEntry {
  readonly label: string;
  readonly detail: string;
  readonly tone: "current" | "retry" | "failed" | "evidence";
}

export interface ConnectionSurfaceActions {
  readonly retry?: () => void;
  readonly diagnose?: () => void;
  readonly repair?: () => void;
}

export interface ConnectionSurfaceOptions {
  readonly repairLabel?: string;
  readonly openingTitle?: string;
  readonly quietRetry?: boolean;
  readonly quietOpening?: boolean;
}

const STAGE_COPY: Record<ConnectionSnapshot["stage"], string> = {
  idle: "waiting to start the connection",
  resolving: "resolving the target node",
  dialing: "checking the machine's HTTP hub",
  auth: "checking session authorization",
  attaching: "opening the machine's event stream or terminal socket",
  live: "waiting for the terminal heartbeat",
};

export function connectionTimeline(snapshot: ConnectionSnapshotView): ConnectionTimelineEntry[] {
  const attempt = Math.max(1, snapshot.attempt);
  const entries: ConnectionTimelineEntry[] = [];
  if (attempt > 1) {
    entries.push({
      label: "Earlier attempts",
      detail: `${attempt - 1} attempt${attempt === 2 ? "" : "s"} did not reach a live session`,
      tone: "evidence",
    });
  }

  const failed = snapshot.fatal === true || snapshot.phase === "failed";
  const retrying = snapshot.phase === "backoff";
  entries.push({
    label: `Attempt ${attempt}`,
    detail: failed ? "Connection failed" : retrying ? "Retry scheduled" : STAGE_COPY[snapshot.stage],
    tone: failed ? "failed" : retrying ? "retry" : "current",
  });

  if (snapshot.reason) {
    entries.push({
      label: failed ? "Outcome" : "Diagnostic",
      detail: snapshot.reason,
      tone: failed ? "failed" : "evidence",
    });
  }
  if (snapshot.cause) {
    const cause = snapshot.cause;
    entries.push({ label: "Connection cause", detail: `${CAUSE_COPY[cause.code].title} · ${cause.layer}${cause.status === undefined ? "" : ` · HTTP ${cause.status}`}${cause.closeCode === undefined ? "" : ` · socket ${cause.closeCode}`}`, tone: "evidence" });
    entries.push({ label: "Recovery action", detail: CAUSE_COPY[cause.code].action, tone: "evidence" });
  }
  entries.push({ label: "Last successful connection", detail: (snapshot.lastSuccessAt && clockLabel(snapshot.lastSuccessAt)) || "Not measured in this visit", tone: "evidence" });
  if (retrying && snapshot.retryInMs !== undefined) {
    const seconds = Math.max(0, Math.ceil((snapshot.nextRetryAt === undefined ? snapshot.retryInMs : snapshot.nextRetryAt - Date.now()) / 1_000));
    entries.push({
      label: "Next attempt",
      detail: `reconnecting in ${seconds}s`,
      tone: "retry",
    });
  }
  return entries;
}

export function attachInProgress(snapshot: ConnectionSnapshotView): boolean {
  return snapshot.fatal !== true && snapshot.phase !== "failed" && snapshot.phase !== "backoff" && snapshot.phase !== "live";
}

export const CONVERSATION_OPENING = "Opening the conversation…";

export const OPENING_MOTION_DELAY_MS = 1_000;

export function openingLine(document: Document, title: string, delayMs: number): HTMLElement {
  const line = document.createElement("p");
  line.className = "conversation-loading";
  line.setAttribute("role", "status");
  line.setAttribute("aria-label", "Opening conversation");
  line.dataset.title = title;
  const dots = document.createElement("span");
  dots.className = "dots";
  dots.setAttribute("aria-hidden", "true");
  const delay = Math.max(0, Math.round(delayMs));
  for (const step of [0, 200, 400]) {
    const dot = document.createElement("i");
    dot.style.animationDelay = `${delay + step}ms`;
    dots.append(dot);
  }
  const text = document.createElement("span");
  text.textContent = title;
  line.append(dots, text);
  return line;
}

export function showOpeningInto(target: HTMLElement, title: string, delayMs: number): HTMLElement {
  const existing = target.querySelector<HTMLElement>(":scope > .conversation-loading");
  const line = existing?.dataset.title === title ? existing : openingLine(target.ownerDocument, title, delayMs);
  target.className = "empty conversation-opening";
  for (const child of [...target.childNodes]) if (child !== line) child.remove();
  if (line.parentElement !== target) target.append(line);
  return line;
}

export const ATTACH_QUIET_MS = 400;

export function elapsedMs(snapshot: ConnectionSnapshotView, now = Date.now()): number {
  const anchor = "session" in snapshot ? snapshot.attachSince ?? snapshot.since : snapshot.connectingSince ?? snapshot.since;
  return Math.max(0, now - anchor);
}

export function elapsedSeconds(snapshot: ConnectionSnapshotView, now = Date.now()): number {
  return "session" in snapshot
    ? attachElapsedSeconds(snapshot, now)
    : stageElapsedSeconds(snapshot, now);
}

export function formatElapsed(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  const remainder = seconds % 60;
  return minutes > 0 ? `${minutes}m ${String(remainder).padStart(2, "0")}s` : `${remainder}s`;
}

export function connectingView(snapshot: ConnectionSnapshotView, now = Date.now()): ConnectingView {
  const elapsed = elapsedSeconds(snapshot, now);
  const stopped = snapshot.fatal === true || Boolean(snapshot.authFailure);
  return {
    elapsedSeconds: elapsed,
    elapsedLabel: formatElapsed(elapsed),
    step: stopped || elapsed >= 5 ? snapshot.reason ?? STAGE_COPY[snapshot.stage] : undefined,
    actionsAvailable: stopped || elapsed >= 15,
  };
}

export function disconnectedView(snapshot: ConnectionSnapshotView, now = Date.now()): DisconnectedView {
  const elapsed = elapsedSeconds(snapshot, now);
  const retrySeconds = snapshot.retryInMs === undefined ? undefined : Math.max(0, Math.ceil(snapshot.retryInMs / 1_000));
  return {
    elapsedSeconds: elapsed,
    attempt: Math.max(1, snapshot.attempt),
    retryLabel: snapshot.fatal === true
      ? "not retrying"
      : retrySeconds === undefined ? "reconnecting" : `reconnecting in ${retrySeconds}s`,
  };
}

export function renderConnectionSurfaceInto(
  target: HTMLElement,
  session: string,
  snapshot: ConnectionSnapshotView,
  actions: ConnectionSurfaceActions = {},
  now = Date.now(),
  options: ConnectionSurfaceOptions = {},
): void {
  const document = target.ownerDocument;
  const view = connectingView(snapshot, now);
  const fatal = snapshot.fatal === true;
  const opening = attachInProgress(snapshot) || (options.quietRetry === true && !fatal);
  const quiet = options.quietOpening === true && opening;
  const detailsOpen = target.querySelector<HTMLDetailsElement>(":scope > .connection-details")?.open === true;
  const focused = document.activeElement instanceof HTMLElement && target.contains(document.activeElement) ? focusKey(document.activeElement) : undefined;
  if (quiet) {
    showOpeningInto(target, options.openingTitle ?? CONVERSATION_OPENING, OPENING_MOTION_DELAY_MS - elapsedMs(snapshot, now));
  } else {
    target.className = `empty terminal-state terminal-connecting${fatal ? " terminal-connect-failed" : ""}`;
    const title = document.createElement("p");
    title.className = "terminal-connecting-title";
    title.textContent = fatal
      ? "Connection failed — not retrying."
      : opening
        ? options.openingTitle ?? `Connecting to ${session}…`
      : snapshot.phase === "failed"
        ? snapshot.authFailure ? "Connection failed — re-pair required." : "Connection failed — retry available."
      : snapshot.phase === "backoff"
        ? "Connection interrupted — retrying."
        : options.openingTitle ?? `Connecting to ${session}…`;
    target.replaceChildren(title);
  }
  if (opening && elapsedMs(snapshot, now) < (quiet ? OPENING_MOTION_DELAY_MS : ATTACH_QUIET_MS) && !view.actionsAvailable) return;

  const timeline = document.createElement("ol");
  timeline.className = "connection-timeline";
  timeline.setAttribute("aria-label", "Connection attempts");
  for (const entry of connectionTimeline(snapshot)) {
    const item = document.createElement("li");
    item.className = `connection-timeline-item ${entry.tone}`;
    const marker = document.createElement("span");
    marker.className = "connection-timeline-marker";
    marker.setAttribute("aria-hidden", "true");
    const content = document.createElement("div");
    const label = document.createElement("span");
    label.className = "connection-timeline-label";
    label.textContent = entry.label;
    const detail = document.createElement("span");
    detail.className = "connection-timeline-detail";
    detail.textContent = entry.detail;
    content.append(label, detail);
    item.append(marker, content);
    timeline.append(item);
  }
  if (opening) {
    const details = document.createElement("details");
    details.className = "connection-details";
    details.open = detailsOpen;
    const summary = document.createElement("summary");
    summary.textContent = "Details";
    details.append(summary, timeline);
    target.append(details);
  } else {
    target.append(timeline);
  }

  if (view.actionsAvailable) {
    const actionRow = document.createElement("div");
    actionRow.className = "terminal-connecting-actions";
    const addAction = (label: string, action: (() => void) | undefined, accessibleLabel?: string): void => {
      if (!action) return;
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = label;
      if (accessibleLabel) button.setAttribute("aria-label", accessibleLabel);
      button.onclick = action;
      actionRow.append(button);
    };
    if (!snapshot.authFailure) addAction("Retry", actions.retry);
    addAction("Diagnose", actions.diagnose);
    if (snapshot.authFailure) {
      addAction("Re-pair", actions.repair, options.repairLabel);
    }
    if (actionRow.childElementCount > 0) target.append(actionRow);
  }
  if (focused) [...target.querySelectorAll<HTMLElement>("summary, button")].find((element) => focusKey(element) === focused)?.focus();
}

function focusKey(element: HTMLElement): string | undefined {
  if (element.tagName === "SUMMARY") return "summary";
  if (element.tagName === "BUTTON") return `button:${element.textContent ?? ""}`;
  return undefined;
}

export function shouldRetainDisconnectedFrame(snapshot: ConnectionSnapshotView): boolean {
  return snapshot.degraded || snapshot.phase !== "live";
}

export function transportFailureNeedsAttention(attach: ConnectionSnapshotView | undefined, machine?: ConnectionSnapshotView): boolean {
  return attach?.fatal === true && !attach.authFailure && (!machine || machine.phase === "live");
}

export function fatalConnectionRecovery(reason?: string): string {
  if (!reason) return "This browser cannot make this connection. Update your browser, then reload this page.";
  return `${reason.replace(/^This browser is missing .+, which Cassy Cloud needs\./, "This browser is missing a feature Cassy Cloud needs.")} Then reload this page.`;
}

export function lostConnectionBanner(machineLabel: string, fatal: boolean, reason?: string): string {
  return fatal ? `This browser can't connect to ${machineLabel}. ${fatalConnectionRecovery(reason)}` : `Lost connection to ${machineLabel}. Reconnecting…`;
}

export function unsteadyBanner(machineLabel: string): string {
  return `Connection to ${machineLabel} unsteady — checking…`;
}

export function pairingRefusal(machineLabel: string): string {
  return `Not sent: ${machineLabel} needs pairing again.`;
}

export function pairingLostBanner(machineLabel: string): string {
  return `${machineLabel} needs pairing again.`;
}

export function sessionReconnectingBanner(sessionLabel: string, machineLabel: string, fatal: boolean): string {
  return fatal
    ? `Lost the link to ${sessionLabel}. Not retrying. ${machineLabel} is still connected.`
    : `Reconnecting to ${sessionLabel}… ${machineLabel} is still connected.`;
}

export const SESSION_OUTAGE_CONTROLS_RETURN = "Interrupt and raw output return when it's back.";

export function sessionOutageControlsReason(sessionLabel: string): string {
  return `Reconnecting to ${sessionLabel}. ${SESSION_OUTAGE_CONTROLS_RETURN}`;
}

export function outageRefusal(machineLabel: string): string {
  return `Not sent: lost connection to ${machineLabel}. Your message is kept; send it again when it's back.`;
}

export const PAIRING_CONTROLS_RETURN = "Re-pair it to interrupt the supervisor or read its raw output.";

export function pairingControlsReason(machineLabel: string): string {
  return `${pairingLostBanner(machineLabel)} ${PAIRING_CONTROLS_RETURN}`;
}

export const OUTAGE_CONTROLS_RETURN = "Interrupt and raw output return when it reconnects.";

export function outageControlsReason(machineLabel: string): string {
  return `Lost connection to ${machineLabel}. ${OUTAGE_CONTROLS_RETURN}`;
}
