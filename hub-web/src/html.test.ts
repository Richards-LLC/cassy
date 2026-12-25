import { readdirSync, readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { html, trustedHtml } from "./html";

const hostile = `<img src=x onerror="alert(1)">`;
const escaped = "&lt;img src=x onerror=&quot;alert(1)&quot;&gt;";

it("escapes every interpolation unless it is already html", () => {
  expect(html`<p title="${hostile}">${hostile}</p>`.markup).toBe(`<p title="${escaped}">${escaped}</p>`);
  expect(html`<ul>${[1, 2].map(n => html`<li>${n}</li>`)}${null}${undefined}${false}</ul>`.markup).toBe("<ul><li>1</li><li>2</li></ul>");
  expect(html`<p>${html`<b>${hostile}</b>`}${trustedHtml("<i></i>")}${"<i></i>"}</p>`.markup).toBe(`<p><b>${escaped}</b><i></i>&lt;i&gt;&lt;/i&gt;</p>`);
});

// Ratchet (cas-492e): a raw HTML sink can only be removed. New markup goes through
// html and setHtml; lower a count here when you migrate its file.
const RAW_SINKS: Record<string, number> = {
  "account-usage-check.ts": 1, "accounts-panel.ts": 6, "attention-objects.ts": 1, "conversation-list.ts": 4, "conversation-shell.ts": 3,
  "conversation-view.ts": 11, "emoji-picker.ts": 1, "launch-session.ts": 5, "main.ts": 9,
  "paired-machines.ts": 3, "project-navigation.ts": 5, "team-view.ts": 2, "work-rows-view.ts": 5,
};

it("no file gains a raw innerHTML, outerHTML or insertAdjacentHTML sink", () => {
  const src = new URL(".", import.meta.url);
  for (const file of readdirSync(src, { recursive: true }) as string[]) {
    if (!/\.ts$/.test(file) || /\.(test|d)\.ts$/.test(file) || file === "html.ts") continue;
    const sinks = readFileSync(new URL(file, src), "utf8").match(/\.(?:innerHTML|outerHTML)\s*=(?!=)|\binsertAdjacentHTML\(/g)?.length ?? 0;
    expect(sinks, `${file} has more raw HTML sinks than its baseline`).toBeLessThanOrEqual(RAW_SINKS[file] ?? 0);
  }
});
