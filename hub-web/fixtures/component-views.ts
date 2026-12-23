import { dormantCommandLabel } from "../src/dormant-visibility";
import type { LedgerRelease } from "../src/quality-model";
import { sessionJumpCommandMarkup, commandPaletteMarkup } from "../src/palette-commands";
import { DEFAULT_COLOURWAY } from "../src/scheme";
import type { TeamSnapshot } from "../src/team-view";
import { renderConversationFixture } from "./conversations";
import type { ComponentView } from "./fixture-names";

const settle = () => new Promise<void>(resolve => setTimeout(resolve, 0));

/** The command palette dialog (the production markup), open over the conversation list. */
function renderPalette(app: HTMLElement): void {
  renderConversationFixture(app, "conversations-list");
  const machine = { id: "atlas", label: "Atlas · Linux" };
  const row = (name: string, project: string, flags: { current?: boolean; needsYou?: boolean }) =>
    sessionJumpCommandMarkup(machine, { name, project_dir: `/home/dev/${project}`, supervisor: name }, { title: "Reviewing the release gate", description: "", phase: "Working" }, flags);
  app.insertAdjacentHTML("beforeend", commandPaletteMarkup({
    sessionCommands: row("agile-hawk-33", "cas-src", { current: true }) + row("patient-pelican-9", "ledger-api", { needsYou: true }),
    launch: "ready",
    pairing: true,
    quality: "cas-src · Atlas",
    info: { count: 2, machines: 1 },
    scheme: "system",
    colourway: DEFAULT_COLOURWAY,
    dormant: dormantCommandLabel(false),
  }));
  app.querySelector<HTMLDialogElement>("#command-palette")!.showModal();
}

/** The toast as the app raises it (main.ts toast()): a popover status line, with a dismiss button when it is a failure. */
function renderToast(app: HTMLElement, failure: boolean): void {
  renderConversationFixture(app, "conversation");
  const output = document.createElement("div");
  output.id = "toast";
  output.setAttribute("role", "status");
  output.setAttribute("aria-label", "Notice");
  output.setAttribute("popover", "manual");
  output.textContent = failure ? "Could not send. The machine did not answer." : "Message sent.";
  if (failure) {
    const dismiss = document.createElement("button");
    dismiss.type = "button";
    dismiss.className = "toast-dismiss";
    dismiss.setAttribute("aria-label", "Dismiss notice");
    output.append(dismiss);
  }
  output.classList.toggle("failure", failure);
  output.classList.add("visible");
  document.body.append(output);
  output.showPopover();
}

async function renderEmojiPicker(app: HTMLElement): Promise<void> {
  renderConversationFixture(app, "conversation-composer");
  const { openEmojiPicker } = await import("../src/emoji-picker");
  openEmojiPicker(app.querySelector<HTMLButtonElement>("#message-emoji")!, () => {}, () => {});
  await settle();
}

async function renderImageViewer(app: HTMLElement): Promise<void> {
  renderConversationFixture(app, "conversation-thread");
  const { openImageViewer } = await import("../src/image-viewer");
  // The viewer shows an image only from an https or loopback URL, so the app's own icon stands in for the artifact.
  const image = (name: string) => ({
    file: { artifact_id: name, name, mime: "image/png", size_bytes: 1, sha256: name },
    fetchView: async () => ({ ok: true as const, view: { artifact_id: name, url: new URL("apple-touch-icon.png", window.location.href).href } }),
  });
  openImageViewer(app.querySelector<HTMLElement>("button")!, [image("before.png"), image("after.png")], 0);
  await new Promise(resolve => setTimeout(resolve, 300));
}

async function renderQuality(app: HTMLElement): Promise<void> {
  renderConversationFixture(app, "conversations-list");
  const { QualitySheet } = await import("../src/quality-panel");
  const turns = { wakes: 40, no_op_wakes: 6, input_tokens: 2e6, output_tokens: 3e5 };
  const release = (name: string, from: string, to: string | null, fields: Partial<LedgerRelease>): LedgerRelease => ({
    release: name, published: to !== null, from, to, turns, interventions_total: 0, interventions: {}, checks: {}, escapes: [], friction: [], ...fields,
  });
  new QualitySheet({
    load: async () => ({ releases: [
      release("v4.12.0", "2026-11-10T00:00:00Z", "2026-11-17T12:00:00Z", { deliveries: 14, interventions_total: 5, interventions: { reopened: 3, rework: 2 } }),
      release("v4.13.0", "2026-11-17T12:00:00Z", "2026-11-24T12:00:00Z", { deliveries: 19, interventions_total: 2, interventions: { reopened: 2 } }),
      release("unreleased", "2026-11-24T12:00:00Z", null, {
        deliveries: 2,
        merged: [{ task: "cas-a1", title: "First", merged_at: "2026-11-25T13:00:00Z" }, { task: "cas-b2", title: "Second", merged_at: "2026-11-25T14:00:00Z" }],
        friction: [{ reference: "Richards-LLC/cassy/issues/900", link: "https://github.com/Richards-LLC/cassy/issues/900", severity: "p1", title: "Gate loops", state: "open" }],
      }),
    ] }),
  }).open("cas-src");
  while (!document.querySelector("[data-quality-release]")) await settle();
}

/** The Team tab with a supervisor, three workers and an ask waiting on the operator. */
async function renderTeamTab(app: HTMLElement): Promise<void> {
  renderConversationFixture(app, "conversation");
  const { renderTeam } = await import("../src/team-view");
  const snapshot: TeamSnapshot = {
    roster: ["lark", "owl", "robin"], supervisor: "agile-hawk-33", supervisors: ["agile-hawk-33"], focused: "release",
    actions: [{ owner: "operator", request_id: 21, task_id: "work", request: { notification_id: 21, device_id: "*", reply_to: null, kind: "blocker", summary: "Choose release", message: "Choose release" } }],
    agents: [
      { name: "lark", current_task: "work", liveness: "executing", harness: "codex", model: "gpt-6.1", route: { kind: "fallback", reason: "hub unreachable" }, task_started_at: "2026-10-28T12:00:00Z", recent_trail: [{ step: "started", reference: "event:1", at: "2026-10-28T12:00:00Z" }] },
      { name: "owl", current_task: "merge", liveness: "waiting_for_input", harness: "claude", model: "sonnet" },
    ],
    tasks: [{ id: "work", title: "Ship the staffing view", status: "InProgress", epic_id: "release" }, { id: "merge", title: "Review", status: "AwaitingMerge", epic_id: "release" }],
    epics: [{ id: "release", title: "Release staffing", status: "InProgress", progress: { total: 8, merged: 3, merges_per_hour: 1.5 } }],
    // Renewed just now, so the countdown stays quiet and the specimen reads the same on every load.
    crown: { holder: "agile-hawk-33", machine: "Atlas", renewed_at: new Date().toISOString(), passes_at: new Date(Date.now() + 15 * 60_000).toISOString(), held_by_session: true },
  };
  const panel = app.querySelector<HTMLElement>("#team-panel")!;
  panel.hidden = false;
  app.querySelector(".conversation-main")!.classList.add("team-open");
  renderTeam(panel, snapshot, () => {});
}

/**
 * One frame of the release firework, frozen mid-burst: the show is handed the four frames up to it and no more, so its canvas stays up.
 * It does not play for a reader who prefers reduced motion, so a page with that preference shows none.
 */
async function renderFirework(app: HTMLElement): Promise<void> {
  renderConversationFixture(app, "conversations-list");
  const [{ ReleaseFirework }, { FireworkShows }] = await Promise.all([import("../src/release-firework"), import("../src/firework-show")]);
  const frames = [0, 500, 1000, 1500];
  const real = window.requestAnimationFrame;
  window.requestAnimationFrame = callback => { const at = frames.shift(); if (at !== undefined) callback(at); return 0; };
  try {
    await new ReleaseFirework(async () => new FireworkShows()).play();
  } finally {
    window.requestAnimationFrame = real;
  }
}

/** Components with no visual-QA fixture of their own, built from the same production code the app uses. */
export async function renderComponentView(app: HTMLElement, name: ComponentView): Promise<void> {
  if (name === "command-palette") renderPalette(app);
  else if (name === "toast" || name === "toast-failure") renderToast(app, name === "toast-failure");
  else if (name === "emoji-picker") await renderEmojiPicker(app);
  else if (name === "image-viewer") await renderImageViewer(app);
  else if (name === "quality-sheet") await renderQuality(app);
  else if (name === "team-tab") await renderTeamTab(app);
  else await renderFirework(app);
}
