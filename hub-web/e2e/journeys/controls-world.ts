import type { SessionModels } from "../../src/supervisor-control-model";
import type { SessionUsage } from "../../src/types";
import { journeyStamp } from "./clock";

const HOUR = 3_600_000;
const HARNESS_NAME: Record<string, string> = { claude: "Claude Code", codex: "Codex", grok: "Grok", agy: "Antigravity", opencode: "OpenCode" };
const COMMANDS = [["model", "Model"], ["usage", "Usage"], ["compact", "Compact"], ["mcp", "Reload Cassy"], ["clear", "Clear"], ["rewind", "Rewind"], ["finish", "Finish"], ["standby", "Standby"], ["exit", "Exit"], ["shell", "Shell"]] as const;
const ALL: readonly string[] = COMMANDS.map(([id]) => id);
const OFFERED: Record<string, readonly string[]> = {
  claude: ALL,
  codex: ALL.filter(id => id !== "shell" && id !== "rewind"),
  grok: ALL,
  agy: ALL.filter(id => id !== "shell"),
  opencode: ALL.filter(id => id !== "clear"),
};

export function commandList(harness: string | undefined) {
  const offered = OFFERED[harness ?? ""] ?? [];
  return COMMANDS.map(([id, label]) => ({
    id, label,
    destructive: ["clear", "rewind", "exit", "finish", "standby"].includes(id) || (harness !== "claude" && id === "mcp"),
    available: offered.includes(id),
    ...(offered.includes(id) ? {} : { reason: `${label} is not available for ${HARNESS_NAME[harness ?? ""] ?? "this harness"}.` }),
  }));
}

export const REJECTED_MODEL = "gpt-6-luna";
export const UNLOADED_MODEL = "bench/unloaded-model";

const efforts = ["low", "medium", "high"];
const MODELS: Record<string, Omit<SessionModels, "session">> = {
  claude: {
    harness: "claude", current: { model: "claude-opus-5-5", effort: "high" }, pick_scope: "default",
    groups: [{ label: "Claude Code", models: [
      { id: "claude-opus-5-5", label: "Opus 5.5", efforts: [...efforts, "xhigh"], speeds: [] },
      { id: "claude-sonnet-5-5", label: "Sonnet 5.5", efforts, speeds: [] },
    ] }],
  },
  codex: {
    harness: "codex", current: { model: "gpt-6-sol", effort: "high" }, pick_scope: "session",
    groups: [{ models: [
      { id: "gpt-6-sol", label: "GPT-6-Sol", efforts: [...efforts, "xhigh"], speeds: [{ id: "standard", label: "Standard" }, { id: "priority", label: "Fast" }] },
      { id: REJECTED_MODEL, label: "GPT-6-Luna", efforts, speeds: [{ id: "standard", label: "Standard" }] },
    ] }],
  },
  grok: {
    harness: "grok", current: { model: "grok-5" }, pick_scope: "default",
    groups: [{ models: [{ id: "grok-5", label: "Grok 5", efforts: [], speeds: [] }, { id: "grok-5-fast", label: "Grok 5 Fast", efforts: [], speeds: [] }] }],
  },
  opencode: {
    harness: "opencode", current: { model: "studio/qwen4-35b" }, pick_scope: "session",
    groups: [{ models: ["studio/qwen4-35b", UNLOADED_MODEL, "bench/org/gemma-4-27b"].map(id => ({ id, label: id, efforts: [], speeds: [] })) }],
  },
  agy: {
    harness: "agy", current: { model: "gemini-4-hydrogen-medium", effort: "medium" }, pick_scope: "default",
    groups: [{ models: [
      { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen", efforts, speeds: [] },
      { id: "gemini-4-helium", label: "Gemini 4 Helium", efforts: ["low", "medium"], speeds: [] },
    ] }],
  },
};

export function modelCatalog(session: string, harness: string | undefined): SessionModels | undefined {
  const catalog = MODELS[harness ?? ""];
  return catalog && { session, ...catalog, source: "the harness's model list", read_at: journeyStamp(-HOUR), stale: false };
}

export function currentModel(harness: string): { model?: string; effort?: string } {
  return MODELS[harness]?.current ?? {};
}

export function sessionUsage(harness: string): SessionUsage | undefined {
  const reset = (days: number) => journeyStamp(days * 24 * HOUR);
  const readAt = journeyStamp(-HOUR);
  switch (harness) {
    case "claude": return { source: "Cassy's account reading (home gateway)", read_at: readAt, windows: [{ name: "5h", used_percent: 31, resets_at: reset(0.1) }, { name: "weekly", used_percent: 47, resets_at: reset(3) }] };
    case "codex": return { source: "Cassy's account reading (home gateway)", read_at: readAt, windows: [{ name: "5h", used_percent: 2, resets_at: reset(0.1) }, { name: "weekly", used_percent: 12, resets_at: reset(5) }] };
    case "grok": return { source: "Grok's usage panel", read_at: readAt, windows: [{ name: "Weekly limit (X Premium+)", used_percent: 0, resets_at: reset(7) }] };
    case "agy": return { source: "Antigravity's account reading", read_at: readAt, windows: [{ name: "Gemini models 5h", used_percent: 3, resets_at: reset(0.1) }, { name: "Gemini models weekly", used_percent: 14, resets_at: reset(4) }, { name: "Claude models 5h", used_percent: 22, resets_at: reset(0.1) }, { name: "Claude models weekly", used_percent: 61, resets_at: reset(4) }] };
    default: return undefined;
  }
}

export function modelReceipt(harness: string | undefined, pick: { id?: string; effort?: string; speed?: string }): { phase: "observed" | "rejected"; detail: string } {
  if (pick.id === REJECTED_MODEL) return { phase: "rejected", detail: `Model '${pick.id}' is unavailable for this account.` };
  if (pick.id === UNLOADED_MODEL) return { phase: "rejected", detail: `OpenCode kept its model: ${pick.id} is no longer loaded.` };
  if (harness === "opencode") return { phase: "observed", detail: `OpenCode switched this session to ${pick.id}.` };
  const named = [pick.id, pick.effort, pick.speed].filter(Boolean).join(" ");
  return { phase: "observed", detail: `Model changed to ${named}${harness === "codex" ? " for this session only" : ""}` };
}
