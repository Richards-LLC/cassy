export interface Refusal {
  readonly reason: string;
  readonly next: string;
  readonly action?: "take-control" | "await-session";
}

const RULES: ReadonlyArray<readonly [RegExp, Refusal]> = [
  [/^Not sent: lost connection to /, {
    reason: "The session didn't come back while it waited.",
    next: "Retry once the session is live again.",
    action: "await-session",
  }],
  [/in_reply_to|not a supervisor turn|belongs to factory session/i, {
    reason: "The question it answered is no longer open.",
    next: "Edit it and send it as a new message.",
  }],
  [/message_send_required|paired without supervisor messages/i, {
    reason: "This device was paired without permission to send messages.",
    next: "Re-pair this device with Send messages to supervisors, then retry.",
  }],
  [/authenticat|credential|revoked|pair/i, {
    reason: "This device's pairing is no longer accepted.",
    next: "Re-pair this device, then retry.",
  }],
  [/forbidden|authori[sz]ation|permission|not allowed|denied|lease|observ|control/i, {
    reason: "This device isn't the one in control of the session.",
    next: "Take control, then retry.",
    action: "take-control",
  }],
  [/expired/i, {
    reason: "This device's pairing is no longer accepted.",
    next: "Re-pair this device, then retry.",
  }],
  [/upstream_unavailable|reconnect|disconnect|closed|timed? ?out|unreachable|offline/i, {
    reason: "The connection to the machine dropped.",
    next: "Retry once the session is live again.",
    action: "await-session",
  }],
  [/enqueue failed|queue/i, {
    reason: "The supervisor's machine couldn't take the message.",
    next: "Retry in a moment.",
  }],
];

const UNKNOWN: Refusal = {
  reason: "The hub didn't accept it.",
  next: "Retry; if it keeps happening, re-pair this device.",
};

const PAIRING_REFUSED = /^Not sent: (.+) needs pairing again\.$/;

export function refusal(detail: string | undefined): Refusal {
  const text = detail ?? "";
  const pairing = PAIRING_REFUSED.exec(text);
  if (pairing) return { reason: `${pairing[1]} needs pairing again.`, next: `Re-pair ${pairing[1]}, then retry.` };
  return RULES.find(([pattern]) => pattern.test(text))?.[1] ?? UNKNOWN;
}

export const REFUSED_SEE_ABOVE = "Not sent — see the message above.";

export function refusalSentence(detail: string | undefined): string {
  const { reason, next } = refusal(detail);
  return `Not sent. ${reason} ${next}`;
}
