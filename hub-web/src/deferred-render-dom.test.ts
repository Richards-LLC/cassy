// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { DeferredRenderScheduler } from "./deferred-render";

function shell(root: HTMLElement, onAction: () => void): void {
  root.innerHTML = `<input id="field"><button id="action">Cancel</button>`;
  root.querySelector<HTMLButtonElement>("#action")!.onclick = onAction;
}

interface PressResult {
  readonly pressedStillConnected: boolean;
  readonly order: readonly string[];
}

interface Harness {
  readonly root: HTMLElement;
  readonly action: () => number;
  readonly rebuilds: () => number;
  press(): PressResult;
}

function harness(options: { gestureAware: boolean }): Harness {
  const root = document.createElement("div");
  document.body.replaceChildren(root);
  let actionCalls = 0;
  let rebuilds = 0;
  const rebuild = (): void => {
    rebuilds += 1;
    shell(root, () => { actionCalls += 1; });
  };
  shell(root, () => { actionCalls += 1; });

  // main.ts schedules this with setTimeout(0), which the browser runs after it
  // has dispatched the click; the harness drains it at the same point.
  const afterGesture: (() => void)[] = [];
  const scheduler = new DeferredRenderScheduler({
    render: rebuild,
    afterGesture: (run) => { afterGesture.push(run); },
  });
  scheduler.defer();

  if (options.gestureAware) {
    root.addEventListener("pointerdown", () => scheduler.gestureStarted(), true);
    root.addEventListener("pointerup", () => scheduler.gestureEnded(), true);
  }
  root.addEventListener("focusout", () => scheduler.focusLeft());

  return {
    root,
    action: () => actionCalls,
    rebuilds: () => rebuilds,
    press(): PressResult {
      const order: string[] = [];
      root.addEventListener("pointerup", () => order.push("pointerup"), true);
      root.addEventListener("click", () => order.push("click"), true);
      const field = root.querySelector<HTMLInputElement>("#field")!;
      const pressed = root.querySelector<HTMLButtonElement>("#action")!;
      field.focus();
      // The browser order for a tap on a button while a field has focus.
      pressed.dispatchEvent(new Event("pointerdown", { bubbles: true }));
      field.blur();
      pressed.dispatchEvent(new Event("pointerup", { bubbles: true }));
      const pressedStillConnected = pressed.isConnected;
      root.querySelector<HTMLButtonElement>("#action")!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      for (const run of afterGesture.splice(0)) run();
      return { pressedStillConnected, order };
    },
  };
}

beforeEach(() => {
  vi.restoreAllMocks();
});

describe("a click that lands during a deferred rebuild", () => {
  it("destroys the pressed button mid-gesture when the rebuild flushes on focus alone — the cas-c142 defect", () => {
    const flat = harness({ gestureAware: false });

    const result = flat.press();

    expect(flat.rebuilds()).toBe(1);
    expect(result.pressedStillConnected).toBe(false);
  });

  it("keeps the pressed button alive through the gesture once the rebuild waits", () => {
    const guarded = harness({ gestureAware: true });

    const result = guarded.press();

    expect(result.pressedStillConnected).toBe(true);
    expect(guarded.action()).toBe(1);
    expect(guarded.rebuilds()).toBe(1);
  });

  it("rebuilds after the click, not instead of it", () => {
    const guarded = harness({ gestureAware: true });

    const result = guarded.press();

    expect(result.order).toEqual(["pointerup", "click"]);
    expect(guarded.rebuilds()).toBe(1);
  });

  it("keeps a body-mounted header action alive until its click", () => {
    document.body.innerHTML = '<section id="app"></section><button></button>';
    const pressed = document.querySelector("button")!;
    const order: string[] = [];
    pressed.onclick = () => order.push("click");
    const afterGesture: (() => void)[] = [];
    const rebuild = () => { order.push("rebuild"); pressed.replaceWith(document.createElement("button")); };
    const scheduler = new DeferredRenderScheduler({ render: rebuild, afterGesture: run => afterGesture.push(run) });
    const events = new AbortController();
    document.addEventListener("pointerdown", () => scheduler.gestureStarted(), { capture: true, signal: events.signal });
    document.addEventListener("pointerup", () => scheduler.gestureEnded(), { capture: true, signal: events.signal });
    try {
      pressed.dispatchEvent(new Event("pointerdown", { bubbles: true }));
      if (!scheduler.deferDuringGesture()) rebuild();
      pressed.dispatchEvent(new Event("pointerup", { bubbles: true }));
      expect(pressed.isConnected).toBe(true);
      pressed.click();
      for (const run of afterGesture) run();
      expect(order).toEqual(["click", "rebuild"]);
    } finally { events.abort(); }
  });

  it("leaves the field alone while focus merely moves between inputs", () => {
    const guarded = harness({ gestureAware: true });

    guarded.root.querySelector<HTMLInputElement>("#field")!.focus();

    expect(guarded.rebuilds()).toBe(0);
  });
});
