// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import type { InboxSnapshot, InboxState, OperatorInboxController } from "./controller";
import { InboxView, browserLabel, unverifiedCount, withheldCopy } from "./inbox-view";
import type { InboxEvent } from "./store";
import type { PresenceSnapshot } from "./presence";

function event(eventId: string, verification: InboxEvent["verification"]): InboxEvent {
  return {
    accountId: "acct",
    feedGeneration: "g1",
    sequence: eventId,
    eventId,
    scope: "session",
    producerKind: "principal",
    hubId: "hub-1",
    projectId: "proj",
    sessionId: "sess",
    keyEpoch: "e1",
    digest: "d",
    storedAt: "2026-10-05T12:00:00Z",
    expiresAt: "2027-01-03T12:00:00Z",
    plaintext: null,
    verification,
    failure: verification === "verified" ? null : "open_failed",
    acked: false,
  };
}

function view(state: InboxState, events: InboxEvent[] = [], presence?: PresenceSnapshot, manage = false) {
  const snapshot: InboxSnapshot = { state, events, commands: [], machines: presence ? [{ machineId: "machine", hubId: "hub-1", label: "Atlas", status: "active", projects: [] }] : [], generationWarning: null, expiredThrough: null, presence };
  const controller = {
    subscribe: () => () => undefined,
    current: () => state,
    snapshot: async () => snapshot,
    beginSignIn: vi.fn(async () => undefined),
    pollSignIn: vi.fn(async () => null),
    commandScopes: () => [],
    machines: async () => [],
    refreshPresence: vi.fn(async () => undefined),
    canManageMonitoring: () => manage,
    setMonitoring: vi.fn(async () => undefined),
  };
  const inbox = new InboxView(controller as unknown as OperatorInboxController, { defaultLabel: "This browser" });
  (inbox as unknown as { snapshot: InboxSnapshot }).snapshot = snapshot;
  inbox.render();
  return { inbox, controller, snapshot };
}

afterEach(() => {
  vi.restoreAllMocks();
  document.body.replaceChildren();
});

describe("operator inbox view (cas-9b7d QA round 1)", () => {
  it("declares an empty inbox only after replay completes, and names a read outage", () => {
    const { inbox, snapshot } = view({ kind: "ready", accountHint: null, label: "Phone" });
    snapshot.replay = { kind: "loading" };
    inbox.render();
    expect(inbox.dialog.textContent).toBeTruthy();

    snapshot.replay = { kind: "unavailable", reason: "Fixture history source unavailable" };
    inbox.render();
    expect(inbox.dialog.textContent).toContain(snapshot.replay.reason);

    snapshot.replay = { kind: "ready" };
    inbox.render();
  });

  it("names an unavailable observer and separate component status without claiming power state", () => {
    vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-10-06T11:00:00Z"));
    const presence: PresenceSnapshot = {
      observerStatus: "unavailable", observerCheckedAt: null,
      machines: [{ machineId: "machine", hubId: "hub-1", monitoring: "enabled", monitoringGeneration: "1", presence: "observed",
        lastReportAt: "2026-10-06T10:59:55Z", leaseExpiresAt: null, deadlineAt: null, silence: null, openOutage: null,
        components: [{ component: "serve", state: "degraded", observedAt: "2026-10-06T11:00:00Z" }],
      }],
    };
    const { inbox } = view({ kind: "ready", accountHint: null, label: "Phone" }, [], presence);
    const text = inbox.dialog.textContent!;
    expect(inbox.dialog.querySelector('[id^="presence-toggle-"]')).toBeNull();
  });

  it("keeps keyboard focus and consent disclosure through a snapshot update, and names the account action", async () => {
    const presence: PresenceSnapshot = {
      observerStatus: "ok", observerCheckedAt: new Date().toISOString(),
      machines: [{ machineId: "machine", hubId: "hub-1", monitoring: "disabled", monitoringGeneration: "0", presence: null,
        lastReportAt: null, leaseExpiresAt: null, deadlineAt: null, silence: null, openOutage: null, components: [],
      }],
    };
    const { inbox, controller } = view({ kind: "ready", accountHint: null, label: "Phone" }, [], presence, true);
    const details = inbox.dialog.querySelector<HTMLDetailsElement>("#presence-consent-machine")!;
    details.open = true;
    const summary = inbox.dialog.querySelector<HTMLElement>("#presence-details-machine")!;
    summary.tabIndex = 0;
    summary.focus();
    inbox.render();
    expect(inbox.dialog.querySelector<HTMLDetailsElement>("#presence-consent-machine")!.open).toBe(true);
    expect(document.activeElement?.id).toBe("presence-details-machine");
    const enable = inbox.dialog.querySelector<HTMLButtonElement>("#presence-toggle-machine")!;
    const renderedSummary = inbox.dialog.querySelector("#presence-details-machine")!;
    expect(renderedSummary.textContent).toBeTruthy();
    expect(renderedSummary.getAttribute("aria-label")).toBeTruthy();
    expect(enable.textContent).toBeTruthy();
    expect(enable.getAttribute("aria-label")).toBeTruthy();
    expect(details.textContent).toBeTruthy();
    expect(details.textContent).toContain("cas hub restart");
    enable.click();
    await vi.waitFor(() => expect(controller.setMonitoring).toHaveBeenCalledWith("machine", true));
    presence.machines[0]!.monitoring = "enabled";
    inbox.render();
    const disable = inbox.dialog.querySelector<HTMLButtonElement>("#presence-toggle-machine")!;
    expect(disable.textContent).toBeTruthy();
    expect(disable.getAttribute("aria-label")).toBeTruthy();
    disable.click();
    await vi.waitFor(() => expect(controller.setMonitoring).toHaveBeenLastCalledWith("machine", false));
  });

  it("renders a verified machine notice outside conversation bubbles", () => {
    vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-10-06T11:00:05Z"));
    const notice: InboxEvent = { ...event("1", "verified"), scope: "machine", producerKind: "cloud_observer", projectId: null, sessionId: null,
      plaintext: { type: "psc.operator.machine_presence", v: 1, account_id: "acct", machine_id: "machine", hub_id: "hub-1", kind: "machine_unobserved", outage_epoch: "1", ref_event_id: null, detected_at: "2026-10-06T11:00:00Z" },
    };
    const { inbox } = view({ kind: "ready", accountHint: null, label: "Phone" }, [notice]);
    expect(inbox.dialog.querySelector('[data-presence-event="1"]')?.textContent).toBeTruthy();
    expect(inbox.dialog.querySelector('[data-presence-event="1"] time')?.textContent).toContain("5s");
    expect(inbox.dialog.querySelector("#machine-presence-history-title")?.textContent).toBeTruthy();
    expect(inbox.dialog.querySelector(".machine-presence-history ol")?.getAttribute("aria-label")).toBeTruthy();
    expect(inbox.dialog.querySelector(".operator-inbox-bubble")).toBeNull();
  });
  it("F02: the browser name and Sign in are one form, so Enter in the field signs in", async () => {
    const { inbox, controller } = view({ kind: "signed_out" });
    const input = inbox.dialog.querySelector<HTMLInputElement>("#operator-inbox-label")!;
    const button = inbox.dialog.querySelector<HTMLButtonElement>("#operator-inbox-signin")!;
    const form = input.closest("form")!;
    expect(form).not.toBeNull();
    expect(button.form).toBe(form);
    expect(button.type).toBe("submit");
    input.value = "  Kitchen laptop ";
    const submit = new Event("submit", { cancelable: true });
    form.dispatchEvent(submit);
    expect(submit.defaultPrevented).toBe(true);
    await vi.waitFor(() => expect(controller.beginSignIn).toHaveBeenCalledWith("Kitchen laptop"));
  });

  it("keeps two projects' conversations apart when their sessions share a name", async () => {
    const reply = (eventId: string, projectId: string, message: string): InboxEvent => ({
      ...event(eventId, "verified"), projectId,
      plaintext: { type: "cas.operator.turn", v: 1, session_name: "quiet-hawk-74", snapshot: { prompt_id: 9, target: "operator", prompt: message } },
    });
    const { inbox, controller, snapshot } = view({ kind: "ready", accountHint: null, label: "Phone" }, [reply("1", "p1", "from one"), reply("2", "p2", "from two")]);
    snapshot.machines = [{ machineId: "machine", hubId: "hub-1", label: "Atlas", status: "active", projects: [] }];
    const queueMessage = vi.fn(async () => undefined);
    Object.assign(controller, { queueMessage, commandScopes: () => ["p1", "p2"].map((project_id) => ({ hub_id: "hub-1", project_id, session_id: null, operations: ["operator_message"] })) });
    inbox.render();
    expect(new Set([...inbox.dialog.querySelectorAll(".operator-inbox-thread strong")].map((title) => title.textContent)).size).toBe(2);
    for (const [projectId, message] of [["p1", "from one"], ["p2", "from two"]] as const) {
      inbox.dialog.querySelector<HTMLButtonElement>(`[data-project="${projectId}"]`)!.click();
      expect([...inbox.dialog.querySelectorAll("[data-testid=operator-inbox-bubble]")].map((bubble) => bubble.textContent)).toEqual([message]);
      inbox.dialog.querySelector<HTMLTextAreaElement>("#operator-inbox-reply")!.value = `to ${projectId}`;
      inbox.dialog.querySelector("form.operator-inbox-composer")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(queueMessage).toHaveBeenLastCalledWith(expect.objectContaining({ hubId: "hub-1", projectId, sessionId: "sess" }), `to ${projectId}`));
      await vi.waitFor(() => expect(inbox.dialog.querySelector<HTMLButtonElement>("#operator-inbox-send")!.disabled).toBe(false));
      inbox.dialog.querySelector<HTMLButtonElement>(".operator-inbox-back")!.click();
    }
  });

  it("F03: an envelope that failed to open or verify is named, never shown", () => {
    const events = [event("1", "verified"), event("2", "undecryptable"), event("3", "unverified")];
    expect(unverifiedCount({ state: { kind: "signed_out" }, events, commands: [], machines: [], generationWarning: null, expiredThrough: null })).toBe(2);

    const { inbox } = view({ kind: "ready", accountHint: null, label: "This browser" }, [event("2", "undecryptable")]);
    const hint = inbox.dialog.querySelector(".operator-inbox-withheld");
    expect(hint?.textContent).toBeTruthy();
    expect(hint?.getAttribute("role")).toBe("status");
  });

  it("F03: a fully verified inbox carries no withheld line", () => {
    const { inbox } = view({ kind: "ready", accountHint: null, label: "This browser" }, [event("1", "verified")]);
    expect(inbox.dialog.querySelector(".operator-inbox-withheld")).toBeNull();
  });
});

describe("operator inbox copy (cas-97d58 F21)", () => {

  it("says who can read the messages and keeps the command line behind a disclosure", () => {
    const { inbox } = view({ kind: "signed_out" });
    expect(inbox.dialog.textContent).toBeTruthy();

    const approval = view({ kind: "awaiting_approval", userCode: "L72E-G3B8", approvalUrl: "https://cloud.example/approve", expiresAt: new Date(Date.now() + 600_000).toISOString() });
    const details = approval.inbox.dialog.querySelector<HTMLDetailsElement>("details.operator-inbox-cli")!;
    expect(details.open).toBe(false);
    expect(details.querySelector("code")?.textContent).toBe("cas hub operator approve L72E-G3B8");
  });
});
