import type { PairingPrefill } from "./fragment";
import type { Scope } from "./types";
import { PAIRING_SCOPES } from "./pairing-scopes";
import { browserLabel } from "./browser-label";

export type PairingStep = "create" | "code" | "authorized" | "link";

export interface PairingDraft {
  hubUrl: string;
  pageOrigin: string;
  machineLabel: string;
  addressHelpOpen: boolean;
  technicalOpen: PairingStep | undefined;
  deviceLabel: string;
  operatorLabel: string;
  scopes: Scope[];
  email: string;
}

export function createPairingDraft(controllerOrigin: string, scopes?: readonly Scope[], prefill: PairingPrefill = {}): PairingDraft {
  return {
    hubUrl: prefill.suggestedHubUrl ?? "",
    pageOrigin: controllerOrigin,
    machineLabel: prefill.suggestedMachineLabel ?? "",
    addressHelpOpen: false,
    technicalOpen: undefined,
    deviceLabel: browserLabel(globalThis.navigator?.userAgent ?? ""),
    operatorLabel: "",
    scopes: scopes ? [...scopes] : [...PAIRING_SCOPES],
    email: "",
  };
}

export function updatePairingDraft(
  current: PairingDraft,
  entries: Iterable<readonly [string, unknown]>,
  captureScopes = false,
): PairingDraft {
  const next = { ...current, scopes: [...current.scopes] };
  const scopes: Scope[] = [];
  let sawEntry = false;
  for (const [name, value] of entries) {
    if (typeof value !== "string") continue;
    sawEntry = true;
    if (name === "url") next.hubUrl = value;
    else if (name === "label") next.machineLabel = value;
    else if (name === "device") next.deviceLabel = value;
    else if (name === "operator") next.operatorLabel = value;
    else if (name === "scope") scopes.push(value as Scope);
  }
  if (captureScopes && sawEntry) next.scopes = scopes;
  return next;
}
