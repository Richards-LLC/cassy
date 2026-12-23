import "./launch-session.css";
import { capacityLine, exclusionText, readings } from "./account-meters";
import type { AccountWindow, UsageSource } from "./accounts-model";
// New session (cas-0f51): start a factory session on a paired machine from
// Commander and land on its supervisor. Three steps (project, supervisor,
// workers) sit under a rail that states the plan; Start is ready as soon as
// a project is chosen. The sheet lives on <body>, outside #app, so a shell rebuild
// (render()) never replaces it mid-choice; it talks to the hub only through
// the LaunchHost it is given.
//
// Wire contracts (cas-cli hub/projects.rs, hub/server.rs):
//   GET  /v1/projects                  {projects[], browse_roots[]}
//   GET  /v1/projects/browse?root&path {root, path, entries[], truncated}
//   GET  /v1/launch/profiles?target   {claude, codex, grok, agy, opencode}; optional JSON LaunchTarget
//   POST /v1/sessions {target, supervisor_cli, workers?, model?}
//        202/200 {session, attached} · error {error, detail} · 403 scope_denied
//   POST /v1/launch/timings {session, click_to_accepted_ms, click_to_close_ms}  best effort, once per landed launch
import { escapeHtml, projectTitle } from "./cloud-brand";
import { bindForm, fieldFeedback } from "./form-submit";
import { announce } from "./live-region";
import { closeModal, dismissModal, openModal } from "./modal";
import { canEnableSessionLaunch } from "./pairing-scopes";
import { providerMark } from "./provider-mark";
import { BROWSER_BLOCKED, BROWSER_UNSUPPORTED, CANT_REACH_RETRYING, NEEDS_PAIRING, UNSTEADY } from "./connection-state";
import type { Scope } from "./types";
import { canLaunch, SessionLaunchGrantError } from "./session-launch-access";
import { countUsage } from "./usage";

/** The supervisors POST /v1/sessions accepts (hub/server.rs launch_session_blocking). */
export type SupervisorCli = "claude" | "codex" | "grok" | "agy" | "opencode";

export const SUPERVISOR_CLIS: ReadonlyArray<{ readonly id: SupervisorCli; readonly label: string }> = [
  { id: "claude", label: "Claude" },
  { id: "codex", label: "Codex" },
  { id: "grok", label: "Grok" },
  { id: "agy", label: "Antigravity" },
  { id: "opencode", label: "OpenCode" },
];

export type LaunchTarget = { readonly kind: "project"; readonly id: string } | { readonly kind: "browse"; readonly root_id: string; readonly path: string };

export interface LaunchProject {
  id: string;
  name: string;
  path: string;
  last_touched_at: string;
  touch_count: number;
  running_session: string | null;
  target: LaunchTarget;
}

export interface BrowseRoot { id: string; name: string; path: string }

export interface ProjectCatalog { projects: LaunchProject[]; browse_roots: BrowseRoot[] }

export interface BrowseEntry {
  name: string;
  path: string;
  launchable: boolean;
  project_id: string | null;
  target: LaunchTarget | null;
}

export interface BrowseListing { root: BrowseRoot; path: string; entries: BrowseEntry[]; truncated: boolean }

export type WorkerRoute = "direct" | "gateway";
export interface LaunchRequest { target: LaunchTarget; supervisor_cli: SupervisorCli; workers?: number; profile?: string; routing?: WorkerRoute; model?: string }

/**
 * New Session's route for the chosen project (GET /v1/launch/profiles `gateway`). Never an address or key.
 * `supervisor_clients` names the supervisors it carries from startup; a hub that predates it carries none.
 */
export interface GatewayRouteOption { available: boolean; reason?: string; preselected: WorkerRoute; clients: string[]; supervisor_clients?: string[] }

/** One account profile a CLI can run as (GET /v1/launch/profiles, cas-7b52). */
export interface LaunchProfile { name: string; logged_in: boolean; is_default: boolean; recommendation?: string; exclusion?: string; usage?: string; windows?: AccountWindow[]; usage_observed_at?: string | null; usage_source?: UsageSource; usage_last_read_at?: string }

/** One OpenCode model. `checked`: Cassy holds a passing check of it. `reason`: why it can't start now. */
export interface LaunchModel { id: string; checked: boolean; reason?: string }

/** One CLI's accounts, or OpenCode's models. A missing CLI is installed=false with no error; a failed check keeps installed=true and names the error. */
export interface CliProfiles { installed: boolean; profiles: LaunchProfile[]; error?: string; detail?: string; models?: LaunchModel[] }

export type LaunchProfiles = Partial<Record<SupervisorCli, CliProfiles>> & {
  gateway?: GatewayRouteOption | null;
  recommended_cli?: SupervisorCli;
};

function formatCliList(clients: readonly string[]): string {
  const labels = clients.map(supervisorCliLabel);
  if (labels.length <= 1) return labels[0] ?? "";
  if (labels.length === 2) return `${labels[0]} and ${labels[1]}`;
  return `${labels.slice(0, -1).join(", ")}, and ${labels[labels.length - 1]}`;
}

/**
 * The session's route, or hidden when the machine's hub predates routing or no
 * project is chosen. A chosen gateway stays chosen while it isn't running, so
 * Start is refused rather than quietly going direct. `supervisor` says whether
 * it carries this supervisor; `enforced` locks out Direct when gateway mode is on.
 */
export function routeStep(
  option: GatewayRouteOption | null | undefined,
  chosen: WorkerRoute | undefined,
  cli: SupervisorCli,
): { kind: "hidden" } | { kind: "choice"; route: WorkerRoute; gateway: boolean; supervisor: boolean; enforced: boolean; routed: string } {
  if (!option) return { kind: "hidden" };
  const enforced = option.preselected === "gateway";
  const supervisor = option.supervisor_clients?.includes(cli) ?? false;
  const workers = formatCliList(option.clients);
  const allCarried = supervisor && SUPERVISOR_CLIS.every(({ id }) => id === "opencode" || option.clients.includes(id));
  const routed = allCarried
    ? `The ${supervisorCliLabel(cli)} supervisor and ${workers} workers go through the home gateway.`
    : supervisor
      ? `The ${supervisorCliLabel(cli)} supervisor goes through it, with ${workers} workers.${enforced ? "" : " The rest stay direct."}`
      : workers
        ? `${workers} workers go through it. The supervisor and the rest stay direct.`
        : "Nothing goes through it yet.";
  return { kind: "choice", route: enforced ? "gateway" : (chosen ?? option.preselected), gateway: option.available, supervisor, enforced, routed };
}

/** The supervisors that run as a chosen account; Grok and Antigravity have none. */
const ACCOUNT_CLIS: readonly SupervisorCli[] = ["claude", "codex"];

/** Prefer the shared recommendation, then retain the machine default fallback. */
export function defaultAccount(entry: CliProfiles | undefined): string | undefined {
  const usable = entry?.profiles.filter((profile) => profile.logged_in) ?? [];
  return (usable.find((profile) => profile.recommendation) ?? usable.find((profile) => profile.is_default) ?? usable[0])?.name;
}

/** The command that logs an account in on the machine. */
export function accountLoginCommand(cli: SupervisorCli, name: string): string {
  const quoted = /^[\w@.+-]+$/.test(name) ? name : `'${name.replaceAll("'", "'\\''")}'`;
  return `cas ${cli} login ${quoted}`;
}

export type AccountStep =
  | { kind: "hidden" }
  | { kind: "loading" }
  | { kind: "unavailable"; message: string; signIn: boolean }
  | { kind: "list"; entry: CliProfiles };

/**
 * What the supervisor step shows under the CLI. Grok, Antigravity and a CLI that is not
 * installed have no accounts; a failed check says so and the launch falls
 * back to the machine's default account.
 */
export function accountStep(cli: SupervisorCli, profiles: { status: string; data?: LaunchProfiles }, machine: string): AccountStep {
  if (!ACCOUNT_CLIS.includes(cli)) return { kind: "hidden" };
  if (profiles.status === "ready" && profiles.data?.gateway?.preselected === "gateway") return { kind: "hidden" };
  const name = supervisorCliLabel(cli);
  if (profiles.status === "idle" || profiles.status === "loading") return { kind: "loading" };
  const fallback = "Starting now uses the machine's default account.";
  if (profiles.status === "failed") return { kind: "unavailable", message: `Couldn't list ${name} accounts on ${machine}.`, signIn: false };
  const entry = profiles.data?.[cli];
  if (!entry || !entry.installed) return { kind: "hidden" };
  if (entry.error) {
    const why = entry.error === "not_logged_in" ? `${name}'s default account is signed out on ${machine}.`
      : entry.error === "profile_missing" ? `The ${name} account ${machine} is set to use doesn't exist there.`
      : `${machine} couldn't check ${name}'s accounts.`;
    return { kind: "unavailable", message: `${why} ${fallback}`, signIn: entry.error === "not_logged_in" };
  }
  if (!entry.profiles.length) return { kind: "unavailable", message: `No ${name} accounts found on ${machine}. ${fallback}`, signIn: false };
  return { kind: "list", entry };
}

/** What a refusal's button does. Each is a control on the sheet, never a command to run. */
type RefusalAction = "sign-in" | "use-account" | "accounts" | "use-supervisor" | "try-again" | "use-direct" | "start-gateway" | "reload-projects" | "check-machine" | "pair-again";

/** Where a refusal shows: the step whose choice caused it, or the machine line. */
export interface LaunchRefusal { seat: 1 | 2 | 3 | "machine"; text: string; actions: RefusalAction[] }

/** The 90-second wait ran out: the hub started the session and it never reported in. */
const NOT_LISTED = "not_listed";
/** The project's route was never read, so a start would have gone direct unasked. */
const ROUTE_UNKNOWN = "route_unknown";
/** OpenCode starts on a model picked here: none is picked, or none can start. */
const MODEL_MISSING = "model_missing";
const NO_MODEL = "no_model";

/**
 * A refused launch as its seat, a sentence and its buttons. Only `use-account`
 * can drop out when drawn (no other account), so every list also holds another.
 */
export function launchRefusal(result: { status: number; code?: string }, context: { cli: string; machine: string; profile?: string; project?: string; gatewayEnforced?: boolean }): LaunchRefusal {
  const name = supervisorCliLabel(context.cli);
  const { machine, profile } = context;
  switch (result.code) {
    case "not_logged_in":
      return { seat: 2, text: `${profile ?? `${name}'s default account`} is signed out on ${machine}. Sign it in, or use another account.`, actions: ["sign-in", "use-account"] };
    case "invalid_profile":
      return { seat: 2, text: `That ${name} account isn't on ${machine} any more. Use another account.`, actions: ["use-account", "accounts"] };
    case "cli_missing":
      return { seat: 2, text: `${name} isn't installed where ${machine} can find it.`, actions: ["use-supervisor"] };
    case "profile_missing":
      return { seat: 2, text: `The ${name} account ${machine} is set to use doesn't exist there.`, actions: ["accounts", "use-supervisor"] };
    case "cli_probe_failed":
      return { seat: 2, text: `${machine} couldn't check that ${name} is ready.`, actions: ["try-again", "use-supervisor"] };
    case "invalid_supervisor_cli":
      return { seat: 2, text: `${machine} doesn't know the ${name} supervisor.`, actions: ["use-supervisor"] };
    case MODEL_MISSING:
      return { seat: 2, text: `Choose a model for ${name} first.`, actions: ["use-supervisor"] };
    case NO_MODEL:
      return { seat: 2, text: `No ${name} model can start on ${machine} right now. The list below says why.`, actions: ["use-supervisor"] };
    case "invalid_model": case "model_unavailable":
      return { seat: 2, text: `That ${name} model can't start on ${machine} right now. The list below says why.`, actions: ["use-supervisor"] };
    case "gateway_unavailable":
      return {
        seat: 2,
        text: `The home gateway isn't running on ${machine}. Nothing was started.`,
        actions: context.gatewayEnforced ? ["start-gateway", "try-again"] : ["use-direct", "start-gateway"],
      };
    case "invalid_routing":
      return {
        seat: 2,
        text: `${machine} doesn't know that route.`,
        actions: context.gatewayEnforced ? ["try-again"] : ["use-direct"],
      };
    case "invalid_workers":
      return { seat: 3, text: `${machine} refused that number of workers.`, actions: ["try-again"] };
    case "invalid_target":
      return { seat: 1, text: `${context.project ?? "That folder"} can't be started. It may have moved since the list loaded.`, actions: ["reload-projects"] };
    case "containment_unavailable":
      return { seat: "machine", text: `${machine} couldn't start the session somewhere that outlives its hub. Nothing was started.`, actions: ["check-machine", "try-again"] };
    case "name_in_use":
      return { seat: "machine", text: `${machine} already has a session with that name. Trying again picks a fresh one.`, actions: ["try-again"] };
    case "revoked":
      return { seat: "machine", text: `This browser's pairing with ${machine} is no longer active.`, actions: ["pair-again"] };
    case "scope_denied":
      return { seat: "machine", text: `This browser isn't allowed to start sessions on ${machine}.`, actions: ["pair-again"] };
    case "ended":
      return { seat: "machine", text: `${machine} stopped ${context.project ?? "the session"} before it came up. Nothing is running.`, actions: ["try-again", "check-machine"] };
    case ROUTE_UNKNOWN:
      return { seat: "machine", text: `${machine} didn't answer with ${context.project ?? "the project"}'s accounts and model traffic, so nothing was started.`, actions: ["try-again", "check-machine"] };
    case NOT_LISTED:
      return { seat: "machine", text: `${machine} started ${context.project ?? "the session"}, but it hasn't come up yet. It shows up in your conversations when it does.`, actions: ["check-machine"] };
    default:
      if (result.status === 0) return { seat: "machine", text: `Couldn't reach ${machine}. Nothing was started.`, actions: ["try-again", "check-machine"] };
      if (result.status === 404 || result.status === 405) return { seat: "machine", text: `${machine} can't start sessions yet. It needs a newer Cassy.`, actions: ["check-machine"] };
      return { seat: "machine", text: `${machine} could not start the session. Nothing was started.`, actions: ["check-machine", "try-again"] };
  }
}

/**
 * What the operator waited for, on this browser's clock (cas-64fb9): the click
 * until the hub accepted the launch, and until the dialog closed. The hub
 * lines both up with its own phases for `cas timings`. Numbers only.
 */
export interface LaunchTiming { session: string; click_to_accepted_ms: number; click_to_close_ms: number }

export type LaunchResult =
  | { readonly ok: true; readonly session: string; readonly attached: boolean }
  | { readonly ok: false; readonly status: number; readonly code?: string; readonly detail?: string };

/** One paired machine as the sheet sees it. */
export interface LaunchMachine {
  id: string;
  label: string;
  scopes: readonly Scope[];
  /** The machine's own default supervisor CLI, when its hub says. */
  defaultCli?: string;
  /**
   * The machine's connection, in the header's words ("Live", "Unsteady",
   * "Reconnecting", "Needs pairing", …) (cas-0e14). Unset reads as live.
   */
  connection?: string;
  /** A code re-pair replaced a pairing that could start sessions (cas-0e14). */
  launchDropped?: boolean;
}

/** Everything the sheet needs from the app; no hub call happens elsewhere. */
export interface LaunchHost {
  machines(): LaunchMachine[];
  currentMachineId(): string | undefined;
  projects(machineId: string, signal: AbortSignal): Promise<ProjectCatalog>;
  /** Each CLI's account profiles, recommended using the selected project's policy. */
  profiles(machineId: string, signal: AbortSignal, target?: LaunchTarget): Promise<LaunchProfiles>;
  browse(machineId: string, rootId: string, path: string, signal: AbortSignal): Promise<BrowseListing>;
  launch(machineId: string, request: LaunchRequest): Promise<LaunchResult>;
  /** Tell the machine how long a launch took to land; best effort, never throws. */
  reportLaunchTiming(machineId: string, timing: LaunchTiming): void;
  grant(machineId: string): Promise<void>;
  /** Refresh the machine's session list; whether `session` is on it now, or why it ended before it was. */
  sessionListed(machineId: string, session: string): Promise<boolean | { ended: string }>;
  /** Land on the session's supervisor. */
  open(machineId: string, session: string): void;
  /** Where an account signs in and the home gateway starts, until the hub can do either from here. */
  openAccounts(machineId: string): void;
  /** Where a machine is checked and paired again. */
  openPairing(machineId: string): void;
}

/**
 * Whether the machine can answer now (cas-0e14 F30). Unsteady still counts:
 * its sockets are up and a missed heartbeat or two often recovers by itself.
 */
export function launchReachable(machine: Pick<LaunchMachine, "connection"> | undefined): boolean {
  const connection = machine?.connection;
  return connection === undefined || connection === "Live" || connection === UNSTEADY;
}

/** The machine list's words for a machine: its name, then why it can't start sessions now. */
function launchMachineOption(machine: LaunchMachine): string {
  if (!canLaunch(machine)) return `${machine.label} · can't start sessions yet`;
  if (launchReachable(machine)) return machine.label;
  const state = machine.connection === CANT_REACH_RETRYING ? "can't reach" : machine.connection!.replace(/…$/, "").toLowerCase();
  return `${machine.label} · ${state}`;
}

/** What the machine line says while the machine can't answer, in the banner's words (cas-0e14 F30). */
function launchOfflineNotice(machine: Pick<LaunchMachine, "label" | "connection">): string {
  const { label, connection } = machine;
  if (connection === NEEDS_PAIRING) return `${label} needs pairing again before it can start sessions.`;
  // cas-d043 G04: the browser's cause, in the banner's words.
  if (connection === BROWSER_BLOCKED) return `This browser is blocking its connection to ${label}. Allow Local network access for this site; its projects load once it connects.`;
  if (connection === BROWSER_UNSUPPORTED) return `This browser can't connect to ${label}. Update your browser, then reload this page.`;
  if (connection === CANT_REACH_RETRYING) return `Can't reach ${label} — retrying. Its projects load once it's back.`;
  if (connection === "Connecting" || connection === "Connecting…" || connection === "Idle") return `Connecting to ${label}… Its projects load once it's connected.`;
  if (connection === "Unreachable") return `Lost connection to ${label}. Its projects load once it's back.`;
  return `Lost connection to ${label}. Reconnecting… Its projects load once it's back.`;
}

/** Ready to show projects: allowed to launch and reachable now. */
function launchUsable(machine: LaunchMachine | undefined): boolean {
  return canLaunch(machine) && launchReachable(machine);
}

export function supervisorCliLabel(cli: string): string {
  return SUPERVISOR_CLIS.find((entry) => entry.id === cli)?.label ?? cli;
}

/** The machine's default when its hub names a CLI this build offers, else Claude. */
export function defaultSupervisorCli(machine: Pick<LaunchMachine, "defaultCli"> | undefined): SupervisorCli {
  const named = SUPERVISOR_CLIS.find((entry) => entry.id === machine?.defaultCli);
  return named?.id ?? "claude";
}

/** Most recently touched first; the name breaks ties so the order is stable. */
export function sortProjects(projects: readonly LaunchProject[]): LaunchProject[] {
  return projects.toSorted((a, b) => (Date.parse(b.last_touched_at) || 0) - (Date.parse(a.last_touched_at) || 0) || a.name.localeCompare(b.name));
}

/** Every whitespace-separated word must appear in the name or the path. */
export function filterProjects(projects: readonly LaunchProject[], query: string): LaunchProject[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [...projects];
  return projects.filter((project) => {
    const haystack = `${project.name} ${project.path}`.toLowerCase();
    return words.every((word) => haystack.includes(word));
  });
}

type View = "form" | "starting";
type Step = 1 | 2 | 3;
/** The chosen project, its explicit route, its last route read (null: none offered; unset until one succeeds) and the harness that read recommended. */
type Selection = { target: LaunchTarget; name: string; path: string; route?: WorkerRoute; routed?: GatewayRouteOption | null; recommended?: LaunchProfiles["recommended_cli"] };
type Load<T> = { status: "idle" } | { status: "loading" } | { status: "ready"; data: T } | { status: "failed" };
type Refused = LaunchRefusal & { cli: SupervisorCli; profile?: string; detail?: string; code?: string };
/** Refusals about the chosen project's route or start, which another project never inherits. */
const TARGET_REFUSALS = new Set(["gateway_unavailable", "invalid_routing", "ended", ROUTE_UNKNOWN]);

/** How long a started session may take to report in before the sheet says so. */
export const LAUNCH_SETTLE_MS = 90_000;
const LAUNCH_POLL_MS = 1_000;
const MAX_WORKERS = 16;
const STEPS: ReadonlyArray<{ readonly step: Step; readonly label: string; readonly question: string }> = [
  { step: 1, label: "Project", question: "Which project?" },
  { step: 2, label: "Supervisor", question: "Who supervises it?" },
  { step: 3, label: "Workers", question: "How many workers?" },
];

const workersWord = (count: number): string => count ? `${count} ${count === 1 ? "worker" : "workers"}` : "No workers";
const quiet = (action: string, label: string, attrs = ""): string => `<button type="button" class="launch-quiet" data-launch-action="${action}"${attrs}>${escapeHtml(label)}</button>`;
/** A control's identity across a redraw: a field by its name and value, a button by its data attributes. */
const focusKey = (node: Element): string => node instanceof HTMLInputElement ? `${node.name}=${node.value}`
  : node.getAttributeNames().filter((name) => name.startsWith("data-")).map((name) => `${name}=${node.getAttribute(name)}`).join("|");

export function launchSheetMarkup(): string {
  const clis = SUPERVISOR_CLIS.map((cli) => `<label class="launch-seg-o"><input type="radio" name="launch-cli" value="${cli.id}">${providerMark(cli.id, "launch-mark")}<span>${escapeHtml(cli.label)}</span></label>`).join("");
  const step = (number: Step, body: string) => `<div class="launch-step" role="group" data-launch-step="${number}" aria-labelledby="launch-q-${number}"${number === 1 ? "" : " hidden"}><h3 class="launch-q" id="launch-q-${number}" tabindex="-1">${STEPS[number - 1]!.question}</h3>${body}</div>`;
  const note = (number: Step) => `<div class="launch-note" data-launch-note="${number}" hidden></div>`;
  return `<dialog id="launch-dialog" class="launch-sheet" aria-labelledby="launch-title">
  <form class="launch-form">
    <header class="launch-head"><h2 id="launch-title" tabindex="-1">New session</h2><button type="button" class="launch-close" data-launch-action="close" aria-label="Close new session">×</button></header>
    <div class="launch-machine" data-testid="launch-machine" data-state="ok"></div>
    <ol class="launch-rail" data-testid="launch-rail" aria-label="Steps"></ol>
    <fieldset class="launch-steps">
      ${step(1, `${note(1)}<div data-launch-known>
        <div class="launch-search" role="search"><svg viewBox="0 0 16 16" aria-hidden="true" focusable="false"><circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" stroke-width="1.5"/><path d="M10.5 10.5L14 14" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg><input type="search" name="launch-query" aria-label="Filter projects" placeholder="Filter projects" autocomplete="off" autocorrect="off" autocapitalize="none" spellcheck="false"></div>
        <div class="launch-list" data-launch-list="known" role="radiogroup" aria-labelledby="launch-q-1" aria-required="true"></div>
        <div data-launch-asides></div>
      </div>
      <div data-launch-browse hidden>
        <nav class="launch-crumbs" aria-label="Folder"></nav>
        <div class="launch-list" data-launch-list="browse" role="radiogroup" aria-label="Folders" aria-required="true"></div>
        <p class="launch-aside">${quiet("known", "Back to projects")}</p>
      </div>`)}
      ${step(2, `<div class="launch-seg" role="radiogroup" aria-labelledby="launch-q-2">${clis}</div>${note(2)}<div data-launch-route data-testid="launch-route" hidden></div><div data-launch-accounts data-state="hidden"></div>`)}
      ${step(3, `<div class="launch-count"><output data-launch-workers-word></output><span class="launch-stepper" role="group" aria-label="Workers"><button type="button" data-launch-action="fewer" aria-label="Fewer workers">−</button><span data-launch-workers aria-hidden="true"></span><button type="button" data-launch-action="more" aria-label="More workers">+</button></span></div>${note(3)}`)}
    </fieldset>
    <dl class="launch-recap" data-testid="launch-recap" hidden></dl>
    <footer class="dialog-actions launch-foot">
      <div class="launch-progress" hidden><p class="launch-prog"><span data-launch-prog></span><span class="launch-elapsed" aria-hidden="true"></span></p><p class="launch-sub">You can close this. It keeps starting and shows up in your conversations.</p></div>
      <button type="button" data-launch-action="close">Cancel</button><button type="button" data-launch-action="back" hidden>Back</button><button type="button" data-launch-action="next">Next</button><button type="submit" class="primary" data-launch-action="start" disabled>Start</button>
    </footer>
  </form>
</dialog>`;
}

export class LaunchSheet {
  private dialog: HTMLDialogElement | undefined;
  private machineId: string | undefined;
  private view: View = "form";
  private step: Step = 1;
  private query = "";
  private catalog: Load<ProjectCatalog> = { status: "idle" };
  private browsing = false;
  private browseRoot: string | undefined;
  private browsePath = "";
  private listing: Load<BrowseListing> = { status: "idle" };
  private selection: Selection | undefined;
  private cli: SupervisorCli = "claude";
  /** The supervisor chosen by hand; a machine without it runs another, and one that has it gets it back. */
  private picked: SupervisorCli | undefined;
  /** The supervisors this machine's last answer said it doesn't have. */
  private missing = new Set<SupervisorCli>();
  /** Why the form isn't on the supervisor it would otherwise use. */
  private moved = "";
  private profiles: Load<LaunchProfiles> = { status: "idle" };
  /** The account chosen by hand per supervisor, so moving along the strip and back keeps it. */
  private accounts: Partial<Record<SupervisorCli, string>> = {};
  /** The OpenCode model chosen by hand; there is no default. */
  private model: string | undefined;
  /** Accounts the machine refused as signed out, as "cli:name", until its list is asked for again. */
  private signedOut = new Set<string>();
  private workers = 0;
  private machinesOpen = false;
  /** The machine answered 403 to a start: it asks for the permission again. */
  private denied = false;
  private granting = new Set<string>();
  private grantNeedsInvitation = false;
  private grantFailure: string | undefined;
  private projectMissing = false;
  private refusal: Refused | undefined;
  private profilesGeneration = 0;
  /** The latest account and route read; Start waits for it rather than launch without them. */
  private profilesLoad: Promise<void> = Promise.resolve();
  private loads = new AbortController();
  /** Bumped per launch; a stale wait never lands the operator anywhere. */
  private launchGeneration = 0;
  private startedAt = 0;
  private ticker: number | undefined;
  /** Focus is on the close button only because nothing else could take it yet. */
  private focusOnFallback = false;
  /** Whether the chosen machine could answer and was allowed when it was chosen (cas-0e14). */
  private reachable = true;
  private allowed = true;
  /** The machines as last drawn, so a repeat refresh is free. */
  private signature = "";

  constructor(private readonly host: LaunchHost, private readonly doc: Document = document) {}

  get isOpen(): boolean { return this.dialog?.open === true; }

  /**
   * Open on `machineId` when given; otherwise on the current machine if it
   * can launch and is reachable, else the first such machine, else the
   * current machine if it can launch (saying it is offline), else the first
   * that can, else the current one (whose machine line then asks) (cas-0e14).
   */
  open(machineId?: string): void {
    const dialog = this.ensureDialog();
    const machines = this.host.machines();
    const current = this.host.currentMachineId();
    const chosen = (machineId ? machines.find((m) => m.id === machineId) : undefined)
      ?? machines.find((m) => m.id === current && launchUsable(m)) ?? machines.find(launchUsable)
      ?? machines.find((m) => m.id === current && canLaunch(m)) ?? machines.find(canLaunch) ?? machines.find((m) => m.id === current) ?? machines[0];
    // Every open starts from the machine's defaults: a supervisor, worker
    // count or filter left from the last launch must never ride along
    // unseen (cas-0f51 QA F01).
    this.picked = undefined;
    this.model = undefined;
    this.query = "";
    this.workers = 0;
    // Open first: what the machine line says on opening is spoken inside the dialog (cas-5e11).
    openModal(dialog, { fallbackOpener: "#new-session-toggle" });
    this.selectMachine(chosen?.id);
    this.focusFirst();
  }

  close(): void {
    if (this.dialog?.open) dismissModal(this.dialog);
  }

  private ensureDialog(): HTMLDialogElement {
    if (this.dialog?.isConnected) return this.dialog;
    const template = this.doc.createElement("template");
    template.innerHTML = launchSheetMarkup();
    const dialog = template.content.firstElementChild as HTMLDialogElement;
    this.doc.body.append(dialog);
    this.dialog = dialog;
    this.bind(dialog);
    return dialog;
  }

  private $(selector: string): HTMLElement {
    return this.dialog!.querySelector<HTMLElement>(selector)!;
  }

  /** Redraw a region and put focus back on the control that held it, so a reload never drops focus. */
  private fill(root: HTMLElement, html: string): void {
    const active = this.doc.activeElement;
    const key = active && root.contains(active) ? focusKey(active) : undefined;
    root.innerHTML = html;
    if (key === undefined) return;
    const same = [...root.querySelectorAll<HTMLElement>("input, button")].find((node) => focusKey(node) === key);
    (same ?? root.closest("[data-launch-step]")?.querySelector<HTMLElement>("h3") ?? this.$("#launch-title")).focus();
  }

  /**
   * Spoken by Commander's one announcer, which sits inside this dialog while
   * it is open (cas-5e11): a result politely, a failure assertively, and ""
   * to clear. A sentence that is true again is heard again.
   */
  private say(text: string, assertive = false): void {
    announce(text, { assertive, repeat: true });
  }

  private bind(dialog: HTMLDialogElement): void {
    dialog.addEventListener("close", () => {
      this.launchGeneration += 1;
      this.stopTicker();
      this.loads.abort();
    });
    const form = dialog.querySelector("form")!;
    bindForm(form, () => { void this.start(); });
    // The missing-project line sits above each list, where a long list can't push it off screen.
    for (const list of form.querySelectorAll<HTMLElement>("[data-launch-list]")) fieldFeedback(list, list.previousElementSibling!);
    dialog.addEventListener("click", (event) => {
      const control = (event.target as HTMLElement).closest<HTMLElement>("[data-launch-action], [data-launch-attach], [data-launch-folder], [data-launch-machine]");
      if (!control || control.getAttribute("aria-disabled") === "true") return;
      const machineId = this.machineId;
      const { launchAction: action, launchAttach: attach, launchMachine: machine, launchFolder: folder } = control.dataset;
      if (action === "close") { this.close(); return; }
      if (action === "change") { this.machinesOpen = !this.machinesOpen; this.renderMachine(); return; }
      if (machine !== undefined) { this.selectMachine(machine); this.focusFirst(); return; }
      if (!machineId) return;
      if (attach) { this.land(machineId, attach); return; }
      if (folder !== undefined) { this.navigate(control.dataset.launchRoot, folder); return; }
      switch (action) {
        case "next": this.next(); return;
        case "back": this.go((this.step - 1) as Step); return;
        case "fewer": case "more": this.setWorkers(this.workers + (action === "more" ? 1 : -1)); return;
        case "allow": void this.grant(); return;
        case "browse": this.browse(true); return;
        case "known": this.browse(false); return;
        case "retry-accounts": void this.loadProfiles(machineId); return;
        case "sign-in": case "accounts": case "start-gateway": this.host.openAccounts(machineId); return;
        case "check-machine": case "pair-again": this.host.openPairing(machineId); return;
        case "use-account": this.accounts[this.cli] = control.dataset.account!; this.clearRefusal(2); this.renderStep2(); return;
        case "use-supervisor": this.setCli(control.dataset.cli as SupervisorCli); return;
        case "use-direct": this.setRoute("direct"); return;
        case "try-again": void this.start(); return;
        case "reload-projects": this.selection = undefined; this.clearRefusal(1); void this.loadCatalog(machineId); return;
      }
    });
    dialog.addEventListener("change", (event) => {
      const target = event.target as HTMLInputElement;
      if (target.name === "launch-cli") { this.setCli(target.value as SupervisorCli); return; }
      if (target.name === "launch-account") { this.accounts[this.cli] = target.value; this.clearRefusal(2); this.renderStep2(); return; }
      if (target.name === "launch-model") { this.model = target.value; this.clearRefusal(2); this.renderStep2(); return; }
      if (target.name === "launch-route") { this.setRoute(target.value as WorkerRoute); return; }
      if (target.name === "launch-project" || target.name === "launch-folder") this.choose(target);
    });
    dialog.addEventListener("input", (event) => {
      const target = event.target as HTMLInputElement;
      if (target.name !== "launch-query") return;
      this.query = target.value;
      this.renderKnown();
      // A filter that leaves nothing says so; one that leaves rows says nothing.
      this.say(dialog.querySelector('[data-launch-list="known"] .launch-empty')?.textContent ?? "");
    });
  }

  private machine(): LaunchMachine | undefined {
    return this.host.machines().find((m) => m.id === this.machineId);
  }

  private label(): string {
    return this.machine()?.label ?? "the machine";
  }

  /** The chosen machine can start a session now: paired for it, reachable, and not refusing the permission. */
  private usable(): boolean {
    return launchUsable(this.machine()) && !this.denied;
  }

  private selectMachine(machineId: string | undefined): void {
    this.loads.abort();
    this.loads = new AbortController();
    this.launchGeneration += 1;
    this.stopTicker();
    this.machineId = machineId;
    this.view = "form";
    this.step = 1;
    this.catalog = { status: "idle" };
    this.profiles = { status: "idle" };
    this.listing = { status: "idle" };
    this.browsing = false;
    this.browseRoot = undefined;
    this.browsePath = "";
    this.selection = undefined;
    this.accounts = {};
    this.signedOut.clear();
    this.machinesOpen = false;
    this.denied = false;
    this.grantNeedsInvitation = false;
    this.grantFailure = undefined;
    this.clearProjectMissing();
    this.refusal = undefined;
    const machine = this.machine();
    this.missing.clear();
    this.moved = "";
    this.cli = this.picked ?? defaultSupervisorCli(machine);
    this.reachable = launchReachable(machine);
    this.allowed = canLaunch(machine);
    this.signature = this.machinesSignature();
    this.renderAll();
    // A machine that can't answer says so aloud as well (cas-0e14 F30); any other machine clears the last sentence.
    this.say(machine && this.allowed && !this.reachable ? launchOfflineNotice(machine) : "");
    if (machine && this.usable()) { void this.loadCatalog(machine.id); void this.loadProfiles(machine.id); }
  }

  /**
   * The app's machines changed (a connection went up or down, a scope was
   * granted, a machine was paired or removed). An open sheet follows: the
   * machine line names the chosen machine's state, and its projects give way
   * to its outage or load once it is back (cas-0e14 F30).
   */
  refresh(): void {
    if (!this.dialog?.open) return;
    const signature = this.machinesSignature();
    if (signature === this.signature) return;
    this.signature = signature;
    const machine = this.machine();
    if (!machine) { this.selectMachine(this.host.machines()[0]?.id); return; }
    // A launch in progress keeps its machine; so does a machine whose reach and permission are unchanged.
    if (this.view === "starting" || (launchReachable(machine) === this.reachable && canLaunch(machine) === this.allowed)) { this.renderMachine(); return; }
    // Reachability or the grant changed: start this machine over, keeping the
    // operator's supervisor choice.
    this.selectMachine(machine.id);
  }

  private machinesSignature(): string {
    return JSON.stringify(this.host.machines().map((m) => [m.id, m.label, [...m.scopes].sort(), launchReachable(m) ? "up" : m.connection, m.launchDropped === true]));
  }

  /** Refresh account choices after a machine mutation, preserving project and workers. */
  accountsChanged(machineId: string): void {
    if (this.dialog?.open && this.machineId === machineId) void this.loadProfiles(machineId);
  }

  /** `afterRefusal` keeps the refused account out of the list even when the machine's answer still calls it signed in. */
  private loadProfiles(machineId: string, afterRefusal = false): Promise<void> {
    return this.profilesLoad = this.readProfiles(machineId, afterRefusal);
  }

  private async readProfiles(machineId: string, afterRefusal: boolean): Promise<void> {
    const generation = ++this.profilesGeneration;
    const signal = this.loads.signal;
    const selection = this.selection;
    if (!afterRefusal) this.signedOut.clear();
    this.profiles = { status: "loading" };
    this.renderStep2();
    // A failed re-read keeps what this project last answered.
    let recommended = selection?.recommended;
    try {
      const data = await this.host.profiles(machineId, signal, selection?.target);
      if (signal.aborted || this.machineId !== machineId || generation !== this.profilesGeneration) return;
      this.profiles = { status: "ready", data };
      // A hub from before Antigravity or OpenCode leaves it out; any other supervisor left out is unknown, not absent.
      this.missing = new Set(SUPERVISOR_CLIS.map(({ id }) => id).filter((id) => data[id] ? !data[id].installed : id === "agy" || id === "opencode"));
      recommended = data.recommended_cli;
      if (selection) { selection.routed = data.gateway ?? null; selection.recommended = recommended; }
    } catch {
      if (signal.aborted || this.machineId !== machineId || generation !== this.profilesGeneration) return;
      this.profiles = { status: "failed" };
    }
    // The one place a load sets the harness, so a project never keeps the last one's.
    this.settleCli(SUPERVISOR_CLIS.find((entry) => entry.id === recommended)?.id ?? defaultSupervisorCli(this.machine()));
    this.renderStep2();
  }

  /** The supervisor chosen by hand, else the suggested one, else one this machine has, saying so when it had to change. */
  private settleCli(suggested: SupervisorCli): void {
    const wanted = this.picked ?? suggested;
    this.cli = [wanted, suggested, ...SUPERVISOR_CLIS.map(({ id }) => id)].find((id) => !this.missing.has(id)) ?? wanted;
    const moved = this.cli === wanted ? "" : `${this.label()} doesn't have ${supervisorCliLabel(wanted)}, so ${supervisorCliLabel(this.cli)} is selected.`;
    if (moved === this.moved) return;
    this.moved = moved;
    this.renderMachine();
    if (moved) this.say(moved);
  }

  /** The supervisor step's accounts as they stand for the chosen CLI; none while the machine can't start one or gateway mode is enforced. */
  private accountState(): AccountStep {
    if (!this.usable() || this.gatewayEnforced()) return { kind: "hidden" };
    return accountStep(this.cli, this.profiles, this.label());
  }

  /** The accounts that can be picked: not a duplicate, and signed in and not just refused as signed out unless the gateway carries the supervisor. */
  private offered(): LaunchProfile[] {
    const state = this.accountState();
    if (state.kind !== "list") return [];
    const carried = this.carried();
    return state.entry.profiles.filter((profile) => !profile.exclusion?.startsWith("duplicate of ") && (carried || (profile.logged_in && !this.signedOut.has(`${this.cli}:${profile.name}`))));
  }

  /** The account to send: the one chosen by hand while it can still be picked, else the recommended or default one. */
  private chosenAccount(): string | undefined {
    const offered = this.offered();
    const explicit = this.accounts[this.cli];
    if (offered.some((profile) => profile.name === explicit)) return explicit;
    const signedIn = defaultAccount({ installed: true, profiles: offered });
    if (signedIn || !this.carried()) return signedIn;
    // A carried supervisor needs no sign-in, but a signed-out main may be only the first-login row, with no folder to run from.
    const named = offered.filter((profile) => profile.name !== "main");
    return defaultAccount({ installed: true, profiles: (named.length ? named : offered).map((profile) => ({ ...profile, logged_in: true })) });
  }

  /** The model to send: the one chosen by hand while it can still start. */
  private chosenModel(): string | undefined {
    return this.models().find((model) => model.id === this.model && !model.reason)?.id;
  }

  private models(): LaunchModel[] {
    return (this.cli === "opencode" && this.profiles.status === "ready" && this.profiles.data.opencode?.models) || [];
  }

  /** OpenCode's models under the strip: the ones that can start, the ones that can't and why, and the unchecked rest folded. */
  private modelsMarkup(): string {
    const machine = escapeHtml(this.label());
    const head = '<p class="launch-k" id="launch-model-k">Model</p>';
    if (this.profiles.status === "loading" || this.profiles.status === "idle") return `${head}<p class="launch-aside"><span>Finding OpenCode's models on ${machine}…</span></p>`;
    const again = quiet("retry-accounts", "Try again");
    const entry = this.profiles.status === "ready" ? this.profiles.data.opencode : undefined;
    if (!entry?.models) return `${head}<div class="launch-note"><p>${machine} couldn't list OpenCode's models.</p>${entry?.detail ? `<p>${proseMarkup(entry.detail)}</p>` : ""}<p class="launch-acts">${again}</p></div>`;
    const chosen = this.chosenModel();
    const unchecked = entry.models.filter((model) => !model.checked);
    const rows = entry.models.filter((model) => model.checked).map((model) => model.reason
      ? `<div class="launch-opt launch-opt-out"><span class="launch-opt-t"><span class="launch-opt-n">${escapeHtml(model.id)}</span><span class="launch-opt-m">${proseMarkup(model.reason)}</span></span>${again}</div>`
      : optionMarkup(`name="launch-model" value="${escapeHtml(model.id)}"`, escapeHtml(model.id), "Checked with Cassy", model.id === chosen)).join("");
    return `${head}<div class="launch-list" role="radiogroup" aria-labelledby="launch-model-k" aria-required="true">${rows || `<p class="launch-empty">OpenCode on ${machine} lists no model Cassy has checked.</p>`}${unchecked.length
      ? `<details class="launch-detail"><summary>${unchecked.length} unavailable: not checked with Cassy yet</summary><pre>${unchecked.map((model) => escapeHtml(model.id)).join("\n")}</pre></details>` : ""}</div>`;
  }

  private routeState(): ReturnType<typeof routeStep> {
    const settled = this.profiles.status === "ready" || this.profiles.status === "failed";
    const option = this.selection
      ? (settled ? this.selection.routed : undefined)
      : (this.profiles.status === "ready" ? this.profiles.data.gateway : undefined);
    return routeStep(option, this.selection?.route, this.cli);
  }

  private gatewayEnforced(): boolean {
    const state = this.routeState();
    return state.kind === "choice" && state.enforced;
  }

  /** The running gateway carries this supervisor's model traffic, so its account needs no sign-in here. */
  private carried(): boolean {
    const state = this.routeState();
    return state.kind === "choice" && state.route === "gateway" && state.gateway && state.supervisor;
  }

  /** The route to pin: sent only to a hub that offered the choice. */
  private chosenRoute(): WorkerRoute | undefined {
    const state = this.routeState();
    return state.kind === "choice" ? state.route : undefined;
  }

  private clearRefusal(seat: LaunchRefusal["seat"]): void {
    if (this.refusal?.seat === seat) this.refusal = undefined;
  }

  private setCli(cli: SupervisorCli): void {
    this.cli = cli;
    this.picked = cli;
    this.moved = "";
    this.clearRefusal(2);
    this.renderMachine();
    this.renderStep2();
  }

  private setRoute(route: WorkerRoute): void {
    if (this.gatewayEnforced() && route === "direct") return;
    if (this.selection) this.selection.route = route;
    this.clearRefusal(2);
    this.renderStep2();
  }

  private setWorkers(count: number): void {
    this.workers = Math.min(MAX_WORKERS, Math.max(0, count));
    this.clearRefusal(3);
    this.renderWorkers();
  }

  private go(step: Step): void {
    this.step = step;
    this.sync();
    this.$(`#launch-q-${step}`).focus();
  }

  /** Next asks for a project before it leaves step 1; the other steps arrive answered. */
  private next(): void {
    if (!this.usable() || this.step === 3) return;
    if (this.step === 1 && !this.selection) {
      this.projectMissing = true;
      this.sync();
      const lists = this.$(this.browsing ? "[data-launch-browse]" : "[data-launch-known]");
      fieldFeedback(lists.querySelector<HTMLElement>("[data-launch-list]")!)
        .show("Choose a project first.", lists.querySelector<HTMLElement>("input[type=radio]") ?? lists.querySelector<HTMLElement>("input, button")!);
      return;
    }
    this.go((this.step + 1) as Step);
  }

  private async loadCatalog(machineId: string): Promise<void> {
    const signal = this.loads.signal;
    this.catalog = { status: "loading" };
    this.renderKnown();
    this.renderNotes();
    this.sync();
    try {
      const data = await this.host.projects(machineId, signal);
      if (signal.aborted || this.machineId !== machineId) return;
      this.catalog = { status: "ready", data: { projects: sortProjects(data.projects ?? []), browse_roots: data.browse_roots ?? [] } };
    } catch {
      if (signal.aborted || this.machineId !== machineId) return;
      this.catalog = { status: "failed" };
      this.say(`Couldn't load ${this.label()}'s projects.`, true);
    }
    this.renderKnown();
    // The sheet opened on its close button while the list loaded; the filter is next.
    if (this.dialog?.open && this.focusOnFallback && this.doc.activeElement === this.$(".launch-close")) this.focusFirst();
  }

  /** Browsing folders and coming back never clears the chosen project (it did, once: TAB-10). */
  private browse(on: boolean): void {
    this.browsing = on;
    this.sync();
    if (!on) { this.$('[data-launch-action="browse"]').focus(); return; }
    const roots = this.catalog.status === "ready" ? this.catalog.data.browse_roots : [];
    // One root opens straight into it; several start from the list of roots.
    if (this.listing.status === "idle" && roots.length === 1) { this.navigate(roots[0]!.id, ""); this.$("#launch-q-1").focus(); return; }
    this.renderBrowse();
    this.focusBrowse();
  }

  private focusBrowse(): void {
    (this.dialog?.querySelector<HTMLElement>('[data-launch-list="browse"] input, [data-launch-list="browse"] button') ?? this.$("#launch-q-1")).focus();
  }

  private navigate(rootId: string | undefined, path: string): void {
    const machineId = this.machineId;
    if (!machineId) return;
    this.browseRoot = rootId;
    this.browsePath = rootId ? path : "";
    this.listing = { status: rootId ? "loading" : "idle" };
    this.renderBrowse();
    if (!rootId) { this.focusBrowse(); return; }
    const signal = this.loads.signal;
    const current = () => !signal.aborted && this.machineId === machineId && this.browseRoot === rootId && this.browsePath === path;
    this.host.browse(machineId, rootId, path, signal).then((data) => {
      if (!current()) return;
      this.listing = { status: "ready", data };
      this.renderBrowse();
      if (this.browsing) this.focusBrowse();
    }, () => {
      if (!current()) return;
      this.listing = { status: "failed" };
      this.renderBrowse();
      this.say("Couldn't open that folder.", true);
    });
  }

  /** The projects and folders are two native radio groups; choosing in one clears the other by hand. */
  private choose(input: HTMLInputElement): void {
    const target = JSON.parse(input.dataset.launchTarget ?? "null") as LaunchTarget | null;
    if (!target) return;
    this.selection = { target, name: input.dataset.launchName ?? input.value, path: input.dataset.launchPath ?? "" };
    // A Start still waiting on the last project's accounts never launches this one.
    this.launchGeneration += 1;
    if (this.refusal && TARGET_REFUSALS.has(this.refusal.code ?? "")) { this.refusal = undefined; this.renderMachine(); }
    for (const other of this.dialog!.querySelectorAll<HTMLInputElement>(`input[name="${input.name === "launch-project" ? "launch-folder" : "launch-project"}"]`)) other.checked = false;
    this.accounts = {};
    this.clearProjectMissing();
    this.clearRefusal(1);
    this.renderNotes();
    if (this.machineId) void this.loadProfiles(this.machineId, true);
  }

  private renderAll(): void {
    if (!this.dialog) return;
    this.renderMachine();
    this.renderKnown();
    this.renderBrowse();
    this.renderStep2();
    this.renderWorkers();
    this.renderNotes();
    this.sync();
  }

  private renderMachine(): void {
    const root = this.$("[data-testid=launch-machine]");
    const machines = this.host.machines();
    const machine = this.machine();
    const change = machines.length > 1 && this.view === "form" ? `<button type="button" class="launch-link" data-launch-action="change" aria-expanded="${this.machinesOpen}">Change</button>` : "";
    const picker = change && this.machinesOpen ? `<div class="launch-machines" role="group" aria-label="Machines">${machines.map((m) => `<button type="button" class="launch-quiet" data-launch-machine="${escapeHtml(m.id)}"${m.id === this.machineId ? ' aria-current="true"' : ""}>${escapeHtml(launchMachineOption(m))}</button>`).join("")}</div>` : "";
    const name = escapeHtml(machine?.label ?? "");
    const named = (text: string) => escapeHtml(text).replace(name, () => `<b>${name}</b>`);
    let state = "ok";
    let text = "";
    let buttons = "";
    let more = "";
    if (!machine) {
      state = "unpaired";
      text = "No machine is paired with this browser.";
    } else if (!canLaunch(machine) || this.denied) {
      // The machine-named Allow is the consent itself; a pairing without control can only pair again.
      const eligible = canEnableSessionLaunch(machine.scopes) && !this.grantNeedsInvitation;
      state = eligible ? "grant" : "invite";
      text = named(!eligible ? `This browser can't start sessions on ${machine.label} yet. Pair it again with permission to start sessions.`
        : machine.launchDropped ? `Re-pairing ${machine.label} didn't keep starting sessions. Allow it again from this browser.`
        : `This browser hasn't been allowed to start sessions on ${machine.label}.`);
      if (this.grantFailure) more = `<p>${escapeHtml(this.grantFailure)}</p>`;
      buttons = eligible ? quiet("allow", `Allow starting sessions on ${machine.label}`, this.granting.has(machine.id) ? ' aria-disabled="true"' : "") : quiet("pair-again", "Pair again");
    } else if (!launchReachable(machine)) {
      state = "offline";
      text = named(launchOfflineNotice(machine));
      if (machine.connection === NEEDS_PAIRING) buttons = quiet("pair-again", "Pair again");
    } else if (this.refusal?.seat === "machine") {
      state = "refused";
      text = named(this.refusal.text);
      buttons = this.refusalButtons(this.refusal);
      // The machine's own words, for whoever fixes it; closed until asked for.
      if (this.refusal.detail) more = `<details class="launch-detail"><summary>What ${name} said</summary><pre>${escapeHtml(this.refusal.detail)}</pre></details>`;
    }
    root.dataset.state = state;
    const dot = '<i class="launch-mdot" aria-hidden="true"></i>';
    this.fill(root, (state === "ok"
      ? `<div class="launch-mline"><p>${dot}<b>${name}</b></p>${change}</div>${this.moved && this.view === "form" ? `<p data-testid="launch-moved">${escapeHtml(this.moved)}</p>` : ""}`
      : `<div class="launch-mline"><p>${dot}<span>${text}</span></p>${more.startsWith("<p>") ? more : ""}<p class="launch-acts">${buttons}${change}</p>${more.startsWith("<details") ? more : ""}</div>`) + picker);
  }

  private refusalButtons(refusal: Refused): string {
    return refusal.actions.map((action) => {
      switch (action) {
        case "sign-in": return quiet(action, refusal.profile ? `Sign in to ${refusal.profile}` : "Sign in");
        case "use-account": {
          const other = defaultAccount({ installed: true, profiles: this.offered().filter((profile) => profile.name !== refusal.profile) });
          return other ? quiet(action, `Use ${other}`, ` data-account="${escapeHtml(other)}"`) : "";
        }
        case "use-supervisor": {
          const other = SUPERVISOR_CLIS.find(({ id }) => id !== refusal.cli && !this.missing.has(id));
          return other ? quiet(action, `Use ${other.label}`, ` data-cli="${other.id}"`) : "";
        }
        case "accounts": return quiet(action, "Open Accounts");
        case "try-again": return quiet(action, "Try again");
        case "use-direct": return quiet(action, "Use direct");
        case "start-gateway": return quiet(action, "Start the gateway");
        case "reload-projects": return quiet(action, "Reload projects");
        case "check-machine": return quiet(action, `Check ${this.label()}`);
        case "pair-again": return quiet(action, "Pair again");
      }
    }).join("");
  }

  private clearProjectMissing(): void {
    this.projectMissing = false;
    for (const list of this.dialog?.querySelectorAll<HTMLElement>("[data-launch-list]") ?? []) fieldFeedback(list).clear();
  }

  /** Each step's note: a refusal that belongs to it, with its buttons. */
  private renderNotes(): void {
    for (const { step } of STEPS) {
      const note = this.$(`[data-launch-note="${step}"]`);
      const refusal = this.refusal?.seat === step ? this.refusal : undefined;
      note.hidden = !refusal;
      this.fill(note, refusal ? `<p>${escapeHtml(refusal.text)}</p><p class="launch-acts">${this.refusalButtons(refusal)}</p>` : "");
    }
  }

  private renderRail(): void {
    const starting = this.view === "starting";
    const state = this.accountState();
    const answers: Record<Step, string> = { 1: this.selection?.name ?? "Not chosen", 2: supervisorCliLabel(this.cli), 3: workersWord(this.workers) };
    const warned: Record<Step, boolean> = { 1: this.projectMissing || this.refusal?.seat === 1, 2: this.refusal?.seat === 2 || state.kind === "unavailable", 3: this.refusal?.seat === 3 };
    this.$("[data-testid=launch-rail]").innerHTML = STEPS.map(({ step, label }) => {
      const current = !starting && step === this.step;
      const warn = !starting && warned[step];
      // While starting the recap below carries the answers; the rail only shows all three done.
      return `<li data-step="${step}" data-state="${current ? "current" : starting || step < this.step ? "done" : "todo"}"${warn ? " data-warn" : ""}${current ? ' aria-current="step"' : ""}><span class="launch-rail-n">${step}</span><span class="launch-rail-t"><span class="launch-k">${label}</span>${starting ? "" : `<span class="launch-rail-a">${escapeHtml(answers[step])}</span>`}${warn ? '<span class="sr-only">needs attention</span>' : ""}</span></li>`;
    }).join("");
  }

  private renderKnown(): void {
    if (!this.dialog) return;
    const list = this.$('[data-launch-list="known"]');
    const asides = this.$("[data-launch-asides]");
    const search = this.$("input[name=launch-query]") as HTMLInputElement;
    if (search.value !== this.query) search.value = this.query;
    search.disabled = this.catalog.status !== "ready";
    const empty = (text: string, button = "") => `<p class="launch-empty">${escapeHtml(text)}</p>${button}`;
    if (this.catalog.status !== "ready") {
      // A machine that can't start one says why on its own line (cas-0e14 F30); nothing is asked of it.
      this.fill(list, !this.usable() ? "" : this.catalog.status === "failed" ? empty(`Couldn't load ${this.label()}'s projects.`, `<p class="launch-acts">${quiet("reload-projects", "Try again")}</p>`) : empty("Loading projects…"));
      this.fill(asides, "");
      return;
    }
    const { projects, browse_roots: roots } = this.catalog.data;
    const shown = filterProjects(projects, this.query);
    const selected = this.selection?.target.kind === "project" ? this.selection.target.id : undefined;
    this.fill(list, !projects.length ? empty(`No projects on ${this.label()} yet.`)
      : !shown.length ? empty(`No project matches “${this.query}”.`)
      : shown.filter((project) => !project.running_session).map((project) => projectRowMarkup(project, project.id === selected)).join(""));
    // One session per project: a running one is opened, not started again.
    this.fill(asides, shown.filter((project) => project.running_session).map((project) => {
      const name = escapeHtml(projectName(project));
      return `<p class="launch-aside"><span><b>${name}</b> is already running.</span><button type="button" class="launch-quiet" data-launch-attach="${escapeHtml(project.running_session!)}">Open ${name}</button></p>`;
    }).join("") + (roots.length ? `<p class="launch-aside"><span>Not in the list?</span>${quiet("browse", "Browse folders")}</p>` : ""));
    this.syncChecked();
  }

  private renderBrowse(): void {
    if (!this.dialog) return;
    const list = this.$('[data-launch-list="browse"]');
    const roots = this.catalog.status === "ready" ? this.catalog.data.browse_roots : [];
    const root = roots.find((r) => r.id === this.browseRoot);
    this.fill(this.$(".launch-crumbs"), crumbsMarkup(roots, root, this.browsePath));
    const folder = (rootId: string, path: string, name: string, meta: string) => `<button type="button" class="launch-opt" data-launch-root="${escapeHtml(rootId)}" data-launch-folder="${escapeHtml(path)}"><span class="launch-opt-t"><span class="launch-opt-n">${escapeHtml(name)}</span><span class="launch-opt-m">${escapeHtml(meta)}</span></span><span class="launch-chevron" aria-hidden="true">›</span></button>`;
    if (!root) { this.fill(list, roots.map((r) => folder(r.id, "", r.name, r.path)).join("")); return; }
    if (this.listing.status !== "ready") { this.fill(list, `<p class="launch-empty">${this.listing.status === "failed" ? "Couldn't open that folder." : "Opening folder…"}</p>`); return; }
    const { entries, truncated } = this.listing.data;
    const selected = this.selection?.target.kind === "browse" ? this.selection.target.path : undefined;
    const rows = entries.map((entry) => entry.launchable && entry.target
      ? browseProjectRowMarkup(entry, root, entry.target.kind === "browse" && entry.target.path === selected)
      : folder(root.id, entry.path, entry.name, "Folder")).join("");
    this.fill(list, (rows || `<p class="launch-empty">No folders here.</p>`)
      + (truncated ? `<p class="launch-empty">Showing the first ${entries.length} folders. Open a folder to narrow it down.</p>` : ""));
    this.syncChecked();
  }

  /** The supervisor strip, its accounts and its note, then everything that reads them. */
  private renderStep2(): void {
    if (!this.dialog) return;
    for (const input of this.dialog.querySelectorAll<HTMLInputElement>("input[name=launch-cli]")) {
      input.checked = input.value === this.cli;
      // Offered unless the machine doesn't have it; Antigravity and OpenCode wait for the machine to say it does.
      const cli = input.value as SupervisorCli;
      input.parentElement!.hidden = cli !== this.cli && (this.missing.has(cli) || ((cli === "agy" || cli === "opencode") && this.profiles.status !== "ready"));
    }
    const body = this.$("[data-launch-accounts]");
    const state = this.accountState();
    const machine = escapeHtml(this.label());
    const name = escapeHtml(supervisorCliLabel(this.cli));
    body.dataset.state = state.kind;
    if (this.cli === "opencode" && this.usable()) { body.dataset.state = "models"; this.fill(body, this.modelsMarkup()); }
    else if (state.kind === "hidden") this.fill(body, "");
    else if (state.kind === "loading") this.fill(body, `<div class="launch-list" aria-hidden="true">${'<div class="launch-skeleton"><i></i><i></i></div>'.repeat(3)}</div><p class="launch-aside"><span>Finding accounts on ${machine}. Starting now uses its default account.</span></p>`);
    else if (state.kind === "unavailable") this.fill(body, `<div class="launch-note"><p>${escapeHtml(state.message)}</p><p class="launch-acts">${quiet("retry-accounts", "Try again")}${state.signIn ? quiet("sign-in", "Sign in") : ""}</p></div>`);
    else {
      const offered = this.offered();
      const chosen = this.chosenAccount();
      const out = this.carried() ? [] : state.entry.profiles.filter((profile) => !profile.logged_in || this.signedOut.has(`${this.cli}:${profile.name}`));
      const rows = offered.map((profile) => accountRowMarkup(profile, profile.name === chosen)).join("")
        + out.map((profile) => `<div class="launch-opt launch-opt-out" data-account="${escapeHtml(profile.name)}"><span class="launch-opt-t"><span class="launch-opt-n">${escapeHtml(profile.name)}</span><span class="launch-opt-m">Signed out on ${machine}</span></span>${quiet("sign-in", "Sign in", ` data-account="${escapeHtml(profile.name)}" aria-label="Sign in to ${escapeHtml(profile.name)}"`)}</div>`).join("");
      this.fill(body, rows ? `<div class="launch-list" role="radiogroup" aria-label="${name} accounts">${rows}</div>`
        : `<p class="launch-aside"><span>No ${name} account on ${machine} can start a session.</span>${quiet("accounts", "Open Accounts")}</p>`);
    }
    this.renderRoute();
    this.renderNotes();
    this.syncChecked();
    this.sync();
  }

  /** Where the session's model traffic goes, shown with the supervisor whatever the worker count. */
  private renderRoute(): void {
    const region = this.$("[data-launch-route]");
    const state = this.routeState();
    region.hidden = state.kind !== "choice";
    if (state.kind !== "choice") { this.fill(region, ""); return; }
    const option = (route: WorkerRoute, title: string, meta: string) => `<label class="launch-opt"><input type="radio" name="launch-route" value="${route}"${state.route === route ? " checked" : ""}><span class="launch-opt-t"><span class="launch-opt-n">${title}</span><span class="launch-opt-m">${escapeHtml(meta)}</span></span></label>`;
    if (state.enforced) {
      const down = `Not running on ${this.label()}. Start the gateway to launch.`;
      const row = state.gateway
        ? `<div class="launch-opt is-on" data-testid="launch-route-gateway"><span class="launch-opt-t"><span class="launch-opt-n">Home gateway</span><span class="launch-opt-m">${escapeHtml(state.routed)}</span></span></div>`
        : `<div class="launch-opt launch-opt-out" data-testid="launch-route-gateway"><span class="launch-opt-t"><span class="launch-opt-n">Home gateway</span><span class="launch-opt-m">${escapeHtml(down)}</span></span>${quiet("start-gateway", "Start the gateway")}</div>`;
      this.fill(region, `<p class="launch-k" id="launch-route-k">Model traffic</p><div class="launch-list" role="group" aria-labelledby="launch-route-k">${row}</div>`);
      return;
    }
    const down = `Not running on ${this.label()}${state.route === "gateway" ? ". Start it, or use Direct." : ""}`;
    this.fill(region, `<p class="launch-k" id="launch-route-k">Model traffic</p><div class="launch-list" role="radiogroup" aria-labelledby="launch-route-k">${state.gateway
      ? option("gateway", "Home gateway", state.routed)
      : `<div class="launch-opt launch-opt-out"><span class="launch-opt-t"><span class="launch-opt-n">Home gateway</span><span class="launch-opt-m">${escapeHtml(down)}</span></span>${quiet("start-gateway", "Start the gateway")}</div>`}${option("direct", "Direct", "The supervisor and workers use their own accounts.")}</div>`);
  }

  /** The worker count. */
  private renderWorkers(): void {
    if (!this.dialog) return;
    this.$("[data-launch-workers-word]").textContent = workersWord(this.workers);
    this.$("[data-launch-workers]").textContent = String(this.workers);
    this.$('[data-launch-action="fewer"]').setAttribute("aria-disabled", String(this.workers <= 0));
    this.$('[data-launch-action="more"]').setAttribute("aria-disabled", String(this.workers >= MAX_WORKERS));
    this.renderNotes();
    this.sync();
  }

  /** The chosen row carries a class, not only :has(), so browsers without :has still show it. */
  private syncChecked(): void {
    for (const input of this.dialog?.querySelectorAll<HTMLInputElement>("input[type=radio]") ?? []) input.closest("label")?.classList.toggle("is-on", input.checked);
  }

  /** Which step shows, what the footer offers, and the rail that states the plan. */
  private sync(): void {
    if (!this.dialog) return;
    const starting = this.view === "starting";
    const usable = this.usable();
    const steps = this.$(".launch-steps") as HTMLFieldSetElement;
    steps.hidden = starting;
    steps.disabled = !usable;
    for (const group of this.dialog.querySelectorAll<HTMLElement>("[data-launch-step]")) group.hidden = Number(group.dataset.launchStep) !== this.step;
    this.$("[data-launch-known]").hidden = this.browsing;
    this.$("[data-launch-browse]").hidden = !this.browsing;
    this.$("[data-testid=launch-recap]").hidden = !starting;
    this.$(".launch-progress").hidden = !starting;
    const foot = (action: string) => this.$(`.launch-foot [data-launch-action="${action}"]`) as HTMLButtonElement;
    foot("close").hidden = !starting && this.step !== 1;
    foot("close").textContent = starting ? "Close" : "Cancel";
    foot("back").hidden = starting || this.step === 1;
    foot("next").hidden = starting || this.step === 3;
    foot("next").disabled = !usable;
    foot("start").hidden = starting;
    foot("start").disabled = !(usable && this.selection);
    this.renderRail();
  }

  private async grant(): Promise<void> {
    const machine = this.machine();
    // Ignore a repeat while one Allow is pending, and never self-grant through the read-only invitation path.
    if (!machine || this.granting.has(machine.id) || this.grantNeedsInvitation || !canEnableSessionLaunch(machine.scopes)) return;
    const machineId = machine.id;
    this.granting.add(machineId);
    this.renderMachine();
    let failure: unknown;
    try { await this.host.grant(machineId); } catch (error) { failure = error ?? new Error(); }
    this.granting.delete(machineId);
    if (!this.dialog?.open || this.machineId !== machineId) return;
    if (failure === undefined) { this.selectMachine(machineId); this.focusFirst(); return; }
    this.grantNeedsInvitation = failure instanceof SessionLaunchGrantError && failure.status === 403;
    this.grantFailure = failure instanceof Error && failure.message ? failure.message : "Could not allow starting sessions.";
    this.renderMachine();
    this.say(this.grantFailure, true);
    this.focusFirst();
  }

  private async start(): Promise<void> {
    const machine = this.machine();
    if (!machine || !this.selection || !this.usable() || this.view === "starting") return;
    const clicked = performance.now();
    const generation = ++this.launchGeneration;
    // A project whose route was never read is read again: without one the start would go direct.
    if (this.profiles.status === "failed" && this.selection.routed === undefined) void this.loadProfiles(machine.id, true);
    const { moved } = this;
    // Start on the project step can beat the project's accounts and route.
    for (let load: Promise<void> | undefined; this.profiles.status === "loading" && load !== this.profilesLoad;) {
      load = this.profilesLoad;
      await load;
      if (generation !== this.launchGeneration || !this.dialog?.open || !this.selection) return;
    }
    // The answer just changed the supervisor and the form says so: that one starts on another press.
    if (this.moved && this.moved !== moved) return;
    const selection = this.selection;
    const cli = this.cli;
    const profile = this.chosenAccount();
    const model = this.chosenModel();
    const routing = this.chosenRoute();
    const request: LaunchRequest = { target: selection.target, supervisor_cli: cli, ...(this.workers ? { workers: this.workers } : {}), ...(profile ? { profile } : {}), ...(routing ? { routing } : {}), ...(model ? { model } : {}) };
    const refuse = (result: { status: number; code?: string; detail?: string }) => {
      this.stopTicker();
      this.view = "form";
      this.refusal = { ...launchRefusal(result, { cli, machine: machine.label, profile, project: selection.name, gatewayEnforced: this.gatewayEnforced() }), cli, profile, detail: result.detail, code: result.code };
      if (result.code === "not_logged_in" && profile) this.signedOut.add(`${cli}:${profile}`);
      if (this.refusal.seat !== "machine") this.step = this.refusal.seat;
      this.renderAll();
      this.say(this.refusal.text, true);
      const seat = this.refusal.seat === "machine" ? "[data-testid=launch-machine]" : `[data-launch-note="${this.refusal.seat}"]`;
      // A machine that went offline meanwhile says so instead and may offer no button.
      const models = result.code === MODEL_MISSING ? this.dialog!.querySelector<HTMLElement>("input[name=launch-model]") : null;
      (models ?? this.dialog!.querySelector<HTMLElement>(`${seat} .launch-acts button`) ?? this.$("#launch-title")).focus();
    };
    if (selection.routed === undefined) { refuse({ status: 0, code: ROUTE_UNKNOWN }); return; }
    if (cli === "opencode" && !model) { refuse({ status: 0, code: this.models().some((entry) => !entry.reason) ? MODEL_MISSING : NO_MODEL }); return; }
    this.refusal = undefined;
    this.showStarting(selection.name, machine.label, `${supervisorCliLabel(cli)}${profile ?? model ? ` · ${profile ?? model}` : ""}${this.carried() ? ", through the home gateway" : ""}`, routing);
    let result: LaunchResult;
    try {
      result = await this.host.launch(machine.id, request);
    } catch (error) {
      result = { ok: false, status: 0, detail: error instanceof Error ? error.message : String(error) };
    }
    if (generation !== this.launchGeneration) return;
    if (!result.ok) {
      if (result.status === 403 && (result.code === "scope_denied" || result.code === undefined)) {
        // The pairing lost the permission: the machine line asks for it again.
        this.stopTicker();
        this.view = "form";
        this.denied = true;
        this.renderAll();
        this.focusFirst();
        return;
      }
      refuse(result);
      // An account that vanished or signed out, or a gateway or model server that stopped: the step shows them as they are now.
      if (result.code === "invalid_profile" || result.code === "not_logged_in" || result.code === "gateway_unavailable" || result.code === "model_unavailable" || result.code === "invalid_model") void this.loadProfiles(machine.id, true);
      return;
    }
    countUsage("session.launch");
    if (result.attached) { this.land(machine.id, result.session); return; }
    const accepted = performance.now();
    const deadline = Date.now() + LAUNCH_SETTLE_MS;
    while (generation === this.launchGeneration) {
      let listed: boolean | { ended: string } = false;
      try { listed = await this.host.sessionListed(machine.id, result.session); } catch { /* keep waiting: the machine may be busy starting it */ }
      if (generation !== this.launchGeneration) return;
      if (listed === true) { this.land(machine.id, result.session, { clicked, accepted }); return; }
      if (listed) { refuse({ status: 200, code: "ended", detail: listed.ended }); return; }
      if (Date.now() >= deadline) { refuse({ status: 200, code: NOT_LISTED }); return; }
      await new Promise((resolve) => setTimeout(resolve, LAUNCH_POLL_MS));
    }
  }

  /** The plan as it was sent, a quiet elapsed count (not a looping animation, DESIGN.md), and Close. */
  private showStarting(project: string, machine: string, supervisor: string, routing: WorkerRoute | undefined): void {
    this.view = "starting";
    const workers = !this.workers ? "None" : `${this.workers}${routing === "gateway" ? ", through the home gateway" : routing === "direct" ? ", direct" : ""}`;
    this.$("[data-testid=launch-recap]").innerHTML = [["Project", project], ["Supervisor", supervisor], ["Workers", workers]].map(([term, value]) => `<div><dt>${term}</dt><dd>${escapeHtml(value!)}</dd></div>`).join("");
    this.$("[data-launch-prog]").innerHTML = `Starting <b>${escapeHtml(project)}</b> on ${escapeHtml(machine)}`;
    this.renderAll();
    this.say(`Starting ${project} on ${machine}`);
    this.startedAt = Date.now();
    this.stopTicker();
    const tick = () => { this.$(".launch-elapsed").textContent = `${Math.floor((Date.now() - this.startedAt) / 1000)} s`; };
    tick();
    this.ticker = window.setInterval(tick, 1000);
    this.$('.launch-foot [data-launch-action="close"]').focus();
  }

  private land(machineId: string, session: string, launched?: { clicked: number; accepted: number }): void {
    // Landing moves focus to the conversation, not back to the opener.
    if (this.dialog?.open) closeModal(this.dialog, { restoreFocus: false });
    const closed = performance.now();
    this.host.open(machineId, session);
    if (launched) this.host.reportLaunchTiming(machineId, { session, click_to_accepted_ms: Math.round(launched.accepted - launched.clicked), click_to_close_ms: Math.round(closed - launched.clicked) });
  }

  /** The machine line's button when it asks for something, else the filter, else the title. */
  private focusFirst(): void {
    queueMicrotask(() => {
      if (!this.dialog?.open) return;
      const ask = this.dialog.querySelector<HTMLElement>('[data-testid=launch-machine] .launch-acts button:not([data-launch-action="change"])');
      const search = this.$("input[name=launch-query]") as HTMLInputElement;
      const target = ask ?? (search.matches(":disabled") || search.closest("[hidden]") ? undefined : search);
      this.focusOnFallback = target === undefined;
      (target ?? this.$(".launch-close")).focus();
    });
  }

  private stopTicker(): void {
    if (this.ticker !== undefined) window.clearInterval(this.ticker);
    this.ticker = undefined;
  }
}

const projectName = (project: LaunchProject): string => project.name || projectTitle(project.path) || project.path;

/** The machine's sentence, its `commands` set as code. */
const proseMarkup = (text: string): string => escapeHtml(text).replace(/`([^`]+)`/g, "<code>$1</code>");

/** One pickable row: a native radio, a name and one quiet line under it. */
function optionMarkup(input: string, name: string, meta: string, checked: boolean, mono = false): string {
  return `<label class="launch-opt"><input type="radio" ${input}${checked ? " checked" : ""}><span class="launch-opt-t"><span class="launch-opt-n">${name}</span>${meta ? `<span class="launch-opt-m${mono ? " launch-mono" : ""}">${meta}</span>` : ""}</span></label>`;
}

function projectRowMarkup(project: LaunchProject, checked: boolean): string {
  const name = escapeHtml(projectName(project));
  const path = escapeHtml(project.path);
  return optionMarkup(`name="launch-project" value="${escapeHtml(project.id)}" data-launch-name="${name}" data-launch-path="${path}" data-launch-target="${escapeHtml(JSON.stringify(project.target))}"`, name, path, checked, true);
}

function browseProjectRowMarkup(entry: BrowseEntry, root: BrowseRoot, checked: boolean): string {
  const name = escapeHtml(entry.name);
  const path = escapeHtml(`${root.path.replace(/\/$/, "")}/${entry.path}`);
  return optionMarkup(`name="launch-folder" value="${escapeHtml(entry.path)}" data-launch-name="${name}" data-launch-path="${path}" data-launch-target="${escapeHtml(JSON.stringify(entry.target))}"`, name, "Project folder", checked);
}

/** One account that can be picked: its name, one tag, and what it has left in one line. */
function accountRowMarkup(profile: LaunchProfile, checked: boolean): string {
  const name = escapeHtml(profile.name);
  const tag = profile.recommendation ? "Recommended" : profile.is_default ? "Default" : "";
  const list = readings(profile.windows, profile.usage_observed_at, Date.now(), profile.usage_source, profile.usage_last_read_at);
  const exclusion = exclusionText(profile.exclusion);
  // An unreachable hub and a login the hub doesn't carry say so in place of numbers; an older hub sends one sentence and no windows.
  const unread = profile.usage_source === "hub_unreachable" || profile.usage_source === "not_on_hub";
  const line = profile.windows || unread ? [capacityLine(list), exclusion].filter(Boolean).join(" · ") : exclusion ?? profile.usage ?? "";
  return optionMarkup(`name="launch-account" value="${name}"`, `${name}${tag ? `<span class="launch-tag">${tag}</span>` : ""}`, escapeHtml(line), checked);
}

function crumbsMarkup(roots: readonly BrowseRoot[], root: BrowseRoot | undefined, path: string): string {
  if (!root) return `<span class="launch-crumb-current">${roots.length > 1 ? "Choose where to look" : ""}</span>`;
  const parts = path.split("/").filter(Boolean);
  const crumbs: string[] = [];
  if (roots.length > 1) crumbs.push(`<button type="button" class="launch-crumb" data-launch-folder="" aria-label="All launch folders">All</button>`);
  const rootLabel = escapeHtml(root.name);
  crumbs.push(parts.length ? `<button type="button" class="launch-crumb" data-launch-root="${escapeHtml(root.id)}" data-launch-folder="">${rootLabel}</button>` : `<span class="launch-crumb-current" aria-current="location">${rootLabel}</span>`);
  parts.forEach((part, index) => {
    const sub = parts.slice(0, index + 1).join("/");
    crumbs.push(index === parts.length - 1
      ? `<span class="launch-crumb-current" aria-current="location">${escapeHtml(part)}</span>`
      : `<button type="button" class="launch-crumb" data-launch-root="${escapeHtml(root.id)}" data-launch-folder="${escapeHtml(sub)}">${escapeHtml(part)}</button>`);
  });
  return crumbs.join('<span class="launch-crumb-sep" aria-hidden="true">/</span>');
}
