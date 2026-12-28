import { LAUNCH_SCOPE } from "./pairing-scopes";
import type { Scope } from "./types";

export class SessionLaunchGrantError extends Error {
  constructor(readonly status: number, message: string) { super(message); }
}

export function canLaunch(machine: { scopes: readonly Scope[] } | undefined): boolean {
  return machine?.scopes.includes(LAUNCH_SCOPE) === true;
}
