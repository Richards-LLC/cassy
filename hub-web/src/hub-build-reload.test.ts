import { afterEach, expect, it, vi } from "vitest";
import { watchHubBuild } from "./hub-build-reload";

afterEach(() => vi.useRealTimers());

it("reloads once on a new hub build, waits out typing, and never loops on the same build", () => {
  vi.useFakeTimers();
  const store = new Map<string, string>();
  const session = { getItem: (key: string) => store.get(key) ?? null, setItem: (key: string, value: string) => void store.set(key, value) };
  let typing = true;
  const reload = vi.fn();
  const page = () => watchHubBuild({ loaded: "4.88.0", session, composerBusy: () => typing, reload });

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
