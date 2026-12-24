// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { documentPreview } from "./reply-documents";
import { pdfPreview } from "./rich-pdf";

const pdf = vi.hoisted(() => ({ getPage: vi.fn(), destroy: vi.fn().mockResolvedValue(undefined) }));
vi.mock("pdfjs-dist", () => ({
  GlobalWorkerOptions: {},
  getDocument: () => ({ promise: Promise.resolve({ numPages: 1000, getPage: pdf.getPage }), destroy: pdf.destroy }),
}));
afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it("bounds a thousand-page PDF viewer and tells the reader how many pages are shown", async () => {
  const viewport = document.createElement("div"); document.body.append(viewport);
  vi.stubGlobal("fetch", vi.fn(async () => new Response("%PDF-1.7")));
  vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,AA");
  pdf.getPage.mockResolvedValue({
    getViewport: ({ scale }: { scale: number }) => ({ width: 640 * scale, height: 800 * scale }),
    render: () => ({ promise: Promise.resolve() }),
  });
  await pdfPreview(viewport, "https://machine.test/content", "Report.pdf", true);
  expect(pdf.getPage).toHaveBeenCalledTimes(20);
  expect(viewport.querySelectorAll("img")).toHaveLength(20);
  expect(viewport.querySelector<HTMLImageElement>("img:last-of-type")?.alt).toBe("Report.pdf · Page 20 of 1000");
  expect(viewport.textContent).toContain("Showing 20 of 1000 pages.");
  expect(pdf.destroy).toHaveBeenCalledOnce();
});

it("keeps images inside a Markdown preview as readable source rather than unresolved placeholders", async () => {
  const viewport = document.createElement("div"); document.body.append(viewport);
  const source = "# Review\n\n![Before evidence](artifact:art-1)\n\n![After local](cas-1/shot.png)";
  const fetch = vi.fn(async () => new Response(source)); vi.stubGlobal("fetch", fetch);
  await documentPreview(viewport, { artifact_id: "file-notes", name: "notes.md", mime: "text/markdown", size_bytes: 0, sha256: "" }, "https://machine.test/content", async () => undefined);
  expect(viewport.querySelector(".markdown-heading")?.textContent).toBe("Review");
  expect(viewport.textContent).toContain("![Before evidence](artifact:art-1)");
  expect(viewport.textContent).toContain("![After local](cas-1/shot.png)");
  expect(viewport.querySelector(".markdown-image, .image-compare, img, button, input")).toBeNull();
  expect(fetch).toHaveBeenCalledOnce();
});

it("frames an HTML file from the machine's page route and renews the ticket when its cached card returns", async () => {
  const { inlineAttachment } = await import("./rich-attachment");
  const file = { artifact_id: "file-report", name: "report.html", mime: "text/html", size_bytes: 0, sha256: "" };
  let minted = 0;
  const fetchView = async () => ({ ok: true as const, view: { artifact_id: file.artifact_id, url: `https://machine.test/v1/pages/T${++minted}/file-report`, expires_at: new Date(Date.now() + 600_000).toISOString() } });
  const fetch = vi.fn(); vi.stubGlobal("fetch", fetch);
  document.documentElement.dataset.scheme = "dark";
  try {
    const card = inlineAttachment(document.createElement("span"), file, fetchView);
    document.body.append(card);
    const frame = await vi.waitFor(() => { const found = card.querySelector("iframe"); expect(found).not.toBeNull(); return found!; });
    // The file's own response policy governs it: Commander neither reads nor rewrites its markup.
    expect([frame.getAttribute("sandbox"), frame.getAttribute("allow"), frame.getAttribute("referrerpolicy"), frame.hasAttribute("srcdoc")]).toEqual(["", "", "no-referrer", false]);
    expect(frame.src).toBe("https://machine.test/v1/pages/T1/file-report?theme=dark");
    expect(fetch).not.toHaveBeenCalled();
    // A returning frame loads its address again, which a ticket that ran out no longer opens.
    card.remove(); document.body.append(card);
    expect(card.querySelector("iframe")).toBe(frame);
    card.remove();
    vi.spyOn(Date, "now").mockReturnValue(Date.now() + 601_000);
    document.body.append(card);
    await vi.waitFor(() => expect(card.querySelector("iframe")?.src).toBe("https://machine.test/v1/pages/T2/file-report?theme=dark"));
  } finally { delete document.documentElement.dataset.scheme; }
});
