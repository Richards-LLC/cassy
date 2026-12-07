/**
 * Commander pairing links (cas-b5c8). A verified operator device holding
 * pane:input asks its hub for a read-only pairing link, confirms it in a
 * dialog that names the origin and the scopes, and gets the link and its QR
 * back for the conversation. The hub is the guard: it mints only the
 * read-only scopes, only for that device, and audits the request. This module
 * is the DOM-free part.
 *
 * Wire: POST /v1/operator/pairings {origin, scopes} → {url, expires_at,
 * scopes, origin, qr:{size, modules}}.
 */

import { AuthenticationError, HubRequestError } from "./connection";
import { READ_ONLY_PAIRING_SCOPES } from "./pairing-scopes";

/** What /v1/machine lists once the hub can mint this link for an operator device. */
export const OPERATOR_PAIRING_CAPABILITY = "operator_pairing";

/** The link's lifetime on the hub (PAIRING_TTL_MINUTES), said in the dialog. */
export const PAIRING_LINK_MINUTES = 10;

export interface PairingQr {
  readonly size: number;
  /** size × size characters, row by row: "1" is a dark module. */
  readonly modules: string;
}

/** The link the hub minted, held in memory for the open conversation only. */
export interface PairingCard {
  readonly url: string;
  /** Epoch milliseconds. */
  readonly expiresAt: number;
  readonly origin: string;
  /** The machine that minted it. */
  readonly machine: string;
  readonly qr: PairingQr;
  /** Read at paint time: an expired link says so and offers a new one. */
  readonly expired: boolean;
}

export type OperatorPairingBody = Readonly<{ origin: string; scopes: readonly string[] }>;
export type OperatorPairingSend = (body: OperatorPairingBody) => Promise<Readonly<Record<string, unknown>> | undefined>;
export type OperatorPairingOutcome =
  | { readonly card: Omit<PairingCard, "expired"> }
  | { readonly error: string };

/** The address the other device opens Commander at, as the hub validates it. */
export function pairingOrigin(value: string): string {
  return value.trim().replace(/\/+$/, "");
}

/** What the dialog's confirm sends: exactly the read-only scopes it named. */
export function operatorPairingBody(origin: string): OperatorPairingBody {
  return { origin: pairingOrigin(origin), scopes: READ_ONLY_PAIRING_SCOPES };
}

function refusal(error: unknown): string {
  // A 403 arrives as AuthenticationError("scope-mismatch"): the pairing works
  // but was made without pane:input. Only a lost pairing re-pairs.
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

/** Send the confirmed request; the answer is the card, or the refusal in words. */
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

/** Whether the card's link has run out, with the clock injectable for tests. */
export function pairingExpired(card: Pick<PairingCard, "expiresAt">, now: number = Date.now()): boolean {
  return now >= card.expiresAt;
}

/** The QR as SVG path data: one rectangle per run of dark modules, no image or data URI. */
export function qrPath(qr: PairingQr): string {
  const rows: string[] = [];
  for (let y = 0; y < qr.size; y++) {
    const row = qr.modules.slice(y * qr.size, (y + 1) * qr.size);
    for (const run of row.matchAll(/1+/g)) rows.push(`M${run.index} ${y}h${run[0].length}v1h-${run[0].length}z`);
  }
  return rows.join("");
}
