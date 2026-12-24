// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { PAGE_SANDBOX } from "./attachment-sheet";
import { documentPreview } from "./reply-documents";

afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it("resolves a Markdown file's images through the session, relative to the file, and keeps a refused one as its source", async () => {
  const viewport = document.createElement("div"); document.body.append(viewport);
  const source = "# Review\n\n![Published](artifact:art-1)\n\n![Sibling](./assets/../shots/phone.png)\n\n![Above](../top.svg)\n\n![Refused](/outside/shot.png)";
  const reference = (path: string) => `file-${btoa(path).replace(/=+$/, "")}`;
  const file = { artifact_id: reference("/repo/docs/notes.md"), name: "notes.md", mime: "text/markdown", size_bytes: 0, sha256: "" };
  const asked: (string | undefined)[] = [];
  const fetchView = async (image?: string) => {
    asked.push(image);
    return image === reference("/outside/shot.png") ? { ok: false as const, status: 404 } : { ok: true as const, view: { artifact_id: image ?? file.artifact_id, url: `https://machine.test/${image}` } };
  };
  const fetch = vi.fn(async () => new Response(source)); vi.stubGlobal("fetch", fetch);
  await documentPreview(viewport, file, "https://machine.test/content", fetchView);
  expect(viewport.querySelector(".markdown-heading")?.textContent).toBe("Review");
  const shown = ["art-1", reference("/repo/docs/shots/phone.png"), reference("/repo/top.svg")];
  await vi.waitFor(() => expect([...viewport.querySelectorAll("img")].map(image => image.getAttribute("src"))).toEqual(shown.map(id => `https://machine.test/${id}`)));
  expect(asked).toEqual([...shown, reference("/outside/shot.png")]);
  expect(viewport.textContent).toContain("![Refused](/outside/shot.png)");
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
    expect([frame.getAttribute("sandbox"), frame.getAttribute("allow"), frame.getAttribute("referrerpolicy"), frame.hasAttribute("srcdoc")]).toEqual([PAGE_SANDBOX, "", "no-referrer", false]);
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
