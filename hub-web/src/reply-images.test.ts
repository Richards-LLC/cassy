// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { artifactRefusal, downloadFailure } from "./artifact-open";
import { renderMarkdown } from "./markdown-renderer";
import { hydrateReplyFiles, hydrateReplyImages, retryReplyMedia } from "./reply-images";

// jsdom has no modal dialog: the stubs open and close it and fire `close` as a browser does.
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { if (!this.open) return; this.open = false; this.dispatchEvent(new Event("close")); };
});
afterEach(() => { document.querySelector<HTMLDialogElement>("dialog.stage")?.close(); document.body.replaceChildren(); });

function reply(source: string): HTMLElement {
  const root = document.createElement("div"); root.append(...renderMarkdown(document, source));
  return root;
}
const alts = (root: ParentNode, selector: string) => [...root.querySelectorAll<HTMLImageElement>(`${selector} img`)].map(image => image.alt);

it("sets three or more adjacent pictures in one contact sheet, and leaves a pair, a comparison and a run broken by prose alone", () => {
  const sheet = reply("Every screen:\n\n![Home](a.png)\n![Phone](b.png)\n![Tablet](c.png)\n\n![Watch](d.png)\n\nDone.");
  const grid = sheet.querySelector<HTMLElement>(".contact-sheet")!;
  expect(sheet.querySelectorAll(".contact-sheet")).toHaveLength(1);
  expect(grid.getAttribute("role")).toBe("group");
  expect(grid.getAttribute("aria-label")).toBe("4 images");
  expect([...grid.childNodes].map(node => (node as HTMLElement).className)).toEqual(Array(4).fill("markdown-image"));
  expect(alts(grid, ".markdown-image")).toEqual(["Home", "Phone", "Tablet", "Watch"]);
  const framed = grid.closest(".media-window")!;
  expect([...framed.parentElement!.childNodes]).toEqual([framed]);
  expect([...sheet.querySelectorAll("p")].map(paragraph => paragraph.textContent?.trim())).toEqual(["Every screen:", "ImagesHide", "Done."]);

  expect(reply("![Home](a.png)\n\n![Phone](b.png)").querySelector(".contact-sheet")).toBeNull();
  expect(reply("![Home](a.png)\n\nThen:\n\n![Phone](b.png)\n\n![Tablet](c.png)").querySelector(".contact-sheet")).toBeNull();
  const mixed = reply("![Before](a.png)\n\n![After](b.png)\n\n![Home](c.png)\n\n![Phone](d.png)\n\n![Tablet](e.png)");
  expect(alts(mixed, ".image-compare")).toEqual(["Before", "After"]);
  expect(alts(mixed, ".contact-sheet")).toEqual(["Home", "Phone", "Tablet"]);
});

it("opens a reply's pictures and file cards in one Stage, in the order drawn, with a comparison as one item", async () => {
  const root = reply("![Before: home](a.png)\n\n![After: home](b.png)\n\n![Home](c.png)\n![Phone](d.png)\n![Tablet](e.png)\n\n/repo/shot.png");
  document.body.append(root);
  const resolve = vi.fn(async (reference: string) => ({ ok: true as const, view: { artifact_id: reference, url: `https://machine.test/${reference}`, ...(reference.startsWith("file-") ? { name: "shot.png", mime: "image/png" } : {}) } }));
  const nodes = [...root.children] as HTMLElement[];
  hydrateReplyImages(nodes, resolve); hydrateReplyFiles(nodes, resolve);
  const pictures = [...root.querySelectorAll<HTMLElement>(".markdown-image")];
  await vi.waitFor(() => expect(pictures.every(picture => picture.querySelector("img")!.getAttribute("src"))).toBe(true));
  pictures[3]!.click();
  expect(document.querySelector("dialog.stage")).toBeNull();
  for (const picture of pictures) picture.querySelector("img")!.dispatchEvent(new Event("load"));
  await vi.waitFor(() => expect(root.querySelector(".reply-file-card")).not.toBeNull());

  const stage = () => document.querySelector<HTMLDialogElement>("dialog.stage");
  const shown = async () => {
    await vi.waitFor(() => expect(stage()?.open).toBe(true), 10_000);
    return [stage()!.querySelector(".stage-title")!.textContent, stage()!.querySelector(".stage-position")!.textContent];
  };
  pictures[3]!.click();
  expect(await shown()).toEqual(["Phone", "3 / 5"]);
  expect([...stage()!.querySelectorAll(".stage-tile")].map(tile => tile.getAttribute("aria-label"))).toEqual([
    "Before: home / After: home, 1 of 5", "Home, 2 of 5", "Phone, 3 of 5", "Tablet, 4 of 5", "shot.png, 5 of 5",
  ]);
  stage()!.close();
  for (const half of pictures.slice(0, 2)) {
    half.click();
    expect(await shown()).toEqual(["Before: home / After: home", "1 / 5"]);
    stage()!.close();
  }
  root.querySelector<HTMLButtonElement>('[aria-label="Open shot.png"]')!.click();
  expect(await shown()).toEqual(["shot.png", "5 / 5"]);
});

it("holds images and file cards drawn before the machine is live, loads them when it is, and renews a ticket that lapsed before the image was asked for", async () => {
  const root = reply("![Report](/repo/shot.png)\n\n/repo/card.png"); document.body.append(root);
  let live = false, issued = 0;
  const resolve = vi.fn(async (reference: string) => live
    ? { ok: true as const, view: { artifact_id: reference, url: `https://machine.test/${++issued}`, name: "card.png", mime: "image/png", ...(reference === root.querySelector<HTMLElement>(".markdown-image")?.dataset.imageRef ? { expires_at: new Date(Date.now() - 1).toISOString() } : {}) } }
    : undefined);
  hydrateReplyImages([root], resolve); hydrateReplyFiles([root], resolve);
  await vi.waitFor(() => expect([...root.querySelectorAll(".preview-note")].map(note => note.textContent)).toEqual([
    "/repo/shot.png · No connection to the machine right now. This loads when it's back.", "No connection to the machine right now. This loads when it's back.",
  ]));
  live = true; retryReplyMedia();
  const image = root.querySelector<HTMLImageElement>(".markdown-image img")!;
  await vi.waitFor(() => expect(image.src).not.toBe(""));
  await vi.waitFor(() => expect(root.querySelector(".reply-file-card")).not.toBeNull(), 10_000);
  expect(root.querySelector(".markdown-image .preview-note, .reply-file-pending")).toBeNull();
  const lapsed = image.src;
  image.dispatchEvent(new Event("error"));
  await vi.waitFor(() => expect(image.src).not.toBe(lapsed));
  image.dispatchEvent(new Event("error"));
  expect(root.textContent).toContain("/repo/shot.png · Preview unavailable");
});

it("keeps a file card in its reply's filmstrip when the bubble is redrawn around it", async () => {
  const resolve = vi.fn(async (reference: string) => ({ ok: true as const, view: { artifact_id: reference, url: `https://machine.test/${reference}`, ...(reference.startsWith("file-") ? { name: "shot.png", mime: "image/png" } : {}) } }));
  const draw = () => {
    const bubble = reply("![Home](a.png)\n\n/repo/shot.png"); bubble.className = "conversation-turn";
    const nodes = [...bubble.children] as HTMLElement[];
    hydrateReplyImages(nodes, resolve); hydrateReplyFiles(nodes, resolve);
    return bubble;
  };
  const first = draw(); document.body.append(first);
  const card = await vi.waitFor(() => { const drawn = first.querySelector<HTMLElement>(".reply-file-card"); expect(drawn).not.toBeNull(); return drawn!; });
  const second = draw();
  second.querySelector(".reply-file-pending")!.replaceWith(card); first.replaceWith(second);
  const picture = second.querySelector<HTMLElement>(".markdown-image")!;
  await vi.waitFor(() => expect(picture.querySelector("img")!.getAttribute("src")).toBeTruthy());
  picture.querySelector("img")!.dispatchEvent(new Event("load"));

  const stage = () => document.querySelector<HTMLDialogElement>("dialog.stage");
  const tiles = async () => {
    await vi.waitFor(() => expect(stage()?.open).toBe(true), 10_000);
    return [stage()!.querySelector(".stage-position")!.textContent, ...[...stage()!.querySelectorAll(".stage-tile")].map(tile => tile.getAttribute("aria-label"))];
  };
  card.querySelector<HTMLButtonElement>('[aria-label="Open shot.png"]')!.click();
  expect(await tiles()).toEqual(["2 / 2", "Home, 1 of 2", "shot.png, 2 of 2"]);
  stage()!.close();
  picture.click();
  expect(await tiles()).toEqual(["1 / 2", "Home, 1 of 2", "shot.png, 2 of 2"]);
});

it("gives every file a Download that outlives a failed preview, a file with no viewer a card of its own, a reply with several a Download all that finishes, and a refused path its reason (#3022)", async () => {
  const saved: Array<{ href: string; name: string; target: string }> = [];
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) { saved.push({ href: this.href, name: this.download, target: this.target }); });
  Object.assign(URL, { createObjectURL: () => "blob:saved", revokeObjectURL: () => {} });
  const read = vi.spyOn(globalThis, "fetch").mockImplementation(async input => String(input).endsWith("download=1")
    ? new Response("bytes", { status: String(input).includes("t=gone") ? 500 : 200 }) : new Promise<Response>(() => {}));
  const bubble = reply("All three are ready.\n\n[Check list](/repo/out/check-list(1).xlsx)\n\n[Signed contract](/repo/report.pdf)\n\n/repo/out/gone.zip\n\n`/etc/secrets.json`"); bubble.className = "conversation-turn";
  document.body.append(bubble);
  const files: Record<string, { name: string; mime: string; size_bytes: number }> = {
    "check-list(1).xlsx": { name: "check-list(1).xlsx", mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", size_bytes: 88_064 },
    "report.pdf": { name: "report.pdf", mime: "application/pdf", size_bytes: 2_048 },
    "gone.zip": { name: "gone.zip", mime: "application/zip", size_bytes: 512 },
  };
  const resolve = vi.fn(async (reference: string) => {
    const file = files[atob(reference.slice(5).replace(/-/g, "+").replace(/_/g, "/")).split("/").pop()!];
    return file
      ? { ok: true as const, view: { artifact_id: reference, url: `https://machine.test/v1/sessions/s/artifacts/${reference}/content?t=${file.name === "gone.zip" ? "gone" : "ticket"}`, ...file } }
      : { ok: false as const, status: 403, code: "outside_write_roots" };
  });
  hydrateReplyFiles([...bubble.children] as HTMLElement[], resolve);
  await vi.waitFor(() => expect(bubble.querySelectorAll(".reply-file-card")).toHaveLength(3));

  const [sheet, archive] = [...bubble.querySelectorAll<HTMLElement>(".reply-file-deliverable")] as [HTMLElement, HTMLElement];
  expect([".reply-file-mark", ".reply-file-name", ".reply-file-sub"].map(part => sheet.querySelector(part)!.textContent)).toEqual(["XLSX", "check-list(1).xlsx", "Check list · 86 KB"]);
  expect([...sheet.querySelectorAll("button")].map(button => [button.textContent, button.className])).toEqual([["Download", "btn btn-primary"], ["Copy path", "btn"]]);
  expect(sheet.querySelector("commander-media-preview")).toBeNull();
  const report = bubble.querySelector<HTMLElement>(".reply-file-card:not(.reply-file-deliverable)")!;
  expect(report.querySelector(".reply-file-sub")!.textContent).toBe("Signed contract · 2.0 KB");
  const shown = () => [...report.querySelectorAll<HTMLButtonElement>(".reply-file-actions button")].filter(button => !button.hidden).map(button => [button.getAttribute("aria-label"), button.className]);
  expect(shown()).toEqual([["Open report.pdf", "btn"], ["Download report.pdf", "btn"], ["Copy path for report.pdf", "btn"]]);
  expect(bubble.querySelector("p > .preview-note")!.textContent).toBe(`/etc/secrets.json · ${artifactRefusal("outside_write_roots")}`);

  const viewport = report.querySelector<HTMLElement & { previewStateChanged(state: string): void }>("commander-media-preview")!;
  report.querySelector<HTMLButtonElement>('[aria-label="Hide report.pdf"]')!.click();
  viewport.dataset.previewReason = "This PDF needs a password."; viewport.previewStateChanged("failed");
  expect(report.isConnected).toBe(true);
  expect(shown()).toEqual([["Download report.pdf", "btn btn-primary"], ["Copy path for report.pdf", "btn"]]);
  expect([...report.querySelectorAll(".preview-note")].map(note => note.textContent).filter(Boolean)).toEqual(["This PDF needs a password."]);

  sheet.querySelector<HTMLButtonElement>('[aria-label="Download check-list(1).xlsx"]')!.click();
  await vi.waitFor(() => expect(saved).toHaveLength(1));
  expect(saved[0]).toEqual({ href: "blob:saved", name: "check-list(1).xlsx", target: "" });
  expect(read.mock.calls.map(([input]) => String(input))).toContainEqual(expect.stringMatching(/\/content\?t=ticket&download=1$/));

  const all = bubble.querySelector<HTMLButtonElement>(".reply-file-all button")!;
  expect(all.textContent).toBe("Download all (3)");
  all.click();
  await vi.waitFor(() => expect(saved).toHaveLength(2));
  viewport.previewStateChanged("waiting");
  expect(report.isConnected).toBe(false);
  await vi.waitFor(() => expect(bubble.querySelector(".reply-file-all [role=status]")!.textContent).toMatch(/^1 of 3 /));
  expect(saved.slice(1).map(file => file.name)).toEqual(["check-list(1).xlsx", "report.pdf"]);
  expect(archive.querySelector(":scope > [role=status]:not(:empty)")!.textContent).toBe(downloadFailure({ ok: false, status: 500 }));
  expect(all.disabled).toBe(false);

  bubble.remove(); // Reconnect while the turn is outside the rendered window.
  retryReplyMedia();
  await vi.waitFor(() => expect(all.textContent).toBe("Download all (3)"));
  const restored = bubble.querySelector<HTMLElement>(".reply-file-card[data-file-path='/repo/report.pdf']")!;
  expect(restored.hasAttribute("data-collapsed")).toBe(true);
  restored.querySelector<HTMLButtonElement>('[aria-label="Download report.pdf"]')!.click();
  await vi.waitFor(() => expect(saved[3]?.name).toBe("report.pdf"));
  restored.querySelector<HTMLButtonElement>('[aria-label="Show report.pdf"]')!.click();
  expect(restored.hasAttribute("data-collapsed")).toBe(false);
  vi.restoreAllMocks();
});
