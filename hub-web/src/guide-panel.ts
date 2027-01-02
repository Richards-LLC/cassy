import "./guide-panel.css";
import { AuthenticationError, HubRequestError } from "./connection";
import { fieldMarkup } from "./field";
import { bindForm, fieldFeedback } from "./form-submit";
import { changedFields, forSave, rowsAt, setAt, valueAt, type GuideDirectory, type GuideEntry, type GuideImportable, type GuideOnboard, type GuidePlan, type GuideProject, type GuideSave, type GuideScan, type GuideScope } from "./guide-model";
import { html, setHtml, type SafeHtml } from "./html";
import { bindModal, dismissModal, openModal } from "./modal";
import { FACTORY_OPERATE_CAPABILITY, FACTORY_OPERATE_SCOPE, canEnableFactoryOperate, scopeGrantCommand } from "./pairing-scopes";
import type { Scope } from "./types";

interface GuideMachine { id: string; label: string; scopes: readonly Scope[] }
export interface GuideHost {
  machines(): GuideMachine[];
  list(machineId: string, scope: GuideScope | undefined, signal: AbortSignal): Promise<GuideDirectory>;
  project(machineId: string, key: string, signal: AbortSignal): Promise<GuideEntry>;
  onboard(machineId: string, body: GuideOnboard, signal: AbortSignal): Promise<GuidePlan>;
  save(machineId: string, body: GuideSave): Promise<GuideEntry>;
  allowEditing(machineId: string): Promise<void>;
  copy(text: string): Promise<void>;
}

type MachineState =
  | { phase: "loading" }
  | { phase: "ready"; directory: GuideDirectory }
  | { phase: "setup" }
  | { phase: "failed"; text: string; retry: boolean };
type View =
  | { kind: "list" }
  | { kind: "import"; failure?: string }
  | { kind: "entry"; key: string; entry?: GuideEntry; failure?: string }
  | { kind: "edit"; machineId: string; key: string; plan: GuidePlan; draft: GuideProject; back: View; review?: GuidePlan; saving?: boolean };
type Editor = Extract<View, { kind: "edit" }>;
type Choices = readonly (readonly [string, string])[];

export const GUIDE_SETUP_COMMAND = "cas guide setup /path/to/hitchhikers_ps";
const SCOPES: Choices = [["internal", "Internal"], ["client", "Client"]];
const CLASSIFICATIONS: Choices = [["assigned", "Assigned"], ["candidate", "Candidate"], ["shared_dependency", "Shared dependency"], ["out_of_scope", "Out of scope"], ["legacy", "Legacy"]];
const PLATFORMS: Choices = [["web", "Web"], ["api", "API"], ["mobile_ios", "iOS"], ["mobile_android", "Android"], ["desktop", "Desktop"], ["worker", "Worker"], ["infra", "Infrastructure"], ["other", "Other"]];
const STRING_KINDS: Choices = [["url", "URL"], ["repo", "Repository"], ["identifier", "Identifier"], ["note", "Note"]];
const LINK_STATUSES: Choices = [["unverified", "Unverified"], ["verified", "Verified"], ["broken", "Broken"]];
const SCAN_KINDS: Choices = [...PLATFORMS, ["backend", "API"], ["package", "Package"]];
const VERIFIED: Choices = [["false", "Not verified"], ["true", "Verified"]];
const FIELD_NAMES: Record<string, string> = {
  slug: "Directory slug", cassy_project_id: "Cassy project", vaults: "Vault names", service_account: "Service account",
  infra: "Infrastructure", "ci_deploy.targets": "Deploy targets", "ci_deploy.rollback": "Rollback",
  name: "Name", scope: "Scope", repo: "GitHub repository", classification: "Guide classification", classification_reason: "Classification reason",
  primary_owner: "Primary owner", backup_owner: "Backup owner", slack_channel: "Slack channel", rehearsal_status: "Holiday rehearsal",
  env_files: "Env files", docs: "Documents", strings: "Copyable values", ci_deploy: "CI and deploy", procedures: "Procedures",
};
const BLANK_ROWS: Record<string, () => object> = {
  strings: () => ({ key: "", label: "", value: "", kind: "url" }),
  "ci_deploy.targets": () => ({ platform: "web", environment: "", method: "", verified: false }),
  procedures: () => ({ title: "", verified: false }),
  docs: () => ({ title: "", url: "", link_status: "unverified" }),
};

const named = (choices: Choices, value: string | null | undefined): string => choices.find(([key]) => key === value)?.[1] ?? value ?? "";
const counted = (count: number, noun: string): string => `${count} ${noun}${count === 1 ? "" : "s"}`;
const entryKey = (entry: GuideEntry): string => entry.project.cassy_project_id ?? entry.project.slug;
const isLink = (value: string): boolean => /^https?:\/\//.test(value);
const fieldId = (path: string): string => `guide-${path.replace(/[^a-z0-9]+/gi, "-")}`;
const hubCode = (error: unknown): string | undefined => error instanceof HubRequestError ? error.code : undefined;

function auditDate(day: string): string {
  const date = new Date(`${day}T12:00:00Z`);
  return Number.isFinite(date.getTime()) ? new Intl.DateTimeFormat("en-US", { timeZone: "UTC", month: "short", day: "numeric", year: "numeric" }).format(date) : day;
}

function machineState(error: unknown, machine: GuideMachine): MachineState {
  const code = hubCode(error);
  if (code === "not_configured") return { phase: "setup" };
  if (error instanceof AuthenticationError) return { phase: "failed", text: `${machine.label} does not accept this browser's pairing for the project directory. Re-pair it to read the directory.`, retry: false };
  if (error instanceof HubRequestError && error.status === 404) return { phase: "failed", text: `${machine.label} needs a Cassy update before it can serve the project directory.`, retry: false };
  if (error instanceof HubRequestError && error.status === 503) return { phase: "failed", text: `The Guide checkout on ${machine.label} can't be used${error.detail ? `: ${error.detail}` : ""}. Fix it on that machine, then try again.`, retry: true };
  return { phase: "failed", text: `Could not read the project directory on ${machine.label}.`, retry: true };
}

function copyButton(label: string, value: string): SafeHtml {
  return html`<button type="button" class="btn btn-quiet btn-sm guide-copy" data-copy="${value}">Copy<span class="sr-only"> ${label}</span></button>`;
}

/** A stored address with its copy button; only an http(s) address becomes a link. */
function itemLink(label: string, value: string): SafeHtml {
  return html`<span class="guide-item-link">${isLink(value) ? html`<a href="${value}" target="_blank" rel="noopener noreferrer">${value}</a>` : html`<span>${value}</span>`}${copyButton(label, value)}</span>`;
}

function fact(label: string, value: string | null | undefined, mono = false, copy = true): SafeHtml {
  if (!value) return html`<div class="guide-fact"><dt>${label}</dt><dd class="guide-unset">Not set</dd></div>`;
  const shown = isLink(value) ? html`<a href="${value}" target="_blank" rel="noopener noreferrer">${value}</a>` : mono ? html`<code>${value}</code>` : html`${value}`;
  return html`<div class="guide-fact"><dt>${label}</dt><dd>${shown}</dd>${copy && copyButton(label, value)}</div>`;
}

function section(title: string, count: number | undefined, body: SafeHtml): SafeHtml {
  return html`<section class="guide-section"><h4 class="guide-eyebrow">${title}${count === undefined ? "" : ` · ${count}`}</h4>${body}</section>`;
}

function driftMarkup(entry: GuideEntry, machine: GuideMachine): SafeHtml {
  if (entry.scan_error) return html`<p class="guide-quiet" data-testid="guide-drift-unchecked">Drift not checked on ${machine.label}: ${entry.scan_error}.</p>`;
  if (!entry.scan) return html`<p class="guide-quiet" data-testid="guide-drift-unchecked">Drift is checked once this entry is linked to its Cassy project.</p>`;
  if (!entry.drift?.length) return html`<p class="guide-quiet" data-testid="guide-drift-clear">No drift against the checkout on ${machine.label}.</p>`;
  return html`<section class="guide-drift" data-testid="guide-drift"><h4 class="guide-eyebrow">Drift · ${entry.drift.length}</h4><p>The checkout on ${machine.label} no longer matches this entry.</p><ul>${entry.drift.map(finding => html`<li><strong>${finding.subject}</strong><span>${finding.message}</span>${finding.evidence && !`${finding.subject} ${finding.message}`.includes(finding.evidence) && html`<code>${finding.evidence}</code>`}</li>`)}</ul></section>`;
}

function evidenceMarkup(scan: GuideScan | null | undefined, error: string | null | undefined, machine: GuideMachine, open: boolean): SafeHtml {
  if (error) return html`<p class="guide-quiet">The repository on ${machine.label} was not read: ${error}.</p>`;
  if (!scan) return html``;
  const missing = Object.entries(scan.env.missing);
  const lines = [
    scan.repo && html`<li>Repository <code>${scan.repo}</code></li>`,
    ...scan.workflows.map(flow => html`<li>Workflow <code>${flow.path}</code>${flow.name && html` · ${flow.name}`}</li>`),
    ...scan.targets.map(target => html`<li>${named(SCAN_KINDS, target.kind)} target${target.provider && html` on ${target.provider}`}${target.status === "uncertain" && ", not certain"}${target.evidence.map(path => html` · <code>${path}</code>`)}</li>`),
    ...scan.identifiers.map(found => html`<li>${found.label} <code>${found.value}</code> · <code>${found.source}</code></li>`),
    scan.env.files.length > 0 && html`<li>Env contract ${scan.env.files.map(path => html`<code>${path}</code> `)}· ${counted(scan.env.declared.length, "name")} declared${missing.length > 0 && html`, ${missing.length} referenced but missing: ${missing.map(([name]) => html`<code>${name}</code> `)}`}</li>`,
    ...scan.docs.map(path => html`<li>Runbook <code>${path}</code></li>`),
    ...scan.notes.map(note => html`<li>${note}</li>`),
  ].filter(Boolean);
  if (!lines.length) return html`<p class="guide-quiet">Nothing was detected in the repository on ${machine.label}.</p>`;
  return html`<details class="guide-evidence" data-testid="guide-evidence"${open ? html` open` : ""}><summary>Found in the repository on ${machine.label} · ${lines.length}</summary><p class="guide-quiet">What ${machine.label} read from the checkout. Check the fields below against it; only the fields are saved.</p><ul>${lines}</ul></details>`;
}

function entryMarkup(entry: GuideEntry): SafeHtml {
  const project = entry.project, ci = project.ci_deploy;
  const strings = project.strings ?? [], procedures = project.procedures ?? [], targets = ci?.targets ?? [], workflows = ci?.workflows ?? [];
  return html`${section("People", undefined, html`<dl class="guide-facts">${fact("Primary owner", project.primary_owner)}${fact("Backup owner", project.backup_owner)}${fact("Slack channel", project.slack_channel)}${fact("Holiday rehearsal", named(VERIFIED, String(project.rehearsal_status === "verified")), false, false)}</dl>`)}
    ${section("Copyable values", strings.length + (project.repo ? 1 : 0), html`<dl class="guide-facts">${fact("GitHub repository", project.repo, true)}${strings.map(row => fact(row.label, row.value, row.kind !== "note"))}</dl>`)}
    ${section("CI and deploy", undefined, html`<dl class="guide-facts">${fact("CI provider", ci?.ci_provider)}${fact("Last audited", ci?.last_audited && auditDate(ci.last_audited))}</dl>
      ${workflows.length > 0 && html`<p class="guide-sublabel">Workflows</p><ul class="guide-paths">${workflows.map(path => html`<li><code>${path}</code></li>`)}</ul>`}
      <p class="guide-sublabel">Deploy targets</p>${targets.length ? html`<ul class="guide-items">${targets.map(target => html`<li data-platform="${target.platform}"><strong>${named(PLATFORMS, target.platform)} · ${target.environment}</strong><span>${target.method} · ${named(VERIFIED, String(target.verified === true))}</span>${target.notes && html`<span>${target.notes}</span>`}${target.url && itemLink(`${named(PLATFORMS, target.platform)} ${target.environment} URL`, target.url)}</li>`)}</ul>` : html`<p class="guide-quiet">No deploy targets recorded.</p>`}
      <p class="guide-sublabel">Rollback</p>${ci?.rollback ? html`<p class="guide-prose">${ci.rollback}</p>` : html`<p class="guide-quiet">No rollback steps recorded.</p>`}`)}
    ${section("Procedures and runbooks", procedures.length + project.docs.length, procedures.length + project.docs.length ? html`<ul class="guide-items">${procedures.map(procedure => html`<li><strong>${procedure.title}</strong><span>${named(VERIFIED, String(procedure.verified === true))}${procedure.summary && html` · ${procedure.summary}`}</span>${(procedure.steps?.length ?? 0) > 0 && html`<ol>${procedure.steps!.map(step => html`<li>${step}</li>`)}</ol>`}${procedure.doc_url && itemLink(`${procedure.title} link`, procedure.doc_url)}</li>`)}${project.docs.map(doc => html`<li><strong>${doc.title}</strong><span>Link ${named(LINK_STATUSES, doc.link_status).toLowerCase()}</span>${itemLink(`${doc.title} link`, doc.url)}</li>`)}</ul>` : html`<p class="guide-quiet">No procedures or runbooks recorded.</p>`)}
    ${section("Vault conventions", undefined, html`<dl class="guide-facts">${fact("Dev vault", project.vaults.dev, true)}${fact("Prod vault", project.vaults.prod, true)}${fact("Service account", project.service_account, true)}${fact("Env files", project.env_files.join(", "), true)}</dl><p class="guide-quiet">Names only. The vault contract assigns them; the secrets stay in 1Password.</p>`)}
    ${section("Guide record", undefined, html`<dl class="guide-facts">${fact("Classification", named(CLASSIFICATIONS, project.classification), false, false)}${fact("Reason", project.classification_reason)}${fact("Directory slug", project.slug, true)}${fact("Cassy project", project.cassy_project_id, true)}</dl>`)}`;
}

function syncAction(plan: GuidePlan): Exclude<GuideOnboard["action"], "preview"> | undefined {
  if (plan.status !== "preview" || !plan.infra || !plan.evidence?.trim() || !plan.capabilities?.includes("apply") || !plan.capabilities.includes("sync")) return;
  if (plan.revision === null && plan.entry.state === "new") return "create_and_sync";
  if (plan.revision?.trim()) return { update_and_sync: { revision: plan.revision } };
}

function planMarkup(plan: GuidePlan, key: string, machine: GuideMachine, review: boolean): SafeHtml {
  const fields = (names: string[]) => names.map(name => FIELD_NAMES[name] ?? name).join(", ");
  const { project, state } = plan.entry;
  const unavailable = plan.status === "auth_required" ? "Sign in to Hitchhiker to share."
    : plan.status === "unsupported" ? "This version of Hitchhiker cannot sync projects."
    : plan.status === "sync_failed" ? "Check the Guide remote, then choose Review sync to retry."
    : !syncAction(plan) ? "Sync unavailable. Check the project again." : "";
  return html`<div class="guide-callout">
    <p><strong>${machine.label}</strong> · <code>${key}</code></p>
    ${review && html`<p>Sync will share the entire project record and its infrastructure snapshot through the Hitchhiker’s Guide. It includes vault names and leaves vaults and permissions unchanged.</p>`}
    ${!review && !unavailable && html`<p>Save locally to keep changes on this machine. Review before sharing.</p>`}
    ${unavailable && html`<p><strong>${unavailable}</strong> ${plan.status !== "sync_failed" && plan.recovery}</p>`}
  </div>
  <dl class="guide-facts">
    ${fact(review ? "Changes" : "Initial changes", state === "new" ? `New entry · ${project.slug}` : fields(plan.changed) || "No field changes", false, false)}
    ${review && fact("Owners", `${project.primary_owner} · backup ${project.backup_owner}`, false, false)}
    ${fact(review ? "Missing details" : "Initially missing", fields(plan.missing) || "None", false, false)}
    ${plan.infra && fact(plan.missing.includes("infra") ? "Proposed inventory" : "Saved inventory", plan.infra.services.map(service => `${service.vendor_name} · ${service.category}`).join(", ") || "No services detected", false, false)}
    ${plan.infra && fact("Inventory sources", plan.infra.sources.join(", ") || "None", true, false)}
    ${plan.vaults.map(vault => fact(vault.name, vault.state.replaceAll("_", " "), false, false))}
  </dl>`;
}

function reviewMarkup(view: Editor, plan: GuidePlan, machine: GuideMachine): SafeHtml {
  const project = plan.entry.project;
  const retry = view.plan.status === "sync_failed" && plan.changed.length === 0;
  return html`<div class="guide-view-head"><h3 class="guide-view-title" tabindex="-1" data-focus="title">Review ${project.name}</h3><span class="status-chip">${named(SCOPES, project.scope) || "Scope not set"}</span></div>
    ${planMarkup(plan, view.key, machine, true)}
    ${Boolean(plan.entry.drift?.length || plan.entry.scan_error) && driftMarkup(plan.entry, machine)}
    <details class="guide-evidence"><summary>Full project record</summary>${entryMarkup(plan.entry)}</details>
    <div class="dialog-actions"><button type="button" class="btn btn-secondary" data-act="revise">Back to edit</button><button type="button" class="btn btn-primary primary" data-act="sync">${plan.revision === null ? "Create and sync" : retry ? "Retry sync" : "Update and sync"}</button></div>`;
}

function formMarkup(view: Editor, machine: GuideMachine): SafeHtml {
  const { draft: project, plan } = view, entry = plan.entry;
  const text = (path: string, label: string, kind: "prose" | "person" | "identifier" | "url", options: { required?: boolean; optional?: boolean; hint?: string; lines?: number; as?: "lines" | "null" } = {}) => {
    const value = valueAt(project, path);
    return fieldMarkup({ kind, id: fieldId(path), name: path, label, enter: options.lines ? "enter" : "next", value: Array.isArray(value) ? value.join("\n") : typeof value === "string" ? value : "", required: options.required, optional: options.optional, hint: options.hint, lines: options.lines, attrs: options.as ? { "data-as": options.as } : undefined });
  };
  const pick = (path: string, label: string, options: Choices, as?: "bool" | "null") => fieldMarkup({ kind: "select", id: fieldId(path), name: path, label, options, value: String(valueAt(project, path) ?? (as === "bool" ? false : "")), attrs: as ? { "data-as": as } : undefined });
  const rows = (path: string, noun: string, title: (row: Record<string, unknown>) => unknown, fields: (at: string) => SafeHtml) => html`<div class="guide-rows" data-rows="${path}">${((valueAt(project, path) as Record<string, unknown>[] | undefined) ?? []).map((row, index) => {
    const legend = String(title(row) || `New ${noun}`);
    return html`<fieldset class="guide-row"><legend>${legend}</legend>${fields(`${path}[${index}]`)}<button type="button" class="btn btn-quiet btn-sm btn-destructive guide-row-remove" data-remove="${path}" data-index="${index}">Remove<span class="sr-only"> ${legend}</span></button></fieldset>`;
  })}<button type="button" class="btn btn-secondary btn-sm" data-add="${path}">Add ${noun}</button></div>`;
  return html`<form class="guide-form" data-testid="guide-form">
    ${planMarkup(plan, view.key, machine, false)}
    ${evidenceMarkup(entry.scan, entry.scan_error, machine, entry.state === "new")}
    <section class="guide-section"><h4 class="guide-eyebrow">Project</h4><div class="guide-fields">${text("name", "Name", "prose", { required: true })}${pick("scope", "Scope", [["", "Not set"], ...SCOPES], "null")}${text("repo", "GitHub repository", "identifier", { optional: true, hint: "Owner and name, such as Richards-LLC/cassy.", as: "null" })}${pick("classification", "Guide classification", CLASSIFICATIONS)}${text("classification_reason", "Classification reason", "prose")}</div></section>
    <section class="guide-section"><h4 class="guide-eyebrow">People</h4><div class="guide-fields">${text("primary_owner", "Primary owner", "person", { required: true })}${text("backup_owner", "Backup owner", "person", { required: true })}${text("slack_channel", "Slack channel", "identifier", { optional: true, as: "null" })}${pick("rehearsal_status", "Holiday rehearsal", [["unverified", "Not verified"], ["verified", "Verified"]])}</div></section>
    <section class="guide-section"><h4 class="guide-eyebrow">Copyable values</h4><p class="guide-quiet">URLs, bundle IDs and dashboard references people copy. Never a password, token or key.</p>${rows("strings", "value", row => row.label, at => html`<div class="guide-fields">${text(`${at}.label`, "Label", "prose", { required: true })}${pick(`${at}.kind`, "Kind", STRING_KINDS)}${text(`${at}.value`, "Value", "identifier", { required: true })}</div>`)}</section>
    <section class="guide-section"><h4 class="guide-eyebrow">CI and deploy</h4><div class="guide-fields">${text("ci_deploy.ci_provider", "CI provider", "prose", { optional: true, as: "null" })}${text("ci_deploy.last_audited", "Last audited", "identifier", { optional: true, hint: "A date as year-month-day, such as 2026-12-28.", as: "null" })}${text("ci_deploy.workflows", "Workflows", "identifier", { optional: true, lines: 3, hint: "One workflow path per line.", as: "lines" })}${text("ci_deploy.rollback", "Rollback", "prose", { optional: true, lines: 3, as: "null" })}</div>
      <p class="guide-sublabel">Deploy targets</p>${rows("ci_deploy.targets", "deploy target", row => row.environment ? `${named(PLATFORMS, String(row.platform))} · ${String(row.environment)}` : "", at => html`<div class="guide-fields">${pick(`${at}.platform`, "Platform", PLATFORMS)}${text(`${at}.environment`, "Environment", "identifier", { required: true, hint: "Such as production, staging, testflight or play-internal." })}${text(`${at}.method`, "Method", "prose", { required: true, hint: "Such as Vercel, EAS Submit or Fastlane." })}${text(`${at}.url`, "URL", "url", { optional: true, as: "null" })}${text(`${at}.notes`, "Notes", "prose", { optional: true, as: "null" })}${pick(`${at}.verified`, "Checked live", VERIFIED, "bool")}</div>`)}</section>
    <section class="guide-section"><h4 class="guide-eyebrow">Procedures</h4>${rows("procedures", "procedure", row => row.title, at => html`<div class="guide-fields">${text(`${at}.title`, "Title", "prose", { required: true })}${pick(`${at}.verified`, "Rehearsed", VERIFIED, "bool")}${text(`${at}.summary`, "Summary", "prose", { optional: true })}${text(`${at}.doc_url`, "Document link", "url", { optional: true, as: "null" })}${text(`${at}.steps`, "Steps", "prose", { optional: true, lines: 4, hint: "One step per line.", as: "lines" })}</div>`)}</section>
    <section class="guide-section"><h4 class="guide-eyebrow">Documents</h4>${rows("docs", "document", row => row.title, at => html`<div class="guide-fields">${text(`${at}.title`, "Title", "prose", { required: true })}${pick(`${at}.link_status`, "Link", LINK_STATUSES)}${text(`${at}.url`, "Link address", "url", { required: true })}</div>`)}</section>
    <section class="guide-section"><h4 class="guide-eyebrow">Vault conventions</h4><div class="guide-fields">${text("env_files", "Env files", "identifier", { lines: 2, hint: "One file per line. Names only.", as: "lines" })}</div><dl class="guide-facts">${fact("Dev vault", project.vaults.dev, true)}${fact("Prod vault", project.vaults.prod, true)}${fact("Service account", project.service_account, true)}${fact("Directory slug", project.slug, true)}</dl><p class="guide-quiet">The vault contract assigns these names from the slug, so they are not edited here.</p></section>
    <div class="dialog-actions"><button type="button" class="btn btn-quiet" data-act="cancel">Cancel</button><button type="submit" class="btn btn-secondary">Save locally</button>${(syncAction(plan) || plan.status === "sync_failed") && html`<button type="button" class="btn btn-primary primary" data-act="review">Review sync</button>`}</div>
  </form>`;
}

export class GuideSheet {
  private dialog?: HTMLDialogElement;
  private loads = new AbortController();
  private states = new Map<string, MachineState>();
  private machineId?: string;
  private scope: GuideScope | undefined;
  private query = "";
  private view: View = { kind: "list" };
  private dirty = false;

  constructor(private readonly host: GuideHost, private readonly doc: Document = document) {}

  open(): void {
    const dialog = this.ensureDialog();
    if (dialog.open) return;
    this.view = { kind: "list" }; this.scope = undefined; this.query = ""; this.dirty = false; this.states.clear();
    this.notice("");
    this.reload();
    openModal(dialog, { fallbackOpener: "#guide-toggle" });
  }

  private ensureDialog(): HTMLDialogElement {
    if (this.dialog?.isConnected) return this.dialog;
    const dialog = this.doc.createElement("dialog");
    dialog.className = "guide-sheet";
    dialog.setAttribute("aria-labelledby", "guide-title");
    setHtml(dialog, html`<header class="guide-heading"><div><h2 id="guide-title">Project directory</h2><p>Owners, copyable values, deploy paths and runbooks for each project, kept in the Hitchhiker's Guide.</p></div><button type="button" class="btn btn-quiet btn-icon btn-lg" data-act="close" aria-label="Close project directory" autofocus>×</button></header><p class="guide-notice" role="status" aria-label="Project directory notice"></p><div class="guide-body"></div>`);
    bindModal(dialog, { beforeDismiss: () => {
      if (this.view.kind !== "edit") return true;
      if (this.view.saving) return false;
      if (!this.dirty) return true;
      this.notice("Save or cancel your edits before closing.", true);
      return false;
    } });
    dialog.addEventListener("close", () => this.loads.abort());
    dialog.addEventListener("click", event => this.clicked(event));
    dialog.addEventListener("input", event => this.typed(event.target as HTMLElement));
    dialog.addEventListener("change", event => this.typed(event.target as HTMLElement));
    this.doc.body.append(dialog);
    return this.dialog = dialog;
  }

  private get body(): HTMLElement { return this.dialog!.querySelector<HTMLElement>(".guide-body")!; }
  private notice(text: string, problem = false): void {
    const notice = this.dialog!.querySelector<HTMLElement>(".guide-notice")!;
    notice.textContent = text;
    notice.classList.toggle("is-problem", problem);
  }

  private machine(): GuideMachine | undefined {
    const ready = this.host.machines().filter(machine => this.states.get(machine.id)?.phase === "ready");
    const machine = ready.find(item => item.id === this.machineId) ?? ready[0];
    this.machineId = machine?.id;
    return machine;
  }
  private directory(machine: GuideMachine): GuideDirectory { return (this.states.get(machine.id) as Extract<MachineState, { phase: "ready" }>).directory; }
  private canEdit(machine: GuideMachine): boolean { return machine.scopes.includes(FACTORY_OPERATE_SCOPE); }

  private reload(): void {
    this.loads.abort();
    const loads = this.loads = new AbortController();
    for (const machine of this.host.machines()) {
      if (!machine.scopes.includes("machine-read")) { this.states.set(machine.id, { phase: "failed", text: `Reading the project directory on ${machine.label} needs machine read access. Update that machine's pairing.`, retry: false }); continue; }
      if (this.states.get(machine.id)?.phase !== "ready") this.states.set(machine.id, { phase: "loading" });
      void this.host.list(machine.id, this.scope, loads.signal).then((directory): MachineState => ({ phase: "ready", directory }), error => machineState(error, machine)).then(state => {
        if (loads.signal.aborted) return;
        this.states.set(machine.id, state);
        if (this.view.kind === "list" || this.view.kind === "import") this.render();
      });
    }
    if (this.view.kind === "list" || this.view.kind === "import") this.render();
  }

  private render(focus?: string): void {
    const view = this.view, body = this.body, machine = this.machine();
    const held = focus ?? (body.contains(this.doc.activeElement) ? (this.doc.activeElement as HTMLElement).dataset.focus : undefined);
    this.dialog!.dataset.view = view.kind;
    if (view.kind === "list" || !machine) setHtml(body, this.listMarkup(machine));
    else if (view.kind === "import") setHtml(body, this.importMarkup(machine, view));
    else if (view.kind === "entry") setHtml(body, this.entryView(machine, view));
    else if (view.review) setHtml(body, reviewMarkup(view, view.review, machine));
    else {
      const entry = view.plan.entry;
      setHtml(body, html`<div class="guide-view-head"><h3 class="guide-view-title" tabindex="-1" data-focus="title">${entry.state === "new" ? "Import" : entry.state === "unlinked" ? "Link" : "Edit"} ${entry.project.name}</h3></div>${formMarkup(view, machine)}`);
      const form = body.querySelector<HTMLFormElement>("form")!;
      bindForm(form, () => { void this.save("local"); });
    }
    if (view.kind === "list" && machine) this.renderRows(machine);
    body.inert = false;
    if (focus) body.scrollTop = 0;
    if (held) this.marked("focus", held)?.focus();
  }

  private machineNote(machine: GuideMachine): SafeHtml {
    const state = this.states.get(machine.id);
    if (!state || state.phase === "ready") return html``;
    if (state.phase === "loading") return html`<p class="guide-quiet" role="status">Reading the project directory on ${machine.label}…</p>`;
    if (state.phase === "failed") return html`<div class="guide-callout" data-testid="guide-unavailable" data-machine="${machine.id}"><p>${state.text}</p>${state.retry && html`<button type="button" class="btn btn-secondary btn-sm" data-act="reload">Try again<span class="sr-only"> on ${machine.label}</span></button>`}</div>`;
    return html`<div class="guide-callout" data-testid="guide-setup" data-machine="${machine.id}"><p><strong>The project directory is not set up on ${machine.label}.</strong> It reads the Hitchhiker's Guide checkout on that machine. Run this on ${machine.label} with the path to that checkout, then check again:</p><div class="guide-command"><code>${GUIDE_SETUP_COMMAND}</code><button type="button" class="btn btn-secondary btn-sm guide-copy" data-copy="${GUIDE_SETUP_COMMAND}">Copy command<span class="sr-only"> for ${machine.label}</span></button><button type="button" class="btn btn-secondary btn-sm" data-act="reload">Check again<span class="sr-only"> on ${machine.label}</span></button></div></div>`;
  }

  private grantCallout(machine: GuideMachine): SafeHtml {
    if (this.canEdit(machine)) return html``;
    const lead = html`<strong>Read-only on ${machine.label}.</strong> Importing and editing need the ${FACTORY_OPERATE_CAPABILITY} permission.`;
    if (canEnableFactoryOperate(machine.scopes)) return html`<div class="guide-callout" id="guide-read-only" data-testid="guide-read-only"><p>${lead}</p><button type="button" class="btn btn-secondary btn-sm" data-act="allow" data-focus="allow">Allow editing on ${machine.label}</button></div>`;
    const command = scopeGrantCommand(this.doc.defaultView?.location.origin ?? "", machine.scopes, FACTORY_OPERATE_SCOPE);
    return html`<div class="guide-callout" id="guide-read-only" data-testid="guide-read-only"><p>${lead} Run this on ${machine.label}, then open the link it prints here:</p><div class="guide-command"><code>${command}</code><button type="button" class="btn btn-secondary btn-sm guide-copy" data-copy="${command}">Copy command<span class="sr-only"> for ${machine.label}</span></button></div></div>`;
  }

  private listMarkup(machine: GuideMachine | undefined): SafeHtml {
    const machines = this.host.machines();
    if (!machines.length) return html`<p class="guide-quiet">No machines are paired with this browser. Pair one to see its project directory.</p>`;
    const others = machines.filter(item => item.id !== machine?.id).map(item => this.machineNote(item));
    if (!machine) return html`${others}`;
    const ready = machines.filter(item => this.states.get(item.id)?.phase === "ready");
    const where = ready.length > 1
      ? fieldMarkup({ kind: "select", id: "guide-machine", name: "guide-machine", label: "Machine", options: ready.map(item => [item.id, item.label] as const), value: machine.id, fieldClass: "guide-machine" })
      : html`<p class="guide-quiet guide-where">On ${machine.label}</p>`;
    const chip = (value: string, label: string) => html`<button type="button" class="conversation-filter" aria-pressed="${String((this.scope ?? "all") === value)}" data-scope="${value}" data-focus="scope:${value}">${label}</button>`;
    return html`<div class="guide-toolbar">${fieldMarkup({ kind: "search", id: "guide-search", name: "guide-search", label: "Find a project", enter: "search", value: this.query, hideLabel: true, fieldClass: "guide-search", attrs: { placeholder: "Find a project", "data-focus": "search" } })}<div class="guide-filters" role="group" aria-label="Scope">${chip("all", "All")}${SCOPES.map(([value, label]) => chip(value, label))}</div><button type="button" class="btn btn-primary" data-act="import" data-focus="import"${this.canEdit(machine) ? "" : html` disabled aria-describedby="guide-read-only"`}>Import a project</button></div>
      ${where}<p class="guide-count" role="status"></p><ul class="guide-projects" data-testid="guide-projects"></ul>${this.grantCallout(machine)}${others}`;
  }

  private renderRows(machine: GuideMachine): void {
    const { projects, importable } = this.directory(machine);
    const words = this.query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const shown = projects.filter(({ project }) => {
      const text = [project.name, project.slug, project.repo, project.primary_owner, project.backup_owner, project.cassy_project_id].join(" ").toLowerCase();
      return words.every(word => text.includes(word));
    });
    const scoped = this.scope ? `${named(SCOPES, this.scope).toLowerCase()} ` : "";
    const waiting = importable.filter(row => row.slug === null).length;
    const count = this.body.querySelector<HTMLElement>(".guide-count")!;
    count.textContent = !projects.length ? (this.scope ? `No ${scoped}projects in the directory.` : `No projects in the directory yet.${waiting ? ` Import one of the ${counted(waiting, "project")} Cassy knows on ${machine.label}.` : ""}`)
      : shown.length === projects.length ? counted(projects.length, `${scoped}project`)
      : `${shown.length} of ${counted(projects.length, `${scoped}project`)} match`;
    setHtml(this.body.querySelector(".guide-projects")!, html`${shown.map(entry => {
      const { project } = entry;
      return html`<li><button type="button" class="guide-project" data-open="${entryKey(entry)}" data-focus="open:${entryKey(entry)}"><span class="guide-project-name">${project.name}</span>${project.scope ? html`<span class="status-chip">${named(SCOPES, project.scope)}</span>` : html`<span class="guide-project-note">Scope not set</span>`}${entry.state === "unlinked" && html`<span class="guide-project-note">Not linked to Cassy</span>`}<span class="guide-project-meta">${project.primary_owner} · backup ${project.backup_owner}</span>${project.repo && html`<code class="guide-project-meta">${project.repo}</code>`}</button></li>`;
    })}`);
  }

  private importMarkup(machine: GuideMachine, view: Extract<View, { kind: "import" }>): SafeHtml {
    const rows = this.directory(machine).importable;
    const row = (item: GuideImportable) => html`<li><button type="button" class="guide-project" data-preview="${item.project_key}" data-focus="preview:${item.project_key}"><span class="guide-project-name">${item.name}</span><span class="guide-project-note">${item.slug === null ? "Not in the directory yet" : `In the directory as ${item.slug}, not linked yet`}</span><code class="guide-project-meta">${item.project_key}</code></button></li>`;
    return html`<div class="guide-view-head"><button type="button" class="btn btn-quiet btn-sm" data-act="back" data-focus="back">All projects</button><h3 class="guide-view-title" tabindex="-1" data-focus="title">Import a project</h3></div>
      <p class="guide-quiet">Projects Cassy has registered on ${machine.label}. Choosing one reads its repository; nothing is saved until you review it.</p>
      ${view.failure && html`<p class="guide-quiet is-problem" role="alert">${view.failure}</p>`}
      ${rows.length ? html`<ul class="guide-projects" data-testid="guide-importable">${rows.map(row)}</ul>` : html`<p class="guide-quiet">Every project Cassy has registered on ${machine.label} is already in the directory.</p>`}`;
  }

  /** The key a save names, when this machine has the project registered: a linked entry was scanned (or its scan failed) there; an unlinked one matches an importable row. */
  private editKey(machine: GuideMachine, entry: GuideEntry): string | undefined {
    if (entry.state === "unlinked") return this.directory(machine).importable.find(row => row.slug === entry.project.slug)?.project_key;
    return entry.scan || entry.scan_error ? entry.project.cassy_project_id ?? undefined : undefined;
  }

  private entryView(machine: GuideMachine, view: Extract<View, { kind: "entry" }>): SafeHtml {
    const entry = view.entry;
    const back = html`<button type="button" class="btn btn-quiet btn-sm" data-act="back" data-focus="back">All projects</button>`;
    if (!entry) return html`<div class="guide-view-head">${back}<h3 class="guide-view-title" tabindex="-1" data-focus="title">${view.failure ? "Project not shown" : "Reading the project…"}</h3></div>${view.failure && html`<div class="guide-callout"><p>${view.failure}</p><button type="button" class="btn btn-secondary btn-sm" data-act="refresh" data-focus="refresh">Try again</button></div>`}`;
    const project = entry.project, registered = this.editKey(machine, entry) !== undefined, allowed = registered && this.canEdit(machine);
    const edit = html`<button type="button" class="btn btn-primary btn-sm" data-act="edit" data-focus="edit"${allowed ? "" : html` disabled aria-describedby="${registered ? "guide-read-only" : "guide-unregistered"}"`}>${entry.state === "unlinked" ? "Link and edit" : "Edit"}</button>`;
    return html`<div class="guide-view-head">${back}<h3 class="guide-view-title" tabindex="-1" data-focus="title">${project.name}</h3>${project.scope ? html`<span class="status-chip">${named(SCOPES, project.scope)}</span>` : html`<span class="guide-project-note">Scope not set</span>`}<span class="guide-view-actions"><button type="button" class="btn btn-secondary btn-sm" data-act="refresh" data-focus="refresh">Check again</button>${edit}</span></div>
      ${view.failure && html`<p class="guide-quiet is-problem" role="alert">${view.failure}</p>`}
      ${registered ? driftMarkup(entry, machine) : html`<p class="guide-quiet" id="guide-unregistered" data-testid="guide-unregistered">${entry.state === "linked" ? `${project.name} has no checkout registered with Cassy on ${machine.label}, so drift is not checked and it can't be edited from here.` : `Cassy has no registered project for this entry on ${machine.label}, so it can't be linked or edited from here.`}</p>`}
      ${registered && this.grantCallout(machine)}
      ${entryMarkup(entry)}`;
  }

  private clicked(event: Event): void {
    const target = event.target as Element;
    const button = target.closest<HTMLButtonElement>("button");
    if (!button || button.disabled || (this.view.kind === "edit" && this.view.saving)) return;
    const machine = this.machine();
    const { act, copy, open, preview, scope, add, remove } = button.dataset;
    if (act === "close") dismissModal(this.dialog!);
    else if (act === "reload") this.reload();
    else if (copy !== undefined) void this.host.copy(copy).then(() => { button.firstChild!.textContent = "Copied"; }, () => { button.firstChild!.textContent = "Copy failed · retry"; });
    else if (!machine) return;
    else if (scope) { this.scope = scope === "all" ? undefined : scope as GuideScope; this.reload(); }
    else if (act === "allow") void this.allow(machine);
    else if (act === "import") { this.view = { kind: "import" }; this.render("title"); }
    else if (act === "back") this.backToList();
    else if (open) void this.openEntry(machine, open);
    else if (preview) void this.beginEdit(machine, preview);
    else if (act === "refresh" && this.view.kind === "entry") void this.openEntry(machine, this.view.key, this.view.entry);
    else if (act === "edit" && this.view.kind === "entry" && this.view.entry) void this.beginEdit(machine, this.editKey(machine, this.view.entry));
    else if (act === "review" || act === "sync") void this.save(act);
    else if (act === "revise" && this.view.kind === "edit") { this.view.review = undefined; this.render("title"); }
    else if (act === "cancel" && this.view.kind === "edit") { this.dirty = false; this.notice(""); this.view = this.view.back; this.render("title"); }
    else if (add && this.view.kind === "edit") { const rows = rowsAt(this.view.draft, add); rows.push(BLANK_ROWS[add]!()); this.dirty = true; this.render(); this.marked("rows", add)?.querySelector<HTMLElement>(`:scope > fieldset:nth-of-type(${rows.length}) .field-control`)?.focus(); }
    else if (remove && this.view.kind === "edit") { rowsAt(this.view.draft, remove).splice(Number(button.dataset.index), 1); this.dirty = true; this.render(); this.marked("add", remove)?.focus(); }
  }

  private marked(name: string, value: string): HTMLElement | undefined {
    return [...this.body.querySelectorAll<HTMLElement>(`[data-${name}]`)].find(node => node.dataset[name] === value);
  }

  private typed(control: HTMLElement): void {
    if (control instanceof HTMLSelectElement && control.id === "guide-machine") { this.machineId = control.value; this.render("search"); return; }
    if (control instanceof HTMLInputElement && control.id === "guide-search") { this.query = control.value; const machine = this.machine(); if (machine) this.renderRows(machine); return; }
    if (this.view.kind !== "edit" || !(control instanceof HTMLInputElement || control instanceof HTMLSelectElement || control instanceof HTMLTextAreaElement) || !control.name) return;
    const as = control.dataset.as, raw = control.value.trim();
    setAt(this.view.draft, control.name, as === "lines" ? control.value.split("\n").map(line => line.trim()).filter(Boolean) : as === "bool" ? raw === "true" : as === "null" ? raw || null : raw);
    this.dirty = true;
  }

  private backToList(): void {
    const from = this.view.kind === "entry" ? `open:${this.view.key}` : "import";
    this.view = { kind: "list" };
    this.notice("");
    this.render(from);
  }

  private async allow(machine: GuideMachine): Promise<void> {
    this.notice(`Allowing editing on ${machine.label}…`);
    try {
      await this.host.allowEditing(machine.id);
      this.notice(`Editing is allowed on ${machine.label}.`);
      this.render(this.view.kind === "entry" ? "edit" : "import");
    } catch (error) {
      this.notice(error instanceof Error ? error.message : `Could not allow editing on ${machine.label}.`, true);
    }
  }

  private readFailure(error: unknown, machine: GuideMachine): string {
    const code = hubCode(error);
    if (code === "unknown_project") return `The directory on ${machine.label} no longer has this project.`;
    if (code === "untrusted_root") return `Cassy can't vouch for this project's checkout on ${machine.label}, so it was not read.`;
    if (error instanceof HubRequestError && error.detail && error.status < 500) return `${machine.label} refused: ${error.detail}`;
    return `Could not read this project on ${machine.label}.`;
  }

  private async openEntry(machine: GuideMachine, key: string, shown?: GuideEntry): Promise<void> {
    if (this.view.kind === "entry") this.notice("");
    const view: View = this.view = { kind: "entry", key, entry: shown };
    this.render(shown ? undefined : "title");
    try {
      view.entry = await this.host.project(machine.id, key, this.loads.signal);
      view.failure = undefined;
    } catch (error) {
      if (this.loads.signal.aborted) return;
      view.failure = this.readFailure(error, machine);
    }
    if (this.view === view) this.render();
  }

  private async beginEdit(machine: GuideMachine, key?: string): Promise<void> {
    const from = this.view;
    if ((from.kind !== "import" && from.kind !== "entry") || !key || !this.canEdit(machine)) return;
    from.failure = undefined;
    this.notice(`Reading the repository on ${machine.label}…`);
    try {
      const plan = await this.host.onboard(machine.id, { project_key: key, action: "preview" }, this.loads.signal);
      if (this.view !== from) return;
      this.notice("");
      this.dirty = plan.entry.state !== "linked";
      this.view = { kind: "edit", machineId: machine.id, key, plan, draft: structuredClone(plan.entry.project), back: from };
      this.render("title");
    } catch (error) {
      if (this.loads.signal.aborted || this.view !== from) return;
      this.notice("");
      from.failure = this.readFailure(error, machine);
      this.render(from.kind === "import" ? `preview:${key}` : "edit");
    }
  }

  /** The control a hub field path names; a line of a list field resolves to its textarea. */
  private control(path: string): { control: HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement; line?: number } | undefined {
    const controls = this.body.querySelector<HTMLFormElement>("form")?.elements;
    const exact = controls?.namedItem(path);
    if (exact instanceof HTMLElement) return { control: exact as HTMLInputElement };
    const line = /^(.*)\[(\d+)\]$/.exec(path);
    const parent = line && controls?.namedItem(line[1]!);
    return parent instanceof HTMLTextAreaElement ? { control: parent, line: Number(line![2]) } : undefined;
  }

  /** Marks what the form declares and nothing else checks: `bindForm` turns the browser's check off and the hub accepts a blank name, owner or title. */
  private unmet(): number {
    const unmet: [HTMLInputElement | HTMLTextAreaElement, string][] = [];
    for (const control of this.body.querySelector<HTMLFormElement>("form")?.elements ?? []) {
      if (!(control instanceof HTMLInputElement || control instanceof HTMLTextAreaElement)) continue;
      const value = control.value.trim(), label = control.labels?.[0]?.firstChild?.textContent?.trim() || "This field";
      if (control.required && !value) unmet.push([control, `${label} is required.`]);
      else if (control.type === "url" && value && !isLink(value)) unmet.push([control, `${label} must start with http:// or https://.`]);
    }
    // Shown last to first, so focus lands on the first field that needs a look.
    for (const [control, problem] of unmet.reverse()) fieldFeedback(control).show(problem);
    return unmet.length;
  }

  private async save(operation: "local" | "review" | "sync"): Promise<void> {
    const view = this.view, machine = this.machine();
    if (view.kind !== "edit" || view.saving || Boolean(view.review) !== (operation === "sync")) return;
    if (!machine || machine.id !== view.machineId || !this.canEdit(machine)) {
      this.notice("Your editing connection is unavailable. Your edits are still here.", true);
      return;
    }
    const unmet = this.unmet();
    if (unmet) { this.notice(`Not saved. ${counted(unmet, "field")} ${unmet === 1 ? "needs" : "need"} another look.`, true); return; }
    view.saving = true;
    this.body.inert = true;
    this.notice(operation === "review" ? "Checking changes…" : operation === "sync" ? "Saving and checking sync…" : "Saving locally…");
    const project_key = view.key;
    try {
      let saved: GuideEntry;
      if (operation === "review") {
        const plan = await this.host.onboard(machine.id, { project_key, action: "preview", project: forSave(view.draft) }, this.loads.signal);
        if (!syncAction(plan)) {
          this.notice(`Sharing unavailable. ${plan.recovery ?? "Check this project again."} Your edits are still here.`, true);
          return;
        }
        // Editing a link changes the observations in the proposed review, even on the same checkout.
        const editedLinks = changedFields(view.plan.entry.project, view.draft).some(key => key === "docs" || key === "procedures");
        if (plan.entry.revision !== view.plan.entry.revision || plan.revision !== view.plan.revision || (!editedLinks && plan.evidence !== view.plan.evidence)) {
          await this.stale(view, machine);
          return;
        }
        view.review = plan;
        this.notice("");
        this.render("title");
        return;
      }
      if (view.review) {
        const action = syncAction(view.review);
        if (!action) return;
        const result = await this.host.onboard(machine.id, { project_key, action, project: view.review.entry.project, evidence: view.review.evidence }, this.loads.signal);
        if (result.status !== "synced") {
          view.review = undefined;
          if (result.status === "sync_failed" || result.status === "local_only") {
            view.plan = result;
            view.back = { kind: "entry", key: entryKey(result.entry), entry: result.entry };
            this.reload();
            this.notice(`Saved locally on ${machine.label}. ${result.status === "sync_failed" ? "Sync failed." : "Sharing was not confirmed."}`, true);
          } else this.notice(`Sync unconfirmed. ${result.recovery ?? "Check the entry before retrying."}`, true);
          this.render("title");
          return;
        }
        saved = result.entry;
        this.notice(`${saved.project.name} synced. Hitchhiker verified the shared entry.`);
      } else {
        saved = await this.host.save(machine.id, { project_key, base_revision: view.plan.entry.revision, project: forSave(view.draft) });
        this.notice(`${saved.project.name} saved locally on ${machine.label}. Nothing shared.`);
      }
      this.dirty = false;
      this.reload();
      void this.openEntry(machine, entryKey(saved), saved);
      this.render("title");
    } catch (error) {
      if (view.review) { view.review = undefined; this.render("title"); }
      this.body.inert = false;
      await this.refused(view, machine, error);
    } finally {
      this.body.inert = false;
      view.saving = false;
    }
  }

  private async stale(view: Editor, machine: GuideMachine): Promise<void> {
    let fresh: GuidePlan;
    try { fresh = await this.host.onboard(machine.id, { project_key: view.key, action: "preview" }, this.loads.signal); }
    catch { this.notice(`Not saved. This entry changed on ${machine.label} and the current copy could not be read. Your edits are still here.`, true); return; }
    const before = view.plan.entry.project;
    const theirs = changedFields(before, fresh.entry.project), mine = changedFields(before, view.draft);
    const draft = view.draft as unknown as Record<string, unknown>, current = fresh.entry.project as unknown as Record<string, unknown>;
    for (const key of theirs) if (!mine.includes(key)) draft[key] = current[key];
    const both = theirs.filter(key => mine.includes(key)).map(key => FIELD_NAMES[key] ?? key);
    view.plan = fresh;
    this.render("title");
    this.notice(`Not saved. The entry or checkout changed on ${machine.label}. ${both.length ? `You both changed ${both.join(", ")}. Saving replaces the value on ${machine.label} with your edit.` : "Your edits are still here."} Review the changes again.`, true);
  }

  private async refused(view: Editor, machine: GuideMachine, error: unknown): Promise<void> {
    const code = hubCode(error), body = error instanceof HubRequestError ? error.body : undefined;
    if (code === "stale") return this.stale(view, machine);
    if (code === "secret" && typeof body?.field === "string") {
      const found = this.control(body.field), what = typeof body.what === "string" ? body.what : "a credential";
      if (!found) {
        this.notice("Not saved. Check the repository and Guide record for a possible credential. Your edits are still here.", true);
        return;
      }
      if (found.line !== undefined) (valueAt(view.draft, found.control.name) as string[]).splice(found.line, 1);
      else setAt(view.draft, body.field, found.control.dataset.as === "null" ? null : "");
      found.control.value = found.line === undefined ? "" : (valueAt(view.draft, found.control.name) as string[]).join("\n");
      fieldFeedback(found.control).show(`Cleared: that looked like ${what}. The directory holds names and references only; keep the secret in 1Password.`);
      this.notice(`Not saved. One value looked like ${what} and was cleared.`, true);
      return;
    }
    if (code === "invalid" && Array.isArray(body?.issues)) {
      const issues = body.issues as { field: string; problem: string }[], unplaced: string[] = [];
      for (const issue of [...issues].reverse()) {
        const found = this.control(issue.field);
        if (found) fieldFeedback(found.control).show(issue.problem);
        else unplaced.push(`${issue.field}: ${issue.problem}`);
      }
      this.notice(`Not saved. ${counted(issues.length, "field")} ${issues.length === 1 ? "needs" : "need"} another look.${unplaced.length ? ` ${unplaced.join("; ")}.` : ""}`, true);
      return;
    }
    if (error instanceof AuthenticationError) {
      this.notice(error.kind === "scope-mismatch" ? `Not saved. This pairing is read-only on ${machine.label}: editing needs the ${FACTORY_OPERATE_CAPABILITY} permission.` : `Not saved. ${machine.label} does not accept this browser's pairing.`, true);
      return;
    }
    const reason = typeof body?.reason === "string" ? body.reason : undefined;
    if (error instanceof HubRequestError && error.status < 500) {
      this.notice(`Not saved. ${machine.label} refused${reason ?? error.detail ? `: ${reason ?? error.detail}` : " the change"}.`, true);
      return;
    }
    this.notice(`Could not confirm the save on ${machine.label}${reason ? `: ${reason}` : ""}. Your edits are still here; check the entry before saving again.`, true);
  }
}
