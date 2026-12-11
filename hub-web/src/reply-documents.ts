import DOMPurify from "dompurify";
import type { ArtifactRef } from "./types";

const fetchesCss = (css: string) => /@import|(?:url|image-set|image|cross-fade|element|paint)\s*\(/i.test(
  css.replace(/\\([0-9a-f]{1,6})\s?|\\(.)/gi, (_, hex?: string, char?: string) => hex ? String.fromCodePoint(Math.min(Number.parseInt(hex, 16), 0x10ffff)) : char!),
);

/** Documents never enter Commander's origin, even when the hub shares it. */
export async function documentPreview(viewport: HTMLElement, file: ArtifactRef, url: string): Promise<void> {
  const response = await fetch(url, { credentials: "omit", referrerPolicy: "no-referrer", cache: "no-store" });
  if (!response.ok) throw Object.assign(new Error("Document unavailable"), { status: response.status });
  const source = await response.text();
  if (!viewport.isConnected) return;
  const document = viewport.ownerDocument;
  if (file.mime === "text/markdown") {
    // Use the reply dialect: no raw HTML or automatic file hydration inside files.
    const { renderMarkdown } = await import("./markdown-renderer");
    const body = document.createElement("div"); body.className = "reply-markdown-document";
    body.append(...renderMarkdown(document, source));
    // A document has no session image resolver: preserve the source instead
    // of leaving image placeholders that can never finish loading.
    for (const compare of body.querySelectorAll(".image-compare")) {
      compare.replaceWith(...compare.querySelectorAll(".markdown-image"));
    }
    for (const image of body.querySelectorAll<HTMLElement>(".markdown-image")) {
      image.replaceWith(document.createTextNode(image.dataset.imageSource ?? ""));
    }
    viewport.replaceChildren(body);
    return;
  }
  const frame = document.createElement("iframe");
  frame.title = `${file.name} preview`;
  frame.setAttribute("sandbox", "");
  frame.referrerPolicy = "no-referrer";
  // Sanitization removes navigation, active content and every address the page
  // could fetch; the opaque sandbox and its own CSP also forbid scripts,
  // network reads and parent access.
  const root = DOMPurify.sanitize(source, {
    WHOLE_DOCUMENT: true,
    RETURN_DOM: true,
    FORBID_TAGS: ["script", "iframe", "object", "embed", "base", "meta", "link", "form", "input", "button", "select", "textarea", "svg", "math"],
    FORBID_ATTR: ["href", "srcset", "action", "formaction", "target", "download", "ping"],
  }) as HTMLElement;
  for (const element of root.querySelectorAll("*")) {
    for (const name of ["src", "poster", "background"]) {
      if (element.hasAttribute(name) && !/^data:/i.test(element.getAttribute(name)!.trim())) element.removeAttribute(name);
    }
    if (fetchesCss(element.getAttribute("style") ?? "")) element.removeAttribute("style");
    if (element.localName === "style" && fetchesCss(element.textContent ?? "")) element.remove();
  }
  frame.srcdoc = `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'"></head><body>${root.outerHTML}</body></html>`;
  viewport.replaceChildren(frame);
}
