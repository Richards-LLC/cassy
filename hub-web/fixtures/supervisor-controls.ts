import { ControlsPanel } from "../src/supervisor-controls";
import { usagePillText, type SessionModels } from "../src/supervisor-control-model";
import type { SessionUsage } from "../src/types";
import { PHONE_MEDIA_QUERY } from "../src/viewport";

const HOUR = 3_600_000;
const efforts = ["low", "medium", "high", "xhigh"];
const at = (offset: number) => new Date(Date.now() + offset).toISOString();

const CODEX_MODELS: SessionModels = {
  session: "fixture", harness: "codex", current: { model: "gpt-6-sol", effort: "high" }, pick_scope: "session",
  groups: [{ models: [
    { id: "gpt-6-sol", label: "GPT-6-Sol", efforts, speeds: [{ id: "standard", label: "Standard" }, { id: "priority", label: "Fast" }] },
    { id: "gpt-6-luna", label: "GPT-6-Luna", efforts: efforts.slice(0, 3), speeds: [{ id: "standard", label: "Standard" }] },
    { id: "gpt-6-terra", label: "GPT-6-Terra", efforts: efforts.slice(0, 2), speeds: [{ id: "standard", label: "Standard" }] },
  ] }],
  source: "Codex's model list", read_at: at(-HOUR), stale: false,
};

const AGY_USAGE: SessionUsage = {
  source: "Antigravity's account reading", read_at: at(-HOUR),
  windows: [
    { name: "Gemini models 5h", used_percent: 3, resets_at: at(2 * HOUR) },
    { name: "Gemini models weekly", used_percent: 14, resets_at: at(96 * HOUR) },
    { name: "Claude models 5h", used_percent: 22, resets_at: at(2 * HOUR) },
    { name: "Claude models weekly", used_percent: 61, resets_at: at(96 * HOUR) },
  ],
};

/** The two states that open the header's controls: the Codex model picker and the four-window Antigravity usage card. */
export const CONTROLS_FIXTURES = {
  "supervisor-controls-model": { header: { harness: "codex", model: "gpt-6-sol", effort: "high" }, usage: undefined as SessionUsage | undefined, view: "model" },
  "supervisor-controls-usage": { header: { harness: "agy", model: "gemini-4-hydrogen", effort: "medium" }, usage: AGY_USAGE as SessionUsage | undefined, view: "usage" },
} as const;

export type ControlsFixtureName = keyof typeof CONTROLS_FIXTURES;
export const isControlsFixture = (name: string): name is ControlsFixtureName => Object.hasOwn(CONTROLS_FIXTURES, name);

export function controlsFixtureHeader(name: ControlsFixtureName) {
  const fixture = CONTROLS_FIXTURES[name];
  return { ...fixture.header, controls: { model: true, usage: true, usageText: usagePillText(fixture.usage) } };
}

/** The production panel over the fixture header, opened under the control that opens it. */
export function openControlsFixture(name: ControlsFixtureName): ControlsPanel {
  const fixture = CONTROLS_FIXTURES[name];
  const panel = new ControlsPanel({
    harness: () => fixture.header.harness,
    models: async () => CODEX_MODELS,
    usage: () => fixture.usage,
    unavailable: () => undefined,
    sheet: () => window.matchMedia(PHONE_MEDIA_QUERY).matches,
    pick: () => {}, readFromHarness: () => undefined, refreshUsage: () => {},
  });
  panel.show(fixture.view);
  return panel;
}
