import { parseGrantedScopes } from "./pairing-scopes";
import type { Scope } from "./types";

export interface PairingPrefill {
  suggestedHubUrl?: string;
  suggestedMachineLabel?: string;
}

export interface PairingFragment extends PairingPrefill {
  token: string;
  hubId: string;
  scopes?: readonly Scope[];
}

const MAX_PREFILL_LENGTH = 256;

function singleParam(params: URLSearchParams, name: string): string | undefined {
  const values = params.getAll(name);
  if (values.length !== 1) return undefined;
  const value = values[0].trim();
  return value && value.length <= MAX_PREFILL_LENGTH ? value : undefined;
}

function prefillOrigin(value: string | undefined): string | undefined {
  if (!value) return undefined;
  try {
    const url = new URL(value);
    if ((url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password) return undefined;
    return url.origin;
  } catch {
    return undefined;
  }
}

export function readPairingPrefill(params: URLSearchParams): PairingPrefill {
  const suggestedHubUrl = prefillOrigin(singleParam(params, "hub_url"));
  const suggestedMachineLabel = singleParam(params, "machine");
  return {
    ...(suggestedHubUrl ? { suggestedHubUrl } : {}),
    ...(suggestedMachineLabel ? { suggestedMachineLabel } : {}),
  };
}

const BASE64URL_32_BYTES = /^[A-Za-z0-9_-]{43}$/;

const FRAGMENT_EVENTS = ["hashchange", "pageshow", "focus", "visibilitychange"] as const;

export interface FragmentWatchTarget {
  readonly location: Location;
  readonly history: History;
  addEventListener(type: string, listener: () => void): void;
  removeEventListener(type: string, listener: () => void): void;
}

interface LegacyPairingStore<T extends PairingFragment> {
  saveLegacy(token: string, hubId: string, scopes?: readonly Scope[], prefill?: PairingPrefill): T;
}

export type PairingFragmentOutcome<T extends PairingFragment> =
  | { readonly kind: "none" }
  | { readonly kind: "invalid" }
  | { readonly kind: "fragment"; readonly fragment: T };

export function readPairingFragment<T extends PairingFragment>(location: Location, history: History, store: LegacyPairingStore<T>): PairingFragmentOutcome<T>;
export function readPairingFragment(location: Location, history: History): PairingFragmentOutcome<PairingFragment>;
export function readPairingFragment<T extends PairingFragment>(location: Location, history: History, store?: LegacyPairingStore<T>): PairingFragmentOutcome<T> | PairingFragmentOutcome<PairingFragment> {
  const params = new URLSearchParams(location.hash.startsWith("#") ? location.hash.slice(1) : "");
  if (!params.has("pair")) return { kind: "none" };
  try {
    const token = params.get("pair");
    const hubId = params.get("hub");
    if (params.getAll("pair").length !== 1 || params.getAll("hub").length !== 1 || !token || !hubId || !BASE64URL_32_BYTES.test(token) || hubId.length > 128) return { kind: "invalid" };
    const scopes: readonly Scope[] | undefined = params.getAll("scopes").length === 1 ? parseGrantedScopes(params.get("scopes")) : undefined;
    const prefill = readPairingPrefill(params);
    const fragment = store?.saveLegacy(token, hubId, scopes, prefill) ?? { token, hubId, ...(scopes ? { scopes } : {}), ...prefill };
    return { kind: "fragment", fragment } as PairingFragmentOutcome<T>;
  } finally {
    history.replaceState(null, "", `${location.pathname}${location.search}`);
  }
}

export function consumePairingFragment<T extends PairingFragment>(location: Location, history: History, store: LegacyPairingStore<T>): T | null;
export function consumePairingFragment(location: Location, history: History): PairingFragment | null;
export function consumePairingFragment<T extends PairingFragment>(location: Location, history: History, store?: LegacyPairingStore<T>): T | PairingFragment | null {
  const outcome = store ? readPairingFragment(location, history, store) : readPairingFragment(location, history);
  return outcome.kind === "fragment" ? outcome.fragment : null;
}

export function watchPairingFragment<T extends PairingFragment>(
  target: FragmentWatchTarget,
  store: LegacyPairingStore<T>,
  onFragment: (fragment: T) => void,
  onInvalid?: () => void,
): () => void {
  const check = (): void => {
    const outcome = readPairingFragment(target.location, target.history, store);
    if (outcome.kind === "fragment") onFragment(outcome.fragment);
    else if (outcome.kind === "invalid") onInvalid?.();
  };
  for (const event of FRAGMENT_EVENTS) target.addEventListener(event, check);
  return () => {
    for (const event of FRAGMENT_EVENTS) target.removeEventListener(event, check);
  };
}
