import { LAUNCH_SCOPE } from "./pairing-scopes";
import type { Scope } from "./types";

/** Preserve the refusal status so a 403 can offer a control invitation. */
export class SessionLaunchGrantError extends Error {
  constructor(readonly status: number, message: string) { super(message); }
}

export function canLaunch(machine: { scopes: readonly Scope[] } | undefined): boolean {
  return machine?.scopes.includes(LAUNCH_SCOPE) === true;
}
