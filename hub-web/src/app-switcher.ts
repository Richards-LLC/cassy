import { escapeHtml } from "./cloud-brand";

export const DEFAULT_EXPLORER_ORIGIN = "https://petra-stella-cloud.vercel.app";

export const EXPLORER_TARGET = "cassy-explorer";

export function explorerOrigin(value: string | null | undefined): string | null {
  if (!value) return null;
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password || parsed.pathname !== "/" || parsed.search || parsed.hash) return null;
    return parsed.origin;
  } catch {
    return null;
  }
}

export function cloudProjectId(value: string | null | undefined): string | null {
  const id = value?.trim();
  return id && id.length <= 200 && /^[A-Za-z0-9][A-Za-z0-9._\/-]*$/.test(id) ? id : null;
}

export function explorerUrl(origin: string, projectId?: string | null): string {
  const id = cloudProjectId(projectId);
  const url = new URL(id ? "/explorer/tasks" : "/explorer", origin);
  if (id) url.searchParams.set("project_id", id);
  return url.href;
}

export function appSwitcherMarkup(href: string | null): string {
  const explorer = href
    ? `<a class="app-switcher-item" href="${escapeHtml(href)}" target="${EXPLORER_TARGET}" rel="noopener noreferrer" referrerpolicy="no-referrer"><span class="app-switcher-name">Explorer</span><span class="app-switcher-out" aria-hidden="true">↗</span><span class="sr-only"> (opens in a new tab)</span><span class="app-switcher-hint">Tasks, issues and project health</span></a>`
    : '<span class="app-switcher-item" aria-disabled="true"><span class="app-switcher-name">Explorer</span><span class="app-switcher-hint">Not configured for this deployment</span></span>';
  return `<nav id="app-switcher" class="app-switcher" popover aria-label="Cassy Cloud apps"><span class="app-switcher-item" aria-current="page"><span class="app-switcher-name">Commander</span><span class="app-switcher-hint">Conversations with your supervisors</span></span>${explorer}</nav>`;
}

export function closeAppSwitcherAfterFollow(target: EventTarget | null): boolean {
  const link = target instanceof Element ? target.closest<HTMLAnchorElement>("#app-switcher a.app-switcher-item[href]") : null;
  if (!link) return false;
  const nav = link.closest<HTMLElement>("#app-switcher");
  try {
    nav?.hidePopover?.();
  } catch {
  }
  link.ownerDocument.getElementById("app-switcher-toggle")?.focus();
  return true;
}

export function projectExplorerLinkMarkup(href: string): string {
  return `<a class="context-explorer-link" href="${escapeHtml(href)}" target="${EXPLORER_TARGET}" rel="noopener noreferrer" referrerpolicy="no-referrer">All tasks in Explorer<span class="app-switcher-out" aria-hidden="true">↗</span><span class="sr-only"> (opens in a new tab)</span></a>`;
}
