import { describe, expect, it } from "vitest";
import { REQUIRED_BROWSER_APIS, browserSupport, unsupportedBrowserNotice } from "./browser-support";

function scope(overrides: Record<string, boolean> = {}): (api: string) => boolean {
  return (api) => overrides[api] ?? true;
}

describe("browser support", () => {
  it("reports nothing missing on an engine that has every required API", () => {
    const support = browserSupport(scope());
    expect(support.missing).toEqual([]);
    expect(support.supported).toBe(true);
    expect(unsupportedBrowserNotice(support)).toBeUndefined();
  });

  it("names the missing API and the minimum browsers in one line", () => {
    const support = browserSupport(scope({ "Array.prototype.toSorted": false }));
    expect(support.supported).toBe(false);
    expect(support.missing.map((requirement) => requirement.api)).toEqual(["Array.prototype.toSorted"]);
    const notice = unsupportedBrowserNotice(support);
    expect(notice).toContain("Array.prototype.toSorted");
    expect(notice?.split("\n")).toHaveLength(1);
  });

  it("requires the UI features and computes the app floor across engines", () => {
    const missingUi = scope({ "Popover API": false, ":has()": false, "::backdrop inheritance": false });
    expect(browserSupport(missingUi).missing.map(({ api }) => api)).toEqual(["Popover API", ":has()", "::backdrop inheritance"]);
    expect(unsupportedBrowserNotice(browserSupport(missingUi))?.match(/\d+(?:\.\d+)?/g)).toEqual(["122", "122", "125", "17.4"]);
    expect(browserSupport(missingUi, "transport").supported).toBe(true);
  });

  it("rejects transport when native AbortSignal.any is unavailable", () => {
    expect(browserSupport(scope({ "AbortSignal.any": false }), "transport").supported).toBe(false);
  });

  it("probes the real engine by default", () => {
    // Node is not a browser, so only the engine-level APIs it shares are
    // asserted here; the DOM requirements are covered by the injected probe.
    const present = new Map(browserSupport().requirements.map((requirement) => [requirement.api, requirement.present]));
    expect(present.get("AbortSignal.timeout")).toBe(true);
    expect(present.get("Array.prototype.toSorted")).toBe(true);
  });

  it("keeps every requirement backed by a real call site and a stated floor", () => {
    for (const requirement of REQUIRED_BROWSER_APIS) {
      expect(requirement.usedBy).toMatch(/\.(ts|css)/);
      expect(requirement.since.chrome).toBeGreaterThan(0);
      expect(requirement.since.safari.length).toBeGreaterThan(0);
    }
  });
});
