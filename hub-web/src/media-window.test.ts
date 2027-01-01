// @vitest-environment jsdom
import { expect, it } from "vitest";
import { renderAttachmentSheet, renderVisualPage } from "./attachment-sheet";
import { renderMarkdown } from "./markdown-renderer";
import { inlineAttachment } from "./rich-attachment";
import { collapseToggle, rememberMedia } from "./media-window";

it("keeps offline live HTML source visible until the restored preview has a Show button", () => {
  const reply = document.createElement("div"), hidden = new Set<string>();
  const render = () => {
    const frame = document.createElement("div"); frame.className = "code-frame";
    reply.replaceChildren(frame);
    rememberMedia(reply, hidden, "reply:1");
    return frame;
  };
  const first = render();
  collapseToggle(first, "Live HTML").click();
  const restored = render();
  expect(restored.hasAttribute("data-collapsed")).toBe(false);
  const toggle = collapseToggle(restored, "Live HTML");
  expect([restored.hasAttribute("data-collapsed"), toggle.textContent]).toEqual([true, "Show"]);
  toggle.click();
  expect(restored.hasAttribute("data-collapsed")).toBe(false);
});

const file = (name: string, mime: string) => ({ artifact_id: `art-${name}`, name, mime, size_bytes: 1024, sha256: "" });
const never = () => new Promise<undefined>(() => {});

it("gives every media window one Hide that folds it away and a Show that brings the same media back", () => {
  const reply = document.createElement("div");
  reply.append(...renderMarkdown(document, "![Home](a.png)\n\nThen:\n\n![Before](b.png)\n\n![After](c.png)\n\nThen:\n\n![One](d.png)\n![Two](e.png)\n![Three](f.png)"));
  const pdf = file("report.pdf", "application/pdf"), shot = file("shot.png", "image/png"), page = file("page.html", "text/html");
  reply.append(
    inlineAttachment(renderAttachmentSheet(document, pdf), pdf, never),
    inlineAttachment(renderAttachmentSheet(document, shot), shot, never),
    renderVisualPage(document, page, renderAttachmentSheet(document, page), never),
  );
  document.body.replaceChildren(reply);
  const windows = [...reply.querySelectorAll<HTMLElement>(".media-window")];
  const toggles = (window: HTMLElement) => [...window.querySelectorAll<HTMLButtonElement>(".media-window-toggle")];
  expect(windows.map(window => toggles(window).map(toggle => toggle.getAttribute("aria-label"))))
    .toEqual([["Hide Home"], ["Hide Before / After"], ["Hide Images"], ["Hide report.pdf"], ["Hide shot.png"], ["Hide page.html"]]);
  for (const window of windows) {
    const toggle = toggles(window)[0]!, name = toggle.getAttribute("aria-label")!.slice(5);
    const media = window.querySelector(".markdown-image, commander-media-preview, .visual-frame")!;
    const state = () => [window.hasAttribute("data-collapsed"), toggle.textContent, toggle.getAttribute("aria-label"), toggle.getAttribute("aria-expanded")];
    toggle.click();
    expect(state()).toEqual([true, "Show", `Show ${name}`, "false"]);
    toggle.click();
    expect(state()).toEqual([false, "Hide", `Hide ${name}`, "true"]);
    expect(window.contains(media)).toBe(true);
  }
});
