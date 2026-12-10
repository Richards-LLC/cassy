// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { holdsFiles, draftFor } from "./composer-uploads";
import { draftStore } from "./conversation-store";
import { everyDraftKept, watchHubBuild } from "./hub-build-reload";

afterEach(() => { vi.useRealTimers(); window.localStorage.clear(); });

function reloading(holdsWords: () => boolean) {
  vi.useFakeTimers();
  const store = new Map<string, string>();
  const session = { getItem: (key: string) => store.get(key) ?? null, setItem: (key: string, value: string) => void store.set(key, value) };
  const reload = vi.fn();
  watchHubBuild({ loaded: "4.88.0", session, holdsWords, reload }).observe("4.89.0");
  return reload;
}

it("holds the reload while a draft the store evicted lives only in memory", () => {
  const store = draftStore(window.localStorage);
  const memory = new Map<string, { text: string; caret: number }>();
  for (let n = 0; n < 51; n++) {
    const draft = { text: `words ${n}`, caret: 0 };
    memory.set(`atlas:thread-${n}`, draft);
    store.save(`atlas:thread-${n}`, draft);
  }
  const reload = reloading(() => !everyDraftKept(memory, store.load()));
  vi.advanceTimersByTime(60_000);
  expect(reload).not.toHaveBeenCalled();
  memory.delete("atlas:thread-0");
  vi.advanceTimersByTime(5_000);
  expect(reload).toHaveBeenCalledTimes(1);
});

it("holds the reload while a pasted attachment waits in a composer nobody is focused on", () => {
  draftFor("atlas:thread-1").addText("x".repeat(13_000));
  const reload = reloading(holdsFiles);
  vi.advanceTimersByTime(60_000);
  expect(reload).not.toHaveBeenCalled();
});

it("holds the reload while the stored words for a conversation differ from this page's", () => {
  const store = draftStore(window.localStorage);
  store.save("atlas:thread-k", { text: "typed in another tab", caret: 0 });
  const memory = new Map([["atlas:thread-k", { text: "typed here", caret: 0 }]]);
  const reload = reloading(() => !everyDraftKept(memory, store.load()));
  vi.advanceTimersByTime(60_000);
  expect(reload).not.toHaveBeenCalled();
});

it("reloads once on a new hub build, waits out typing, and never loops on the same build", () => {
  vi.useFakeTimers();
  const store = new Map<string, string>();
  const session = { getItem: (key: string) => store.get(key) ?? null, setItem: (key: string, value: string) => void store.set(key, value) };
  let typing = true;
  const reload = vi.fn();
  const page = () => watchHubBuild({ loaded: "4.88.0", session, holdsWords: () => typing, reload });

  const { observe, pending } = page();
  expect(pending()).toBe(false);
  observe("4.88.0");
  vi.advanceTimersByTime(60_000);
  expect(reload).not.toHaveBeenCalled();

  observe("4.89.0");
  expect(pending()).toBe(true);
  vi.advanceTimersByTime(60_000);
  expect(reload).not.toHaveBeenCalled();

  typing = false;
  vi.advanceTimersByTime(5_000);
  expect(reload).toHaveBeenCalledTimes(1);
  observe("4.89.0");
  vi.advanceTimersByTime(60_000);
  expect(reload).toHaveBeenCalledTimes(1);

  const next = page();
  next.observe("4.89.0");
  expect(next.pending()).toBe(false);
  expect(reload).toHaveBeenCalledTimes(1);
});
