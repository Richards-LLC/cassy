import { AuthenticationError, HubRequestError } from "./connection";
import { READ_ONLY_PAIRING_SCOPES } from "./pairing-scopes";

export const OPERATOR_PAIRING_CAPABILITY = "operator_pairing";

export const PAIRING_LINK_MINUTES = 10;

export interface PairingQr {
  readonly size: number;
  readonly modules: string;
}

export interface PairingCard {
  readonly url: string;
  readonly expiresAt: number;
  readonly origin: string;
  readonly machine: string;
  readonly qr: PairingQr;
  readonly expired: boolean;
}

export type OperatorPairingBody = Readonly<{ origin: string; scopes: readonly string[] }>;
export type OperatorPairingSend = (body: OperatorPairingBody) => Promise<Readonly<Record<string, unknown>> | undefined>;
export type OperatorPairingOutcome =
  | { readonly card: Omit<PairingCard, "expired"> }
  | { readonly error: string };

export function pairingOrigin(value: string): string {
  return value.trim().replace(/\/+$/, "");
}

export function operatorPairingBody(origin: string): OperatorPairingBody {
  return { origin: pairingOrigin(origin), scopes: READ_ONLY_PAIRING_SCOPES };
}

function refusal(error: unknown): string {
  if (error instanceof AuthenticationError) {
    return error.kind === "scope-mismatch"
      ? "this pairing lacks the pane:input permission. Pair this browser again with it."
      : "the pairing is no longer accepted. Pair the machine again.";
  }
  if (!(error instanceof HubRequestError)) return "the machine could not be reached. Check its connection and try again.";
  if (error.status === 403) return "this pairing lacks the pane:input permission. Pair this browser again with it.";
  if (error.status === 401) return "the pairing is no longer accepted. Pair the machine again.";
  if (error.detail?.trim()) return error.detail.trim();
  return error.status >= 500 ? "the machine returned an error. Try again." : "the machine refused the request.";
}

function qrOf(value: unknown): PairingQr | undefined {
  const { size, modules } = (value ?? {}) as Partial<PairingQr>;
  return Number.isInteger(size) && size! > 0 && typeof modules === "string" && modules.length === size! * size! ? { size: size!, modules } : undefined;
}

export async function requestOperatorPairing(origin: string, machine: string, send: OperatorPairingSend): Promise<OperatorPairingOutcome> {
  try {
    const answer = await send(operatorPairingBody(origin));
    const url = answer?.url, expiresAt = Date.parse(String(answer?.expires_at)), qr = qrOf(answer?.qr);
    if (typeof url !== "string" || !Number.isFinite(expiresAt) || !qr) return { error: "Could not create the link: the machine answered without one. Try again." };
    return { card: { url, expiresAt, origin: typeof answer?.origin === "string" ? answer.origin : pairingOrigin(origin), machine, qr } };
  } catch (error) {
    return { error: `Could not create the link: ${refusal(error)}` };
  }
}

export function pairingExpired(card: Pick<PairingCard, "expiresAt">, now: number = Date.now()): boolean {
  return now >= card.expiresAt;
}

export function qrPath(qr: PairingQr): string {
  const rows: string[] = [];
  for (let y = 0; y < qr.size; y++) {
    const row = qr.modules.slice(y * qr.size, (y + 1) * qr.size);
    for (const run of row.matchAll(/1+/g)) rows.push(`M${run.index} ${y}h${run[0].length}v1h-${run[0].length}z`);
  }
  return rows.join("");
}
