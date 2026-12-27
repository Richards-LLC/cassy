// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { AppearanceSheet } from "./appearance-panel";
import { ThemeController, type LibraryThumbnail, type ThemeHost } from "./theme";

const PALETTE = { light: ["#EFE6EC", "#FFF7FC", "#241E22", "#C2416B", "#B1315D"], dark: ["#1E181C", "#2F282D", "#F2E9EF", "#CF4D75", "#F36E94"] };
const STORY = "A dusty-rose night theme with two slow waves drifting along the foot of the page.";
const ROSE = "0123456789abcdef", BARE = "fedcba9876543210", PAGE = "00000000000000aa";

beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function() { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function() { this.removeAttribute("open"); this.dispatchEvent(new Event("close")); };
  // jsdom has no media queries: a preview is asked for at desktop size.
  window.matchMedia = (() => ({ matches: false })) as unknown as typeof window.matchMedia;
});
afterEach(() => {
  document.body.innerHTML = "";
  delete document.documentElement.dataset.scheme;
  localStorage.clear();
});

/** A sheet over one machine whose gallery pictures arrive only when the test lets them. */
function openGallery() {
  const asked: Array<LibraryThumbnail & { signal: AbortSignal; answer: (blob?: Blob) => void }> = [];
  const host: ThemeHost = {
    hubs: () => ["atlas"],
    read: async () => ({ revision: 0, set_at: null, current: null, owner: "open", mood_themes: true, last_mood_set_at: null, history: [] }),
    image: async () => new Blob(),
    scene: async () => undefined,
    write: async () => undefined,
    revert: async () => undefined,
    library: async () => ({ themes: [
      { name: "Rose", description: STORY, palette: PALETTE, thumbnail: ROSE },
      { name: "Bare", description: "", palette: PALETTE, thumbnail: BARE },
      { name: "Page", description: "", palette: null, thumbnail: PAGE },
      // An older hub sends no key, and a key that is not one is not asked for.
      { name: "Legacy", description: "", palette: PALETTE },
      { name: "Odd", description: "", palette: null, thumbnail: "../state.json" },
    ] }),
    libraryChoice: () => new Promise(() => {}),
    libraryThumbnail: (_hub, picture, signal) => new Promise(answer => { asked.push({ ...picture, signal, answer }); }),
  };
  const made: string[] = [], revoked: string[] = [];
  // jsdom has no object URLs.
  URL.createObjectURL = () => { made.push(`blob:picture-${made.length}`); return made.at(-1)!; };
  URL.revokeObjectURL = url => { revoked.push(url); };
  new AppearanceSheet(new ThemeController(host)).open();
  const card = (name: string) => document.querySelector<HTMLButtonElement>(`[data-act="preview"][data-id="${name}"]`)!;
  const picture = (name: string) => card(name).querySelector<HTMLImageElement>(".appearance-thumb img");
  return { asked, made, revoked, card, picture };
}
const jpeg = () => new Blob(["picture"], { type: "image/jpeg" });

it("fills each team theme's frame with its picture for the scheme on screen and lets the pictures go when it closes", async () => {
  document.documentElement.dataset.scheme = "light";
  const { asked, made, revoked, card, picture } = openGallery();
  await vi.waitFor(() => expect(asked).toHaveLength(2));
  expect(asked.map(({ name, key, scheme }) => [name, key, scheme])).toEqual([["Rose", ROSE, "light"], ["Bare", BARE, "light"]]);
  // Every card has its frame before any picture arrives, and a card with a palette sketches the page in it.
  for (const name of ["Rose", "Bare", "Page", "Legacy", "Odd"]) expect(card(name).querySelector(".appearance-thumb"), name).not.toBeNull();
  expect(card("Legacy").querySelector<HTMLElement>(".appearance-thumb")!.style.getPropertyValue("--chip")).toBe(PALETTE.light[0]);
  expect(picture("Rose")).toBeNull();

  asked[0]!.answer(jpeg());
  await vi.waitFor(() => expect(picture("Rose")?.getAttribute("src")).toBe(made[0]));
  // A machine with no picture, and an answer that is not a still image, both leave the frame on its palette.
  asked[1]!.answer(undefined);
  await vi.waitFor(() => expect(asked).toHaveLength(3));
  asked[2]!.answer(new Blob(["<p>"], { type: "text/html" }));
  // The refused answer settles without a trace on screen, so let the sheet finish reading it.
  await new Promise(resolve => setTimeout(resolve));
  expect(card("Rose").closest("dialog")!.querySelectorAll(".appearance-thumb img")).toHaveLength(1);
  expect(asked.map(({ name }) => name)).toEqual(["Rose", "Bare", "Page"]);

  // Dark is another picture; coming back to light asks for nothing it already settled.
  const scheme = (value: string) => {
    document.documentElement.dataset.scheme = value;
    const radio = document.querySelector<HTMLInputElement>(`input[name="appearance-scheme"][value="${value}"]`)!;
    radio.checked = true;
    radio.dispatchEvent(new Event("change", { bubbles: true }));
  };
  scheme("dark");
  await vi.waitFor(() => expect(asked).toHaveLength(5));
  expect(asked.slice(3).map(({ name, scheme }) => [name, scheme])).toEqual([["Rose", "dark"], ["Bare", "dark"]]);
  expect(picture("Rose")).toBeNull();
  asked[3]!.answer(jpeg());
  await vi.waitFor(() => expect(picture("Rose")?.getAttribute("src")).toBe(made[1]));
  await vi.waitFor(() => expect(asked).toHaveLength(6));

  // Opening a preview stops the pictures still on their way, and the preview carries the whole description.
  card("Rose").click();
  expect(asked.slice(4).map(({ signal }) => signal.aborted)).toEqual([true, true]);
  expect(document.querySelector(".appearance-preview-description")!.textContent).toBe(STORY);
  document.querySelector<HTMLButtonElement>('[data-act="preview-back"]')!.click();
  expect(picture("Rose")?.getAttribute("src")).toBe(made[1]);
  await vi.waitFor(() => expect(asked).toHaveLength(8));
  expect(asked.slice(6).map(({ name, scheme }) => [name, scheme])).toEqual([["Bare", "dark"], ["Page", "dark"]]);

  scheme("light");
  expect(picture("Rose")?.getAttribute("src")).toBe(made[0]);
  expect(asked).toHaveLength(8);

  document.querySelector<HTMLButtonElement>('[data-act="close"]')!.click();
  expect(revoked).toEqual(made);
  expect(made).toHaveLength(2);
});
