export const JOURNEY_TIMEZONE = "UTC";
const instant = process.env.HUB_JOURNEY_NOW ?? "2026-09-30T12:00:00.000Z";
if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{3})?Z$/.test(instant) || !Number.isFinite(Date.parse(instant))) {
  throw new Error("HUB_JOURNEY_NOW must be an ISO UTC instant, e.g. 2026-09-30T00:30:00Z");
}
export const JOURNEY_NOW = Date.parse(instant);
let journeyClockStartedAt = performance.now();
let journeyClockRunning = false;

export function startJourneyClock(): number {
  journeyClockStartedAt = performance.now();
  journeyClockRunning = true;
  return JOURNEY_NOW;
}

export function stopJourneyClock(): void {
  journeyClockRunning = false;
}

export function journeyNow(): number {
  return journeyClockRunning ? JOURNEY_NOW + performance.now() - journeyClockStartedAt : JOURNEY_NOW;
}

export function journeyStamp(offsetMs = 0): string {
  return new Date(journeyNow() + offsetMs).toISOString();
}

export function journeyDay(daysAgo: number, hour = 12, minute = 0): string {
  const day = new Date(JOURNEY_NOW);
  day.setUTCDate(day.getUTCDate() - daysAgo);
  day.setUTCHours(hour, minute, 0, 0);
  return day.toISOString();
}
