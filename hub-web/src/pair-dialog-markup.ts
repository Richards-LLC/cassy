import { cloudBrand, escapeHtml } from "./cloud-brand";
import { fieldMarkup } from "./field";
import { pairingShareText } from "./pair-share";
import { cleanupStepCopy, type CleanupStepContext } from "./pairing-cleanup";
import type { PairingDraft, PairingStep } from "./pairing-draft";
import { DEFAULT_PAIRING_SCOPES } from "./pairing-relay";
import { HUB_ADMIN_NOTE, HUB_ADMIN_SCOPE, PAIRING_SCOPES, pairCommand, scopeChoices, scopeLabel, scopeSummary, ungrantedScopes } from "./pairing-scopes";
import type { PendingPairing } from "./pending-pairing";
import type { Scope } from "./types";

export interface PairDialogState {
  cleanupFailed: boolean;
  cleanupContext: CleanupStepContext;
  pendingPairing: PendingPairing | null;
  draft: PairingDraft;
  status: string;
  createInFlight: boolean;
  exchangeInFlight: boolean;
  relayOrigin: string | undefined | null;
  pageOrigin: string;
  repairCommand?: string;
  countdown?: string;
}

function escapeAttr(value: string): string { return escapeHtml(value); }

function capabilityLead(scopes: readonly Scope[], adminMachine?: string): string {
  const summary = scopeSummary(scopes.filter((scope) => scope !== HUB_ADMIN_SCOPE)).map(escapeHtml).join(" · ");
  const admin = adminMachine === undefined ? "" : `<span class="pair-summary-admin" data-testid="pair-summary-admin"> · ${escapeHtml(hubAdminConsentLabel(adminMachine))}</span>`;
  return `<p class="pair-lead" data-testid="pair-lead">This browser will be able to: <strong class="pair-summary">${summary}${admin}</strong></p>`;
}

export function hubAdminConsentLabel(machine: string): string {
  return `See and revoke other browsers on ${machine.trim() || "this machine"}`;
}

function detailRow(term: string, value: string, identifier = true): string {
  return `<div><dt>${escapeHtml(term)}</dt><dd${identifier ? ' class="pair-identifier"' : ""}>${escapeHtml(value)}</dd></div>`;
}

function exactScopes(scopes: readonly Scope[]): string {
  return scopes.map(scopeLabel).join(", ");
}

function technicalDetails(step: PairingStep, draft: PairingDraft, rows: string, extra = ""): string {
  return `<details class="pair-technical" data-testid="pair-technical" data-step="${step}"${draft.technicalOpen === step ? " open" : ""}><summary>Technical details</summary><dl class="pair-details">${rows}</dl>${extra}</details>`;
}

type InvitationField = "url" | "label" | "operator" | "device";

export function firstEmptyField(draft: PairingDraft, relayVerified: boolean): InvitationField {
  const fields: [InvitationField, string][] = [
    ...(relayVerified ? [] : [["url", draft.hubUrl], ["label", draft.machineLabel]] as [InvitationField, string][]),
    ["operator", draft.operatorLabel],
    ["device", draft.deviceLabel],
  ];
  return fields.find(([, value]) => !value.trim())?.[0] ?? "operator";
}

function addressHelp(pageOrigin: string, open: boolean): string {
  return `<details class="pair-address-help"${open ? " open" : ""}><summary>Where do I find this?</summary><p class="field-hint">The link <code>cas hub pair</code> printed fills this in. Otherwise it is the address of the machine you are pairing (usually its Tailscale name). It is not this page's address unless this page is served by that machine.</p><div class="pair-address-actions"><button id="pair-use-page-origin" type="button" class="secondary" data-page-origin="${escapeAttr(pageOrigin)}">Use this page's address</button><small class="field-hint">This page is <span class="pair-identifier">${escapeHtml(pageOrigin)}</span></small></div></details>`;
}

function pairStatusMarkup(pairingStatus: string): string {
  return `<p id="pair-status" class="pair-status" role="status" aria-label="Pairing status" tabindex="-1"${pairingStatus ? "" : " hidden"}>${escapeHtml(pairingStatus)}</p>`;
}

export function pairCommandMarkup(command: string): string {
  // word-break: keep-all still allows a break after a hyphen, so keep each command word in a nowrap span.
  const words = command.split(" ").map((word) => `<span class="pair-command-word">${escapeHtml(word)}</span>`).join(" ");
  return `<div class="pair-code-actions pair-command"><code class="pair-command-token" id="pair-repair-command" data-testid="pair-repair-command">${words}</code><button type="button" class="pair-command-copy" data-pair-command="${escapeAttr(command)}" aria-describedby="pair-repair-command">Copy command</button><span class="sr-only pair-command-status" role="status" aria-label="Copy status"></span></div>`;
}

function pairShareMarkup(userCode: string): string {
  return `<div class="pair-share" data-testid="pair-share"><p class="scope-hint" id="pair-share-hint">Not your machine? Send this code to whoever runs it. It works for 10 minutes; they approve this browser with the command above.</p><button id="pair-share" type="button" data-share-text="${escapeAttr(pairingShareText(userCode))}" aria-describedby="pair-share-hint">Send the code</button><span class="sr-only pair-share-status" role="status"></span></div>`;
}

export function pairDialogMarkup(state: PairDialogState): string {
  const {
    cleanupFailed: pairingCleanupFailed,
    cleanupContext: pairingCleanupContext,
    pendingPairing,
    draft: pairingDraft,
    status: pairingStatus,
    createInFlight: pairingCreateInFlight,
    exchangeInFlight: pairingExchangeInFlight,
    relayOrigin,
    pageOrigin,
  } = state;
  if (pairingCleanupFailed) {
    const copy = cleanupStepCopy(pairingCleanupContext);
    return `<dialog id="pair-dialog" aria-labelledby="pair-cleanup-title">${cloudBrand()}<section class="pair-flow pair-cleanup"><h2 id="pair-cleanup-title">${escapeHtml(copy.title)}</h2><p>${escapeHtml(copy.discarded)} ${escapeHtml(copy.outstanding)}</p><p>${escapeHtml(copy.next)}</p>${pairStatusMarkup(pairingStatus)}<div class="dialog-actions" data-testid="dialog-actions"><button id="pair-close" type="button" data-role="cleanup">Close</button><button id="pair-cleanup-retry" type="button" class="primary" autofocus>Retry cleanup</button></div></section></dialog>`;
  }
  if (pendingPairing?.kind === "relay-request") {
    const scopes = pendingPairing.requestedScopes;
    return `<dialog id="pair-dialog" aria-labelledby="pair-title">${cloudBrand()}<section class="pair-flow" data-testid="pair-flow"><h2 id="pair-title">Pair a machine</h2>${capabilityLead(scopes)}<p>On the machine you want to pair, run this command, then approve the request it prints:</p><p><code>cas hub authorize ${escapeHtml(pendingPairing.userCode)}</code></p><div class="pair-code" role="group" aria-label="Pairing code">${escapeHtml(pendingPairing.userCode)}</div><div class="pair-code-actions"><button id="pair-copy" type="button" autofocus data-pair-command="cas hub authorize ${escapeAttr(pendingPairing.userCode)}">Copy command</button></div><p>Expires in <strong id="pair-countdown">${escapeHtml(state.countdown ?? "10:00")}</strong></p>${pairShareMarkup(pendingPairing.userCode)}${technicalDetails("code", pairingDraft, detailRow("Cassy Cloud origin", pendingPairing.controllerOrigin) + detailRow("Exact scopes", exactScopes(scopes)))}${pairStatusMarkup(pairingStatus)}<div class="dialog-actions" data-testid="dialog-actions"><button id="pair-cancel" type="button">Cancel</button></div></section></dialog>`;
  }
  if (pendingPairing?.kind === "invitation") {
    const relay = Boolean(pendingPairing.relay);
    const hubUrl = pendingPairing.hubUrl;
    const origin = pendingPairing.controllerOrigin;
    const invitationScopes = pendingPairing.scopes;
    const relayVerified = relay && Boolean(hubUrl && origin && invitationScopes);
    const autofocus = firstEmptyField(pairingDraft, relayVerified);
    const focus = (field: InvitationField): boolean => autofocus === field;
    const leadScopes = invitationScopes ? pairingDraft.scopes.filter((scope) => invitationScopes.includes(scope)) : pairingDraft.scopes;
    const adminMachine = invitationScopes?.includes(HUB_ADMIN_SCOPE) ? (relayVerified ? pendingPairing.machineLabel ?? "" : pairingDraft.machineLabel) : undefined;
    const machine = relayVerified && hubUrl && origin && invitationScopes
      ? `${capabilityLead(invitationScopes, adminMachine)}<p>Check this is your machine.</p><dl class="pair-details pair-machine" data-testid="pair-machine"><div><dt>Machine</dt><dd>${escapeHtml(pendingPairing.machineLabel ?? pendingPairing.hubId)}</dd></div></dl><p class="pair-expiry">Invitation expires in <strong id="pair-countdown">${escapeHtml(state.countdown ?? "10:00")}</strong></p>${technicalDetails("authorized", pairingDraft, detailRow("Machine's hub address", hubUrl) + detailRow("Cassy Cloud origin", origin) + detailRow("Granted scopes", exactScopes(invitationScopes)))}`
      : `${capabilityLead(leadScopes.length ? leadScopes : invitationScopes ?? pairingDraft.scopes, adminMachine)}${withheldLead(invitationScopes, pairingDraft.machineLabel)}<p>One-time invitation ready. Check the machine, then add your name.</p>${fieldMarkup({ kind: "url", id: "pair-url", name: "url", label: "Machine's hub address", enter: "go", required: true, value: pairingDraft.hubUrl, attrs: { autofocus: focus("url"), placeholder: "https://studio.tailnet.ts.net" } })}${addressHelp(pairingDraft.pageOrigin, pairingDraft.addressHelpOpen)}${fieldMarkup({ kind: "identifier", id: "pair-label", name: "label", label: "Machine name", enter: "go", required: true, value: pairingDraft.machineLabel, attrs: { autofocus: focus("label"), placeholder: "Studio Mac" } })}`;
    const linkTechnical = relayVerified ? "" : technicalDetails("link", pairingDraft, detailRow("Cassy Cloud origin", pageOrigin), `<fieldset class="pair-scope-list"><legend>Scopes requested</legend>${scopeChecks(pairingDraft.scopes.filter((scope) => scope !== HUB_ADMIN_SCOPE), invitationScopes?.filter((scope) => scope !== HUB_ADMIN_SCOPE))}</fieldset>${widerLinkCommand(pageOrigin, invitationScopes)}`);
    const adminConsent = invitationScopes?.includes(HUB_ADMIN_SCOPE)
      ? `<fieldset class="pair-admin-consent"><legend>Hub administration</legend><label class="scope"><input type="checkbox" name="scope" value="${HUB_ADMIN_SCOPE}"${pairingDraft.scopes.includes(HUB_ADMIN_SCOPE) ? " checked" : ""}>${escapeHtml(hubAdminConsentLabel(adminMachine ?? ""))}<span class="scope-note">${escapeHtml(HUB_ADMIN_NOTE)} Scope: <span class="pair-identifier">${scopeLabel(HUB_ADMIN_SCOPE)}</span>.</span></label></fieldset>`
      : "";
    return `<dialog id="pair-dialog" aria-labelledby="pair-title">${cloudBrand()}<form id="pair-form"><h2 id="pair-title">${relay ? "Machine authorized" : "Pair a machine"}</h2>${machine}${fieldMarkup({ kind: "person", id: "pair-operator", name: "operator", label: "Your name", hint: "Shown on the machine.", enter: "go", required: true, value: pairingDraft.operatorLabel, attrs: { autofocus: focus("operator") } })}${fieldMarkup({ kind: "identifier", id: "pair-device", name: "device", label: "Name for this browser", enter: "go", required: true, value: pairingDraft.deviceLabel, attrs: { autofocus: focus("device") } })}${adminConsent}${linkTechnical}<details><summary>Browser signing key</summary><label><input type="checkbox" name="rotate-key"> Rotate the signing key when updating this installation</label><p>The existing key proves this is the same browser. If browser storage was lost, this creates a new installation; revoke the old device explicitly.</p></details>${pairStatusMarkup(pairingStatus)}<div class="dialog-actions" data-testid="dialog-actions"><button id="pair-cancel" type="button">Cancel</button><button type="submit" class="primary" ${pairingExchangeInFlight ? "disabled" : ""}>${pairingExchangeInFlight ? "Pairing…" : "Pair"}</button></div></form></dialog>`;
  }
  const relayAction = relayOrigin
    ? `<button id="pair-create" type="submit" class="primary" autofocus ${pairingCreateInFlight ? "disabled" : ""}>${pairingCreateInFlight ? "Creating…" : "Create pairing code"}</button>`
    : '<p class="pairing-disabled-reason">Page-initiated pairing is unavailable because this Cassy Cloud build has no reviewed relay origin.</p>';
  return `<dialog id="pair-dialog" aria-labelledby="pair-title">${cloudBrand()}<form id="pair-create-form" class="pair-flow" data-testid="pair-flow"><h2 id="pair-title">Pair a machine</h2>${capabilityLead(DEFAULT_PAIRING_SCOPES)}<p>Create a ten-minute code, then approve it on the machine you want to pair. Not your machine? Create the code anyway; you can send it to whoever runs it.</p>${fieldMarkup({ kind: "email", id: "pair-email", name: "email", label: "Email me the code too", optional: true, enter: "go", hint: "Handy when you approve it on the machine from another screen.", value: pairingDraft.email, attrs: { placeholder: "you@example.com" } })}${technicalDetails("create", pairingDraft, detailRow("Cassy Cloud origin", pageOrigin) + detailRow("Exact scopes", exactScopes(DEFAULT_PAIRING_SCOPES)))}${pairStatusMarkup(pairingStatus)}${state.repairCommand ? pairCommandMarkup(state.repairCommand) : ""}<p class="pair-alternative">Already have a link? Open the pairing URL that <code>cas hub pair</code> printed on the machine; it continues straight to confirmation.</p><div class="dialog-actions" data-testid="dialog-actions"><button id="pair-close" type="button"${relayOrigin && !pairingCreateInFlight ? "" : " autofocus"}>${pairingCreateInFlight ? "Cancel" : "Close"}</button>${relayAction}</div></form></dialog>`;
}


function scopeChecks(selectedScopes: readonly Scope[], grantedScopes: readonly Scope[] | undefined): string {
  return scopeChoices(grantedScopes, selectedScopes).map((choice) => `<label class="scope${choice.granted ? "" : " scope-denied"}"><input type="checkbox" name="scope" value="${choice.scope}" ${choice.checked ? "checked" : ""} ${choice.granted ? "" : "disabled"}>${choice.label}${choice.granted ? choice.note ? `<span class="scope-note">${escapeHtml(choice.note)}</span>` : "" : '<span class="scope-note">not granted by this invitation</span>'}</label>`).join("");
}

function withheldLead(grantedScopes: readonly Scope[] | undefined, machineLabel: string): string {
  const missing = ungrantedScopes(grantedScopes);
  if (!missing.length) return "";
  const machine = machineLabel.trim() || "the machine";
  const ask = missing.includes("message-send")
    ? `To send messages from this browser, ask whoever runs ${machine} for a link that can, then open it here.`
    : `For more, ask whoever runs ${machine} for a link that allows it, then open it here.`;
  return `<div class="pair-withheld"><p class="pair-lead" data-testid="pair-lead">This link does not let it: <strong class="pair-summary">${scopeSummary(missing).map(escapeHtml).join(" · ")}</strong></p><p class="scope-hint pair-withheld-ask">${escapeHtml(ask)}</p></div>`;
}

function widerLinkCommand(pageOrigin: string, grantedScopes: readonly Scope[] | undefined): string {
  if (!ungrantedScopes(grantedScopes).length) return "";
  const command = pairCommand(pageOrigin, PAIRING_SCOPES);
  return `<div class="pair-withheld-command"><p class="scope-hint" id="pair-withheld-hint">On the machine, this prints a link that can also send messages:</p><button id="pair-copy" type="button" data-pair-command="${escapeAttr(command)}" aria-describedby="pair-withheld-hint">Copy command</button><code>${escapeHtml(command).replaceAll(",", ",<wbr>")}</code></div>`;
}
