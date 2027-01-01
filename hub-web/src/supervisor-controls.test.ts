// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { ControlsPanel, effortPick, modelPick, scopeSentence, speedPick } from "./supervisor-controls";
import { usagePillText, type ModelOption, type SessionModels } from "./supervisor-control-model";

const option = (id: string, efforts: string[] = [], speeds: string[] = []): ModelOption => ({ id, label: id.toUpperCase(), efforts, speeds: speeds.map(speed => ({ id: speed, label: speed })) });
const catalog = (harness: string, current: SessionModels["current"], models: ModelOption[], pick_scope?: SessionModels["pick_scope"]): SessionModels =>
  ({ session: "s", harness, current, pick_scope, groups: [{ models }] });

describe("what a tap sends, per harness", () => {
  it("sends Claude's model or effort alone, Codex's id with its effort and speed, and carries agy's effort", () => {
    const claude = catalog("claude", { model: "opus", effort: "high" }, [option("opus", ["low", "high"]), option("sonnet", ["low"])]);
    expect(modelPick(claude, claude.groups[0]!.models[1]!)).toEqual({ id: "sonnet" });
    expect(effortPick(claude, "low")).toEqual({ effort: "low" });
    const codex = catalog("codex", { model: "gpt-6-sol", effort: "high" }, [option("gpt-6-sol", ["medium", "high"], ["standard", "priority"])], "session");
    expect(effortPick(codex, "medium")).toEqual({ id: "gpt-6-sol", effort: "medium" });
    expect(speedPick(codex, "priority")).toEqual({ id: "gpt-6-sol", effort: "high", speed: "priority" });
    const agy = catalog("agy", { model: "gemini-4-hydrogen-high", effort: "high" }, [option("gemini-4-hydrogen", ["medium", "high"]), option("gemini-4-helium", ["low", "medium"])]);
    expect(modelPick(agy, agy.groups[0]!.models[0]!)).toEqual({ id: "gemini-4-hydrogen", effort: "high" });
    expect(modelPick(agy, agy.groups[0]!.models[1]!)).toEqual({ id: "gemini-4-helium", effort: "medium" });
  });
});

describe("the usage pill", () => {
  const usage = (windows: { name: string; used_percent: number | null }[]) => ({ source: "Grok", read_at: new Date().toISOString(), windows: windows.map(window => ({ ...window, resets_at: null })) });
  it("says the least share left over one to four windows, and only the word Usage when nothing is known", () => {
    expect(usagePillText(usage([{ name: "Weekly limit", used_percent: 47 }]))).toBe("53% left this week");
    expect(usagePillText(usage([{ name: "5h", used_percent: 3 }, { name: "weekly", used_percent: 40 }, { name: "Gemini models 5h", used_percent: 90 }, { name: "Gemini models weekly", used_percent: 10 }]))).toBe("10% left gemini models 5h");
    expect(usagePillText(usage([{ name: "weekly", used_percent: null }]))).toBe("Usage");
    expect(usagePillText(usage([{ name: "Context", used_percent: 20 }]))).toBe("80% left of context");
    expect(usagePillText(undefined)).toBe("Usage");
  });
});

describe("the model panel", () => {
  const panelFor = (models: SessionModels, picked: (pick: unknown) => void) => {
    document.body.innerHTML = '<button id="conversation-model-pill">Model</button>';
    const panel = new ControlsPanel({
      harness: () => models.harness, models: async () => models, usage: () => undefined, unavailable: () => undefined, sheet: () => false,
      pick: picked, readFromHarness: () => undefined, refreshUsage: () => {},
    });
    return panel;
  };
  it("marks the current model, moves with arrows, picks with Enter in one command, and Escape returns to the pill", async () => {
    const models = catalog("codex", { model: "b", effort: "high" }, [option("a", ["high"]), option("b", ["high"], ["standard", "priority"]), option("c", ["high"])], "session");
    const picked = vi.fn();
    const panel = panelFor(models, picked);
    panel.show("model");
    await vi.waitFor(() => expect(panel.panel.querySelector('[data-value="b"]')?.getAttribute("aria-current")).toBe("true"));
    expect(panel.panel.querySelector(".controls-scope")?.textContent).toBe(scopeSentence(models));
    expect(panel.panel.querySelectorAll('[data-pick="model"][aria-current]')).toHaveLength(1);
    const focused = () => document.activeElement as HTMLElement;
    expect(focused().dataset.value).toBe("b");
    focused().dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    expect(focused().dataset.value).toBe("c");
    focused().click();
    expect(picked).toHaveBeenCalledExactlyOnceWith({ id: "c" });
    panel.panel.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(panel.shown).toBeUndefined();
    expect(document.activeElement?.id).toBe("conversation-model-pill");
  });
});

describe("OpenCode's loaded models", () => {
  it.each([["low", "low (default)"], ["default", "Model settings"]])("marks the recorded %s selection", async (effort, label) => {
    const local = { ...option("lab/probe", ["low", "high"]), default_effort: "low" };
    const panel = new ControlsPanel({
      harness: () => "opencode", models: async () => catalog("opencode", { model: local.id, effort }, [local], "session"),
      usage: () => undefined, unavailable: () => undefined, sheet: () => false, pick: vi.fn(), readFromHarness: vi.fn(), refreshUsage: vi.fn(),
    });
    panel.show("model");
    await vi.waitFor(() => expect(panel.panel.querySelector('[data-pick="effort"][aria-current]')?.textContent).toBe(label));
    panel.dispose();
  });
  it("names a current model that is not listed, says why none can be picked, and reads the list again on Refresh", async () => {
    document.body.innerHTML = '<button id="conversation-model-pill">Model</button>';
    const empty: SessionModels = { ...catalog("opencode", { model: "deepseek/deepseek-flash" }, [], "session"), reason: "studio/qwen4: the server did not answer." };
    const local = { ...option("studio/qwen4", ["medium", "xhigh"]), default_effort: "xhigh" };
    const models = vi.fn().mockResolvedValueOnce(empty).mockResolvedValue(catalog("opencode", { model: local.id, effort: "medium" }, [local, option("bench/gemma")], "session"));
    const picked = vi.fn();
    const panel = new ControlsPanel({ harness: () => "opencode", models, usage: () => undefined, unavailable: () => undefined, sheet: () => false, pick: picked, readFromHarness: () => undefined, refreshUsage: () => {} });
    panel.show("model");
    await vi.waitFor(() => expect(panel.panel.textContent).toContain("the server did not answer"));
    expect(panel.panel.textContent).toContain("Current model: deepseek/deepseek-flash");
    expect(panel.panel.querySelector('[aria-label="Reasoning"]')).toBeNull();
    [...panel.panel.querySelectorAll("button")].find(button => button.textContent === "Refresh")!.click();
    await vi.waitFor(() => expect(panel.panel.querySelector("[aria-current='true']")?.getAttribute("data-value")).toBe("studio/qwen4"));
    expect(panel.panel.textContent).not.toContain("Current model:");
    panel.panel.querySelector<HTMLElement>('[data-value="bench/gemma"]')!.click();
    expect(picked).toHaveBeenCalledExactlyOnceWith({ id: "bench/gemma" });
    expect(panel.panel.querySelector('[data-pick="effort"][aria-current]')?.textContent).toBe("medium");
    const level = panel.panel.querySelector<HTMLButtonElement>('[data-value="xhigh"]')!;
    expect(level.textContent).toBe("xhigh (default)");
    expect(panel.panel.textContent).toContain("reread the conversation");
    level.click();
    expect(picked).toHaveBeenLastCalledWith({ id: local.id, variant: "xhigh" });
  });
});

describe("the usage card", () => {
  it("says so in a sentence, never a coloured meter, when no window has a reading", () => {
    document.body.innerHTML = '<button id="conversation-usage-pill">Usage</button>';
    const panel = new ControlsPanel({
      harness: () => "opencode", models: async () => { throw new Error("none"); }, usage: () => ({ source: "Cassy", windows: [{ name: "weekly", used_percent: null, resets_at: null }] }),
      unavailable: () => undefined, sheet: () => false, pick: () => {}, readFromHarness: () => undefined, refreshUsage: () => {},
    });
    panel.show("usage");
    expect(panel.panel.querySelector(".meter")).toBeNull();
    expect(panel.panel.querySelector('[role="status"]')?.textContent).toContain("no usage reading");
  });
});
