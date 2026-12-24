import "./broadcast-panel.css";
import { AuthenticationError, HubRequestError } from "./connection";
import { fieldMarkup } from "./field";
import { html, setHtml, type SafeHtml } from "./html";
import { dismissModal, openModal } from "./modal";
import type { Scope } from "./types";

export interface BroadcastSupervisor { session: string; started_at: string | null; supervisor: string; project: string }
export interface BroadcastPreview { ownership: "account" | "local_pairing" | "none"; count: number; supervisors: BroadcastSupervisor[] }
export interface BroadcastRecipient { session: string; status: "delivered" | "queued" | "offline" | "failed"; detail?: string }
export interface BroadcastSend { client_ref: string; text: string; targets: { session: string; started_at: string | null }[] }

export interface BroadcastHost {
  machines(): { id: string; label: string; scopes: readonly Scope[] }[];
  preview(machineId: string, signal: AbortSignal): Promise<BroadcastPreview>;
  send(machineId: string, request: BroadcastSend): Promise<{ recipients: BroadcastRecipient[] }>;
  /** Once per confirmed broadcast, however many machines or retries it takes. */
  confirmed(): void;
}

interface Machine {
  id: string;
  label: string;
  supervisors: BroadcastSupervisor[];
  /** What the operator should know about this machine before sending. */
  note?: string;
  loading?: boolean;
  recipients?: BroadcastRecipient[];
  /** Refused outright, so nothing was sent; or no answer, so it may have been. */
  failure?: { sent: "no" | "unknown"; detail: string };
}

const counted = (count: number, noun: string): string => `${count} ${noun}${count === 1 ? "" : "s"}`;
const STATUS = {
  delivered: ["Delivered", "merged"],
  queued: ["Queued", "waiting"],
  offline: ["Offline, not sent", "offline"],
  failed: ["Failed, not sent", "blocked"],
  unknown: ["No answer", "blocked"],
} as const;

function previewFailure(error: unknown): string {
  if (error instanceof HubRequestError && error.status === 404) return "Needs a Cassy update to receive broadcasts. Not included.";
  if (error instanceof AuthenticationError) return "Does not accept this browser's pairing. Not included.";
  return "Couldn't be reached. Not included.";
}

/** A refusal means nothing was sent. Anything else may have lost only the answer. */
function sendFailure(error: unknown): NonNullable<Machine["failure"]> {
  if (error instanceof AuthenticationError) return { sent: "no", detail: "This machine does not accept this browser's pairing." };
  if (error instanceof HubRequestError && error.status < 500) return { sent: "no", detail: error.detail ?? "This machine refused the broadcast." };
  return { sent: "unknown", detail: "The message may have been sent. Checking again won't send it twice." };
}

/** One message to every live supervisor the operator owns: see who gets it, confirm, then see each result. */
export class BroadcastSheet {
  private dialog?: HTMLDialogElement;
  private stage: "compose" | "sending" | "done" = "compose";
  private machines: Machine[] = [];
  private loads = new AbortController();
  /** The confirmed message; every retry repeats it under the same reference. */
  private message = { client_ref: "", text: "" };

  constructor(private readonly host: BroadcastHost, private readonly doc: Document = document) {}

  open(): void {
    const dialog = this.ensureDialog();
    // A send that outlived the sheet still has results to show.
    if (this.stage === "compose") void this.preview();
    this.render();
    openModal(dialog, { fallbackOpener: "#command-palette-toggle", focus: this.stage === "compose" ? "textarea" : undefined });
  }

  private ensureDialog(): HTMLDialogElement {
    if (this.dialog?.isConnected) return this.dialog;
    const dialog = this.doc.createElement("dialog");
    dialog.className = "broadcast-sheet";
    dialog.setAttribute("aria-labelledby", "broadcast-title");
    setHtml(dialog, html`<div class="broadcast-heading"><h2 id="broadcast-title">Message all your supervisors</h2><button type="button" class="btn btn-quiet btn-icon btn-lg" data-act="close" aria-label="Close broadcast">×</button></div>
      <div class="broadcast-body">${fieldMarkup({ kind: "prose", name: "broadcast", label: "Message", enter: "enter", lines: 4 })}
        <p class="broadcast-summary" role="status"></p><div class="broadcast-machines"></div></div>
      <div class="dialog-actions"></div>`);
    dialog.addEventListener("click", event => {
      const act = (event.target as Element).closest<HTMLElement>("button[data-act]")?.dataset.act;
      if (act === "close") dismissModal(dialog);
      else if (act === "refresh") void this.preview();
      else if (act === "send") void this.confirm();
      else if (act === "retry") void this.deliver();
    });
    dialog.addEventListener("input", () => this.renderActions());
    dialog.addEventListener("close", () => {
      this.loads.abort();
      if (this.stage !== "done") return;
      this.stage = "compose";
      this.input.value = "";
    });
    this.doc.body.append(dialog);
    return this.dialog = dialog;
  }

  private get input(): HTMLTextAreaElement { return this.dialog!.querySelector("textarea")!; }

  private async preview(): Promise<void> {
    this.loads.abort();
    const loads = this.loads = new AbortController();
    this.machines = this.host.machines().map(({ id, label, scopes }) => {
      const allowed = scopes.includes("pane-input") && scopes.includes("message-send");
      return { id, label, supervisors: [], loading: allowed, note: allowed ? undefined : "This browser is paired without message access. Not included." };
    });
    this.render();
    await Promise.all(this.machines.filter(machine => machine.loading).map(async machine => {
      try {
        const { ownership, supervisors } = await this.host.preview(machine.id, loads.signal);
        machine.supervisors = supervisors;
        if (ownership === "none") machine.note = "Belongs to an account this browser is not enrolled in. Not included.";
        else if (ownership === "local_pairing") machine.note = "Local pairing, not enrolled in an account";
      } catch (error) { machine.note = previewFailure(error); }
      machine.loading = false;
      if (!loads.signal.aborted) this.render();
    }));
  }

  private get targets(): number { return this.machines.reduce((total, machine) => total + machine.supervisors.length, 0); }
  private get ready(): boolean {
    return this.stage === "compose" && this.targets > 0 && !this.machines.some(machine => machine.loading) && this.input.value.trim() !== "";
  }

  private async confirm(): Promise<void> {
    if (!this.ready) return;
    this.message = { client_ref: crypto.randomUUID(), text: this.input.value.trim() };
    this.host.confirmed();
    await this.deliver();
  }

  /** Send to every machine that has not answered yet. */
  private async deliver(): Promise<void> {
    if (this.stage === "sending") return;
    this.stage = "sending";
    const pending = this.machines.filter(machine => machine.supervisors.length && !machine.recipients && machine.failure?.sent !== "no");
    this.render();
    await Promise.all(pending.map(async machine => {
      try {
        const targets = machine.supervisors.map(({ session, started_at }) => ({ session, started_at }));
        machine.recipients = (await this.host.send(machine.id, { ...this.message, targets })).recipients;
        machine.failure = undefined;
      } catch (error) { machine.failure = sendFailure(error); }
      this.render();
    }));
    this.stage = "done";
    this.render();
    if (this.dialog!.open) this.dialog!.querySelector<HTMLElement>(".dialog-actions .primary")!.focus();
  }

  private outcome(machine: Machine, session: string): { status: keyof typeof STATUS; detail?: string } | undefined {
    if (machine.recipients) return machine.recipients.find(recipient => recipient.session === session) ?? { status: "unknown" };
    if (machine.failure) return { status: machine.failure.sent === "no" ? "failed" : "unknown" };
    return undefined;
  }

  private render(): void {
    const dialog = this.dialog!;
    this.input.readOnly = this.stage !== "compose";
    dialog.querySelector(".broadcast-summary")!.textContent = this.summary();
    setHtml(dialog.querySelector(".broadcast-machines")!, html`${this.machines.map(machine => this.machine(machine))}`);
    this.renderActions();
  }

  private summary(): string {
    if (this.stage === "sending") return "Sending…";
    const reached = this.machines.filter(machine => machine.supervisors.length);
    if (this.stage === "compose") {
      if (!this.machines.length) return "No machines are paired with this browser.";
      if (this.machines.some(machine => machine.loading)) return "Finding your live supervisors…";
      return this.targets ? `Goes to ${counted(this.targets, "live supervisor")} on ${counted(reached.length, "machine")}` : "None of your supervisors are live right now.";
    }
    const tally = new Map<string, number>();
    for (const machine of reached) for (const { session } of machine.supervisors) {
      const [label] = STATUS[this.outcome(machine, session)!.status];
      tally.set(label, (tally.get(label) ?? 0) + 1);
    }
    return [...tally].map(([label, count]) => `${label}: ${count}`).join(" · ");
  }

  private machine(machine: Machine): SafeHtml {
    const note = machine.loading ? "Checking…" : machine.failure?.detail ?? machine.note ?? (machine.supervisors.length ? undefined : "No live supervisors");
    return html`<section class="broadcast-machine" data-machine="${machine.id}"><h3>${machine.label}</h3>${note && html`<p>${note}</p>`}${machine.supervisors.length > 0 && html`<ul>${machine.supervisors.map(supervisor => {
      const outcome = this.outcome(machine, supervisor.session);
      const [label, tone] = outcome ? STATUS[outcome.status] : [];
      return html`<li data-session="${supervisor.session}"><span class="broadcast-who"><strong>${supervisor.project}</strong><span>${supervisor.supervisor}</span>${outcome?.detail && html`<span>${outcome.detail}</span>`}</span>${label && html`<span class="status-chip status-chip--${tone}">${label}</span>`}</li>`;
    })}</ul>`}</section>`;
  }

  private renderActions(): void {
    const actions = this.dialog!.querySelector(".dialog-actions")!;
    if (this.stage === "done") {
      const unanswered = this.machines.some(machine => machine.failure?.sent === "unknown");
      setHtml(actions, html`${unanswered && html`<button type="button" data-act="retry">Check again</button>`}<button type="button" class="primary" data-act="close">Done</button>`);
      return;
    }
    const sending = this.stage === "sending";
    setHtml(actions, html`${!sending && html`<button type="button" data-act="refresh">Refresh list</button>`}<button type="button" class="primary" data-act="send" aria-disabled="${String(!this.ready)}">${sending ? "Sending…" : this.targets ? `Confirm and send to ${this.targets}` : "Confirm and send"}</button>`);
  }
}
