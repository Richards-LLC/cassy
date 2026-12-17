// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { catalogCacheStore, CONVERSATION_STORE_PREFIX, purgeConversations, validCachedSession } from "./conversation-store";
import type { HubSession } from "./types";

function memoryStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    values,
    get length() { return values.size; },
    key: (index: number) => [...values.keys()][index] ?? null,
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => { values.set(key, value); },
    removeItem: (key: string) => { values.delete(key); },
  };
}

const session = (name: string, extra: Partial<HubSession> = {}): HubSession => ({
  name, supervisor: "supervisor", workers: ["worker-1"], liveness: "live", project_dir: "/repo/cas-src", ws_port: 4100, ...extra,
});

describe("cached session catalog (cas-9846)", () => {
  it("keeps each machine's last catalog across a reload, without browser-only flags, until it empties", () => {
    const storage = memoryStorage();
    catalogCacheStore(storage).save("atlas", [session("cas-src", { unreachable: true, last_activity_at: "2026-10-16T15:00:00Z" })]);
    catalogCacheStore(storage).save("linux", [session("remote", { workers: [], dormant: true,
      worker_host: { machine: "atlas", name: "supervisor", session: "cas-src" } })]);
    const reloaded = catalogCacheStore(storage);
    expect(reloaded.load("linux")).toBeUndefined();
    expect(reloaded.load("atlas")).toEqual([
      { name: "cas-src", supervisor: "supervisor", workers: ["worker-1"], liveness: "live", project_dir: "/repo/cas-src", ws_port: 4100, last_activity_at: "2026-10-16T15:00:00Z" },
    ]);
    expect(reloaded.load("pelican")).toBeUndefined();
    // An empty catalog removes the machine's entry.
    reloaded.save("atlas", []);
    expect(reloaded.load("atlas")).toBeUndefined();
  });

  it("is purged with the machine's pairing, like every conversation namespace", () => {
    const storage = memoryStorage();
    const store = catalogCacheStore(storage);
    store.save("atlas", [session("cas-src")]);
    store.save("pelican", [session("gabber")]);
    purgeConversations(storage, "atlas");
    expect(store.load("atlas")).toBeUndefined();
    expect(store.load("pelican")?.map((row) => row.name)).toEqual(["gabber"]);
  });

  it("drops a planted catalog with a row this page could not have written", () => {
    const key = `${CONVERSATION_STORE_PREFIX}:catalog:v1`;
    const storage = memoryStorage({
      [key]: JSON.stringify({ "atlas:catalog-owners": { value: [session("cas-src"), { name: "x", supervisor: "s", workers: [1], liveness: "live" }], updatedAt: 1 } }),
    });
    expect(catalogCacheStore(storage).load("atlas")).toBeUndefined();
    expect(validCachedSession({ name: "x", supervisor: "s", workers: [], liveness: "exploded" })).toBeUndefined();
  });

  it("missing or refusing storage never breaks the page", () => {
    expect(catalogCacheStore(undefined).load("atlas")).toBeUndefined();
    const denied = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); }, removeItem: () => undefined };
    const store = catalogCacheStore(denied);
    expect(() => store.save("atlas", [session("cas-src")])).not.toThrow();
    expect(store.load("atlas")).toBeUndefined();
  });
});

describe("footer count before any machine answers (cas-9846)", () => {
  it("counts a kept catalog as last known, never as not loaded or zero", async () => {
    const { machineFooterMarkup } = await import("./paired-machines");
    const meta = (markup: string) => { const node = document.createElement("div"); node.innerHTML = markup; return node.querySelector(".hub-footer-meta span")?.textContent; };
    expect(meta(machineFooterMarkup([], undefined, "b"))).toBeTruthy();
    expect(meta(machineFooterMarkup([], 1, "b", false, true))).toMatch(/\b1\b/);
    expect(meta(machineFooterMarkup([], 3, "b", false, true))).toMatch(/\b3\b/);
    expect(meta(machineFooterMarkup([], 3, "b"))).toMatch(/\b3\b/);
    // cas-c552: a live machine's conversations are not last known beside a reconnecting one's.
    expect(meta(machineFooterMarkup([], 2, "b", false, 1))).toMatch(/\b2\b[\s\S]*\b1\b/);
    expect(meta(machineFooterMarkup([], 2, "b", false, 2))).toMatch(/\b2\b/);
  });
});
