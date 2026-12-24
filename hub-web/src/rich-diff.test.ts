// @vitest-environment jsdom
import { afterEach, expect, test, vi } from "vitest";
import { mountDiff } from "./rich-diff";

const patch = [
  "--- a/src/launch.ts", "+++ b/src/launch.ts", "@@ -9,4 +9,5 @@ export",
  " /* spans", "-   two lines */ const wait = 10;", "+   two lines */ const wait = 250;", "+const ready = true;", " launch(wait);", "-old();", "\\ No newline at end of file", "+fresh();",
].join("\n");

function mount(source: string, wide: boolean): HTMLElement {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide && query === "(min-width: 60rem)" }));
  const host = document.createElement("div"); document.body.append(host);
  expect(mountDiff(host, source)).toBe(true);
  return host;
}
const panes = (host: HTMLElement) => [...host.querySelectorAll("pre")].map((pre) =>
  [...pre.querySelectorAll<HTMLElement>(".diff-line")].map((line) => `${line.dataset.change}|${line.textContent!.trimEnd()}`));
const button = (host: HTMLElement, label: string) => [...host.querySelectorAll("button")].find((item) => item.textContent === label)!;

afterEach(() => { vi.unstubAllGlobals(); document.body.replaceChildren(); });

test("a wide viewport pairs old with new, and the chosen layout outlives a repaint", () => {
  const host = mount(patch, true);
  expect(panes(host)).toEqual([
    ["header|  --- a/src/launch.ts", "hunk|  @@ -9,4 +9,5 @@ export", "context| 9 /* spans", "remove|10-   two lines */ const wait = 10;", "empty|", "context|11 launch(wait);", "remove|12-old();", "header|  \\ No newline at end of file"],
    ["header|  +++ b/src/launch.ts", "header|", "context| 9 /* spans", "add|10+   two lines */ const wait = 250;", "add|11+const ready = true;", "context|12 launch(wait);", "add|13+fresh();", "header|"],
  ]);
  button(host, "Unified").click();
  expect(button(host, "Unified").getAttribute("aria-pressed")).toBe("true");
  expect(panes(host)).toHaveLength(1);
  const repainted = mount(patch, true);
  expect(panes(repainted)).toHaveLength(1);
  button(repainted, "Side by side").click();
  expect(panes(repainted)).toHaveLength(2);
});

test("a file heading pairs with its own other half, not with the previous file's last change", () => {
  const next = ["--- a/next.ts", "+++ b/next.ts"];
  expect(panes(mount(["--- a/old.ts", "+++ /dev/null", "@@ -1 +0,0 @@", "-gone", ...next, "@@ -0,0 +1 @@", "+x"].join("\n"), true))).toEqual([
    ["header| --- a/old.ts", "hunk| @@ -1 +0,0 @@", "remove|1-gone", "header| --- a/next.ts", "hunk| @@ -0,0 +1 @@", "empty|"],
    ["header| +++ /dev/null", "header|", "empty|", "header| +++ b/next.ts", "header|", "add|1+x"],
  ]);
  expect(panes(mount(["-gone", ...next, "+x"].join("\n"), true))).toEqual([
    ["remove|-gone", "header|--- a/next.ts", "empty|"],
    ["empty|", "header|+++ b/next.ts", "add|+x"],
  ]);
});

test("a phone reads one unified column with both line numbers", () => {
  const [lines, ...rest] = panes(mount(patch, false));
  expect(rest).toEqual([]);
  expect(lines!.slice(3, 8)).toEqual(["context| 9  9 /* spans", "remove|10   -   two lines */ const wait = 10;", "add|   10+   two lines */ const wait = 250;", "add|   11+const ready = true;", "context|11 12 launch(wait);"]);
});

test("only the words that changed are marked, and unrelated lines are not", () => {
  const words = (source: string) => [...mount(source, false).querySelectorAll(".diff-word")].map((word) => `${word.localName}:${word.textContent}`);
  expect(words("-const wait = 10;\n+const wait = 250;")).toEqual(["del:10", "ins:250"]);
  expect(words("-call(one two, kept)\n+call(three four, kept, more)")).toEqual(["del:one two", "ins:three four", "ins:, more"]);
  expect(words("-alpha beta\n+gamma delta")).toEqual([]);
});

test("the header's language colors code across lines without disturbing numbers or word marks", async () => {
  const host = mount(patch, false);
  await vi.waitFor(() => expect(host.querySelector(".syntax-keyword")).not.toBeNull());
  const added = host.querySelectorAll<HTMLElement>('.diff-line[data-change="add"]')[0]!;
  expect(added.querySelector(".syntax-comment")?.textContent).toBe("   two lines */");
  expect(added.querySelector("ins .syntax-literal")?.textContent).toBe("250");
  expect(added.textContent).toBe("   10+   two lines */ const wait = 250;\n");
});

test.each([
  ["CRLF lines", "--- a/app.ts\r\n+++ b/app.ts\r\n@@ -1 +1 @@\r\n-const a = 1;\r\n+const a = 2;\r"],
  ["a git-quoted path", '--- "a/caf\\303\\251.ts"\n+++ "b/caf\\303\\251.ts"\n@@ -1 +1 @@\n-const a = 1;\n+const a = 2;'],
])("%s: code keeps its syntax colors", async (_, source) => {
  const host = mount(source, false);
  await vi.waitFor(() => expect(host.querySelectorAll(".syntax-keyword")).toHaveLength(2));
  expect(host.textContent).not.toContain("\r");
});

test("a long diff costs nothing until it is opened", async () => {
  const host = mount(`@@ -0,0 +1,30 @@\n${Array.from({ length: 30 }, (_, index) => `+line ${index}`).join("\n")}`, true);
  expect(host.querySelector("summary")?.textContent).toBe("Show diff · 31 lines");
  expect(host.querySelector(".diff-line")).toBeNull();
  host.querySelector("details")!.open = true;
  await vi.waitFor(() => expect(host.querySelectorAll('[data-change="add"]')).toHaveLength(30));
});
