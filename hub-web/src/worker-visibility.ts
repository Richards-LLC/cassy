import type { HubSession, PaneInfo } from "./types";


export function sessionsPath(revealDormant = false): string {
  return revealDormant ? "/v1/sessions?dormant=1" : "/v1/sessions";
}

export function readablePanes(panes: readonly PaneInfo[]): PaneInfo[] {
  return panes.filter((pane) => pane.kind !== "Director" && pane.kind !== "Worker" && !pane.exited);
}

export function sessionRunning(session: HubSession): boolean {
  return !session.worker_host && !session.ended && session.liveness === "live" && Boolean(session.supervisor.trim());
}

export function sessionReachable(session: HubSession, catalogFresh = true): boolean {
  return sessionRunning(session) && catalogFresh && !session.unreachable && session.dormant !== true;
}

export function pendingSessionLabel(session: HubSession | undefined, machineConnected: boolean): string | undefined {
  return session?.unreachable && machineConnected ? "Waiting for supervisor" : undefined;
}

export function sessionStopped(session: HubSession): boolean {
  return Boolean(session.ended) || session.liveness === "stale_metadata";
}

export function reconcileCatalog(previous: readonly HubSession[], listed: readonly HubSession[], stopped: readonly HubSession[] = [], expireCachedBefore = -Infinity): HubSession[] {
  const reported = new Set(listed.map(session => session.name));
  const known = new Map<string, HubSession>();
  for (const session of previous) {
    if (session.worker_host) continue;
    if (session.unreachable && !reported.has(session.name)
        && Date.parse(session.last_activity_at ?? session.started_at ?? "") < expireCachedBefore) continue;
    known.set(session.name, { ...session, stale: true });
  }
  for (const session of stopped) if (sessionStopped(session)) known.set(session.name, session);
  for (const session of listed) {
    if (session.worker_host) { known.delete(session.name); continue; }
    if (session.liveness === "missing_endpoint" && known.has(session.name)) continue;
    known.set(session.name, session);
  }
  return [...known.values()];
}

export function visibleCatalog(sessions: readonly HubSession[], catalogFresh = true, recovery = false): HubSession[] {
  return sessions.filter(sessionRunning).map(session => catalogFresh ? session : { ...session, stale: true });
}
