import { escapeHtml } from "./cloud-brand";
import { machineName, type ConversationRow } from "./conversation-list";
import { cassyLoaded, easternTime, hubRestartMarkup, isNewerRelease, type HubRestartState } from "./machine-version";

const UPDATE_WINDOW_MS = 15 * 60_000;

export interface LaneMachine { id: string; label: string; online?: boolean; runtime?: string; installed?: string; latestRelease?: string; offlineSince?: number }
export interface MachineUpdate { version?: string; since?: number; installing: boolean }
export interface BuildWord { state: "loaded" | "loading" | "next" | "behind" | "unread"; text: string; version?: string }
export interface Lane {
  machineId: string;
  name: string;
  online?: boolean;
  state: "steady" | "updating" | "reload" | "offline";
  text: string;
  updateVersion?: string;
  progress?: string;
  versionShown: boolean;
  hubLag?: string;
}

const clean = (version: string | undefined): string | undefined => {
  const value = version?.trim().replace(/^v/, "");
  return value && value !== "unknown" ? value : undefined;
};
const reads = (row: ConversationRow) => !row.ended && !row.unreachable && row.machine_online !== false && row.supervisorState !== "offline";

function buildState(row: ConversationRow): "current" | "restart_needed" | "unverified" | "updating" | undefined {
  if (!reads(row)) return undefined;
  if (row.supervisor_build) return row.supervisor_build.state;
  if (!clean(row.mcp_version)) return undefined;
  return isNewerRelease(row.mcp_version, row.installed_version) ? "restart_needed" : "current";
}

export function installedVersion(rows: readonly { installed_version?: string }[], machine?: { installed?: string }): string | undefined {
  let newest: string | undefined;
  for (const version of [machine?.installed, ...rows.map(row => row.installed_version)].map(clean)) {
    if (version && (!newest || isNewerRelease(newest, version))) newest = version;
  }
  return newest;
}

const needReload = (rows: readonly ConversationRow[]) => rows.filter(row => buildState(row) === "restart_needed").length;
const reloadText = (count: number) => `${count} supervisor${count === 1 ? " needs" : "s need"} Reload Cassy`;

export function machineUpdate(rows: readonly ConversationRow[], now: number, machine?: LaneMachine): MachineUpdate | undefined {
  const live = rows.filter(reads);
  const installs = live.map(row => Date.parse(row.installed_at ?? "")).filter(Number.isFinite);
  const installed = installs.length ? Math.max(...installs) : undefined;
  const since = installed !== undefined && now - installed < UPDATE_WINDOW_MS ? installed : undefined;
  const marked = live.find(row => row.supervisor_build?.state === "updating");
  const settling = since !== undefined && live.some(row => ["restart_needed", "unverified"].includes(buildState(row)!));
  if (!marked && !settling) return undefined;
  return { version: clean(marked?.supervisor_build?.version) ?? installedVersion(live, machine), since, installing: Boolean(marked) };
}

function updateProgress(rows: readonly ConversationRow[]): { current: number; total: number } {
  const states = rows.map(buildState).filter(state => state !== undefined);
  return { current: states.filter(state => state === "current").length, total: states.length };
}

export function buildWord(row: ConversationRow, update: MachineUpdate | undefined): BuildWord | undefined {
  const state = buildState(row);
  if (!state) return undefined;
  const running = clean(row.supervisor_build?.version ?? row.mcp_version);
  if (update) {
    if (state === "current") {
      const loaded = cassyLoaded(running, row.mcp_loaded_at);
      return loaded ? { state: "loaded", text: `loaded ${loaded.time}`, version: loaded.version } : undefined;
    }
    if (state === "restart_needed" && !update.installing) return { state: "behind", text: "needs Reload Cassy", version: running };
    const next = state === "restart_needed" || (state === "updating" && Boolean(clean(row.mcp_version)) && row.mcp_reload_needed === true);
    return next ? { state: "next", text: "next" } : { state: "loading", text: "loading" };
  }
  if (state === "restart_needed") return { state: "behind", text: running ? `still on ${running}` : "reload needed", version: running };
  if (state === "unverified") return { state: "unread", text: "build not read" };
  return undefined;
}

function since(at: number, now: number): string {
  const day = (value: number) => new Date(value).toLocaleDateString("en-US", { timeZone: "America/New_York", month: "short", day: "numeric" });
  return day(at) === day(now) ? easternTime(at) : `${day(at)}, ${easternTime(at)}`;
}

export function machineLane(host: ConversationRow, cardRows: readonly ConversationRow[], machineRows: readonly ConversationRow[], machine: LaneMachine | undefined, update: MachineUpdate | undefined, fleetSkew: boolean, now: number): Lane {
  const base = { machineId: host.machineId, name: machineName(machine?.label ?? host.host), online: machine?.online ?? host.machine_online };
  if (base.online === false) {
    const at = machine?.offlineSince;
    return { ...base, state: "offline", versionShown: false, text: `offline${at === undefined ? "" : ` since ${since(at, now)}`} · ${cardRows.length} last known` };
  }
  const installed = installedVersion(machineRows, machine);
  const runtime = clean(machine?.runtime);
  const hubLag = runtime && isNewerRelease(runtime, installed) ? runtime : undefined;
  if (update) {
    const behind = update.installing ? 0 : needReload(cardRows);
    if (behind) return { ...base, state: "reload", updateVersion: update.version, versionShown: Boolean(update.version), hubLag, text: reloadText(behind) };
    const { current, total } = updateProgress(cardRows);
    if (update.installing || current < total) {
      const progress = total > 1 ? `${current}/${total}` : undefined;
      return { ...base, state: "updating", updateVersion: update.version, progress, versionShown: Boolean(update.version), hubLag,
        text: `updating${update.version ? ` to ${update.version}` : ""}${progress ? ` · ${current} of ${total}` : ""}` };
    }
  }
  const release = clean(machine?.latestRelease);
  const available = installed && isNewerRelease(installed, release) ? release : undefined;
  const versionShown = Boolean(installed) && (fleetSkew || hubLag !== undefined);
  return { ...base, state: "steady", versionShown, hubLag, text: versionShown ? `${installed}${available ? ` · ${available} available` : ""}` : "" };
}

type LaneRestart = { state: HubRestartState } | { denied: string };

export function laneMarkup(lane: Lane, restart: LaneRestart): string {
  const status = lane.online === undefined ? "" : lane.online ? ", online" : ", offline";
  const chip = `<button type="button" class="project-machine-chip" data-project-machine="${escapeHtml(lane.machineId)}" aria-label="Filter conversations on ${escapeHtml(lane.name)}${status}"><span class="machine-online-dot${lane.online === true ? " online" : lane.online === false ? " offline" : ""}" aria-hidden="true"></span>${escapeHtml(lane.name)}<span class="sr-only">${status}</span></button>`;
  const state = lane.text ? `<span class="lane-state" data-testid="lane-state">${escapeHtml(lane.text)}</span>` : "";
  const action = "denied" in restart ? (restart.denied ? `<span class="lane-note-why">${escapeHtml(restart.denied)}</span>` : "")
    : hubRestartMarkup(restart.state);
  const note = lane.hubLag ? `<span class="lane-note" data-testid="lane-note">hub still on ${escapeHtml(lane.hubLag)} ${action}</span>` : "";
  return chip + state + note;
}

export function markLane(node: HTMLElement, lane: Lane | undefined): void {
  const set = (name: string, value: string | undefined) => { if (value === undefined) delete node.dataset[name]; else node.dataset[name] = value; };
  set("machine", lane?.machineId);
  set("laneState", lane?.state);
  set("updateVersion", lane?.updateVersion);
  set("updateProgress", lane?.progress);
  set("versionShown", lane && String(lane.versionShown));
  set("hubLag", lane?.hubLag);
}

interface FleetUpdate { version?: string; projects: number; text: string }

export function fleetUpdate(projects: readonly (readonly ConversationRow[])[], updates: ReadonlyMap<string, MachineUpdate>, machineRows: ReadonlyMap<string, readonly ConversationRow[]>, names: ReadonlyMap<string, string>): FleetUpdate | undefined {
  const touched = projects.filter(rows => rows.some(row => updates.has(row.machineId))).length;
  if (touched < 2) return undefined;
  const versions = new Set([...updates.values()].map(update => update.version));
  const version = versions.size === 1 ? [...versions][0] : undefined;
  const starts = [...updates.values()].flatMap(update => update.since === undefined ? [] : [update.since]);
  const behind = [...updates].map(([id, update]) => [id, update.installing ? 0 : needReload(machineRows.get(id) ?? [])] as const);
  const waiting = behind.reduce((sum, [, count]) => sum + count, 0);
  if (waiting && ![...updates.values()].some(update => update.installing)) {
    return { version, projects: touched, text: [reloadText(waiting), ...behind.filter(([, count]) => count).map(([id, count]) => `${names.get(id) ?? id} ${count}`)].join(" · ") };
  }
  const machines = [...updates.keys()].map(id => {
    const { current, total } = updateProgress(machineRows.get(id) ?? []);
    return `${names.get(id) ?? id} ${current} of ${total}`;
  });
  return { version, projects: touched, text: [`Updating${version ? ` to ${version}` : ""}`, ...(starts.length ? [`since ${easternTime(Math.min(...starts))}`] : []), ...machines].join(" · ") };
}
