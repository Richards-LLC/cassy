import { escapeHtml } from "./cloud-brand";
import type { SupervisorBuildBadge } from "./types";

export const LATEST_RELEASE_URL = "https://api.github.com/repos/Richards-LLC/cassy/releases/latest";
export const RELEASE_CHECK_INTERVAL = 60 * 60_000;
const CACHE_KEY = "commander.latest-release.v1";
type ReleaseCache = { checkedAt: number; version?: string };

function parsed(version: string | undefined) {
  const match = /^v?(\d+)\.(\d+)\.(\d+)(-[\da-z.-]+)?(?:\+[\da-z.-]+)?$/i.exec(version ?? "");
  if (!match) return undefined;
  const parts = match.slice(1, 4).map(Number);
  return parts.every(Number.isSafeInteger) ? { parts, prerelease: Boolean(match[4]) } : undefined;
}

export function stableReleaseVersion(version: string | undefined): string | undefined {
  const release = parsed(version);
  return release && !release.prerelease ? release.parts.join(".") : undefined;
}

export function isNewerRelease(current: string | undefined, latest: string | undefined): boolean {
  const installed = parsed(current), release = parsed(latest);
  if (!installed || !release || release.prerelease) return false;
  for (let i = 0; i < 3; i++) {
    if (release.parts[i] !== installed.parts[i]) return release.parts[i]! > installed.parts[i]!;
  }
  return installed.prerelease;
}

export function supervisorVersion(running: string | undefined, installed?: string): { version: string; update: boolean; description: string } | undefined {
  if (!parsed(running)) return undefined;
  const version = running!.trim().replace(/^v/, "");
  const update = isNewerRelease(running, installed);
  const description = update
    ? `Cassy ${version}. Update available: ${installed!.replace(/^v/, "")} is installed on this machine. Reconnect MCP to use the installed version.`
    : `Cassy ${version}, running in this supervisor's MCP server.`;
  return { version, update, description };
}

export function cassyLoadedBadge(running: string | undefined, loadedAt: string | undefined): string | undefined {
  const parts = cassyLoaded(running, loadedAt);
  return parts && `cassy ${parts.version} · loaded ${parts.time} ET`;
}

export function cassyLoaded(running: string | undefined, loadedAt: string | undefined): { version: string; time: string } | undefined {
  const at = loadedAt ? new Date(loadedAt) : undefined;
  if (!parsed(running) || !at || !Number.isFinite(at.getTime())) return undefined;
  return { version: running!.trim().replace(/^v/, ""), time: easternTime(at) };
}

export function easternTime(at: number | Date): string {
  return new Date(at).toLocaleTimeString("en-US", { timeZone: "America/New_York", hour: "numeric", minute: "2-digit", hour12: true });
}

export function supervisorBuildNotice(build: SupervisorBuildBadge | undefined): string | undefined {
  return build?.state === "updating" ? (build.version ? `Updating to ${build.version}` : "Updating") : undefined;
}

export function supervisorBuildWarning(build: SupervisorBuildBadge | undefined): string | undefined {
  if (build?.state === "restart_needed") return build.version ? `Restart needed · ${build.version}` : "Restart needed";
  if (build?.state === "unverified") return "Build unverified";
  return undefined;
}

export function machineVersionMarkup(runtime: string | undefined, latest?: string, unknownLabel = "Version unknown", installed?: string, restart?: HubRestartState): string {
  const known = typeof runtime === "string" && runtime && runtime !== "unknown";
  const stale = known && isNewerRelease(runtime, installed);
  const label = !known ? escapeHtml(unknownLabel)
    : stale ? `Hub ${escapeHtml(runtime)} · installed ${escapeHtml(installed!.replace(/^v/, ""))}` : `Cassy ${escapeHtml(runtime)}`;
  const action = stale && restart ? ` ${hubRestartMarkup(restart)}` : "";
  const update = isNewerRelease(stale ? installed : runtime, latest);
  return `<span class="machine-version" data-testid="machine-version"><span class="machine-version-installed${known ? "" : " unknown"}">${label}</span>${action}${update ? ` <span class="machine-version-update">Update available → ${escapeHtml(latest!.replace(/^v/, ""))}</span>` : ""}</span>`;
}

export type HubRestartState = "idle" | "restarting" | "failed";

export function hubRestartMarkup(state: HubRestartState): string {
  return `${state === "failed" ? '<span data-testid="hub-restart-failed">did not restart</span> ' : ""}<button type="button" class="hub-restart" data-hub-restart="${state}"${state === "restarting" ? " disabled" : ""}>${state === "restarting" ? "Restarting…" : "Restart hub"}</button>`;
}

export class LatestRelease {
  private cache?: ReleaseCache;
  private pending?: Promise<void>;
  private storage?: Storage;

  constructor() {
    try { this.storage = localStorage; } catch {  }
    this.read();
  }

  get version(): string | undefined { return this.cache?.version; }

  private read(): void {
    try {
      const value = JSON.parse(this.storage?.getItem(CACHE_KEY) ?? "null") as ReleaseCache | null;
      if (value && Number.isFinite(value.checkedAt) && (!this.cache || value.checkedAt >= this.cache.checkedAt)) {
        const version = typeof value.version === "string" && parsed(value.version) && !parsed(value.version)!.prerelease ? value.version : undefined;
        this.cache = { checkedAt: value.checkedAt, version };
      }
    } catch {  }
  }

  private save(): void {
    try { this.storage?.setItem(CACHE_KEY, JSON.stringify(this.cache)); } catch {  }
  }

  check(): Promise<void> {
    if (this.pending) return this.pending;
    const run = async () => {
      this.read();
      const now = Date.now();
      if (this.cache && now >= this.cache.checkedAt && now - this.cache.checkedAt < RELEASE_CHECK_INTERVAL) return;
      this.cache = { checkedAt: now, version: this.version };
      this.save();
      try {
        const response = await fetch(LATEST_RELEASE_URL, { credentials: "omit", referrerPolicy: "no-referrer", signal: AbortSignal.timeout(5000) });
        if (!response.ok) return;
        const release = await response.json() as { tag_name?: string; prerelease?: boolean; draft?: boolean };
        const version = release.tag_name;
        if (release.prerelease || release.draft || typeof version !== "string" || !parsed(version) || parsed(version)!.prerelease) return;
        this.cache.version = version.replace(/^v/, "");
        this.save();
      } catch {  }
    };
    const locks = globalThis.navigator?.locks;
    this.pending = (async () => { if (locks) await locks.request(CACHE_KEY, run); else await run(); })().finally(() => { this.pending = undefined; });
    return this.pending;
  }
}
