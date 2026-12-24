import type { ArtifactViewResult } from "./artifact-open";
import type { ArtifactRef } from "./types";
import { bindModal, dismissModal, openModal } from "./modal";
import "./image-viewer.css";

/** Images keep their gallery; documents use the same full-screen modal shell. */
export async function openReplyFile(opener: HTMLElement, file: ArtifactRef, fetchView: () => Promise<ArtifactViewResult | undefined>): Promise<void> {
  if (file.mime.startsWith("image/")) {
    const { openImageViewer } = await import("./image-viewer");
    openImageViewer(opener, [{ file, fetchView }], 0);
    return;
  }
  const document = opener.ownerDocument;
  const dialog = document.createElement("dialog"); dialog.className = "image-viewer reply-file-viewer";
  dialog.setAttribute("aria-label", file.name);
  const header = document.createElement("header");
  const title = document.createElement("h2"); title.textContent = file.name;
  const close = document.createElement("button"); close.type = "button"; close.textContent = "Close"; close.setAttribute("aria-label", "Close file viewer");
  const viewport = document.createElement("div"); viewport.className = "reply-file-document"; viewport.textContent = "Loading file…";
  header.append(title, close); dialog.append(header, viewport);
  bindModal(dialog); close.onclick = () => dismissModal(dialog);
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  document.body.append(dialog); openModal(dialog, { opener, focus: close });
  try {
    const result = await fetchView();
    if (!dialog.isConnected) return;
    if (!result?.ok || result.view.artifact_id !== file.artifact_id) throw new Error("File unavailable");
    const url = new URL(result.view.url);
    const loopback = url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
    if (url.protocol !== "https:" && !loopback || url.username || url.password) throw new Error("Unsafe address");
    if (file.mime === "application/pdf") {
      const { pdfPreview } = await import("./rich-pdf");
      await pdfPreview(viewport, url.href, file.name, true);
    } else {
      const { documentPreview } = await import("./reply-documents");
      await documentPreview(viewport, file, url.href, fetchView);
    }
  } catch { if (dialog.isConnected) viewport.textContent = "Couldn't load the file. Close and open it again to retry."; }
}
