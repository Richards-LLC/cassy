import { ARTIFACT_LINK_PREFIX } from "./attachment-sheet";

export interface ArtifactView {
  readonly artifact_id: string;
  readonly url: string;
  readonly expires_at?: string | null;
  readonly name?: string | null;
  readonly mime?: string | null;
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

export type ArtifactMachineReach = "live" | "reconnecting" | "unreachable";

export function artifactOpenFailure(result: Extract<ArtifactViewResult, { ok: false }>, machineLabel: string, reach: ArtifactMachineReach | boolean = false): string {
  const machineReach: ArtifactMachineReach = reach === true ? "live" : reach === false ? "unreachable" : reach;
  switch (result.code) {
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
