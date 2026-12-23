import { namedReadings } from "./account-meters";
import type { SessionUsage } from "./types";

export interface ModelPick { id?: string; effort?: string; speed?: string }
export interface ModelOption { id: string; label: string; efforts: string[]; speeds: { id: string; label: string }[] }
export interface SessionModels {
  session: string;
  harness: string;
  current: { model?: string; effort?: string };
  pick_scope?: "session" | "default";
  groups: { label?: string; models: ModelOption[] }[];
  source?: string;
  read_at?: string;
  stale?: boolean;
}
/** One command the running supervisor's CLI can take, as its daemon listed it on Welcome. */
export interface CommandEntry { id: string; label: string; destructive: boolean; available: boolean; reason?: string; confirm?: string }

export function commandEntries(value: unknown): CommandEntry[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap(item => item && typeof item.id === "string" && typeof item.label === "string"
    ? [{ id: item.id, label: item.label, destructive: item.destructive === true, available: item.available === true, ...(typeof item.reason === "string" ? { reason: item.reason } : {}), ...(typeof item.confirm === "string" ? { confirm: item.confirm } : {}) }]
    : []);
}

const WINDOW_WORDS = (name: string): string => /week|7d|seven/i.test(name) ? "this week" : /^5h$|five|session/i.test(name) ? "per 5 hours" : name === "Context" ? "of context" : name.toLowerCase();

/** The header pill's words: the least share left, or a neutral "Usage" when no window has a reading. */
export function usagePillText(usage: SessionUsage | undefined, now = Date.now()): string {
  const known = namedReadings(usage?.windows ?? [], usage?.read_at, now).flatMap(({ name, reading }) => "left" in reading ? [{ name, left: reading.left }] : []);
  const least = known.sort((a, b) => a.left - b.left)[0];
  return least ? `${least.left}% left ${WINDOW_WORDS(least.name)}` : "Usage";
}

export type ControlView = "model" | "usage";
