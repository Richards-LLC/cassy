import { escapeHtml } from "./cloud-brand";

export type Harness = "claude" | "codex" | "grok" | "agy" | "opencode";
export type AvatarState = "working" | "idle" | "needs-you" | "offline";

export const HARNESS_PROVIDER: Readonly<Record<Harness, string>> = { claude: "Claude", codex: "OpenAI", grok: "Grok", agy: "Antigravity", opencode: "OpenCode" };
export const HARNESS_NAME: Readonly<Record<Harness, string>> = { claude: "Claude Code", codex: "Codex", grok: "Grok", agy: "Antigravity", opencode: "OpenCode" };

const ray = (angle: number, length: number) => {
  const r = (angle * Math.PI) / 180;
  const x = (12 + Math.cos(r) * length).toFixed(2), y = (12 + Math.sin(r) * length).toFixed(2);
  return `<path d="M12 12L${x} ${y}"/>`;
};
const petal = (angle: number) => `<rect x="9" y="2.6" width="6" height="12.4" rx="3" transform="rotate(${angle} 12 12)"/>`;

const MARKS: Readonly<Partial<Record<Harness, string>>> = {
  claude: `<g stroke="#D97757" stroke-width="2.3" stroke-linecap="round">${[0, 30, 60, 90, 120, 150, 180, 210, 240, 270, 300, 330].map((angle, index) => ray(angle - 90, index % 2 ? 7.4 : 10)).join("")}</g>`,
  codex: `<g fill="none" stroke="currentColor" stroke-width="1.6">${[0, 60, 120, 180, 240, 300].map(petal).join("")}</g>`,
  grok: `<g fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"><path d="M17.6 6.9A8 8 0 1 0 18.9 15"/><path d="M4.5 20.5L20.5 3.5"/></g>`,
  agy: `<g fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 19.5C7.5 14.5 8.8 8.5 12 4.5C15.2 8.5 16.5 14.5 20.5 19.5"/></g>`,
};

export function providerMark(harness: Harness, className: string): string {
  const mark = MARKS[harness];
  return mark ? `<svg class="${className}" viewBox="0 0 24 24" aria-hidden="true" focusable="false">${mark}</svg>` : "";
}

export function modelLabel(harness: string | undefined, model?: string | null, effort?: string | null): string | undefined {
  const known = isHarness(harness) ? harness : undefined;
  const id = model?.trim();
  if (!id) return known ? HARNESS_NAME[known] : undefined;
  // A local server's own name for a model, which the picker lists as it is.
  if (known === "opencode") return effort?.trim() ? `${id} · ${effort.trim()}` : id;
  const words = id.replace(/(\d+)[-_](?=\d)/g, "$1.").split(/[-_\s]+/).filter(Boolean).map(word => /^gpt$/i.test(word) ? "GPT" : word[0]!.toUpperCase() + word.slice(1));
  let name = words.join(" ").replace(/^GPT (\d)/, "GPT-$1");
  if (known === "claude" && !/^claude\b/i.test(name)) name = `Claude ${name}`;
  return effort?.trim() ? `${name} · ${effort.trim()}` : name;
}

export const harnessOfProvider = (provider: string): string =>
  provider === "antigravity" ? "agy" : provider === "xai" ? "grok" : provider;

export function isHarness(value: unknown): value is Harness {
  return typeof value === "string" && Object.hasOwn(HARNESS_PROVIDER, value);
}

export function avatarLetters(name: string): string {
  const words = name.match(/[A-Z]?[a-z0-9]+|[A-Z]+(?![a-z])/g) ?? [];
  const letters = words.length > 1 ? words[0]![0]! + words[1]![0]! : (words[0] ?? name).slice(0, 2);
  return letters.toUpperCase() || "?";
}

export function providerAvatarMarkup(options: { harness?: string | null; fallback: string; state?: AvatarState; size?: "row" | "lane"; className?: string }): string {
  const harness = isHarness(options.harness) ? options.harness : undefined;
  const label = options.state ? { working: "Working", idle: "Idle", "needs-you": "Needs you", offline: "Offline" }[options.state] : undefined;
  const dot = options.state ? `<span class="supervisor-state ${options.state}" role="img" aria-label="${label}" title="${label}"></span>` : "";
  const testId = options.className ? ` data-testid="${options.className}"` : "";
  if (!harness && options.className) return `<span class="${options.className}"${testId}><span aria-hidden="true">${escapeHtml(options.fallback)}</span>${dot}</span>`;
  const face = (harness && providerMark(harness, "provider-mark"))
    || `<span class="provider-letters" aria-hidden="true">${escapeHtml(harness ? avatarLetters(HARNESS_PROVIDER[harness]) : options.fallback)}</span>`;
  const classes = ["provider-avatar", options.size === "lane" ? "provider-avatar--lane" : "", harness ? "harness-mark" : "", options.className ?? ""].filter(Boolean).join(" ");
  return `<span class="${classes}"${testId}${harness ? ` data-harness="${harness}" title="${HARNESS_PROVIDER[harness]}"` : ""}>${face}${dot}</span>`;
}
