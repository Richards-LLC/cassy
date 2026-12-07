import "../src/styles.css";
import { renderAttentionNoticeFixture } from "./attention-notice";
import { renderFleetOpsFixture } from "./fleet-ops";
import { renderConversationFixture } from "./conversations";
import { pairingDialogCancellationActive } from "../src/pairing-dialog";
import { pairingExchangeFailure } from "../src/pairing-messages";
import { pairDialogMarkup } from "../src/pair-dialog-markup";
import { createPairingDraft } from "../src/pairing-draft";
import { DEFAULT_PAIRING_SCOPES } from "../src/pairing-relay";
import type { Scope } from "../src/types";
import type { AppliedTheme, SolvedTheme } from "../src/theme";
import { applyFixtureLook, renderThemeSpecimen } from "./theme-specimen";
import { LaunchSheet, type LaunchHost, type LaunchProfiles, type LaunchResult } from "../src/launch-session";

export const FIXTURE_NAMES = [
  "paired-machines", "paired-machines-down", "conversations-machine-down-long", "conversations-machine-label-overlong", "conversations-list", "conversations-lanes", "conversation", "conversation-replied", "conversation-error",
  "conversation-thread", "conversation-evidence", "conversation-terminal",
  "conversation-ask", "conversation-ask-answered", "conversation-blocker", "conversation-pairs",
  "conversation-code-frames", "conversation-rich-content", "conversation-attachment", "conversation-sent-attachment", "conversation-attachment-failure", "conversation-empty", "conversation-empty-long-machine", "conversation-cassy-badge-long-machine", "conversation-composer", "conversation-keyboard", "conversation-upload-progress", "conversation-upload-refusal",
  "conversation-sessions", "conversation-earlier", "conversation-dated", "conversation-clock-ahead", "conversations-sessions",
  "conversations-session-ended",
  "conversations-session-end-error",
  "conversation-needs-pairing",
  "conversation-interrupt-unavailable",
  "conversation-raw-output",
  "conversation-show-work",
  "conversation-worker-timeline",
  "conversation-visual-page",
  "attention-notice-details",
  "fleet-ops-menu",
  "fleet-ops-confirm",
  "fleet-ops-undo",
  "fleet-ops-write-access",
  "fleet-ops-write-access-confirm",
  "connection-failed-retry",
  "connection-fatal-browser",
  "pairing-step-1",
  "pairing-email",
  "pairing-code",
  "pairing-cleanup",
  "conversation-long-status",
  "conversation-loading-earlier",
  "conversation-opening",
  "conversation-mic-idle",
  "conversation-mic-listening",
  "conversation-mic-unavailable",
  "conversation-draft-too-long",
  "conversation-draft-not-saved",
  "conversation-unconfirmed-dismissed",
  "conversations-loading",
  "conversations-unpaired",
  "launch-open",
  "launch-ready",
  "launch-accounts-loading",
  "launch-signed-out",
  "launch-gateway-down",
  "launch-refused-account",
  "launch-refused-machine",
  "launch-starting",
  "accounts",
  "accounts-read-only",
  "accounts-gateway",
  "accounts-gateway-unreachable",
  "appearance",
  "appearance-agent-theme",
  "theme-specimen",
] as const;

export type FixtureName = (typeof FIXTURE_NAMES)[number];

const fixtureParam = new URLSearchParams(window.location.search).get("fixture") ?? "conversations-list";
const fixtureName: FixtureName = FIXTURE_NAMES.includes(fixtureParam as FixtureName)
  ? fixtureParam as FixtureName
  : "conversations-list";

const appRoot = document.querySelector<HTMLDivElement>("#app");
if (!appRoot) throw new Error("Fixture shell is missing #app");
const app: HTMLDivElement = appRoot;

/** The app's toast region at rest: present, hidden from assistive tech, as main.ts leaves it between notices. */
function renderRestingToast(): void {
  const toast = document.createElement("div");
  toast.textContent = "A previous hub notice is resting.";
  toast.id = "toast";
  toast.setAttribute("role", "status");
  toast.setAttribute("aria-hidden", "true");
  document.body.append(toast);
}

type PairingFixture = "pairing-step-1" | "pairing-email" | "pairing-code" | "pairing-cleanup";

/**
 * The production pairing dialog (the same pairDialogMarkup main.ts renders)
 * for one fixture state: the entry step with its email field, the email field
 * live under focus, the relay code, and the cleanup step.
 */
function renderPairing(view: PairingFixture): HTMLDialogElement {
  const origin = window.location.origin;
  const cleanup = view === "pairing-cleanup";
  const code = view === "pairing-code";
  const template = document.createElement("template");
  template.innerHTML = pairDialogMarkup({
    cleanupFailed: cleanup,
    cleanupContext: { cause: "failure", storeOpen: true, rollbackPending: true },
    pendingPairing: code
      ? { kind: "relay-request", pairingRequestId: "fixture", userCode: "K7MW-4H2Q", pollSecret: "fixture", controllerOrigin: origin, requestedScopes: DEFAULT_PAIRING_SCOPES, expiresAt: new Date(Date.now() + 600_000).toISOString(), interval: 5 }
      : null,
    draft: createPairingDraft(origin),
    status: cleanup ? "Pairing failed; cleanup is still being verified." : code ? "Waiting for a machine to claim the code…" : "",
    createInFlight: false,
    exchangeInFlight: false,
    relayOrigin: "https://petra-stella-cloud.vercel.app",
    pageOrigin: origin,
  });
  const dialog = template.content.querySelector<HTMLDialogElement>("#pair-dialog");
  if (!dialog) throw new Error("pairDialogMarkup rendered no #pair-dialog");
  // Exercise the production cancellation policy at the fixture seam. The
  // result is intentionally not shown; it prevents a fixture from drifting
  // into a flow that the real dialog would not allow.
  dialog.dataset.cancellationActive = String(pairingDialogCancellationActive({ createInFlight: false, exchangeInFlight: false, hasPendingPairing: code || cleanup }));
  const failure = pairingExchangeFailure({ status: 502, body: "", controllerOrigin: origin });
  dialog.dataset.failureCopy = failure.message;
  return dialog;
}

function appendOpenPairingDialog(view: PairingFixture): void {
  const dialog = renderPairing(view);
  app.append(dialog);
  dialog.showModal();
  if (!dialog.open) throw new Error("Pairing fixture dialog did not open");
  if (view === "pairing-email") {
    // The live field: focused and empty, so its placeholder and edge are what is measured (D4).
    const email = dialog.querySelector<HTMLInputElement>("#pair-email");
    if (!email) throw new Error("Production pairing dialog has no #pair-email field");
    email.focus();
  }
}

type LaunchFixture = "launch-open" | "launch-ready" | "launch-accounts-loading" | "launch-signed-out" | "launch-gateway-down" | "launch-refused-account" | "launch-refused-machine" | "launch-starting";

/**
 * The production New session sheet (LaunchSheet, cas-0f51) driven through its
 * own controls to one state, over a host that answers like a hub.
 */
async function openLaunchSheet(view: LaunchFixture): Promise<void> {
  const control: Scope[] = ["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt"];
  const target = (id: string) => ({ kind: "project" as const, id });
  const root = { id: "root-code", name: "code", path: "/home/dev/code" };
  const later = (hours: number) => new Date(Date.now() + hours * 3_600_000).toISOString();
  const observed = new Date().toISOString();
  const host: LaunchHost = {
    machines: () => [
      { id: "atlas", label: "Atlas · Linux", scopes: [...control, "session-launch"] },
      { id: "studio", label: "Studio Mac · macOS", scopes: control },
    ],
    currentMachineId: () => "atlas",
    projects: async () => ({
      projects: [
        { id: "p-ledger", name: "ledger-api", path: "/home/dev/ledger-api", last_touched_at: "2026-09-28T08:00:00Z", touch_count: 12, running_session: null, target: target("p-ledger") },
        { id: "p-cas", name: "cas-src", path: "/home/dev/cas-src", last_touched_at: "2026-09-27T18:00:00Z", touch_count: 90, running_session: "patient-pelican-9", target: target("p-cas") },
        { id: "p-old", name: "old-notes-with-a-rather-long-project-name", path: "/home/dev/archive/2025/old-notes-with-a-rather-long-project-name", last_touched_at: "2026-03-01T09:00:00Z", touch_count: 2, running_session: null, target: target("p-old") },
      ],
      browse_roots: [root],
    }),
    profiles: (): Promise<LaunchProfiles> => view === "launch-accounts-loading" ? new Promise(() => {}) : Promise.resolve({
      claude: { installed: true, profiles: [
        { name: "main", logged_in: view !== "launch-signed-out", is_default: true, windows: [{ name: "5h", used_percent: 88, resets_at: later(1) }, { name: "weekly", used_percent: 61, resets_at: later(40) }], usage_observed_at: observed },
        { name: "support@petrastella.io", logged_in: true, is_default: false, recommendation: "Most weekly capacity left", windows: [{ name: "5h", used_percent: 23, resets_at: later(2) }, { name: "weekly", used_percent: 38, resets_at: later(60) }], usage_observed_at: observed },
        { name: "customer-success-escalations@petrastella-international.example", logged_in: true, is_default: false },
        { name: "old@petrastella.io", logged_in: false, is_default: false },
      ] },
      codex: { installed: true, profiles: [], error: "cli_probe_failed" },
      grok: { installed: true, profiles: [] },
      gateway: { available: view !== "launch-gateway-down", preselected: view === "launch-gateway-down" ? "direct" : "gateway", clients: ["claude", "codex"] },
    }),
    browse: async () => ({ root, path: "clients", truncated: true, entries: [
      { name: "archive", path: "clients/archive", launchable: false, project_id: null, target: null },
      { name: "acme-portal", path: "clients/acme-portal", launchable: true, project_id: null, target: { kind: "browse", root_id: root.id, path: "clients/acme-portal" } },
    ] }),
    launch: (): Promise<LaunchResult> => view === "launch-refused-account" ? Promise.resolve({ ok: false, status: 422, code: "not_logged_in" })
      : view === "launch-refused-machine" ? Promise.resolve({ ok: false, status: 500, code: "containment_unavailable", detail: "systemd user manager did not answer within 5 s" })
      : new Promise(() => {}),
    sessionListed: async () => false,
    open: () => {},
    openAccounts: () => {},
    openPairing: () => {},
    grant: async () => {},
  };
  const sheet = new LaunchSheet(host);
  sheet.open("atlas");
  const dialog = document.querySelector<HTMLDialogElement>("#launch-dialog");
  if (!dialog?.open) throw new Error("Launch fixture sheet did not open");
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  const press = (action: string) => dialog.querySelector<HTMLButtonElement>(`[data-launch-action="${action}"]`)!.click();
  await settle();
  if (view === "launch-open") return;
  dialog.querySelector<HTMLInputElement>('[data-launch-list="known"] input[type=radio]')!.click();
  await settle();
  if (view === "launch-accounts-loading" || view === "launch-signed-out") press("next");
  if (view === "launch-gateway-down" || view === "launch-starting") {
    press("next");
    press("next");
    for (let count = 0; count < 3; count += 1) press("more");
  }
  if (view === "launch-refused-account" || view === "launch-refused-machine" || view === "launch-starting") {
    press("start");
    await settle();
  }
}

/**
 * The production Accounts sheet (cas-392c) over a host that answers like a hub:
 * two machines, every provider, a stale duplicate and, read-only, the
 * manage-access command instead of hidden actions.
 */
async function openAccountsSheet(view: FixtureName): Promise<void> {
  const { AccountsSheet } = await import("../src/accounts-panel");
  const supported = { remove: null, disable: null, enable: "Already enabled.", rename: null, set_default: null };
  const later = (hours: number) => new Date(Date.now() + hours * 3_600_000).toISOString();
  const observed = new Date(Date.now() - 20 * 60_000).toISOString();
  const soundwave = [
    { key: "claude:support@gabber.studio", provider: "claude", name: "support@gabber.studio", display_name: "support@gabber.studio", location: "~/.claude-support@gabber.studio", login_state: "logged_in", disabled: false, duplicate_of: null, is_default: false, recommendation: "Most weekly capacity left", windows: [{ name: "5h", used_percent: 6, resets_at: later(3) }, { name: "weekly", used_percent: 48, resets_at: later(60) }], usage_observed_at: observed, capabilities: supported },
    { key: "claude:daniel@petrastella.io", provider: "claude", name: "daniel@petrastella.io", display_name: "daniel@petrastella.io", location: "~/.claude-daniel@petrastella.io", login_state: "logged_in", disabled: false, duplicate_of: null, is_default: true, recommendation: null, windows: [{ name: "5h", used_percent: 88, resets_at: later(1) }, { name: "weekly", used_percent: 99, resets_at: later(40) }], usage_observed_at: observed, capabilities: supported },
    { key: "claude:main", provider: "claude", name: "main", display_name: "daniel@petrastella.io", location: "~/.claude", login_state: "stale_login", disabled: false, duplicate_of: "claude:daniel@petrastella.io", is_default: false, recommendation: null, windows: [], usage_observed_at: null, capabilities: { ...supported, remove: "The main account is protected.", rename: "The main account is protected." } },
    { key: "codex:support@gabber.studio", provider: "codex", name: "support@gabber.studio", display_name: "support@gabber.studio", location: "~/.codex-support@gabber.studio", login_state: "logged_in", disabled: false, duplicate_of: null, is_default: true, recommendation: null, windows: [{ name: "weekly", used_percent: 56, resets_at: later(120) }], usage_observed_at: observed, capabilities: supported },
    { key: "codex:work", provider: "codex", name: "work", display_name: "work", location: "~/.codex-work", login_state: "never_logged_in", disabled: true, duplicate_of: null, is_default: false, recommendation: null, windows: [], usage_observed_at: null, capabilities: { ...supported, disable: "Already disabled.", enable: null } },
    { key: "grok:default", provider: "grok", name: "default", display_name: "Grok", location: "~/.grok", login_state: "unknown", disabled: false, duplicate_of: null, is_default: true, recommendation: null, windows: [], usage_observed_at: null, capabilities: { remove: "Grok has one account.", disable: "Grok has one account.", enable: "Grok has one account.", rename: "Grok has one account.", set_default: "Grok has one account." } },
  ];
  const gateway = view.startsWith("accounts-gateway"), unreachable = view === "accounts-gateway-unreachable";
  const lastRead = new Date(Date.now() - 45 * 60_000).toISOString();
  const accounts = !gateway ? soundwave : soundwave.map(row => row.provider === "grok" ? row
    : unreachable || row.key === "claude:daniel@petrastella.io" ? { ...row, windows: [], usage_observed_at: null, recommendation: null, usage_source: unreachable ? "hub_unreachable" : "not_on_hub" }
    : { ...row, usage_source: "hub" });
  const quota_source = !gateway ? undefined : unreachable ? { state: "unreachable", reason: "dashboard unreachable (ConnectionFailed)", last_read_at: lastRead } : { state: "hub" };
  const control: Scope[] = ["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt"];
  const sheet = new AccountsSheet({
    machines: () => [{ id: "soundwave", label: "soundwave", scopes: view === "accounts-read-only" ? ["machine-read"] : [...control, "factory-manage"] }],
    list: async () => ({ accounts: accounts as never, quota_source: quota_source as never }),
    gateway: async () => { throw new Error("no hub route"); },
    checkUsage: async () => ({ checked_at: new Date().toISOString(), observed_at: null, source: "home gateway", windows: [], reason: "Home gateway unreachable (ConnectionFailed)", usage_source: "hub_unreachable", usage_last_read_at: lastRead }),
    change: async () => {}, changed: () => {}, copy: async () => {}, returnFocus: () => {},
  });
  sheet.open();
  if (view !== "accounts-gateway") return;
  await new Promise((resolve) => setTimeout(resolve, 0));
  document.querySelector<HTMLButtonElement>('[data-account-key="codex:support@gabber.studio"] [data-testid="account-refresh"]')!.click();
}

/**
 * The production Appearance sheet (cas-6a6f) over a still controller: the operator's
 * own look, or a forest theme an agent set on a mood, with the way back in history.
 * The solved colours only feed each timeline entry's five-chip strip; the page keeps its colourway.
 */
async function openAppearanceSheet(view: FixtureName): Promise<void> {
  const { AppearanceSheet } = await import("../src/appearance-panel");
  const roles = (canvas: string, surface: string, ink: string, action: string, link: string) =>
    ({ canvas, mark: surface, surface, sunken: canvas, line: ink, edge: ink, ink, ink2: ink, off: canvas, action, "on-action": canvas, link, select: surface, you: action, "on-you": canvas });
  const forest: SolvedTheme = {
    solver: 1, name: "Forest night, lantern-lit lowland", light: roles("#eef2ea", "#f8faf5", "#1b2a22", "#2f6b4a", "#1f5f7a"), dark: roles("#101a15", "#17251d", "#e4efe6", "#6fcf97", "#7cc4e6"),
    radius: { container: 12, control: 8, tag: 4 }, shadow: "soft", motion: { pace: "standard", easing: "gentle", effects: ["crossfade"] },
  };
  const operator = { name: "operator", role: "operator" };
  const entry = (id: string, choice: AppliedTheme["choice"], author: AppliedTheme["author"], intent: AppliedTheme["intent"], set_at: string): AppliedTheme => ({ id, choice, author, intent, set_at });
  const slate = entry("slate", { colourway: "slate" }, operator, "manual", "2026-12-05T15:10:00.000000000Z");
  const moss = entry("moss", { colourway: "moss" }, operator, "manual", "2026-12-06T13:20:00.000000000Z");
  const agent = view === "appearance-agent-theme";
  const night = entry("forest-night", { custom: forest }, { name: "agile-hawk-33", role: "supervisor" }, "mood", "2026-12-06T16:42:00.000000000Z");
  const history = agent ? [night, moss, slate] : [moss, slate];
  const none = async () => {};
  new AppearanceSheet({
    snapshot: () => ({ look: history[0], history, owner: agent ? "open" : "operator", moodThemes: agent, hubs: 1, canRevert: true }),
    onChange: () => () => {},
    chooseColourway: none, restoreDefault: none, applyHistory: none, revertPrevious: none, setMoodThemes: none, handBack: none,
    library: async () => ({ hub: "fixture", themes: [] }), previewLibrary: async () => ({ preview_id: "", image: null, can_apply: false, unavailable: null }), applyLibrary: none,
  }).open();
}

/**
 * A dialog fixture opens over the conversation list, where the app's Pair a
 * machine and New session controls live.
 */
function renderDialogFixture(): void {
  renderConversationFixture(app, "conversations-list");
  renderRestingToast();
  if (fixtureName.startsWith("pairing")) appendOpenPairingDialog(fixtureName as PairingFixture);
  if (fixtureName.startsWith("launch")) void openLaunchSheet(fixtureName as LaunchFixture);
  if (fixtureName.startsWith("accounts")) void openAccountsSheet(fixtureName);
  if (fixtureName.startsWith("appearance")) void openAppearanceSheet(fixtureName);
}

/** The strict gate's self-test: ?broken=1 plants one deliberate contrast defect on the default fixture. */
function plantBrokenContrast(): void {
  const style = document.createElement("style");
  style.textContent = ".fixture-broken-contrast { color: var(--bg-panel); background: var(--bg-panel); }";
  document.head.append(style);
  const defect = document.createElement("p");
  defect.className = "fixture-broken-contrast";
  defect.textContent = "Deliberate contrast defect";
  document.querySelector("main")?.append(defect);
}

if (fixtureName === "theme-specimen") void renderThemeSpecimen(app);
else if (fixtureName === "attention-notice-details") renderAttentionNoticeFixture(app);
// The rail takes a capture's scheme, colourway or served theme, as the specimen does.
else if (fixtureName.startsWith("fleet-ops-")) void applyFixtureLook(document.documentElement, new URLSearchParams(window.location.search)).finally(() => renderFleetOpsFixture(app, fixtureName));
else if (fixtureName.startsWith("pairing") || fixtureName.startsWith("launch") || fixtureName.startsWith("accounts") || fixtureName.startsWith("appearance")) renderDialogFixture();
else renderConversationFixture(app, fixtureName);
if (fixtureName === "conversations-list" && new URLSearchParams(window.location.search).has("broken")) plantBrokenContrast();
