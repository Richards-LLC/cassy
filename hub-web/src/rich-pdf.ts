import { getDocument, GlobalWorkerOptions } from "pdfjs-dist";
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";

GlobalWorkerOptions.workerSrc = workerUrl;

/** Render pixels only: no PDF actions, annotations, HTML or scripting layer. */
export async function pdfPreview(viewport: HTMLElement, url: string, name: string, fullDocument = false): Promise<void> {
  const response = await fetch(url, { credentials: "omit", referrerPolicy: "no-referrer" });
  if (!response.ok) {
    await response.body?.cancel();
    throw Object.assign(new Error("PDF could not be loaded"), { status: response.status });
  }
  const data = new Uint8Array(await response.arrayBuffer());
  if (!viewport.isConnected) return;
  const task = getDocument({ data, useWasm: false, useSystemFonts: true, disableFontFace: true });
  try {
    const pdf = await task.promise;
    if (fullDocument) viewport.replaceChildren();
    const pages = fullDocument ? Math.min(pdf.numPages, 20) : 1;
    for (let number = 1; number <= pages; number++) {
      const page = await pdf.getPage(number);
      if (!viewport.isConnected) return;
      const original = page.getViewport({ scale: 1 });
      const rendered = page.getViewport({ scale: Math.min(2, 640 / original.width, 800 / original.height) });
      const canvas = viewport.ownerDocument.createElement("canvas"); canvas.width = Math.ceil(rendered.width); canvas.height = Math.ceil(rendered.height);
      await page.render({ canvas, viewport: rendered, annotationMode: 0 }).promise;
      if (viewport.isConnected) {
        const image = viewport.ownerDocument.createElement("img");
        image.width = canvas.width; image.height = canvas.height;
        image.alt = fullDocument ? `${name} · Page ${number} of ${pdf.numPages}` : `${name} · PDF preview, page 1 of ${pdf.numPages}. Open the file below for a larger view.`;
        image.src = canvas.toDataURL("image/png");
        if (fullDocument) viewport.append(image); else viewport.replaceChildren(image);
      }
    }
    if (fullDocument && pdf.numPages > pages && viewport.isConnected) {
      const note = viewport.ownerDocument.createElement("p");
      note.textContent = `Showing ${pages} of ${pdf.numPages} pages.`;
      viewport.append(note);
    }
  } finally { await task.destroy(); }
}
