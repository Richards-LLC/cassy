export interface ShareTarget {
  share?: (data: { text: string }) => Promise<void>;
  clipboard?: { writeText: (text: string) => Promise<void> };
}

export type ShareOutcome = "shared" | "copied" | "cancelled" | "failed";

export async function sendPairingCode(target: ShareTarget, text: string): Promise<ShareOutcome> {
  if (typeof target.share === "function") {
    try {
      await target.share({ text });
      return "shared";
    } catch (error) {
      if ((error as { name?: string } | null)?.name === "AbortError") return "cancelled";
    }
  }
  try {
    if (!target.clipboard) return "failed";
    await target.clipboard.writeText(text);
    return "copied";
  } catch {
    return "failed";
  }
}

export function pairingShareText(userCode: string): string {
  return `Please approve my Cassy Commander pairing. On your machine, run: cas hub authorize ${userCode} (the code works for 10 minutes).`;
}
