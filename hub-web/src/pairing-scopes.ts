import type { PendingPairing } from "./pending-pairing";
import type { Scope } from "./types";

export const PAIRING_SCOPES: Scope[] = ["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt"];

export const LAUNCH_SCOPE: Scope = "session-launch";

export const FACTORY_OPERATE_SCOPE: Scope = "factory-operate";
export const FACTORY_MANAGE_SCOPE: Scope = "factory-manage";

export const HUB_ADMIN_SCOPE: Scope = "hub-admin";

export const HUB_ADMIN_CONSENT = "See and revoke this machine's other browser installations";
export const HUB_ADMIN_NOTE = "Also lets this browser take control of a session from another device.";

const OPTIONAL_INVITATION_SCOPES: readonly Scope[] = [LAUNCH_SCOPE, FACTORY_OPERATE_SCOPE, FACTORY_MANAGE_SCOPE, HUB_ADMIN_SCOPE];

const EXPLICIT_CONSENT_SCOPES: readonly Scope[] = [HUB_ADMIN_SCOPE];

const KNOWN_INVITATION_SCOPES: readonly Scope[] = [...PAIRING_SCOPES, ...OPTIONAL_INVITATION_SCOPES];

export const READ_ONLY_PAIRING_SCOPES: Scope[] = ["machine-read", "session-read", "pane-read"];

export function scopeLabel(scope: Scope): string {
  return scope.replaceAll("-", ":");
}

export function parseGrantedScopes(value: string | null | undefined): Scope[] | undefined {
  if (!value) return undefined;
  const parsed = value.split(",").map((part) => part.trim().replaceAll(":", "-") as Scope);
  if (!parsed.length || new Set(parsed).size !== parsed.length) return undefined;
  if (parsed.some((scope) => !KNOWN_INVITATION_SCOPES.includes(scope))) return undefined;
  return parsed;
}

export function preselectedScopes(pending: PendingPairing | null | undefined): Scope[] {
  if (pending?.kind !== "invitation") return [...PAIRING_SCOPES];
  return pending.scopes ? pending.scopes.filter((scope) => !EXPLICIT_CONSENT_SCOPES.includes(scope)) : [...READ_ONLY_PAIRING_SCOPES];
}

export const READ_CAPABILITY = "See its sessions and raw output";
export const CONTROL_CAPABILITY = "Type, send messages and interrupt";
const CONTROL_SCOPES: readonly Scope[] = ["pane-input", "message-send", "pane-interrupt"];

export function canEnableSessionLaunch(scopes: readonly Scope[]): boolean {
  return CONTROL_SCOPES.every((scope) => scopes.includes(scope));
}

export function canEnableFactoryOperate(scopes: readonly Scope[]): boolean {
  return CONTROL_SCOPES.every((scope) => scopes.includes(scope));
}

export const FACTORY_OPERATE_CAPABILITY = "Manage workers and tasks";
export const FACTORY_MANAGE_CAPABILITY = "Stop and restart workers and sessions";

const SCOPE_CAPABILITY: Readonly<Record<Scope, string>> = {
  "machine-read": "See this machine",
  "session-read": "See its sessions",
  "pane-read": "Read raw output",
  "pane-input": "Type into its sessions",
  "message-send": "Send messages to supervisors",
  "pane-interrupt": "Interrupt supervisors",
  "session-launch": "Start new sessions",
  "factory-operate": FACTORY_OPERATE_CAPABILITY,
  "factory-manage": FACTORY_MANAGE_CAPABILITY,
  "hub-admin": HUB_ADMIN_CONSENT,
};

export function scopeSummary(scopes: readonly Scope[]): string[] {
  const granted = new Set(scopes);
  const summary: string[] = [];
  const group = (members: readonly Scope[], whole: string): void => {
    const present = members.filter((scope) => granted.has(scope));
    if (present.length === members.length) summary.push(whole);
    else for (const scope of present) summary.push(SCOPE_CAPABILITY[scope]);
  };
  group(READ_ONLY_PAIRING_SCOPES, READ_CAPABILITY);
  group(CONTROL_SCOPES, CONTROL_CAPABILITY);
  for (const scope of scopes) {
    if (!READ_ONLY_PAIRING_SCOPES.includes(scope) && !CONTROL_SCOPES.includes(scope)) summary.push(SCOPE_CAPABILITY[scope] ?? `Also ${scopeLabel(scope)}`);
  }
  return summary;
}

export interface ScopeChoice {
  scope: Scope;
  label: string;
  granted: boolean;
  checked: boolean;
  note?: string;
}

export function scopeChoices(granted: readonly Scope[] | undefined, selected: readonly Scope[]): ScopeChoice[] {
  const offered = [...PAIRING_SCOPES, ...OPTIONAL_INVITATION_SCOPES.filter((scope) => granted?.includes(scope))];
  return offered.map((scope) => {
    const allowed = !granted || granted.includes(scope);
    return { scope, label: scopeLabel(scope), granted: allowed, checked: allowed && selected.includes(scope), ...(scope === HUB_ADMIN_SCOPE ? { note: HUB_ADMIN_CONSENT } : {}) };
  });
}

export function ungrantedScopes(granted: readonly Scope[] | undefined): Scope[] {
  if (!granted) return [];
  return PAIRING_SCOPES.filter((scope) => !granted.includes(scope));
}

export function pairCommand(controllerOrigin: string, scopes: readonly Scope[]): string {
  return `cas hub pair --origin ${controllerOrigin} --scopes ${scopes.map(scopeLabel).join(",")}`;
}

export function launchGrantCommand(controllerOrigin: string, current: readonly Scope[]): string {
  return scopeGrantCommand(controllerOrigin, current, LAUNCH_SCOPE);
}

export function scopeGrantCommand(controllerOrigin: string, current: readonly Scope[], scope: Scope): string {
  return pairCommand(controllerOrigin, [...current.filter((held) => held !== scope), scope]);
}

export function launchDropped(previous: readonly Scope[] | undefined, next: readonly Scope[]): boolean {
  return previous?.includes(LAUNCH_SCOPE) === true && !next.includes(LAUNCH_SCOPE);
}

export function repairStatus(label: string, scopes: readonly Scope[]): string {
  const plain = `Re-pairing ${label}: create a new code and approve it on that machine. Its saved access here is replaced when the new credential is installed.`;
  if (!scopes.includes(LAUNCH_SCOPE)) return plain;
  return `Re-pairing ${label}: a new code replaces its saved access here, and starting sessions will need to be allowed again afterwards. To keep it, run this on ${label} and open the link it prints instead:`;
}

export function repairCommand(scopes: readonly Scope[], controllerOrigin: string): string | undefined {
  return scopes.includes(LAUNCH_SCOPE) ? launchGrantCommand(controllerOrigin, scopes) : undefined;
}

export function launchDroppedNotice(label: string): { headline: string; detail: string } {
  return {
    headline: "Starting sessions needs allowing again",
    detail: `Re-pairing ${label} with a code didn't include starting sessions. Open New session to allow it again.`,
  };
}
