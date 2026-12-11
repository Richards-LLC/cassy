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
  await documentPreview(viewport, { artifact_id: "file-notes", name: "notes.md", mime: "text/markdown", size_bytes: 0, sha256: "" }, "https://machine.test/content");
  expect(viewport.querySelector(".markdown-heading")?.textContent).toBe("Review");
  expect(viewport.textContent).toContain("![Before evidence](artifact:art-1)");
  expect(viewport.textContent).toContain("![After local](cas-1/shot.png)");
  expect(viewport.querySelector(".markdown-image, .image-compare, img, button, input")).toBeNull();
  expect(fetch).toHaveBeenCalledOnce();
});

it("never lets an HTML preview's markup name a resource to fetch, whatever order the sandbox and policy apply in", async () => {
  const viewport = document.createElement("div"); document.body.append(viewport);
  const dot = "data:image/png;base64,iVBORw0KGgo=";
  const source = [
    '<html style="background-image: url(/root.png)"><body><h1>HTML report ready</h1><script>fetch("/file-card-script-ran")</script><img src="/file-card-image-ran"><a href="/file-card-link-ran">Hostile link</a>',
    '<img src="relative.png" alt="relative"><img src="', dot, '" alt="inline">',
    '<video poster="/poster.png" src="/clip.webm"></video><table background="/table.png"><tr><td>cell</td></tr></table>',
    '<style>@import "/sheet.css"; .a { background: u\\72l(/escaped.png) }</style><style>.b { color: red; content: "\\2014" }</style>',
    '<p style="background-image: url(/inline.png)">p</p><p style="color: blue">q</p></body></html>',
  ].join("");
  vi.stubGlobal("fetch", vi.fn(async () => new Response(source)));
  await documentPreview(viewport, { artifact_id: "file-report", name: "report.html", mime: "text/html", size_bytes: 0, sha256: "" }, "https://machine.test/content");
  const frame = viewport.querySelector("iframe")!;
  expect(frame.getAttribute("sandbox")).toBe("");
  const page = new DOMParser().parseFromString(frame.srcdoc, "text/html");
  const references = [...page.querySelectorAll("[src], [poster], [background]")].flatMap(element => ["src", "poster", "background"].map(name => element.getAttribute(name))).filter(Boolean);
  expect(references).toEqual([dot]);
  expect(frame.srcdoc).not.toMatch(/-ran|\.png"|\.webm|\.css|inline\.png|root\.png|escaped/);
  expect(frame.srcdoc).toContain("color: red");
  expect(frame.srcdoc).toContain("color: blue");
  expect(frame.srcdoc.indexOf("Content-Security-Policy")).toBeLessThan(frame.srcdoc.indexOf("HTML report ready"));
});
