// The Operator inbox dialog (cas-9b7d S3): read retained supervisor messages
// from every enrolled machine with no hub reachable, and queue a reply for a
// machine that is off.
//
// It lives outside #app, so the shell's rebuilds never replace it, and it is
// built with DOM nodes and textContent only; supervisor text goes through the
// safe markdown renderer. Copy follows docs/design: plain words first, the
// consequence before the mechanism.

import "./inbox-view.css";
import { announce } from "../live-region";
import { bindModal, dismissModal, openModal } from "../modal";
import { renderMarkdown } from "../markdown-renderer";
import { field } from "../field";
import { bindForm, fieldFeedback } from "../form-submit";
import { relativeTimestamp } from "../time";
import { commandStatusLabel } from "./commands";
import type { CommandState } from "./store";
import type { InboxSnapshot, InboxState, OperatorInboxController } from "./controller";
import { inboxThreads, type InboxTurn } from "./projection";
import { presenceLabel, presenceNotices } from "./presence";

export interface InboxViewDeps {
  defaultLabel: string;
  /** Called when the operator opens a thread of a paired machine. */
  onOpenPaired?: (hubId: string, session: string) => void;
}

interface Thread {
  hubId: string;
  machineLabel: string;
  session: string;
  projectId: string;
  sessionId: string;
  turns: InboxTurn[];
  lastAt: string;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, attributes: Record<string, string> = {}, text?: string): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  if (text !== undefined) node.textContent = text;
  return node;
}

function presenceTimestamp(value: string): string {
  const age = relativeTimestamp(value);
  return age === "now" ? age : `${age} ago`;
}

/** QA F03: envelopes refused on open or verification are kept for replay
 * coverage and never shown; the operator still learns that they exist. */
export function unverifiedCount(snapshot: InboxSnapshot): number {
  return snapshot.events.filter((event) => event.verification !== "verified").length;
}

export function withheldCopy(count: number): string {
  return count === 1
    ? "1 message couldn’t be verified, so it isn’t shown."
    : `${count} messages couldn’t be verified, so they aren’t shown.`;
}

/** QA F01: the reply's trust state is a state line, not metadata. */
function commandStateMarkup(state: CommandState, machine?: string): HTMLElement {
  return el("span", { class: "operator-inbox-command-state", "data-testid": "operator-inbox-command-state", "data-state": state }, commandStatusLabel(state, machine));
}

export { browserLabel } from "../browser-label";

function codename(session: string): string {
  return /([a-z]+-[a-z]+-\d+)$/i.exec(session)?.[1] ?? session;
}

export function inboxThreadList(snapshot: InboxSnapshot): Thread[] {
  const hubs = new Set(snapshot.events.map((event) => event.hubId));
  const labels = new Map(snapshot.machines.map((machine) => [machine.hubId, machine.label ?? "Machine"]));
  const threads: Thread[] = [];
  for (const hubId of hubs) {
    for (const [session, turns] of inboxThreads(snapshot.events, hubId)) {
      const last = turns.at(-1)!;
      threads.push({
        hubId,
        machineLabel: labels.get(hubId) ?? "Machine",
        session,
        projectId: last.projectId,
        sessionId: last.sessionId,
        turns,
        lastAt: last.at,
      });
    }
  }
  return threads.sort((a, b) => (a.lastAt < b.lastAt ? 1 : -1));
}

export class InboxView {
  readonly dialog: HTMLDialogElement;
  private snapshot: InboxSnapshot | null = null;
  private selected: { hubId: string; session: string } | null = null;
  private polling = false;
  private busy = false;
  private status = "";
  private statusError = false;
  /** The drawn body; the dialog's announcer region sits beside it and survives every redraw. */
  private body?: HTMLElement;
  private readonly replyDrafts = new Map<string, string>();

  constructor(private readonly controller: OperatorInboxController, private readonly deps: InboxViewDeps) {
    this.dialog = el("dialog", { id: "operator-inbox-dialog", "aria-labelledby": "operator-inbox-title", class: "operator-inbox" });
    document.body.append(this.dialog);
    controller.subscribe((snapshot) => {
      this.snapshot = snapshot;
      if (this.dialog.open) this.render();
    });
    bindModal(this.dialog);
    this.dialog.addEventListener("close", () => {
      this.selected = null;
    });
  }

  async open(): Promise<void> {
    if (!this.dialog.open) {
      // Heading and Close exist before it opens, so its name resolves and focus
      // lands on a control, not on an empty dialog, while the snapshot loads.
      if (!this.body) {
        this.body = el("section", { class: "operator-inbox-body" });
        this.body.append(this.headingMarkup());
        this.dialog.prepend(this.body);
      }
      openModal(this.dialog);
    }
    this.snapshot = await this.controller.snapshot();
    this.render();
    if (this.controller.current().kind === "ready") void this.controller.machines().then(async () => {
      await this.controller.refreshPresence();
      this.snapshot = await this.controller.snapshot();
      this.render();
    }).catch(() => undefined);
    if (this.controller.current().kind === "ready" && this.controller.refreshReplyGrants) {
      void this.controller.refreshReplyGrants().catch(() => undefined);
    }
    this.pollIfWaiting();
  }

  private pollIfWaiting(): void {
    if (this.polling || this.controller.current().kind !== "awaiting_approval") return;
    this.polling = true;
    const step = async () => {
      let delay: number | null = 5000;
      try {
        delay = await this.controller.pollSignIn();
      } catch {
        this.status = "Can't reach Cassy Cloud. Still waiting…";
        this.render();
      }
      if (delay === null) {
        this.polling = false;
        this.status = "";
        this.snapshot = await this.controller.snapshot();
        this.render();
        return;
      }
      window.setTimeout(() => void step(), delay);
    };
    void step();
  }

  private async act(work: () => Promise<unknown>, failure: string): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.status = "";
    this.statusError = false;
    this.render();
    try {
      await work();
    } catch (error) {
      this.statusError = true;
      this.status = `${failure} ${error instanceof Error && "reason" in error ? `(${String((error as { reason: unknown }).reason)})` : ""}`.trim();
    } finally {
      this.busy = false;
      this.snapshot = await this.controller.snapshot();
      this.render();
      this.pollIfWaiting();
    }
  }

  private headingMarkup(): HTMLElement {
    const header = el("header", { class: "operator-inbox-heading" });
    header.append(el("h2", { id: "operator-inbox-title" }, "Operator inbox"));
    const close = el("button", { type: "button", id: "operator-inbox-close", "aria-label": "Close the operator inbox" }, "×");
    close.onclick = () => { dismissModal(this.dialog); };
    header.append(close);
    return header;
  }

  render(): void {
    const focusedId = this.dialog.contains(document.activeElement) ? document.activeElement?.id : null;
    const focusedText = document.activeElement instanceof HTMLTextAreaElement ? document.activeElement : null;
    const selection = focusedText ? [focusedText.selectionStart, focusedText.selectionEnd] as const : null;
    const expanded = new Set(Array.from(this.dialog.querySelectorAll<HTMLDetailsElement>(".machine-presence details[open]")).map((node) => node.id));
    const state = this.controller.current();
    const body = el("section", { class: "operator-inbox-body" });
    body.append(this.headingMarkup());
    if (this.snapshot?.generationWarning) {
      const warning = el("p", { class: "operator-inbox-warning", role: "status" }, this.snapshot.generationWarning);
      const dismiss = el("button", { type: "button" }, "OK");
      dismiss.onclick = () => this.controller.dismissGenerationWarning();
      warning.append(" ", dismiss);
      body.append(warning);
    }
    if (state.kind === "ready") {
      const requests = this.ownerReplyRequestsMarkup();
      if (requests) body.append(requests);
    }
    body.append(this.stateMarkup(state));
    if (this.status) body.append(el("p", { class: "operator-inbox-status", "data-testid": "operator-inbox-status" }, this.status));
    if (state.kind !== "ready") this.replyDrafts.clear();
    if (this.body?.parentElement === this.dialog) this.body.replaceWith(body);
    else this.dialog.prepend(body);
    this.body = body;
    // Spoken from the dialog's own persistent region, not from a node built filled
    // inside the redraw (cas-5e11); the same text is not spoken again.
    announce(this.status, { assertive: this.statusError });
    for (const details of this.dialog.querySelectorAll<HTMLDetailsElement>(".machine-presence details")) details.open = expanded.has(details.id);
    if (focusedId) {
      const next = this.dialog.ownerDocument.getElementById(focusedId);
      if (next && this.dialog.contains(next)) {
        next.focus();
        if (selection && next instanceof HTMLTextAreaElement) next.setSelectionRange(...selection);
      }
    }
  }

  private stateMarkup(state: InboxState): HTMLElement {
    switch (state.kind) {
      case "awaiting_approval":
        return this.approvalMarkup(state);
      case "ready":
        return this.readyMarkup(state);
      default:
        return this.signInMarkup(state);
    }
  }

  private signInMarkup(state: InboxState): HTMLElement {
    const section = el("form", { class: "operator-inbox-signin" });
    if (state.kind === "revoked" || state.kind === "unavailable") section.append(el("p", { class: "operator-inbox-warning" }, state.reason));
    section.append(
      el("p", { class: "operator-inbox-lead", "data-testid": "operator-inbox-lead" }, "Read your supervisors’ messages here even when their machines are off, and leave a reply for when they’re back."),
      // cas-97d58 F21: one brand, and plainly who can read the messages.
      el("p", { class: "operator-inbox-disclosure", "data-testid": "operator-inbox-disclosure" }, "Your Cassy Cloud account approves this browser. Cassy Cloud keeps messages for 90 days, encrypted when stored and sent. It holds the keys, so Cassy Cloud can read them as well as you: this isn’t end-to-end encryption."),
    );
    const name = field(document, { kind: "identifier", id: "operator-inbox-label", name: "label", label: "Name this browser", enter: "go", value: this.deps.defaultLabel, attrs: { maxlength: "80" } });
    const input = name.control;
    section.append(name.root);
    // QA F02: Enter in "Name this browser" signs in, like the button.
    const signIn = el("button", { id: "operator-inbox-signin", type: "submit", class: "primary" }, this.busy ? "Signing in…" : "Sign in");
    section.onsubmit = (event) => {
      event.preventDefault();
      void this.act(() => this.controller.beginSignIn(input.value.trim() || this.deps.defaultLabel), "Sign-in could not start.");
    };
    const actions = el("div", { class: "dialog-actions" });
    actions.append(signIn);
    section.append(actions);
    return section;
  }

  private approvalMarkup(state: Extract<InboxState, { kind: "awaiting_approval" }>): HTMLElement {
    const section = el("div", { class: "operator-inbox-approval" });
    section.append(el("p", { class: "operator-inbox-lead", "data-testid": "operator-inbox-lead" }, "Approve this browser from your Cassy Cloud account. Check that the code matches."));
    section.append(el("div", { class: "pair-code operator-inbox-code", "aria-label": "Sign-in code" }, state.userCode));
    const link = el("a", { href: state.approvalUrl, target: "_blank", rel: "noopener noreferrer", class: "button primary", id: "operator-inbox-approve-link" }, "Approve on Cassy Cloud");
    section.append(link);
    // cas-97d58 F21: the command-line route is for engineers; it stays one tap away.
    const other = el("details", { class: "operator-inbox-cli" });
    other.append(el("summary", {}, "Approve from an enrolled machine instead"));
    const command = el("p", {}, "On a machine already enrolled, run ");
    command.append(el("code", {}, `cas hub operator approve ${state.userCode}`));
    other.append(command);
    section.append(other);
    const minutes = Math.max(0, Math.round((Date.parse(state.expiresAt) - Date.now()) / 60_000));
    section.append(el("p", { role: "status", class: "operator-inbox-waiting" }, `Waiting for approval · the code expires in ${minutes < 1 ? "under a minute" : `${minutes} min`}`));
    const cancel = el("button", { type: "button", id: "operator-inbox-cancel" }, "Cancel");
    cancel.onclick = () => void this.act(() => this.controller.cancelSignIn(), "Could not cancel.");
    section.append(cancel);
    return section;
  }

  private readyMarkup(state: Extract<InboxState, { kind: "ready" }>): HTMLElement {
    const section = el("div", { class: "operator-inbox-ready" });
    const snapshot = this.snapshot;
    const threads = snapshot ? inboxThreadList(snapshot) : [];
    const selected = this.selected ? threads.find((thread) => thread.hubId === this.selected!.hubId && thread.session === this.selected!.session) : undefined;
    const withheld = snapshot ? unverifiedCount(snapshot) : 0;
    if (snapshot?.replay?.kind === "unavailable") section.append(el("p", { class: "operator-inbox-warning", role: "status" }, snapshot.replay.reason));
    if (withheld > 0) section.append(el("p", { class: "operator-inbox-withheld", "data-testid": "operator-inbox-withheld", role: "status" }, withheldCopy(withheld)));
    if (!selected) section.append(this.presenceMarkup());
    if (selected) {
      section.append(this.threadMarkup(selected));
    } else if (threads.length === 0) {
      if (snapshot?.replay?.kind === "loading") {
        section.append(el("p", { class: "operator-inbox-empty", "data-testid": "operator-inbox-empty" }, "Loading inbox history…"));
      } else if (snapshot?.replay?.kind !== "unavailable") {
        section.append(el("p", { class: "operator-inbox-empty" }, "No messages yet. Supervisor messages from enrolled machines appear here, including ones sent while this browser was away."));
      }
    } else {
      const list = el("ul", { class: "operator-inbox-threads", "aria-label": "Conversations in your inbox" });
      for (const thread of threads) {
        const item = el("li");
        const open = el("button", { type: "button", class: "operator-inbox-thread", "data-hub": thread.hubId, "data-session": thread.session });
        const last = thread.turns.at(-1)!;
        open.append(
          el("strong", {}, `${thread.machineLabel} · ${codename(thread.session)}`),
          el("span", { class: "operator-inbox-preview" }, last.kind === "reply" ? last.summary || last.message.slice(0, 120) : `You: ${last.text.slice(0, 120)}`),
          el("time", { datetime: thread.lastAt }, relativeTimestamp(thread.lastAt)),
        );
        open.onclick = () => {
          this.selected = { hubId: thread.hubId, session: thread.session };
          this.render();
        };
        item.append(open);
        list.append(item);
      }
      section.append(list);
    }
    if (snapshot?.expiredThrough) section.append(el("p", { class: "operator-inbox-expired" }, "Older history has expired. Messages are kept for 90 days."));
    const footer = el("footer", { class: "operator-inbox-footer" });
    footer.append(el("span", {}, `Signed in as ${state.label}${state.accountHint ? ` (${state.accountHint})` : ""}`));
    const signOut = el("button", { type: "button", id: "operator-inbox-signout" }, "Sign out of the inbox");
    signOut.onclick = () => void this.act(() => this.controller.signOut(), "Could not sign out.");
    footer.append(signOut);
    section.append(footer);
    return section;
  }

  private threadMarkup(thread: Thread): HTMLElement {
    const section = el("div", { class: "operator-inbox-thread-view" });
    const back = el("button", { type: "button", id: "operator-inbox-back", class: "operator-inbox-back" }, "← All conversations");
    back.onclick = () => {
      this.selected = null;
      this.render();
    };
    section.append(back, el("h3", {}, `${thread.machineLabel} · ${codename(thread.session)}`));
    const log = el("ol", { class: "operator-inbox-turns", "aria-label": `Messages with ${codename(thread.session)}` });
    const commands = new Map((this.snapshot?.commands ?? []).map((command) => [command.commandId, command]));
    // Like the Conversations thread, a run of turns by one author is named once.
    let previousAuthor: string | null = null;
    const author = (name: string): HTMLElement[] => {
      const first = name !== previousAuthor;
      previousAuthor = name;
      return first ? [el("span", { class: "operator-inbox-author", "data-testid": "operator-inbox-author" }, name)] : [];
    };
    for (const turn of thread.turns) {
      const item = el("li", { class: `operator-inbox-turn operator-inbox-${turn.kind}` });
      if (turn.kind === "reply") {
        const bubble = el("div", { class: "operator-inbox-bubble", "data-testid": "operator-inbox-bubble" });
        bubble.append(...renderMarkdown(document, turn.message));
        item.append(...author("Supervisor"), bubble);
      } else {
        item.append(...author("You"), el("p", { class: "operator-inbox-bubble", "data-testid": "operator-inbox-bubble" }, turn.text));
        if (turn.kind === "command") {
          const command = commands.get(turn.commandId);
          item.append(commandStateMarkup(command?.state ?? "pending_machine", thread.machineLabel));
        }
      }
      item.append(el("time", { datetime: turn.at }, relativeTimestamp(turn.at)));
      log.append(item);
    }
    // This device's own queued messages that have not replayed back yet.
    for (const command of this.snapshot?.commands ?? []) {
      if (command.hubId !== thread.hubId || command.sessionName !== thread.session) continue;
      if (thread.turns.some((turn) => turn.kind === "command" && turn.commandId === command.commandId)) continue;
      const item = el("li", { class: "operator-inbox-turn operator-inbox-command" });
      item.append(...author("You"), el("p", { class: "operator-inbox-bubble", "data-testid": "operator-inbox-bubble" }, command.body), commandStateMarkup(command.state, thread.machineLabel));
      log.append(item);
    }
    section.append(log);
    section.append(this.composerMarkup(thread));
    return section;
  }

  private presenceMarkup(): HTMLElement {
    const section = el("section", { class: "machine-presence", "aria-labelledby": "machine-presence-title" });
    section.append(el("h3", { id: "machine-presence-title" }, "Machine alerts"));
    const snapshot = this.snapshot;
    const presence = snapshot?.presence;
    if (snapshot?.presenceError) section.append(el("p", { role: "status" }, snapshot.presenceError));
    if (!presence) {
      section.append(el("p", {}, "Machine status has not been checked yet."));
    } else {
      const observerStale = presence.observerCheckedAt === null || Date.now() - Date.parse(presence.observerCheckedAt) > 180_000;
      if (presence.observerStatus === "unavailable" || observerStale) {
        section.append(el("p", { class: "operator-inbox-warning", "data-testid": "operator-inbox-warning", role: "status" }, "Cassy Cloud's alert check is unavailable, so an alert may take longer than five minutes."));
      }
      const machines = el("ul", { class: "machine-presence-rows", "aria-label": "Monitored machines" });
      for (const machine of presence.machines) {
        const label = snapshot?.machines.find((entry) => entry.machineId === machine.machineId)?.label ?? "Machine";
        const row = el("li", { "data-machine-presence": machine.machineId, "data-monitoring": machine.monitoring, "data-presence": machine.presence ?? "none" });
        row.append(el("strong", {}, label), el("p", {}, `${snapshot?.presenceError ? "Last known: " : ""}${presenceLabel(machine)}`));
        if (machine.lastReportAt) {
          const report = el("p", {}, "Last report ");
          report.append(el("time", { datetime: machine.lastReportAt }, presenceTimestamp(machine.lastReportAt)));
          row.append(report);
        }
        if (machine.silence) row.append(el("p", {}, `Alerts resume ${new Date(machine.silence.until).toLocaleString()}.`));
        if (machine.components.length > 0) {
          const components = el("ul", { "aria-label": `${label} component observations` });
          for (const component of machine.components) {
            const names = { hub: "Hub", serve: "Serve", factory: "Factory" };
            const states = { up: "up", degraded: "degraded", down: "down", unknown: "not known" };
            const item = el("li", { "data-component": component.component, "data-state": component.state }, `${names[component.component]}: ${states[component.state]} · observed `);
            item.append(el("time", { datetime: component.observedAt }, presenceTimestamp(component.observedAt)));
            components.append(item);
          }
          row.append(components);
        }
        if (machine.monitoring !== "not_capable") {
          if (this.controller.canManageMonitoring()) {
            const consent = el("details", { id: `presence-consent-${machine.machineId}` });
            const summary = el("summary", { id: `presence-details-${machine.machineId}`, "aria-label": `Monitoring settings for ${label}` });
            summary.append(el("span", { class: "machine-presence-chevron", "data-testid": "machine-presence-chevron", "aria-hidden": "true" }), document.createTextNode("Monitoring settings"));
            consent.append(summary);
            consent.append(el("p", {}, "Cassy Cloud receives a report about this machine's Hub, Serve and Factory about once a minute. If reports stop, an alert appears in this inbox within about five minutes while Cassy Cloud's alert check is working. It keeps only the latest status and keeps notices for 90 days; Cassy Cloud can read them. No email or phone push is sent."));
            if (machine.monitoring === "disabled") {
              const setup = el("p", {}, "Enable alerts, then run ");
              setup.append(el("code", {}, "cas hub restart"), document.createTextNode(` on ${label}. This machine must be allowed to send status reports to Cassy Cloud.`));
              consent.append(setup);
            }
            const enabled = machine.monitoring !== "enabled";
            const action = `${enabled ? "Enable" : "Disable"} alerts`;
            const toggle = el("button", { type: "button", id: `presence-toggle-${machine.machineId}`, "aria-label": `${action} for ${label}` }, action);
            toggle.disabled = this.busy;
            toggle.onclick = () => void this.act(() => this.controller.setMonitoring(machine.machineId, enabled), `Could not ${enabled ? "enable" : "disable"} alerts. Review the current setting and try again.`);
            consent.append(toggle);
            row.append(consent);
          } else {
            row.append(el("p", {}, "An account-management device can change monitoring, even while this machine is off."));
          }
        }
        machines.append(row);
      }
      if (presence.machines.length > 0) section.append(machines);
      else section.append(el("p", {}, "No enrolled machines yet."));
    }
    const notices = snapshot ? presenceNotices(snapshot.events) : [];
    if (notices.length > 0) {
      const history = el("section", { class: "machine-presence-history", "aria-labelledby": "machine-presence-history-title" });
      history.append(el("h4", { id: "machine-presence-history-title" }, "Alert history"));
      const list = el("ol", { class: "machine-presence-notices", "aria-label": "Machine alert history" });
      for (const notice of notices.slice().reverse()) {
        const label = snapshot?.machines.find((entry) => entry.machineId === notice.machineId)?.label ?? "Machine";
        const item = el("li", { "data-presence-event": notice.eventId, "data-outage-epoch": notice.outageEpoch });
        item.append(el("strong", {}, `${label} ${notice.kind === "machine_unobserved" ? "unreachable" : "recovered"}`), el("time", { datetime: notice.detectedAt }, presenceTimestamp(notice.detectedAt)));
        if (notice.refEventId) item.setAttribute("data-ref-event", notice.refEventId);
        list.append(item);
      }
      history.append(list);
      section.append(history);
    }
    const refresh = el("button", { type: "button", id: "presence-refresh" }, "Refresh machine status");
    refresh.disabled = this.busy;
    refresh.onclick = () => void this.act(() => this.controller.refreshPresence(true), "Could not refresh machine status.");
    section.append(refresh);
    return section;
  }

  private ownerReplyRequestsMarkup(): HTMLElement | null {
    const state = this.snapshot?.replyGrants;
    if (!state?.supported || !state.owner) return null;
    const pending = state.requests.filter(r => r.status === "pending");
    if (!pending.length) return null;
    const section = el("section", { "aria-label": "Reply requests" });
    section.append(el("h3", {}, "Reply requests"));
    const threads = this.snapshot ? inboxThreadList(this.snapshot) : [];
    for (const request of pending) {
      const thread = threads.find(t => t.hubId === request.hub_id && t.projectId === request.project_id && t.sessionId === request.session_id);
      const conversation = thread ? `${thread.machineLabel} · ${codename(thread.session)}` : `${request.hub_id} · ${request.session_id}`;
      const group = el("section", { "aria-label": `${request.device_label} asks to reply` });
      group.append(el("p", {}, `${request.device_label} (${request.origin}) asks to reply to ${conversation}. This allows replies only in this conversation and keeps the browser's messages.`));
      const actions = el("div", { class: "dialog-actions" });
      for (const [decision, text] of [["approve", "Allow"], ["deny", "Deny"]] as const) {
        const button = el("button", { type: "button", class: decision === "approve" ? "primary" : "", id: `reply-decision-${request.request_id}-${decision}`, "aria-label": `${text} ${request.device_label} to reply to ${conversation}` }, text);
        button.disabled = this.busy;
        button.onclick = () => void this.act(async () => {
          await this.controller.decideReplyRequest(request.request_id, decision);
          this.status = decision === "approve" ? `Replying allowed for ${request.device_label}.` : `Reply request denied for ${request.device_label}.`;
        }, "The decision could not be confirmed. Refresh and try again.");
        actions.append(button);
      }
      group.append(actions);
      section.append(group);
    }
    return section;
  }

  private composerMarkup(thread: Thread): HTMLElement {
    const form = el("form", { class: "operator-inbox-composer", "data-testid": "operator-inbox-composer" });
    const machine = this.snapshot?.machines.find((entry) => entry.hubId === thread.hubId && entry.status === "active");
    const granted = this.controller.commandScopes().some(
      (scope) =>
        scope.hub_id === thread.hubId &&
        scope.project_id === thread.projectId &&
        (scope.session_id === null || scope.session_id === thread.sessionId) &&
        scope.operations.includes("operator_message"),
    );
    if (!machine || !granted) {
      form.append(el("p", { class: "operator-inbox-hint" }, !machine
        ? "This machine is not enrolled for offline replies."
        // cas-d043 G05: what replying takes, and what signing out costs. A
        // grant's reply access is fixed when it is approved; asking for it in
        // place needs Cassy Cloud to upgrade a grant, which it cannot yet.
        : "This browser can read this conversation but not reply. To reply from it, sign out of the inbox, sign in again and allow replies when you approve it. Signing out removes the messages kept in this browser."));
      const upgrades = this.snapshot?.replyGrants;
      if (machine && upgrades?.supported) {
        form.replaceChildren(el("p", {}, "This browser can read this conversation but not reply."));
        const request = [...upgrades.requests].reverse().find(r => r.device_id === upgrades.deviceId && r.hub_id === thread.hubId && r.project_id === thread.projectId && r.session_id === thread.sessionId);
        form.dataset.requestStatus = request?.status ?? "none";
        const copy = request?.status === "pending" ? "Waiting for the account owner to allow replies. Your messages stay here."
          : request?.status === "denied" ? "The owner denied this reply request. This browser is still read-only."
          : request?.status === "expired" ? "This reply request expired. This browser is still read-only."
          : request?.status === "approved" ? "Reply permission is being refreshed. Your messages stay here." : "Ask the account owner to allow replies without signing out.";
        form.append(el("p", { role: "status" }, copy));
        if (request?.status !== "pending" && request?.status !== "approved") {
          const ask = el("button", { type: "button", id: "operator-inbox-ask-reply" }, this.busy ? "Asking…" : "Ask to reply");
          ask.disabled = this.busy;
          ask.onclick = () => void this.act(() => this.controller.askToReply({ hubId: thread.hubId, projectId: thread.projectId, sessionId: thread.sessionId }), "The request could not be confirmed. Try again.");
          form.append(ask);
        }
      }
      return form;
    }
    const reply = field(document, { kind: "prose", id: "operator-inbox-reply", name: "reply", label: `Reply — ${machine.label ?? "the machine"} gets it when it’s back`, enter: "enter", lines: 3, required: true, attrs: { maxlength: "8000" } });
    const text = reply.control;
    const draftKey = JSON.stringify([thread.hubId, thread.projectId, thread.sessionId]);
    text.value = this.replyDrafts.get(draftKey) ?? "";
    text.oninput = () => this.replyDrafts.set(draftKey, text.value);
    const send = el("button", { type: "submit", class: "primary", id: "operator-inbox-send" }, this.busy ? "Queuing…" : "Queue reply");
    form.append(reply.root, send);
    const feedback = fieldFeedback(text);
    bindForm(form, () => {
      const body = text.value.trim();
      if (!body) { feedback.show("Write a reply first."); return; }
      void this.act(async () => {
        await this.controller.queueMessage(
          { machineId: machine.machineId, hubId: thread.hubId, projectId: thread.projectId, sessionId: thread.sessionId, sessionName: thread.session },
          body,
        );
        this.replyDrafts.delete(draftKey);
        text.value = "";
      }, "The reply was not queued.");
    });
    return form;
  }
}
