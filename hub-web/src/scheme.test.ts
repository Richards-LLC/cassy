// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { applyScheme, COLOURWAYS, markAppearanceCommands, setColourway, setCustomTheme, setScheme } from "./scheme";

afterEach(() => {
  localStorage.clear();
  delete document.documentElement.dataset.scheme;
  delete document.documentElement.dataset.colourway;
  delete document.documentElement.dataset.schemeSwitching;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("honors stored light even when the operating system is dark", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
  localStorage.setItem("commander.scheme", "light");
  expect(applyScheme()).toBe("light");
  expect(document.documentElement.dataset.scheme).toBe("light");
});

it("persists light, dark and the return to system across boot", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {} }));
  applyScheme();
  for (const [choice, expected] of [["dark", "dark"], ["light", "light"], ["system", "light"]] as const) {
    expect(setScheme(choice)).toBe(expected);
    expect(localStorage.getItem("commander.scheme")).toBe(choice);
    expect(applyScheme()).toBe(expected);
    expect(document.documentElement.dataset.scheme).toBe(expected);
  }
});

it("follows OS changes only in system mode, including after returning from an override", () => {
  const media = new EventTarget() as EventTarget & { matches: boolean };
  media.matches = false;
  vi.stubGlobal("matchMedia", () => media);
  applyScheme();
  media.matches = true;
  media.dispatchEvent(new Event("change"));
  expect(document.documentElement.dataset.scheme).toBe("dark");
  setScheme("light");
  media.dispatchEvent(new Event("change"));
  expect(document.documentElement.dataset.scheme).toBe("light");
  setScheme("system");
  expect(document.documentElement.dataset.scheme).toBe("dark");
  media.matches = false;
  media.dispatchEvent(new Event("change"));
  expect(document.documentElement.dataset.scheme).toBe("light");
});

it("defaults to light without matchMedia and treats invalid storage as system", () => {
  vi.stubGlobal("matchMedia", undefined);
  localStorage.setItem("commander.scheme", "unknown");
  expect(applyScheme()).toBe("light");
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
  expect(applyScheme()).toBe("dark");
});

it("can change the page even when browser storage is denied", () => {
  vi.stubGlobal("matchMedia", undefined);
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => { throw new Error("denied"); });
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("denied"); });
  expect(applyScheme()).toBe("light");
  expect(setScheme("dark")).toBe("dark");
  expect(document.documentElement.dataset.scheme).toBe("dark");
});

it("uses the system dark preference when no preference is stored", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
  expect(applyScheme()).toBe("dark");
  expect(document.documentElement.dataset.scheme).toBe("dark");
});

it("switches the scheme with colour transitions suspended for the flip (cas-97d58 F20)", () => {
  const frames: FrameRequestCallback[] = [];
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => { frames.push(callback); return frames.length; });
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  applyScheme();
  const root = document.documentElement;
  expect(root.dataset.scheme).toBe("light");
  expect(root.hasAttribute("data-scheme-switching")).toBe(false);
  setScheme("dark");
  expect(root.dataset.scheme).toBe("dark");
  expect(root.hasAttribute("data-scheme-switching")).toBe(true);
  frames.shift()!(0);
  expect(root.hasAttribute("data-scheme-switching")).toBe(true);
  frames.shift()!(0);
  expect(root.hasAttribute("data-scheme-switching")).toBe(false);
  // Choosing the scheme already in effect does not suspend anything.
  setScheme("dark");
  expect(root.hasAttribute("data-scheme-switching")).toBe(false);
});

it("keeps a chosen colourway across boot beside the scheme, and marks its Appearance row", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {} }));
  applyScheme();
  expect(document.documentElement.dataset.colourway).toBeUndefined();
  const chosen = COLOURWAYS[1];
  setScheme("dark");
  setColourway(chosen.key);
  delete document.documentElement.dataset.colourway;
  expect(applyScheme()).toBe("dark");
  expect(document.documentElement.dataset.colourway).toBe(chosen.key);
  document.body.innerHTML = COLOURWAYS.map(({ key }) => `<button data-palette-colourway="${key}"><small></small></button>`).join("");
  markAppearanceCommands(document.body);
  expect([...document.querySelectorAll('[aria-checked="true"]')].map((row) => (row as HTMLElement).dataset.paletteColourway)).toEqual([chosen.key]);
  localStorage.setItem("commander.colourway", "retired");
  applyScheme();
  expect(document.documentElement.dataset.colourway).toBeUndefined();
});

it("a crossfade the browser aborts is not an unhandled page error", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {} }));
  const aborted = Promise.reject(new DOMException("Transition was aborted because of timeout in DOM update", "TimeoutError"));
  const startViewTransition = vi.fn(() => ({ ready: aborted }));
  Object.defineProperty(document, "startViewTransition", { value: startViewTransition, configurable: true });
  const unhandled = vi.fn();
  process.on("unhandledRejection", unhandled);
  try {
    setCustomTheme({}, true);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(startViewTransition).toHaveBeenCalledOnce();
    expect(unhandled).not.toHaveBeenCalled();
  } finally {
    process.off("unhandledRejection", unhandled);
    Reflect.deleteProperty(document, "startViewTransition");
  }
});
