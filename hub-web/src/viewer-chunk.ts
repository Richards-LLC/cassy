// Import errors don't expose HTTP status. Chromium and Firefox include the URL,
// while WebKit may only report that importing a module script failed.
export const VIEWER_UPDATED = "Commander was updated. Reload to see images.";
export const VIEWER_OFFLINE = "The preview didn't load. It tries again when the connection is back.";
const VIEWER_FAILED = "The viewer couldn't load. Try opening it again.";

export async function viewerFailure(document: Document, error: unknown): Promise<string> {
  const message = error instanceof Error ? error.message : String(error);
  const path = message.match(/\/commander\/chunk-[\w-]+-[\w-]{8}\.(?:js|css)\b/)?.[0];
  try {
    if (path) {
      const probe = await fetch(path, { method: "HEAD", cache: "no-store" });
      if (probe.status !== 404 && probe.status !== 410) return VIEWER_FAILED;
    } else {
      const response = await fetch("/commander/", { cache: "no-store" });
      if (!response.ok) return VIEWER_FAILED;
      const build = (await response.text()).match(/<meta name="commander-build" content="([a-f0-9]+)"\s*\/?>/)?.[1];
      if (!build || build === __HUB_BUILD__) return VIEWER_FAILED;
    }
  } catch { return VIEWER_OFFLINE; }
  document.dispatchEvent(new Event("commander-viewer-updated"));
  return VIEWER_UPDATED;
}
