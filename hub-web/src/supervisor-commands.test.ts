// @vitest-environment jsdom
import { beforeAll, describe, expect, it, vi } from "vitest";
import { COMMAND_ERROR_PREFIX, SlashCommands, SupervisorCommandSession, commandReceiptNode, updateCommandReceipts, type CommandReceipt } from "./supervisor-commands";
import type { CommandEntry } from "./supervisor-control-model";
import { sendsOnEnter } from "./supervisor-message";

const COMMAND_LIST = [["model", "Model"], ["usage", "Usage"], ["compact", "Compact"], ["mcp", "Reload Cassy"], ["clear", "Clear"], ["finish", "Finish"], ["standby", "Standby"], ["exit", "Exit"], ["shell", "Shell"]] as const;
const DESTRUCTIVE = new Set(["clear", "exit", "finish", "standby"]);
function entriesFor(harness: string | undefined): CommandEntry[] {
  const lacks: Record<string, string[]> = { claude: [], codex: ["shell"], grok: [], agy: ["shell"] };
  const offered = (id: string) => harness !== undefined && harness in lacks && !lacks[harness]!.includes(id);
  return COMMAND_LIST.map(([id, label]) => ({
    id, label, destructive: DESTRUCTIVE.has(id) || (harness === "codex" && id === "mcp"), available: offered(id),
    ...(offered(id) ? {} : { reason: "this CLI has no such command" }),
  }));
}

function commandComposer(harness: string | undefined, send: (message: unknown) => void, options: {
  unavailable?: () => string | undefined;
  control?: () => Promise<void>;
  birth?: () => string;
  openControl?: (view: "model" | "usage") => void;
} = {}) {
  let input: HTMLTextAreaElement;
  let palette: SlashCommands | undefined;
  let storedDraft = "";
  const unavailable = options.unavailable ?? (() => undefined);
  const session = new SupervisorCommandSession({
    unavailable,
    control: options.control ?? (async () => {}),
    birth: options.birth,
    send: message => {
      send(message);
      return true;
    },
    changed: () => palette?.reconcile(),
    clearDraft: original => {
      if (storedDraft === original) storedDraft = "";
      if (input.value === original) input.value = "";
    },
    completed: origin => palette?.returnFocus(origin),
  });
  session.entries = entriesFor(harness);
  return {
    session,
    get draft() { return storedDraft; },
    mount(next: HTMLTextAreaElement) {
      input = next;
      input.addEventListener("input", () => { storedDraft = input.value; });
      palette = new SlashCommands(input, { harness: () => harness, unavailable, label: () => "test supervisor", session, openControl: options.openControl ?? (() => {}) });
      return palette;
    },
  };
}

// jsdom has no modal dialog: the stubs open and close it and fire `close` as a browser does.
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; this.dispatchEvent(new Event("close")); };
});
const confirmation = () => document.querySelector<HTMLDialogElement>('dialog[role="alertdialog"]');
const cancelConfirmation = () => confirmation()!.dispatchEvent(new Event("cancel", { cancelable: true }));

function holdControl() {
  let resolve!: () => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<void>((release, refuse) => { resolve = release; reject = refuse; });
  return { promise, resolve, reject };
}

describe("supervisor slash commands", () => {
  it("draws the daemon's list: Standby asks first, an unavailable command keeps its row and reason, an unmeasured harness gets one sentence", () => {
    const rows = (harness: string | undefined) => {
      document.body.innerHTML = '<section><textarea></textarea></section>';
      const commands = commandComposer(harness, vi.fn()).mount(document.querySelector("textarea")!);
      commands.show();
      const buttons = [...document.querySelectorAll<HTMLButtonElement>("[data-supervisor-command]")];
      return { buttons, text: document.querySelector("#supervisor-command-palette")!.textContent ?? "", commands };
    };
    for (const harness of ["claude", "codex"]) {
      const { buttons, commands } = rows(harness);
      expect(buttons.map(button => button.dataset.supervisorCommand)).toEqual(COMMAND_LIST.map(([id]) => id));
      commands.dispose();
    }
    const codex = rows("codex");
    expect(codex.buttons.find(button => button.dataset.supervisorCommand === "shell")?.getAttribute("aria-disabled")).toBe("true");
    expect(codex.buttons.find(button => button.dataset.supervisorCommand === "usage")?.hasAttribute("aria-disabled")).toBe(false);
    expect(codex.text).toContain("Unavailable · this CLI has no such command");
    codex.commands.dispose();
    const other = rows("unmeasured");
    expect(other.buttons).toEqual([]);
    expect(other.text).toContain("has not measured");
    other.commands.dispose();
  });
  it("routes /mcp to Reload Cassy for Claude, confirms Codex's supervisor restart, and names unsupported harnesses", async () => {
    for (const [harness, typed] of [["claude", " /mcp \n"], ["claude", "/reload-cassy"], ["codex", "/mcp"], ["codex", " /reload-cassy\n"], ["other", "/mcp"], [undefined, "/mcp"]] as const) {
      document.body.innerHTML = '<section><textarea></textarea></section>';
      const input = document.querySelector("textarea")!;
      const run = vi.fn();
      const commands = commandComposer(harness, run).mount(input);
      input.value = typed;
      const typeAndSubmit = () => {
        input.dispatchEvent(new Event("input", { bubbles: true }));
        const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
        input.dispatchEvent(enter);
        expect(enter.defaultPrevented).toBe(true);
      };
      typeAndSubmit();
      if (harness === "claude") {
        await Promise.resolve();
        expect(run).toHaveBeenCalledWith({ SupervisorCommand: { client_ref: expect.any(String), command: "mcp", confirmed: false } });
        await vi.waitFor(() => expect(input.value).toBe(""));
      } else if (harness === "codex") {
        const panel = document.querySelector<HTMLElement>("#supervisor-command-palette")!;
        const reload = () => document.querySelector<HTMLButtonElement>('[data-command-confirm="mcp"]');
        const expectConfirmation = () => {
          expect(confirmation()?.open).toBe(true);
          expect(reload()?.closest("[hidden]")).toBeNull();
          expect(reload()?.disabled).toBe(false);
        };
        expectConfirmation();
        input.dispatchEvent(new Event("input", { bubbles: true }));
        expectConfirmation();
        commands.sync();
        expectConfirmation();
        document.querySelector<HTMLButtonElement>('[role="alertdialog"] button.secondary')!.click();
        expect(panel.hidden).toBe(true);
        expect(confirmation()).toBeNull();
        expect(run).not.toHaveBeenCalled();
        typeAndSubmit();
        reload()!.click();
        await Promise.resolve();
        expect(run).toHaveBeenCalledTimes(1);
        expect(run).toHaveBeenCalledWith({ SupervisorCommand: { client_ref: expect.any(String), command: "mcp", confirmed: true } });
        await vi.waitFor(() => expect(input.value).toBe(""));
      } else {
        expect(run).not.toHaveBeenCalled();
        const panel = document.querySelector("#supervisor-command-palette")!.textContent;
        expect(panel).toMatch(/Unavailable|has not measured/);
      }
      commands.dispose();
    }
    document.body.innerHTML = '<section><textarea></textarea></section>';
    const input = document.querySelector("textarea")!;
    const run = vi.fn();
    const commands = commandComposer("claude", run).mount(input);
    input.value = "\\reload-cassy";
    expect(commands.submit()).toBe(false);
    await Promise.resolve();
    expect(run).not.toHaveBeenCalled();
    commands.dispose();
  });
  it("sends a ! line to Claude as one shell frame, refuses it naming any other harness, and keeps the output card (cas-4039)", async () => {
    const enter = (input: HTMLTextAreaElement, text: string) => {
      input.value = text;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
      input.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
    };
    for (const [harness, typed, refusal] of [["claude", "! cas hub pair --origin https://hub.example ", ""], ["codex", "!echo hi", "codex"], ["claude", "!", "Type a command"], ["claude", "!echo hi\nwhoami", "one line"]] as const) {
      document.body.innerHTML = '<section><textarea></textarea></section>';
      const input = document.querySelector("textarea")!;
      const run = vi.fn();
      const commands = commandComposer(harness, run);
      commands.mount(input);
      enter(input, typed);
      if (typed.startsWith("! cas")) {
        await vi.waitFor(() => expect(input.value).toBe(""));
        expect(confirmation()).toBeNull();
        expect(run).toHaveBeenCalledExactlyOnceWith({ SupervisorCommand: { client_ref: expect.any(String), command: "shell", confirmed: false, input: "cas hub pair --origin https://hub.example" } });
      } else {
        expect(run).not.toHaveBeenCalled();
        expect(input.value).toBe(typed);
        expect(document.querySelector('[role="status"]')?.textContent).toContain(refusal);
      }
    }
    const receipt: CommandReceipt = { client_ref: "cmd-1", command: "shell", phase: "observed", detail: "The harness ran the shell command. Its output is below.", output: "hi", interactive: false };
    const settled = vi.fn();
    const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send: () => true, changed: () => {}, settled });
    await session.run("shell", false);
    session.receive({ ...receipt, client_ref: [...session.receipts.keys()][0]! });
    expect(settled).not.toHaveBeenCalled();
    expect(session.visibleReceipts).toHaveLength(1);
    const card = commandReceiptNode(receipt);
    expect(card.querySelector("strong")?.textContent).toBe("! command · Observed");
    expect(card.querySelector("details")?.open).toBe(true);
  });
  it("filters command suggestions but submits only an exact supported command", async () => {
    document.body.innerHTML = '<section><textarea aria-label="Message"></textarea></section>';
    const input = document.querySelector("textarea")!;
    const run = vi.fn();
    const openControl = vi.fn();
    const commands = commandComposer("grok", run, { openControl }).mount(input);
    input.value = "/us"; input.dispatchEvent(new Event("input"));
    expect(document.querySelectorAll("[data-supervisor-command]")).toHaveLength(1);
    const partial = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
    input.dispatchEvent(partial);
    expect(partial.defaultPrevented).toBe(false);
    expect(openControl).not.toHaveBeenCalled();
    document.querySelector<HTMLButtonElement>("[data-supervisor-command]")!.click();
    expect(openControl).toHaveBeenLastCalledWith("usage");
    expect(input.value).toBe("");
    input.value = "/model"; input.dispatchEvent(new Event("input"));
    const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
    input.dispatchEvent(enter);
    expect(enter.defaultPrevented).toBe(true);
    expect(openControl).toHaveBeenLastCalledWith("model");
    expect(run).not.toHaveBeenCalled();
    commands.dispose();
  });

  it("keeps an unsent draft when a header command opens a control or Shell; only the typed command is consumed", () => {
    document.body.innerHTML = '<button id="conversation-commands"></button><section><textarea></textarea></section>';
    const anchor = document.querySelector<HTMLButtonElement>("#conversation-commands")!;
    const input = document.querySelector("textarea")!;
    const openControl = vi.fn();
    const commands = commandComposer("claude", vi.fn(), { openControl }).mount(input);
    const choose = (id: string, from?: HTMLElement) => { commands.show(from); document.querySelector<HTMLButtonElement>(`[data-supervisor-command="${id}"]`)!.click(); };
    input.value = "/usage report is due"; choose("model", anchor);
    expect(openControl).toHaveBeenLastCalledWith("model");
    expect(input.value).toBe("/usage report is due");
    input.value = "ship the fix"; choose("shell", anchor);
    expect(input.value).toBe("! ship the fix");
    input.value = "/sh"; input.dispatchEvent(new Event("input")); choose("shell");
    expect(input.value).toBe("! ");
    commands.dispose();
  });

  it("sends an ordinary chat message with a command confirmation open", () => {
    document.body.innerHTML = '<section><textarea></textarea></section>';
    const input = document.querySelector("textarea")!;
    const run = vi.fn();
    const sendChat = vi.fn();
    const commands = commandComposer("codex", run).mount(input);
    input.onkeydown = event => {
      if (event.defaultPrevented || !sendsOnEnter(event)) return;
      event.preventDefault();
      if (!commands.submit()) sendChat(input.value);
    };
    const pressEnter = (text: string) => {
      input.focus();
      input.value = text;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    };
    try {
      pressEnter("/reload-cassy");
      expect(document.querySelector('[data-command-confirm="mcp"]')).not.toBeNull();
      pressEnter("Continue with the review.");
      expect(sendChat.mock.calls).toEqual([["Continue with the review."]]);
      expect(run).not.toHaveBeenCalled();
    } finally {
      commands.dispose();
    }
  });

  it("lets pasted paths and unsupported slash text reach the normal composer send", () => {
    document.body.innerHTML = '<section><textarea aria-label="Message"></textarea></section>';
    const input = document.querySelector("textarea")!;
    const run = vi.fn();
    const commands = commandComposer("codex", run, { unavailable: () => "No command control" }).mount(input);
    for (const text of ["/home/pippenz/notes.md", "/mnt/notes.md review this", "/shell whoami", "/usage-report", "//usage", " /usage"]) {
      input.value = text; input.dispatchEvent(new Event("input"));
      const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
      input.dispatchEvent(enter);
      expect(enter.defaultPrevented, text).toBe(false);
      expect(commands.submit(), text).toBe(false);
      expect(document.querySelector<HTMLElement>("#supervisor-command-palette")!.hidden, text).toBe(true);
      expect(input.value).toBe(text);
    }
    expect(run).not.toHaveBeenCalled();
    commands.dispose();
  });

  it("requires a separate destructive confirmation naming the supervisor", async () => {
    document.body.innerHTML = '<section><textarea></textarea></section>';
    const input = document.querySelector("textarea")!;
    const run = vi.fn();
    const commands = commandComposer("claude", run).mount(input);
    input.value = "/clear";
    commands.submit();
    expect(run).not.toHaveBeenCalled();
    const confirm = document.querySelector<HTMLButtonElement>("[data-command-confirm]")!;
    expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain("test supervisor");
    const dialog = document.querySelector<HTMLElement>('[role="alertdialog"]')!;
    expect(document.getElementById(dialog.getAttribute("aria-labelledby")!)?.tagName).toBe("H2");
    confirm.click(); await Promise.resolve();
    expect(run).toHaveBeenCalledWith({ SupervisorCommand: { client_ref: expect.any(String), command: "clear", confirmed: true } });
    await vi.waitFor(() => expect(input.value).toBe(""));
    commands.dispose();
  });

  it("asks with the line the daemon sent for the running harness", () => {
    document.body.innerHTML = '<section><textarea></textarea></section>';
    const input = document.querySelector("textarea")!;
    const composer = commandComposer("grok", vi.fn());
    composer.session.entries = composer.session.entries.map(entry => entry.id === "mcp" ? { ...entry, destructive: true, confirm: "Grok restarts its supervisor on the installed build." } : entry);
    const commands = composer.mount(input);
    input.value = "/mcp";
    commands.submit();
    expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain("Grok restarts its supervisor on the installed build.");
    commands.dispose();
  });

  it("opens the confirmation as a modal on Cancel, and Escape returns to the composer (cas-c009, cas-eb70)", () => {
    document.body.innerHTML = '<section><textarea></textarea></section>';
    const input = document.querySelector("textarea")!;
    const run = vi.fn();
    const commands = commandComposer("claude", run).mount(input);
    input.value = "/finish"; input.focus();
    commands.submit();
    const dialog = confirmation()!;
    expect(dialog.open).toBe(true);
    expect(dialog.parentElement).toBe(document.body);
    expect(document.getElementById(dialog.getAttribute("aria-labelledby")!)?.textContent).toBe("test supervisor");
    const [cancel, finish] = [...dialog.querySelectorAll("button")];
    expect([cancel.hasAttribute("data-command-confirm"), finish.getAttribute("data-command-confirm")]).toEqual([false, "finish"]);
    expect(document.activeElement).toBe(cancel);
    cancelConfirmation();
    expect(confirmation()).toBeNull();
    expect(document.querySelector<HTMLElement>("#supervisor-command-palette")!.hidden).toBe(true);
    expect(document.activeElement).toBe(input);
    expect(run).not.toHaveBeenCalled();
    commands.dispose();
  });

  it.each(["confirming", "sending", "refused", "outside press", "Commands toggle", "Escape", "pre-confirm Cancel"])("reconciles reload through %s", async scenario => {
    const lease = holdControl();
    const send = vi.fn();
    const controller = commandComposer("codex", send, { control: () => lease.promise });
    const fromHeader = !["confirming", "sending", "refused"].includes(scenario);
    const textarea = () => {
      document.body.innerHTML = '<button id="conversation-commands"></button><section><textarea></textarea></section>';
      const input = document.querySelector("textarea")!;
      input.value = "/reload-cassy";
      return input;
    };
    const panel = () => document.querySelector<HTMLElement>("#supervisor-command-palette")!;
    const anchor = () => document.querySelector<HTMLButtonElement>("#conversation-commands")!;
    const confirm = () => document.querySelector<HTMLButtonElement>('[data-command-confirm="mcp"]')!;
    const first = textarea();
    const original = controller.mount(first);
    first.dispatchEvent(new Event("input"));
    if (fromHeader) {
      original.show(anchor());
      panel().querySelector<HTMLButtonElement>('[data-supervisor-command="mcp"]')!.click();
    } else original.submit();
    confirm().focus();
    if (scenario === "pre-confirm Cancel") {
      document.querySelector<HTMLButtonElement>('[role="alertdialog"] button.secondary')!.click();
    } else if (scenario !== "confirming") confirm().click();
    original.dispose();
    const input = textarea();
    const replacement = controller.mount(input);
    try {
      if (scenario === "confirming") {
        expect(document.activeElement).toBe(confirm());
        expect(confirm().disabled).toBe(false);
        return;
      }
      if (scenario !== "pre-confirm Cancel") {
        expect(confirm().disabled).toBe(true);
        expect(replacement.submit()).toBe(true);
      }
      if (scenario === "refused") {
        const refusal = new Error("Studio iPad");
        lease.reject(refusal);
        await vi.waitFor(() => expect(document.querySelector('[role="status"]')?.textContent).toBe(refusal.message));
        anchor().onclick = () => replacement.show(anchor());
        anchor().click();
        expect(anchor().getAttribute("aria-expanded")).toBe("true");
        expect(input.value).toBe("/reload-cassy");
        expect(controller.draft).toBe("/reload-cassy");
        expect(send).not.toHaveBeenCalled();
        return;
      }
      if (scenario === "outside press") document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
      if (scenario === "Commands toggle") replacement.show(anchor());
      if (scenario === "Escape") cancelConfirmation();
      lease.resolve();
      await lease.promise;
      if (scenario === "pre-confirm Cancel") expect(send).not.toHaveBeenCalled();
      else expect(send.mock.calls).toEqual([[{ SupervisorCommand: { client_ref: expect.any(String), command: "mcp", confirmed: true } }]]);
      if (scenario === "sending") {
        await vi.waitFor(() => expect(input.value).toBe(""));
        expect(controller.draft).toBe("");
        expect(document.activeElement).toBe(input);
      }
    } finally {
      replacement.dispose();
    }
  });

  it("dismisses the header confirmation with Escape and removes its dialog and the body panel on dispose", () => {
    document.body.innerHTML = '<button id="conversation-commands"></button><section><textarea></textarea></section>';
    const anchor = document.querySelector<HTMLButtonElement>("#conversation-commands")!;
    const send = vi.fn();
    const { mount, session } = commandComposer("codex", send);
    const palette = mount(document.querySelector("textarea")!);
    const confirmFromHeader = () => {
      palette.show(anchor);
      document.querySelector<HTMLButtonElement>('[data-supervisor-command="mcp"]')!.click();
      expect(confirmation()?.open).toBe(true);
    };
    confirmFromHeader();
    cancelConfirmation();
    expect(session.intent).toBeUndefined();
    expect(confirmation()).toBeNull();
    confirmFromHeader();
    palette.dispose();
    expect(document.querySelector("#supervisor-command-palette")).toBeNull();
    expect(confirmation()).toBeNull();
    expect(send).not.toHaveBeenCalled();
  });

  it("drops a sending intent on a new session birth before any frame is sent", async () => {
    const lease = holdControl();
    const send = vi.fn();
    let birth = "first";
    document.body.innerHTML = '<section><textarea></textarea></section>';
    const controller = commandComposer("claude", send, { control: () => lease.promise, birth: () => birth });
    const input = document.querySelector("textarea")!;
    const palette = controller.mount(input);
    input.value = "/mcp";
    palette.submit();
    birth = "replacement";
    palette.reconcile();
    expect(controller.session.intent).toBeUndefined();
    lease.resolve();
    await lease.promise;
    expect(send).not.toHaveBeenCalled();
    expect(input.value).toBe("/mcp");
    palette.dispose();
  });

  it("keeps submission separate from execution and allows only Close for uncertain Usage", async () => {
    const detail = "Command submitted; harness execution is not confirmed yet.";
    const row = commandReceiptNode({ client_ref: "cmd-1", command: "compact", phase: "submitted", detail, output: "<unsafe>", interactive: false });
    expect(row.dataset.phase).toBe("submitted");
    expect(row.querySelector("p")?.textContent).toBe(detail);
    expect(row.querySelector("unsafe")).toBeNull();
    expect(row.querySelector("pre")?.textContent).toBe("<unsafe>");
    for (const [phase, waiting] of [["queued", true], ["submitted", true], ["observed", false], ["unconfirmed", false]] as const) {
      expect(Boolean(commandReceiptNode({ client_ref: "r", command: "mcp", phase, detail: "", output: "", interactive: false }).querySelector(".reload-wait"))).toBe(waiting);
    }
    const send = vi.fn().mockReturnValue(true);
    const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
    await session.run("usage", false);
    const ref = [...session.receipts.keys()][0];
    const uncertain: CommandReceipt = { client_ref: ref, command: "usage", phase: "unconfirmed", detail: "Outcome unknown", output: "", interactive: false };
    session.receive(uncertain);
    const pending: Promise<void>[] = [];
    const recovery = commandReceiptNode(uncertain, key => { pending.push(session.step(ref, key)); });
    const close = recovery.querySelector("button");
    expect(close?.textContent).toBeTruthy();
    expect(recovery.querySelectorAll("button")).toHaveLength(1);
    close!.click();
    await Promise.all(pending);
    expect(send).toHaveBeenLastCalledWith({ SupervisorCommandStep: { client_ref: ref, key: "cancel" } });
    session.receive({ ...uncertain, phase: "observed" });
    expect(commandReceiptNode({ ...uncertain, command: "compact" }, () => {}).querySelector("button")).toBeNull();
  });
});

describe("supervisor command receipts", () => {
  it("settles a finished /mcp into one toast with no card, while a failure keeps its card until Dismiss (cas-95ea)", async () => {
    vi.useFakeTimers();
    try {
      const settled = vi.fn();
      const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send: () => true, changed: () => {}, settled });
      await session.run("mcp", false);
      const ok = [...session.receipts.keys()][0]!;
      const observed: CommandReceipt = { client_ref: ok, command: "mcp", phase: "observed", detail: "Cassy reloaded: PID 2202, version 9.99.2 (previous PID 1101).", output: "", interactive: false };
      session.receive(observed); session.receive(observed);
      expect(settled).toHaveBeenCalledExactlyOnceWith(observed);
      expect(session.visibleReceipts).toEqual([]);

      await session.run("mcp", false);
      const failed = [...session.receipts.keys()][1]!;
      session.reject(failed, `${COMMAND_ERROR_PREFIX} The supervisor is busy.`);
      expect(session.visibleReceipts.map(receipt => [receipt.client_ref, receipt.phase])).toEqual([[failed, "refused"]]);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(session.visibleReceipts).toHaveLength(1);
      await session.dismiss(failed);
      expect(session.visibleReceipts).toEqual([]);
      expect(settled).toHaveBeenCalledTimes(1);
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });
  it("cancels queued or interactive receipts on Dismiss and waits for the daemon before allowing Exit (cas-f1a2)", async () => {
    vi.useFakeTimers();
    try {
      for (const interactive of [false, true]) {
        const send = vi.fn().mockReturnValue(true);
        const commands = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
        await commands.run(interactive ? "model" : "finish", true);
        const ref = [...commands.receipts.keys()][0]!;
        const receipt: CommandReceipt = { client_ref: ref, command: interactive ? "model" : "finish", phase: interactive ? "observed" : "queued", detail: "Pending", output: "", interactive };
        commands.receive(receipt);
        const row = commandReceiptNode(receipt, () => {}, () => {});
        expect(row.querySelectorAll("button")).toHaveLength(interactive ? 2 : 1);
        send.mockReturnValueOnce(false);
        await expect(Promise.resolve().then(() => commands.dismiss(ref))).rejects.toThrow(Error);
        expect(commands.visibleReceipts).toHaveLength(1);
        await commands.dismiss(ref);
        expect(send).toHaveBeenLastCalledWith({ SupervisorCommandCancel: { client_ref: ref } });
        expect(commands.visibleReceipts).toHaveLength(1);
        await expect(commands.run("exit", true)).rejects.toThrow(Error);
        await vi.advanceTimersByTimeAsync(1_000);
        expect(send).toHaveBeenLastCalledWith({ SupervisorCommandStatus: { client_ref: ref } });
        commands.receive({ ...receipt, phase: "cancelled", interactive: false });
        expect(commands.visibleReceipts).toEqual([]);
        await commands.run("exit", true);
        expect(send).toHaveBeenLastCalledWith({ SupervisorCommand: { client_ref: expect.any(String), command: "exit", confirmed: true } });
        const exit = [...commands.receipts.keys()].at(-1)!;
        send.mockClear();
        await commands.dismiss(exit);
        expect(send).not.toHaveBeenCalled();
        await expect(commands.run("finish", true)).rejects.toThrow(Error);
      }
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });
  it("resumes outcome polling after a refused or timed-out Cancel (cas-5b23)", async () => {
    vi.useFakeTimers();
    try {
      for (const cancellation of ["refused", "timed-out"] as const) {
        const send = vi.fn().mockReturnValue(true);
        const commands = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
        await commands.run("finish", true);
        const ref = [...commands.receipts.keys()][0]!;
        const receipt: CommandReceipt = { client_ref: ref, command: "finish", phase: "queued", detail: "Pending", output: "", interactive: false };
        commands.receive(receipt);
        await commands.dismiss(ref);
        expect(send).toHaveBeenLastCalledWith({ SupervisorCommandCancel: { client_ref: ref } });
        if (cancellation === "refused") commands.reject(ref, `${COMMAND_ERROR_PREFIX} already submitted`);
        else await vi.advanceTimersByTimeAsync(96_000);
        await expect(commands.run("exit", true)).rejects.toThrow(Error);
        send.mockClear();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(send).toHaveBeenCalledExactlyOnceWith({ SupervisorCommandStatus: { client_ref: ref } });
        commands.receive({ ...receipt, phase: "submitted" });
        await vi.advanceTimersByTimeAsync(1_000);
        expect(send).toHaveBeenCalledTimes(2);
        commands.receive({ ...receipt, phase: "observed" });
        await vi.advanceTimersByTimeAsync(1_000);
        expect(send).toHaveBeenCalledTimes(2);
        await commands.run("exit", true);
        expect(send).toHaveBeenLastCalledWith({ SupervisorCommand: { client_ref: expect.any(String), command: "exit", confirmed: true } });
        vi.clearAllTimers();
      }
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });
  it("sends Exit in place of a command the daemon holds queued (cas-47995)", async () => {
    vi.useFakeTimers();
    try {
      const send = vi.fn().mockReturnValue(true);
      const commands = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
      await commands.run("finish", true);
      const ref = [...commands.receipts.keys()][0]!;
      commands.receive({ client_ref: ref, command: "finish", phase: "queued", detail: "/finish is queued: the supervisor's empty prompt is not on screen. Nothing has been typed yet.", output: "", interactive: false });
      await commands.run("exit", true);
      expect(send).toHaveBeenLastCalledWith({ SupervisorCommand: { client_ref: expect.any(String), command: "exit", confirmed: true } });
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });
  it("keeps output open and keyboard focus through receipt updates", () => {
    const parent = document.createElement("section"); document.body.replaceChildren(parent);
    const receipt: CommandReceipt = { client_ref: "cmd-1", command: "usage", phase: "observed", detail: "Usage shown", output: "Usage", interactive: false };
    updateCommandReceipts(parent, [receipt], () => {});
    const details = parent.querySelector("details")!; details.open = true;
    parent.querySelector("summary")!.focus();
    updateCommandReceipts(parent, [{ ...receipt, output: "Usage updated" }], () => {});
    expect(parent.querySelector("details")!.open).toBe(true);
    expect(document.activeElement).toBe(parent.querySelector("summary"));
  });

  it("sends Reload now for the queued OpenCode receipt that offers it", async () => {
    const send = vi.fn().mockReturnValue(true);
    const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
    await session.run("mcp", false);
    const ref = [...session.receipts.keys()][0]!;
    const queued: CommandReceipt = { client_ref: ref, command: "mcp", phase: "queued", can_reload_now: true,
      detail: "The supervisor's turn has not ended.", output: "", interactive: false };
    session.receive(queued);
    let sent: Promise<void> | undefined;
    const row = commandReceiptNode(queued, key => { sent = session.step(ref, key); });
    expect(row.textContent).toContain(queued.detail);
    row.querySelector("button")!.click();
    await sent;
    expect(send).toHaveBeenLastCalledWith({ SupervisorCommandStep: { client_ref: ref, key: "reload_now" } });
    session.receive({ ...queued, phase: "observed" });
  });

  it("keeps a held Reload Cassy's own status through a reconnecting status read (cas-6b21)", async () => {
    vi.useFakeTimers();
    try {
      const send = vi.fn().mockReturnValue(true);
      const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
      await session.run("mcp", true);
      const ref = [...session.receipts.keys()][0];
      const reconnecting = "The session's daemon connection is reconnecting, so the message was not sent. Retry once the session is live again.";
      for (const phase of ["queued", "submitted"] as const) {
        const held = { client_ref: ref, command: "mcp" as const, phase, detail: `daemon ${phase}`, output: "", interactive: false };
        session.receive(held);
        expect(session.reject(ref, reconnecting, true)).toBe(true);
        expect(session.receipts.get(ref)).toEqual(held);
      }
      const reads = send.mock.calls.length;
      await vi.advanceTimersByTimeAsync(1_000);
      expect(send.mock.calls.length).toBeGreaterThan(reads);
      session.receive({ client_ref: ref, command: "mcp", phase: "observed", detail: "Cassy reloaded", output: "", interactive: false });
      expect(session.receipts.get(ref)?.phase).toBe("observed");
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it("settles a recent Exit after disconnect or late status without claiming other commands completed", async () => {
    vi.useFakeTimers();
    try {
      for (const command of ["exit", "finish", "usage"] as const) {
        for (const phase of ["queued", "submitted"] as const) {
        for (const ordering of ["ended", "reject-ended", "ended-reject", "ended-status", "ended-observed"] as const) {
          const send = vi.fn().mockReturnValue(true);
          const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
          await session.run(command, true);
          const ref = [...session.receipts.keys()][0];
          session.receive({ client_ref: ref, command, phase, detail: "Pending", output: "", interactive: false });
          const disconnected = "The session is reconnecting, so the message was not sent. Retry once live.";
          if (ordering === "reject-ended") session.reject(ref, disconnected);
          session.ended("prompt_input_exit");
          if (ordering === "ended-reject") session.reject(ref, disconnected);
          if (ordering === "ended-status") {
            await vi.advanceTimersByTimeAsync(125_000);
            session.receive({ client_ref: ref, command, phase: "submitted", detail: "Awaiting harness", output: "", interactive: false });
          }
          if (ordering === "ended-observed") session.receive({ client_ref: ref, command, phase: "observed", detail: "Native outcome", output: "", interactive: false });
          const receipt = session.receipts.get(ref)!;
          const submitted = phase === "submitted" || ordering === "ended-status";
          expect(receipt.phase, `${command}/${phase}/${ordering}`).toBe(ordering === "ended-observed" || command === "exit" && submitted ? "observed" : "unconfirmed");
          const sent = send.mock.calls.length;
          await vi.advanceTimersByTimeAsync(125_000);
          expect(send).toHaveBeenCalledTimes(sent);
          expect(send.mock.calls.filter(([message]) => "SupervisorCommand" in message)).toHaveLength(1);
        }
        }
      }
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it("does not attribute an unrelated later session end to a timed-out Exit", async () => {
    vi.useFakeTimers();
    try {
      const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send: () => true, changed: () => {} });
      await session.run("exit", true);
      const ref = [...session.receipts.keys()][0];
      await vi.advanceTimersByTimeAsync(96_000);
      const timedOut = { ...session.receipts.get(ref)! };
      expect(timedOut.phase).toBe("unconfirmed");
      session.ended("daemon_shutdown");
      expect(session.receipts.get(ref)).toEqual(timedOut);
      session.receive({ ...timedOut, detail: "Late status; execution not confirmed." });
      expect(session.receipts.get(ref)?.phase).toBe("unconfirmed");
      const detail = "Still unconfirmed after reconnect.";
      session.reject(ref, detail);
      expect(session.receipts.get(ref)?.phase).toBe("unconfirmed");
      expect(session.receipts.get(ref)?.detail).toBe(detail);
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it("does not borrow session-end evidence for a refused, unsent or foreign command", async () => {
    vi.useFakeTimers();
    try {
      const send = vi.fn().mockReturnValue(true);
      const options = { unavailable: () => undefined, control: async () => {}, send, changed: () => {} };
      const ended = new SupervisorCommandSession(options);
      const other = new SupervisorCommandSession(options);
      await ended.run("exit", true);
      await other.run("exit", true);
      const ref = [...ended.receipts.keys()][0];
      const refused: CommandReceipt = { client_ref: ref, command: "exit", phase: "refused", detail: "Not sent: control was refused. Retry after taking control.", output: "", interactive: false };
      ended.receive({ ...refused, command: "usage" });
      expect(ended.receipts.get(ref)?.phase).toBe("submitted");
      ended.receive({ ...refused, phase: "queued" });
      ended.ended("prompt_input_exit");
      expect(ended.receipts.get(ref)?.phase).toBe("unconfirmed");
      ended.receive(refused);
      ended.ended("prompt_input_exit");
      ended.receive({ ...refused, phase: "submitted", detail: "Late pending status" });
      expect(ended.receipts.get(ref)).toEqual(refused);
      expect([...other.receipts.values()][0].phase).toBe("submitted");
      const unsent = new SupervisorCommandSession({ ...options, send: () => false });
      await expect(unsent.run("exit", true)).rejects.toThrow(Error);
      unsent.ended("prompt_input_exit");
      expect(unsent.receipts.size).toBe(0);
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it("reads a stopped session's retained outcome without resending, and stays Unconfirmed without one (cas-b521)", async () => {
    vi.useFakeTimers();
    try {
      for (const retained of ["refused", "missing"] as const) {
        const send = vi.fn().mockReturnValue(true);
        let answers: (CommandReceipt | "retry" | undefined)[] = [];
        const readRetained = vi.fn(async () => answers.shift());
        const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {}, readRetained });
        await session.run("compact", false);
        const ref = [...session.receipts.keys()][0];
        const queued: CommandReceipt = { client_ref: ref, command: "compact", phase: "queued", detail: "Queued", output: "", interactive: false };
        session.receive(queued);
        answers = ["retry", retained === "refused" ? { ...queued, phase: "refused", detail: "Command not sent." } : undefined];
        session.ended("daemon_stopped");
        session.ended("daemon_stopped");
        await vi.advanceTimersByTimeAsync(10_000);
        expect(session.receipts.get(ref)?.phase, retained).toBe(retained === "refused" ? "refused" : "unconfirmed");
        expect(readRetained, retained).toHaveBeenCalledTimes(2);
        expect(send.mock.calls.filter(([message]) => "SupervisorCommand" in message)).toHaveLength(1);
      }
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it("keeps one row for a command's refusals, clears it once accepted, and never hides an uncertain outcome", async () => {
    vi.useFakeTimers();
    try {
      const commands = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send: () => true, changed: () => {} });
      const busy = `${COMMAND_ERROR_PREFIX} The supervisor is busy. Wait until its turn ends.`;
      const newest = () => [...commands.receipts.keys()].at(-1)!;
      await commands.run("usage", false); commands.reject(newest(), busy);
      await commands.run("usage", false); commands.reject(newest(), busy);
      await commands.run("model", false); commands.reject(newest(), busy);
      expect([...commands.receipts.values()].map(({ command, phase }) => [command, phase])).toEqual([["usage", "refused"], ["model", "refused"]]);
      const reason = busy.slice(COMMAND_ERROR_PREFIX.length).trim();
      for (const receipt of commands.receipts.values()) expect(receipt.detail).toContain(reason);
      expect([...commands.receipts.values()][0].detail).toMatch(/\b2\b/);

      await commands.run("usage", false);
      const accepted = newest();
      commands.receive({ client_ref: accepted, command: "usage", phase: "submitted", detail: "Command submitted.", output: "", interactive: false });
      expect([...commands.receipts.values()].map(({ command, phase }) => [command, phase])).toEqual([["model", "refused"], ["usage", "submitted"]]);

      commands.reject(accepted, `${COMMAND_ERROR_PREFIX} The original command receipt is unavailable.`);
      expect(commands.receipts.get(accepted)?.phase).toBe("unconfirmed");
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it("sends a model pick as one command, shows the CLI's own refusal as Not changed, and clears it on the next pick", async () => {
    const send = vi.fn().mockReturnValue(true);
    const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
    session.choose("model", false, "header", { pick: { id: "gpt-6-sol", effort: "high" } });
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    const ref = [...session.receipts.keys()][0]!;
    expect(send).toHaveBeenCalledWith({ SupervisorCommand: { client_ref: ref, command: "model", confirmed: false, model: { id: "gpt-6-sol", effort: "high" } } });
    const rejected: CommandReceipt = { client_ref: ref, command: "model", phase: "rejected", detail: "Model 'gpt-6-sol' is unavailable for this account.", output: "", interactive: false };
    session.receive(rejected);
    expect(commandReceiptNode(rejected).querySelector("strong")?.textContent).toBe("/model · Not changed");
    expect(session.visibleReceipts).toEqual([rejected]);
    session.choose("model", false, "header", { pick: { id: "gpt-6" } });
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
    expect([...session.receipts.values()].map(receipt => receipt.phase)).toEqual(["submitted"]);
  });

  it("polls only the outcome and stops after observation, without replaying a mutation", async () => {
    vi.useFakeTimers();
    try {
      const send = vi.fn().mockReturnValue(true);
      const session = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, send, changed: () => {} });
      await session.run("finish", true);
      const ref = [...session.receipts.keys()][0];
      session.receive({ client_ref: ref, command: "finish", phase: "queued", detail: "Waiting for the native turn to end", output: "", interactive: false });
      await vi.advanceTimersByTimeAsync(120_000);
      expect(session.receipts.get(ref)?.phase).toBe("queued");
      expect(send.mock.calls.filter(([message]) => "SupervisorCommand" in message)).toHaveLength(1);
      session.receive({ client_ref: ref, command: "finish", phase: "submitted", detail: "Command submitted", output: "", interactive: false });
      send.mockClear();
      await vi.advanceTimersByTimeAsync(97_000);
      expect(session.receipts.get(ref)?.phase).toBe("unconfirmed");
      session.receive({ ...session.receipts.get(ref)!, phase: "unconfirmed" });
      const reads = send.mock.calls.filter(([message]) => "SupervisorCommandStatus" in message).length;
      await vi.advanceTimersByTimeAsync(8_000);
      expect(send.mock.calls.filter(([message]) => "SupervisorCommand" in message)).toHaveLength(0);
      expect(send.mock.calls.filter(([message]) => "SupervisorCommandStatus" in message).length).toBeGreaterThan(reads);
      const sent = send.mock.calls.length;
      session.receive({ client_ref: ref, command: "finish", phase: "observed", detail: "Harness completed Finish", output: "", interactive: false });
      expect(session.visibleReceipts).toEqual([]);
      await vi.advanceTimersByTimeAsync(5_000);
      expect(send).toHaveBeenCalledTimes(sent);
      await session.run("finish", true);
      await vi.advanceTimersByTimeAsync(10 * 60_000 + 5_000);
      const expired = send.mock.calls.length;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(send).toHaveBeenCalledTimes(expired);
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });

  it.each(["finish", "standby"] as const)("keeps a running /%s requested while the daemon reports it, then unconfirmed on silence, then observed late", async command => {
    vi.useFakeTimers();
    try {
      let answering = true;
      const session: SupervisorCommandSession = new SupervisorCommandSession({ unavailable: () => undefined, control: async () => {}, changed: () => {}, send: message => {
        const status = (message as { SupervisorCommandStatus?: { client_ref: string } }).SupervisorCommandStatus;
        if (status && answering) session.receive({ client_ref: status.client_ref, command, phase: "submitted", detail: "Running", output: "", interactive: false });
        return true;
      } });
      await session.run(command, true);
      const ref = [...session.receipts.keys()][0]!;
      await vi.advanceTimersByTimeAsync(200_000);
      expect(session.receipts.get(ref)?.phase).toBe("submitted");
      answering = false;
      await vi.advanceTimersByTimeAsync(97_000);
      expect(session.receipts.get(ref)?.phase).toBe("unconfirmed");
      answering = true;
      await vi.advanceTimersByTimeAsync(5_000);
      expect(session.receipts.get(ref)?.phase).toBe("submitted");
      await session.run("exit", true);
      session.receive({ client_ref: ref, command, phase: "observed", detail: "Done", output: "", interactive: false });
      expect(session.visibleReceipts.map(receipt => receipt.command)).toEqual(["exit"]);
    } finally { vi.clearAllTimers(); vi.useRealTimers(); }
  });
});
