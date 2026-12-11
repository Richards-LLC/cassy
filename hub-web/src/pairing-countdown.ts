/** m:ss, from milliseconds left. */
export function countdownLabel(remainingMs: number): string {
  const seconds = Math.max(0, Math.floor(remainingMs / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

/**
 * The time left to show, from one clock: never more than was last shown for
 * the same request, so the countdown only goes down (journey F31).
 */
export function nextCountdown(expiresAt: string, now: number, lastShownMs: number | undefined): number {
  const remaining = Math.max(0, Date.parse(expiresAt) - now);
  return lastShownMs === undefined ? remaining : Math.min(remaining, lastShownMs);
}
