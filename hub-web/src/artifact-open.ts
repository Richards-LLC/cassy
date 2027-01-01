import { ARTIFACT_LINK_PREFIX } from "./attachment-sheet";

export interface ArtifactView {
  readonly artifact_id: string;
  readonly url: string;
  readonly expires_at?: string | null;
  readonly name?: string | null;
  readonly mime?: string | null;
  readonly size_bytes?: number | null;
}

export type ArtifactViewResult =
  | { readonly ok: true; readonly view: ArtifactView }
  | { readonly ok: false; readonly status: number; readonly code?: string; readonly detail?: string | null };

export function artifactIdFromHref(href: string | null | undefined): string | undefined {
  if (!href) return undefined;
  const hash = href.slice(href.indexOf("#"));
  if (!hash.startsWith(ARTIFACT_LINK_PREFIX)) return undefined;
  try {
    const id = decodeURIComponent(hash.slice(ARTIFACT_LINK_PREFIX.length)).trim();
    return id || undefined;
  } catch {
    return undefined;
  }
}

export function artifactLinkFor(target: EventTarget | null): HTMLAnchorElement | undefined {
  const element = target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
  const link = element?.closest<HTMLAnchorElement>("a[href]");
  return link && artifactIdFromHref(link.getAttribute("href")) ? link : undefined;
}

export function artifactFailureFollowsConnection(result: ArtifactViewResult | undefined): result is Extract<ArtifactViewResult, { ok: false }> {
  return result !== undefined && !result.ok && result.status === 0 && !["artifact_not_in_cloud", "artifact_not_committed", "cloud_not_configured", "cloud_storage_not_live", "not_found", "cloud_artifact_not_found", "cloud_failed"].includes(result.code ?? "");
}

export function artifactFailureIsAboutTheFile(result: ArtifactViewResult | undefined): boolean {
  return result !== undefined && !result.ok && ["artifact_not_in_cloud", "not_found", "cloud_artifact_not_found"].includes(result.code ?? "");
}

export function artifactIsLocalOnly(result: ArtifactViewResult | undefined): boolean {
  return result !== undefined && !result.ok && result.code === "artifact_not_in_cloud";
}

/** Why the machine will not hand over a path, in words a file card can show. */
export function artifactRefusal(code: string | undefined): string | undefined {
  if (code === "outside_write_roots") return "Refused: this file is outside the project's allowed write roots.";
  if (code === "private_path") return "Refused: files inside private .cas or .git directories cannot be shared in Commander.";
  return undefined;
}

export type ArtifactMachineReach = "live" | "reconnecting" | "unreachable";

export function artifactOpenFailure(result: Extract<ArtifactViewResult, { ok: false }>, machineLabel: string, reach: ArtifactMachineReach | boolean = false): string {
  const machineReach: ArtifactMachineReach = reach === true ? "live" : reach === false ? "unreachable" : reach;
  switch (result.code) {
    case "outside_write_roots":
    case "private_path":
      return artifactRefusal(result.code)!;
    case "artifact_not_in_cloud":
      return `This file was only saved on ${machineLabel}. It was never uploaded to Cloud, so it can't open here.`;
    case "artifact_not_committed":
      return "Cloud is still checking this file. Try again in a moment.";
    case "cloud_not_configured":
      return `${machineLabel} isn't signed in to Cassy Cloud, so it can't open hosted files.`;
    case "cloud_storage_not_live":
      return "Cloud file storage isn't available yet, so this file can't open here.";
    case "not_found":
    case "cloud_artifact_not_found":
      return "This file isn't available any more.";
    case "cloud_failed":
      return "Cassy Cloud couldn't open the file right now. Wait a minute, then open it again.";
    default:
      if (result.status === 401 || result.status === 403) {
        return "This device isn't allowed to open files on this machine. Pair it again.";
      }
      if (result.status === 0) {
        if (machineReach === "live") return `${machineLabel} is connected but didn't send the file. Try again in a moment.`;
        if (machineReach === "reconnecting") return `Lost connection to ${machineLabel}. Reconnecting… Open the file again when it's back.`;
        return `Couldn't reach ${machineLabel}. Check that it's on and connected, then open the file again.`;
      }
      return "The file didn't open. Try again.";
  }
}

export interface ArtifactOpenDeps {
  readonly fetchView: () => Promise<ArtifactViewResult>;
  /** Open the new tab; must run synchronously inside the tap. */
  readonly openWindow: () => Window | null;
  readonly notify: (message: string, result?: ArtifactViewResult) => void;
  readonly machineLabel: string;
  readonly machineLive?: () => ArtifactMachineReach | boolean;
  readonly knownLocalOnly?: boolean;
  readonly fileName?: string;
}

export async function openArtifact(deps: ArtifactOpenDeps): Promise<boolean> {
  const tab = deps.knownLocalOnly ? null : deps.openWindow();
  if (tab) {
    // The opened page must not be able to reach back into Commander.
    try { tab.opener = null; } catch { /* a closed or cross-origin tab */ }
    try { tab.document.title = "Opening file…"; } catch {  }
    try { tab.document.body.textContent = `Opening ${deps.fileName ?? "the file"} from ${deps.machineLabel}…`; } catch {  }
  }
  let result: ArtifactViewResult;
  try {
    result = await deps.fetchView();
  } catch {
    result = { ok: false, status: 0 };
  }
  if (!result.ok) {
    tab?.close();
    deps.notify(artifactOpenFailure(result, deps.machineLabel, deps.machineLive?.() ?? false), result);
    return false;
  }
  if (deps.knownLocalOnly) {
    deps.notify("This file is in Cloud now. Open it again to view it.", result);
    return false;
  }
  if (!tab) {
    deps.notify("Your browser blocked the new tab. Allow pop-ups for Commander and open the file again.", result);
    return false;
  }
  tab.location.href = result.view.url;
  return true;
}

/** The machine's own copy of a file, answered as an attachment under its own name. */
export function downloadUrl(url: string): string | undefined {
  try {
    const target = new URL(url);
    if (!/\/artifacts\/[^/]+\/content$/.test(target.pathname)) return undefined;
    target.searchParams.set("download", "1");
    return target.href;
  } catch {
    return undefined;
  }
}

/**
 * Saves one file and answers its HTTP status. The machine's copy is read into this page before it is saved, so a
 * refusal is an answer here instead of a page that replaces Commander, and one save cannot cancel another.
 */
async function saveFile(document: Document, url: string, name: string): Promise<number> {
  const link = document.createElement("a"), attachment = downloadUrl(url);
  link.download = name; link.rel = "noopener";
  if (attachment) {
    const response = await fetch(attachment, { credentials: "omit", referrerPolicy: "no-referrer", cache: "no-store" });
    if (!response.ok) return response.status;
    const saved = URL.createObjectURL(await response.blob());
    link.href = saved;
    setTimeout(() => URL.revokeObjectURL(saved), 60_000);
  } else {
    // Only the machine's content can be read here. Anything else opens beside Commander, never over it.
    link.href = url; link.target = "_blank";
  }
  link.click();
  return 200;
}

/** Some browsers drop a save that starts in the same moment as another. */
export const betweenDownloads = (): Promise<void> => new Promise(resolve => setTimeout(resolve, 400));

export function downloadFailure(result: ArtifactViewResult): string {
  return (result.ok ? undefined : artifactRefusal(result.code)) ?? "The download didn't start. Check the connection to that machine and try again.";
}

export async function downloadArtifact(document: Document, fetchView: () => Promise<ArtifactViewResult | undefined>, name: string): Promise<ArtifactViewResult> {
  let result: ArtifactViewResult;
  try {
    result = (await fetchView()) ?? { ok: false, status: 0 };
  } catch {
    result = { ok: false, status: 0 };
  }
  if (!result.ok) return result;
  try {
    const status = await saveFile(document, result.view.url, result.view.name || name);
    return status === 200 ? result : { ok: false, status };
  } catch {
    return { ok: false, status: 0 };
  }
}
