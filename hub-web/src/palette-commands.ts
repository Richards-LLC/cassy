import { escapeHtml, projectTitle } from "./cloud-brand";
import { applePlatform } from "./conversation-shell";
import { fieldMarkup } from "./field";
import { COLOURWAYS, type Colourway, type SchemePreference } from "./scheme";
import type { HubSession, SessionCardSummary } from "./types";

/**
 * One "Jump to" row in the command palette. The list titles conversations by
 * project (journey F7), so the palette row leads with the project too and the
 * generated codename is secondary: it opens the row's description, ahead of
 * the machine and the session summary (3.30.0 journey F2). The description
 * sits right of the title on a desktop and drops beneath it on a phone
 * (styles.css `.palette-command`), as docs/qa/journeys.md HUB-J3 says. With no project
 * named, the session name leads, as the list falls back to the codename. The
 * filter indexes the project, the codename and the summary, so typing any of
 * them finds the session (cas-cfcb).
 */
export function sessionJumpCommandMarkup(
  machine: { readonly id: string; readonly label: string },
  session: Pick<HubSession, "name" | "project_dir" | "supervisor">,
  summary?: Pick<SessionCardSummary, "title" | "description" | "phase">,
  state: { readonly current?: boolean; readonly needsYou?: boolean } = {},
): string {
  const project = projectTitle(session.project_dir);
  const codename = session.supervisor || session.name;
  const secondary = [project ? codename : undefined, machine.label, summary?.title, summary?.phase].filter(Boolean).join(" · ");
  const searchText = [project, session.supervisor, summary?.title, summary?.description, summary?.phase].filter(Boolean).join(" ");
  // cas-786a (journey F30): the conversation already open is the palette's
  // current item, so a jump that would go nowhere is never mistaken for one
  // that moves. It reads "Open now" ahead of its description (styles.css).
  const flags = `${state.current ? ' data-palette-current="true" aria-current="true"' : ""}${state.needsYou ? ' data-palette-needs-you="true"' : ""}`;
  return `<button type="button" class="palette-command" data-palette-machine="${escapeHtml(machine.id)}" data-palette-session="${escapeHtml(session.name)}"${flags} data-search-text="${escapeHtml(searchText)}"><span>Jump to ${escapeHtml(project ?? session.name)}</span><small${summary ? ` title="${escapeHtml(summary.description)}"` : ""}>${escapeHtml(secondary)}</small></button>`;
}

/**
 * The command Enter runs in the palette filter (cas-537f, cas-786a). With a
 * query it is the first row on screen, unless that row only jumps to the
 * conversation already open and another row is on screen. With no query it
 * is the first other conversation that needs the operator (unread or
 * waiting), else the first other conversation, else the first command.
 */
export function paletteEnterTarget<T extends { readonly dataset: DOMStringMap }>(shown: readonly T[], query: string): T | undefined {
  const jumpsElsewhere = (command: T) => command.dataset.paletteSession !== undefined && command.dataset.paletteCurrent !== "true";
  if (!query.trim()) {
    return shown.find((command) => jumpsElsewhere(command) && command.dataset.paletteNeedsYou === "true")
      ?? shown.find(jumpsElsewhere)
      ?? shown[0];
  }
  return shown.find((command) => command.dataset.paletteCurrent !== "true") ?? shown[0];
}

const counted = (count: number, noun: string) => `${count} ${noun}${count === 1 ? "" : "s"}`;

/**
 * The command palette dialog (#command-palette), closed. `sessionCommands` is
 * the conversations group, already built by sessionJumpCommandMarkup.
 */
export function commandPaletteMarkup(input: {
  readonly sessionCommands: string;
  readonly launch: "ready" | "grant" | undefined;
  /** Whether the open conversation's hub mints read-only pairing links for this device. */
  readonly pairing: boolean;
  /** The open conversation's label; present when it can show its quality. */
  readonly quality: string | undefined;
  /** What "Dismiss all info" acts on: the info notices outstanding as the palette opens, and the machines they are from. */
  readonly info: { readonly count: number; readonly machines: number };
  readonly scheme: SchemePreference;
  readonly colourway: Colourway;
  readonly dormant: { readonly title: string; readonly hint: string };
}): string {
  return `
  <dialog id="command-palette" class="command-palette" aria-labelledby="command-palette-title">
    <section>
      <header><h2 id="command-palette-title">Commands</h2><button id="command-palette-close" type="button" aria-label="Close command palette">×</button></header>
      ${fieldMarkup({ kind: "search", id: "command-palette-query", name: "command", label: "Filter commands", enter: "go", attrs: { placeholder: "Command or conversation" } })}
      <div class="palette-commands" data-testid="palette-commands">
        <section class="palette-group" data-palette-group="conversations" role="group" aria-labelledby="palette-group-conversations">
          <h3 id="palette-group-conversations" class="palette-group-heading" data-testid="palette-group-heading">Conversations</h3>
          ${input.sessionCommands || '<p class="palette-empty">No live conversations yet.</p>'}
        </section>
        <section class="palette-group" data-palette-group="machines" role="group" aria-labelledby="palette-group-machines">
          <h3 id="palette-group-machines" class="palette-group-heading" data-testid="palette-group-heading">Machines</h3>
          ${input.launch === "ready" ? '<button type="button" class="palette-command" data-palette-action="new-session"><span>New session</span><small>Start a supervisor on a project</small></button>' : ""}
          <button type="button" class="palette-command" id="palette-paired-machines"><span>Paired machines</span><small>Hosts, connection and last seen</small></button>
          ${input.pairing ? '<button type="button" class="palette-command" data-palette-action="pairing-link"><span>Create a pairing link</span><small>A read-only link for another device</small></button>' : ""}
          ${input.quality ? `<button type="button" class="palette-command" data-palette-action="quality"><span>Quality</span><small>${escapeHtml(input.quality)}, release over release</small></button>` : ""}
          ${input.launch === "grant" ? '<button type="button" class="palette-command" data-palette-action="new-session" data-launch-grant="true"><span>New session</span><small>Asks this browser\'s permission first</small></button>' : ""}
          ${input.info.count > 0 ? `<button type="button" class="palette-command" data-palette-action="dismiss-info" data-search-label="Dismiss all info"><span>Dismiss all info</span><small>${counted(input.info.count, "notice")} on ${counted(input.info.machines, "machine")}; warnings stay</small></button>` : ""}
        </section>
        <section class="palette-group" data-palette-group="appearance" role="group" aria-labelledby="palette-group-appearance">
          <h3 id="palette-group-appearance" class="palette-group-heading" data-testid="palette-group-heading">Appearance</h3>
          ${(["system", "light", "dark"] as const).map((scheme) => `<button type="button" class="palette-command" role="menuitemradio" aria-checked="${input.scheme === scheme}" data-palette-scheme="${scheme}"><span>Appearance · ${scheme === "system" ? "System" : scheme === "light" ? "Light" : "Dark"}</span><small data-testid="palette-command-hint">${scheme === "system" ? "Follow this device" : "Use this scheme"}</small></button>`).join("")}
          <button type="button" class="palette-command" data-palette-action="appearance"><span>Appearance · Themes and history</span><small>Browse team themes and past looks</small></button>
          <button type="button" class="palette-command" data-palette-action="default-theme"><span>Appearance · Default theme</span><small data-testid="palette-command-hint">${applePlatform() ? "⌘⌥0" : "Ctrl+Alt+0"}</small></button>
          <div class="palette-colourways" role="group" aria-label="Colour">${COLOURWAYS.map(({ key, name, hint }) => `<button type="button" class="palette-command" role="menuitemradio" aria-checked="${input.colourway === key}" data-palette-colourway="${key}"><span>Colour · ${name}</span><small data-testid="palette-command-hint">${hint}</small></button>`).join("")}</div>
        </section>
        <section class="palette-group" data-palette-group="supervisors" role="group" aria-labelledby="palette-group-supervisors">
          <h3 id="palette-group-supervisors" class="palette-group-heading" data-testid="palette-group-heading">Supervisors</h3>
          <button type="button" class="palette-command" data-palette-action="broadcast"><span>Message all your supervisors</span><small>Broadcast to every live one you own</small></button>
        </section>
        <details class="palette-group palette-advanced" data-palette-group="advanced">
          <summary class="palette-group-heading" data-testid="palette-group-heading">Advanced</summary>
          <button type="button" class="palette-command" data-palette-action="dormant"><span>${escapeHtml(input.dormant.title)}</span><small>${escapeHtml(input.dormant.hint)}</small></button>
        </details>
        <p class="palette-empty" id="palette-no-match" role="status" aria-label="No match" hidden></p>
      </div>
    </section>
  </dialog>`;
}
