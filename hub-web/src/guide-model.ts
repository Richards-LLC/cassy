export type GuideScope = "internal" | "client";
interface GuideDoc { title: string; url: string; link_status: "verified" | "broken" | "unverified" }
interface GuideString { key: string; label: string; value: string; kind: "url" | "repo" | "identifier" | "note" }
interface GuideTarget { platform: string; environment: string; method: string; url?: string | null; notes?: string | null; verified?: boolean }
interface GuideCiDeploy { ci_provider?: string | null; workflows?: string[]; targets?: GuideTarget[]; rollback?: string | null; last_audited?: string | null }
interface GuideProcedure { title: string; summary?: string; doc_url?: string | null; steps?: string[]; verified?: boolean }
export interface GuideProject {
  slug: string; name: string; repo: string | null;
  classification: "assigned" | "candidate" | "shared_dependency" | "out_of_scope" | "legacy"; classification_reason: string;
  scope?: GuideScope | null; cassy_project_id?: string | null;
  primary_owner: string; backup_owner: string; slack_channel: string | null;
  vaults: { dev: string; prod: string }; service_account: string; env_files: string[];
  docs: GuideDoc[]; rehearsal_status: "verified" | "unverified";
  strings?: GuideString[]; ci_deploy?: GuideCiDeploy | null; procedures?: GuideProcedure[];
}
interface GuideFinding { kind: string; subject: string; message: string; evidence: string | null }
export interface GuideScan {
  repo: string | null;
  workflows: { path: string; name: string | null; triggers: string[] }[];
  targets: { kind: string; provider: string | null; status: "detected" | "uncertain"; evidence: string[] }[];
  identifiers: { label: string; value: string; source: string }[];
  env: { files: string[]; declared: string[]; referenced: number; missing: Record<string, string> };
  docs: string[]; notes: string[];
}
export interface GuideEntry {
  revision: string | null; state: "linked" | "unlinked" | "new"; project: GuideProject;
  scan?: GuideScan | null; scan_error?: string | null; drift?: GuideFinding[];
}
export interface GuideImportable { project_key: string; name: string; slug: string | null }
export interface GuideDirectory { projects: GuideEntry[]; importable: GuideImportable[] }
export interface GuideSave { project_key: string; base_revision: string | null; project: GuideProject }

export type GuideOnboard = { project_key: string } & (
  | { action: "preview"; project?: GuideProject }
  | { action: "create_and_sync" | { update_and_sync: { revision: string } }; project: GuideProject; evidence: string }
);
export interface GuidePlan {
  entry: GuideEntry;
  /** Sharing precondition, independent of entry.revision (local save). */
  revision: string | null;
  evidence: string;
  capabilities: string[];
  infra: { sources: string[]; services: { vendor_name: string; category: string }[] } | null;
  changed: string[];
  missing: string[];
  vaults: { name: string; state: string }[];
  status: "preview" | "unsupported" | "auth_required" | "local_only" | "sync_failed" | "synced";
  recovery: string | null;
}

type Step = string | number;
type Node = Record<Step, unknown>;

/** `ci_deploy.targets[1].url`, the notation the hub names a rejected field in. */
function steps(path: string): Step[] {
  return path.split(/[.[\]]+/).filter(Boolean).map(step => /^\d+$/.test(step) ? Number(step) : step);
}

export function valueAt(project: GuideProject, path: string): unknown {
  let node: unknown = project;
  for (const step of steps(path)) node = (node as Node | null | undefined)?.[step];
  return node;
}

export function setAt(project: GuideProject, path: string, value: unknown): void {
  const [last, ...parents] = steps(path).reverse();
  let node = project as unknown as Node;
  for (const step of parents.reverse()) node = (node[step] ??= {}) as Node;
  node[last!] = value;
}

export function rowsAt(project: GuideProject, path: string): unknown[] {
  const rows = valueAt(project, path);
  if (Array.isArray(rows)) return rows;
  const made: unknown[] = [];
  setAt(project, path, made);
  return made;
}

/** A value the operator did not key gets one from its label, unique in the project. */
export function forSave(draft: GuideProject): GuideProject {
  const project = structuredClone(draft);
  const taken = new Set((project.strings ?? []).map(row => row.key).filter(Boolean));
  for (const row of project.strings ?? []) {
    if (row.key) continue;
    const base = row.label.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "") || "value";
    let key = base;
    for (let n = 2; taken.has(key); n++) key = `${base}_${n}`;
    taken.add(row.key = key);
  }
  const ci = project.ci_deploy;
  if (ci && !ci.ci_provider && !ci.rollback && !ci.last_audited && !ci.workflows?.length && !ci.targets?.length) project.ci_deploy = null;
  return project;
}

/** The top-level fields whose value on the machine differs between two reads. */
export function changedFields(before: GuideProject, after: GuideProject): string[] {
  const keys = new Set([...Object.keys(before), ...Object.keys(after)]);
  return [...keys].filter(key => JSON.stringify((before as unknown as Node)[key] ?? null) !== JSON.stringify((after as unknown as Node)[key] ?? null));
}
