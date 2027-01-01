// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { plainTextMarkdown, renderMarkdown } from "./markdown-renderer";

vi.mock("pele/lazy", async (original) => ({ ...await original<typeof import("pele/lazy")>() }));

describe("supervisor markdown subset", () => {
  it("keeps complete emoji sequences colored without changing text, code or safe literal markup", () => {
    const prose = '<script> & ☺️ 👍🏽 👩🏽‍💻 🇯🇵 1️⃣ 🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}';
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, `${prose}\n\n\`👍🏽\``));
    expect(root.querySelector("p")?.textContent).toBe(prose);
    expect([...root.querySelectorAll(".emoji-text")].map(node => node.textContent)).toEqual(["☺️", "👍🏽", "👩🏽‍💻", "🇯🇵", "1️⃣", "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}"]);
    expect(root.querySelector("script")).toBeNull();
    expect(root.querySelector("code")?.textContent).toBe("👍🏽");
    expect(root.querySelector("code .emoji-text")).toBeNull();
  });
  it.each([
    {
      language: "bash",
      source: "awk '{\n  print $1\n}' file.txt\njq '.items[]\n  | .name' data.json",
      strings: ["'{\n  print $1\n}'", "'.items[]\n  | .name'"],
      keywords: [],
    },
    {
      language: "rust",
      source: String.raw`fn borrow<'a>(value: &'a str) -> &'a str {
  let chars = ['a', '\n', '\'', '\x41', '\u{1F980}', '🦀'];
  let forever: &'static str = "ready";
  return value;
}`,
      strings: ["'a'", String.raw`'\n'`, String.raw`'\''`, String.raw`'\x41'`, String.raw`'\u{1F980}'`, "'🦀'", '"ready"'],
      keywords: ["fn", "let", "let", "return"],
    },
    {
      language: "jsx",
      source: "const label = <p>don't stop</p>;\r\nconst other = 'ready';\nreturn true;",
      strings: ["'ready'"],
      keywords: ["const", "const", "return"],
    },
    {
      language: "ts",
      source: "const broken = 'unfinished\\\r\nconst good = 'ready';\nreturn true;",
      strings: ["'unfinished\\", "'ready'"],
      keywords: ["const", "const", "return"],
    },
  ])("keeps $language apostrophes from swallowing following code", async ({ language, source, strings, keywords }) => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, `\`\`\`${language}\n${source}\n\`\`\``));
    await vi.waitFor(() => expect(root.querySelector('[data-syntax-state="ready"]')).not.toBeNull());
    const code = root.querySelector("code")!;
    expect(code.textContent).toBe(source);
    expect([...code.querySelectorAll(".syntax-string")].map((node) => node.textContent)).toEqual(strings);
    expect([...code.querySelectorAll(".syntax-keyword")].map((node) => node.textContent)).toEqual(keywords);
  });

  it("keeps cached source when another colored block is too large to cache", async () => {
    const { highlightCode, SYNTAX_LIMITS } = await import("./rich-syntax");
    const paint = (source: string) => {
      const pre = document.createElement("pre");
      const code = document.createElement("code");
      code.textContent = source;
      pre.append(code);
      expect(highlightCode(pre, "ts")).toBeUndefined();
      expect(code.textContent).toBe(source);
    };
    const cached = "const retainedCacheEntry = true;";
    paint(cached);
    paint("let ".repeat(SYNTAX_LIMITS.spans).padEnd(SYNTAX_LIMITS.sourceUnits, " "));
    const tokenize = vi.spyOn(String.prototype, "matchAll");
    try {
      paint(cached);
      expect(tokenize).not.toHaveBeenCalled();
    } finally { tokenize.mockRestore(); }
  });

  it("colors safe source lazily while preserving selection and oversized plain text", async () => {
    const source = 'const message = "<script>&雪"; // keep source\r\nreturn true;';
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, `\`\`\`ts example.ts\n${source}\n\`\`\``));
    document.body.append(root);
    const code = root.querySelector("code")!;
    expect(code.textContent).toBe(source);
    expect(code.querySelector("span")).toBeNull();
    const selection = document.getSelection()!;
    selection.setBaseAndExtent(code.firstChild!, 35, code.firstChild!, 6);
    const selected = selection.toString();
    await vi.waitFor(() => expect(root.querySelector('[data-syntax-state="ready"]')).not.toBeNull());
    expect(code.querySelector('.syntax-keyword')?.textContent).toBe("const");
    expect(code.querySelector('.syntax-string')?.textContent).toBe('"<script>&雪"');
    expect(code.querySelector('.syntax-comment')?.textContent).toBe("// keep source");
    expect(code.textContent).toBe(source);
    expect(root.querySelector("script")).toBeNull();
    expect(selection.toString()).toBe(selected);
    const offsets = [selection.anchorNode!, selection.focusNode!].map((node, index) => {
      const range = document.createRange(); range.selectNodeContents(code);
      range.setEnd(node, index === 0 ? selection.anchorOffset : selection.focusOffset);
      return range.toString().length;
    });
    expect(offsets).toEqual([35, 6]);
    root.querySelector<HTMLButtonElement>('[data-action="wrap"]')!.click();
    expect(selection.toString()).toBe(selected);
    selection.removeAllRanges();
    root.remove();
    const large = "const a = 1;\n".repeat(4000);
    root.replaceChildren(...renderMarkdown(document, `\`\`\`js\n${large}\n\`\`\``));
    await vi.waitFor(() => expect(root.querySelector('[data-syntax-state="plain"]')).not.toBeNull());
    expect(root.querySelector("code")!.textContent).toBe(large);
    expect(root.textContent).toBeTruthy();
  });

  it("copies literal fence source with honest feedback and wraps each block independently", async () => {
    const source = '\tconst literal = "<script>&amp;雪";  \r\n\r\n  done();';
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, `\`\`\`ts src/example.ts\r\n${source}\r\n\`\`\`\r\n\r\n~~~unknown\nuntouched\n~~~`));
    const frames = root.querySelectorAll<HTMLElement>(".code-frame");
    expect(frames).toHaveLength(2);
    expect(frames[0]!.querySelector(".code-frame-label")?.textContent).toBe("src/example.ts");
    expect(frames[1]!.querySelector(".code-frame-label")?.textContent).toBe("unknown");
    expect(root.querySelector("script")).toBeNull();
    const copy = frames[0]!.querySelector<HTMLButtonElement>('[data-action="copy"]')!;
    copy.click();
    await vi.waitFor(() => expect(frames[0]!.querySelector('[role="status"]')?.textContent).toBeTruthy());
    expect(writeText).toHaveBeenCalledWith(source);
    writeText.mockRejectedValueOnce(new Error("Denied"));
    copy.click();
    await vi.waitFor(() => expect(frames[0]!.querySelector('[role="status"]')?.textContent).toBeTruthy());
    expect(copy.disabled).toBe(false);
    const wrap = frames[0]!.querySelector<HTMLButtonElement>('[data-action="wrap"]')!;
    expect(wrap.getAttribute("aria-pressed")).toBe("false");
    wrap.click();
    expect(wrap.getAttribute("aria-pressed")).toBe("true");
    expect(frames[0]!.dataset.wrap).toBe("true");
    expect(frames[1]!.dataset.wrap).toBe("false");
    wrap.click();
    expect(wrap.getAttribute("aria-pressed")).toBe("false");
    Reflect.deleteProperty(navigator, "clipboard");
    frames[1]!.querySelector<HTMLButtonElement>('[data-action="copy"]')!.click();
    expect(frames[1]!.querySelector('[role="status"]')?.textContent).toBeTruthy();
  });

  it("renders reply structure without leaking markdown markers", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, [
      "# Ship result",
      "",
      "**Ready** with *care*, `cargo check` and [the receipt](https://example.com/receipt).",
      "",
      "- **one**",
      "- two",
      "  - nested",
      "",
      "1. first",
      "2. second",
      "",
      "```sh",
      "cargo check -p cas",
      "```",
      "",
      "> [!NOTE]\r\n> ```sh\r\n> \tkeep();  \r\n> \r\n> end();\r\n> ```",
    ].join("\n")));

    expect(root.querySelector("h3.markdown-heading strong")?.textContent).toBe("Ship result");
    expect(root.querySelector("p:not(.markdown-heading) strong")?.textContent).toBe("Ready");
    expect(root.querySelector("p:not(.markdown-heading) em")?.textContent).toBe("care");
    expect(root.querySelector(".markdown-inline-code")?.textContent).toBe("cargo check");
    expect(root.querySelector("a")?.textContent).toBe("the receipt");
    expect(root.querySelector("a")?.target).toBe("_blank");
    expect(root.querySelector("a")?.rel).toBe("noopener");
    expect(root.querySelectorAll(".markdown-list")).toHaveLength(3);
    expect(root.querySelectorAll(".markdown-list-nested")).toHaveLength(1);
    expect(root.querySelector("ol")?.textContent).toContain("first");
    expect(root.querySelector(".markdown-code code")?.textContent).toBe("cargo check -p cas");
    expect(root.querySelector(".code-frame-label")?.textContent).toBe("sh");
    expect(root.querySelector(".markdown-callout code")?.textContent).toBe("\tkeep();  \r\n\r\nend();");
    expect(root.textContent).not.toContain("**");
    expect(root.textContent).not.toContain("```sh");
  });

  it("renders quotes, rules, struck text, task lists and deep lists, and strips their markers from previews", () => {
    const root = document.createElement("div");
    const source = [
      "Before the quote", "> Quoted **claim**", ">> Reply inside", ">", "> - point", "---", "~~old plan~~ new plan, but a ~~ b ~~ c stays",
      "* * *", "- [x] shipped", "- [ ] pending", "  - two", "    1. three", "       - four", "  - back at two", "- plain [ ] text",
    ].join("\n");
    root.append(...renderMarkdown(document, source));
    expect([...root.children].map(node => node.tagName)).toEqual(["P", "BLOCKQUOTE", "HR", "P", "HR", "UL"]);
    const quote = root.querySelector("blockquote")!;
    expect([...quote.children].map(node => node.tagName)).toEqual(["P", "BLOCKQUOTE", "UL"]);
    expect(quote.querySelector("blockquote")?.textContent).toBe("Reply inside");
    expect([...root.querySelectorAll("del")].map(node => node.textContent)).toEqual(["old plan"]);
    expect(root.textContent).toContain("a ~~ b ~~ c stays");
    expect([...root.querySelectorAll(".markdown-task")].map(item => [item.querySelector('[role="img"]')!.getAttribute("aria-label"), item.childNodes[1]!.textContent])).toEqual([["Done", "shipped"], ["To do", "pending"]]);
    expect(root.querySelector("ul > li > ul > li > ol > li > ul > li")?.textContent).toBe("four");
    expect([...root.querySelectorAll(":scope > ul > li > ul > li")].map(item => item.firstChild!.textContent)).toEqual(["two", "back at two"]);
    const preview = plainTextMarkdown(source);
    for (const marker of [">", "---", "* *", "[x]", "~~old"]) expect(preview).not.toContain(marker);
    for (const kept of ["old plan new plan", "shipped pending", "plain [ ] text"]) expect(preview).toContain(kept);
    root.replaceChildren(...renderMarkdown(document, `${">".repeat(20_000)} deep`));
    expect(root.querySelectorAll("blockquote")).toHaveLength(8);
  });

  it("keeps tags, entities, and unsafe links literal", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, "<script>alert(1)</script> &lt;b&gt; [run](javascript:alert(1)) [safe](https://example.com)"));

    expect(root.querySelector("script")).toBeNull();
    expect(root.textContent).toContain("<script>alert(1)</script>");
    expect(root.textContent).toContain("&lt;b&gt;");
    expect(root.textContent).toContain("[run](javascript:alert(1))");
    expect(root.querySelectorAll("a")).toHaveLength(1);
    expect(root.querySelector("a")?.textContent).toBe("safe");
  });

  it("links bare https URLs without trailing punctuation, outside code", () => {
    const root = document.createElement("div");
    const issue = "https://github.com/Richards-LLC/violet_ps/issues/110";
    root.append(...renderMarkdown(document, `See ${issue}. (https://example.com/a_(b)) \`https://example.com/code\` http://example.com/plain`));

    const links = [...root.querySelectorAll<HTMLAnchorElement>("a.markdown-link")];
    expect(links.map((link) => link.getAttribute("href"))).toEqual([issue, "https://example.com/a_(b)"]);
    expect(links[0]!.target).toBe("_blank");
    expect(links[0]!.rel).toBe("noopener");
  });

  it("reads a destination with its own balanced parentheses whole: as a link, a file, a picture and preview text", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, "[wiki](https://example.com/a_(b)) [Check list](/repo/out/check-list(1).xlsx) ![Shot](/repo/shot(1).png) [odd](https://example.com/a_(b)"));
    expect(root.querySelector("a.markdown-link")!.getAttribute("href")).toBe("https://example.com/a_(b)");
    expect(root.querySelector<HTMLElement>(".reply-file-pending")!.dataset.filePath).toBe("/repo/out/check-list(1).xlsx");
    expect(root.querySelector<HTMLElement>(".markdown-image")!.dataset.imageSource).toBe("![Shot](/repo/shot(1).png)");
    expect(root.querySelectorAll("a.markdown-link")[1]!.getAttribute("href")).toBe("https://example.com/a_(b");
    expect(root.textContent).not.toContain(".xlsx)");
    expect(plainTextMarkdown("[wiki](https://example.com/a_(b)) done")).toBe("wiki done");
  });

  it("sets a reply's headings below the page h1 and section h2", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, "# One\n\n## Two\n\n### Three\n\n###### Six"));
    expect([...root.querySelectorAll(".markdown-heading")].map((heading) => heading.localName)).toEqual(["h3", "h4", "h5", "h5"]);
    expect(root.querySelector("h1, h2")).toBeNull();
  });

  it("strips supported markers from conversation previews", () => {
    expect(plainTextMarkdown("# **Ready**\n\n- one\n- `cargo check`\n\n[receipt](https://example.com)"))
      .toBe("Ready one cargo check receipt");
    expect(plainTextMarkdown("[unsafe](javascript:alert(1))")).toBe("[unsafe](javascript:alert(1))");
    expect(plainTextMarkdown("See [state.json](file:///home/user/.cas/footprint/state.json) [report](<file://localhost/repo/Report%20draft.md#L10>) [unsafe](data:text/html,x)")).toBe("See state.json report [unsafe](data:text/html,x)");
  });

  it("renders local code link labels and keeps invalid file links and unsafe schemes literal", () => {
    const root = document.createElement("div");
    const literal = [
      "[remote](file://host/repo/report.pdf)",
      "[network path](file:////host/repo/report.pdf)",
      "[control](file:///repo/rep%00ort.pdf)",
      "[malformed](file:///repo/rep%ZZort.pdf)",
      "[script](javascript:alert(1))",
      "[data](data:text/html,x)",
    ];
    root.append(...renderMarkdown(document, [
      "[state.json](file:///home/user/.cas/footprint/state.json)",
      "[main.rs](file:///repo/src/main.rs#L10-L20)",
      "[other.rs](/repo/src/other.rs#L12)",
      "[config.json](/repo/config.json)",
      "[Draft config](file:///repo/config%23draft.json#preview)",
      ...literal,
    ].join(" ")));

    expect([...root.querySelectorAll<HTMLElement>("code.markdown-inline-code")].map(code => [code.textContent, code.title])).toEqual([
      ["state.json", "/home/user/.cas/footprint/state.json"],
      ["main.rs", "/repo/src/main.rs"],
      ["other.rs", "/repo/src/other.rs"],
      ["config.json", "/repo/config.json"],
      ["Draft config", "/repo/config#draft.json"],
    ]);
    expect(root.querySelector("a")).toBeNull();
    expect([...root.querySelectorAll<HTMLElement>(".reply-file-pending")].map(holder => [holder.dataset.fileLabel, holder.dataset.filePath])).toEqual([
      ["state.json", "/home/user/.cas/footprint/state.json"], ["config.json", "/repo/config.json"], ["Draft config", "/repo/config#draft.json"],
    ]);
    expect(root.textContent).toBe(`state.json main.rs other.rs config.json Draft config ${literal.join(" ")}`);
    expect(plainTextMarkdown(literal.join(" "))).toBe(literal.join(" "));
  });

  it("turns an older status enumeration into a bold lead and an ordered list", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, "Status 13:28Z. WAITING ON YOU: (1) merge the branch — it is ready (2) close the task after the receipt"));

    expect(root.querySelector(".markdown-heading strong")?.textContent).toBe("Status 13:28Z. WAITING ON YOU:");
    expect([...root.querySelectorAll("ol > li")].map((item) => item.textContent)).toEqual([
      "merge the branch — it is ready",
      "close the task after the receipt",
    ]);
  });

  it("renders the verbatim status row with a malformed minute as a bold lead and three items", () => {
    const source = "Status 13:2xZ. WAITING ON YOU: (1) mockup shape — final 5 posts / 10 issues at ~/.cas/artifacts/cas-7771/slack-by-flow/index.html, Blocked paths first, every item proven by real login / measurement / real click; (2) \"post\"; (3) \"run it\" — the real 80-cell one-command run (~$53, <2 h), and whether Luna or Opus explores. LUNA vs OPUS (20 same cells, same verify+vet): Opus 66 raw → 35 vetted, 27 false positives, $12.42; Luna 19 raw → 14 vetted, 6 false positives, cost receipt missing from Codex CLI; both recovered 4 of 9 known defects — a floor, the comparison's verifier ran 1 attempt on an older build and dropped 2 items that reproduce 3/3; being re-verified. flow-opus.png / flow-luna.png in ~/.cas/artifacts/cas-db69/. MERGED TODAY (tests green, honest typecheck): action-replay verifier + real form login; code-vet step; cross-route dedupe; one cell per route + 120 s + 429 cap; capture fix; one-command qa-run with scorecard. Retrospective: docs/qa/2026-09-21-user-eye-pilot-retrospective.md. IN FLIGHT: recall re-check, dev-pages cleanup PR. Nothing posted.";
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, source));

    expect(root.querySelector(".markdown-heading strong")?.textContent).toBe("Status 13:2xZ. WAITING ON YOU:");
    expect([...root.querySelectorAll("ol > li")].map((item) => item.textContent)).toEqual([
      expect.stringContaining("mockup shape"),
      '"post";',
      expect.stringContaining('"run it"'),
    ]);
    expect(root.querySelectorAll("ol > li")).toHaveLength(3);
  });

  it("recognizes a short sentence followed by an all-caps lead label", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, "The release gate is green. WAITING ON YOU: (1) review the receipt (2) close the task"));

    expect(root.querySelector(".markdown-heading strong")?.textContent).toBe("The release gate is green. WAITING ON YOU:");
    expect(root.querySelectorAll("ol > li")).toHaveLength(2);
  });

  it("keeps the plain prefix when an enumeration has no recognizable lead", () => {
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, "A note with (1) a parenthetical and (2) another colon: stays structured."));

    expect(root.querySelector(".markdown-heading")).toBeNull();
    expect(root.querySelector("p")?.textContent).toBe("A note with");
    expect([...root.querySelectorAll("ol > li")].map((item) => item.textContent)).toEqual(["a parenthetical and", "another colon: stays structured."]);
  });

  it("keeps Markdown bodies untouched", () => {
    const markdown = document.createElement("div");
    markdown.append(...renderMarkdown(document, "**Already formatted**\n\n(1) leave this literal (2) too"));
    expect(markdown.querySelector("strong")?.textContent).toBe("Already formatted");
    expect(markdown.querySelector("ol")).toBeNull();
    expect(markdown.textContent).toContain("(1) leave this literal (2) too");
  });
});

it("renders Mermaid through sanitized SVG and keeps invalid diagrams as source", async () => {
  const root = document.createElement("div"); document.body.append(root);
  // jsdom has no canvas font metrics; the browser journey proves real layout.
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  root.append(...renderMarkdown(document, "```mermaid\nflowchart LR\nA[Ready] --> B[Ship]\n```\n\n```mermaid\nthis is invalid\n```"));
  await vi.waitFor(() => expect(root.querySelector("svg" )).not.toBeNull());
  expect(root.querySelector("svg")?.textContent).toContain("Ready");
  const frame = root.querySelector<HTMLElement>(".code-frame")!;
  const source = frame.querySelector<HTMLButtonElement>('[data-action="source"]')!;
  expect(source).not.toBeNull();
  source.click();
  expect(frame.querySelector<HTMLPreElement>("pre")!.hidden).toBe(false);
  expect(frame.querySelector<HTMLElement>(".rich-diagram")!.hidden).toBe(true);
  expect(frame.querySelector("pre")!.textContent).toBe("flowchart LR\nA[Ready] --> B[Ship]");
  source.click();
  expect(frame.querySelector<HTMLPreElement>("pre")!.hidden).toBe(true);
  expect(frame.querySelector<HTMLElement>(".rich-diagram")!.hidden).toBe(false);
  const expand = frame.querySelector<HTMLButtonElement>('[data-action="expand"]')!;
  expand.click();
  expect(expand.getAttribute("aria-expanded")).toBe("true");
  expand.click();
  expect(expand.getAttribute("aria-expanded")).toBe("false");
  await vi.waitFor(() => expect(root.querySelector('[data-rich-state="fallback"]')?.textContent).toContain("this is invalid"));
  canvas.mockRestore(); root.remove();
});

it("keeps a diagram's links, HTML labels and motion, and never its scripts, handlers or embeds", async () => {
  const pele = await import("pele/lazy");
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100" style="font-size:12px;fill:var(--_fg)" onload="window.compromised=1"><script>window.compromised=1</script>
    <a href="https://example.com/runbook" onclick="window.compromised=1"><text>Runbook</text></a><a href="javascript:window.compromised=1"><text>Trap</text></a><a href="#step-2"><text>Step 2</text></a><a xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="https://example.com/older"><text>Older</text></a>
    <rect width="10" height="10"><animateTransform attributeName="transform" type="rotate" from="0" to="360" dur="2s"/><animate attributeName="opacity" values="0;1" dur="1s"/><animate attributeName="href" values="javascript:window.compromised=1"/><set attributeName="onclick" to="window.compromised=1"/></rect>
    <foreignObject width="100" height="40"><div xmlns="http://www.w3.org/1999/xhtml"><b>Bold</b> label<img src="x" onerror="window.compromised=1" /><form action="https://example.com"><input name="q" /></form><iframe src="https://example.com"></iframe></div></foreignObject>
    <text onclick="window.compromised=1">Safe label</text></svg>`;
  const render = vi.spyOn(pele, "renderAsync").mockResolvedValue({ svg, width: 200, height: 100, links: [], type: "flowchart", mermaidType: "flowchart-v2" });
  const root = document.createElement("div"); document.body.append(root);
  try {
    root.append(...renderMarkdown(document, "```mermaid\nflowchart LR\nA --> B\n```"));
    await vi.waitFor(() => expect(root.querySelector("svg")?.textContent).toContain("Safe label"));
    const drawn = root.querySelector("svg")!;
    expect(drawn.querySelector('script, style, img, form, input, iframe, set, [attributeName="href"], [onload], [onclick], [onerror], [style]')).toBeNull();
    expect(drawn.getAttribute("font-size")).toBe("12px");
    const [runbook, trap, local, older] = drawn.querySelectorAll("a");
    expect([runbook!.getAttribute("href"), runbook!.getAttribute("target"), runbook!.getAttribute("rel")]).toEqual(["https://example.com/runbook", "_blank", "noopener noreferrer"]);
    expect([trap!.hasAttribute("href"), trap!.hasAttribute("target")]).toEqual([false, false]);
    expect([local!.getAttribute("href"), local!.hasAttribute("target")]).toEqual(["#step-2", false]);
    expect([older!.getAttribute("xlink:href"), older!.getAttribute("target"), older!.getAttribute("rel")]).toEqual(["https://example.com/older", "_blank", "noopener noreferrer"]);
    expect(drawn.querySelector("animateTransform")).not.toBeNull();
    expect(drawn.querySelector('animate[attributeName="opacity"]')).not.toBeNull();
    expect(drawn.querySelector("foreignObject b")?.textContent).toBe("Bold");
    drawn.dispatchEvent(new Event("load"));
    for (const node of drawn.querySelectorAll("a, text")) node.dispatchEvent(new MouseEvent("click", { cancelable: true }));
    expect((window as unknown as { compromised?: number }).compromised).toBeUndefined();
  } finally { render.mockRestore(); root.remove(); }
});

it("renders unified diff lines literally and collapses long changes", async () => {
  const root = document.createElement("div"); document.body.append(root);
  const patch = ['--- a/app.ts', '+++ b/app.ts', '@@ -1,26 +1,26 @@', '-<script>bad()</script>', '+safe()', '--- SQL comment', '+++ counter', ...Array.from({ length: 24 }, (_, i) => ` context ${i}`)].join("\n");
  const snippet = "--- a/note.txt\n+++ b/note.txt\n- delivered after 11.5 minutes\n+ delivered in about 1 second\n unchanged";
  const noChange = "--- a/note.txt\n+++ b/note.txt\nrename only";
  root.append(...renderMarkdown(document, `\`\`\`diff\n${patch}\n\`\`\`\n\n\`\`\`diff\n${snippet}\n\`\`\`\n\n\`\`\`diff\n${noChange}\n\`\`\``));
  await vi.waitFor(() => expect(root.querySelector("details")).not.toBeNull());
  expect(root.querySelector("details")?.open).toBe(false);
  expect(root.querySelector("summary")?.textContent).toContain("lines");
  root.querySelector("summary")!.click();
  expect(root.querySelector("details")?.open).toBe(true);
  await vi.waitFor(() => expect(root.querySelector('[data-change="remove"]')?.textContent).toContain("<script>bad()</script>"));
  expect(root.querySelector('[data-change="add"]')?.textContent).toContain("safe()");
  expect([...root.querySelectorAll('[data-change="remove"]')].some((row) => row.textContent?.includes("--- SQL comment"))).toBe(true);
  expect([...root.querySelectorAll('[data-change="add"]')].some((row) => row.textContent?.includes("+++ counter"))).toBe(true);
  await vi.dynamicImportSettled();
  const handwritten = root.querySelectorAll(".rich-diff")[1]!;
  expect([...handwritten.querySelectorAll<HTMLElement>(".diff-line")].map((row) => row.dataset.change)).toEqual(["header", "header", "remove", "add", "context"]);
  expect(handwritten.querySelector(".diff-numbers")).toBeNull();
  const code = [...root.querySelectorAll("pre.markdown-code")].find((node) => node.textContent === noChange)!;
  expect(code).toBeDefined(); expect(code.hasAttribute("aria-label")).toBe(false);
  expect(root.querySelectorAll(".rich-diff")).toHaveLength(2);
  expect(root.querySelector("script")).toBeNull(); root.remove();
});

it("pairs only consecutive Before/After image alt text, including admitted file-card paths", () => {
  const taught = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../../crates/cas-notices/src/provenance.rs"), "utf8").match(/(?:^!\[.*\n){2}/m)![0];
  for (const [source, count] of [
    ["![Before desktop](artifact:art-before)\n\n![aFtEr desktop](artifact:art-after)", 1],
    ["See ![BEFORE](cas-d7e6/before.png) ![After](cas-d7e6/after.png)", 1],
    ["See ![Before](artifact:art-before)\n\n![After](artifact:art-after) caption", 1],
    ["> [!NOTE]\n> ![Before](artifact:art-before)\n>\n> ![After](artifact:art-after)", 1],
    [taught, 1],
    ["![Before](artifact:art-before)\n\nIntervening explanation\n\n![After](artifact:art-after)", 0],
    ["![Before](artifact:art-before) intervening text ![After](artifact:art-after)", 0],
    ["- ![Before](artifact:art-before)\n- ![After](artifact:art-after)", 0],
    ["![After](artifact:art-after) ![Before](artifact:art-before)", 0],
    ["![Before](artifact:art-before) ![Desktop](artifact:art-after)", 0],
    ["![Before](artifact:art-before)", 0],
    ["![Before](https://example.com/before.png) ![After](artifact:art-after)", 1],
    ["![Before](http://example.com/before.png) ![After](artifact:art-after)", 0],
    ["~~~md\n![Before](artifact:art-before) ![After](artifact:art-after)\n~~~", 0],
  ] as const) {
    const root = document.createElement("div"); root.append(...renderMarkdown(document, source));
    expect(root.querySelectorAll(".image-compare"), source).toHaveLength(count);
    if (count) expect(root.querySelectorAll(".image-compare .markdown-image")).toHaveLength(2);
    if (source === taught) expect([...root.querySelectorAll<HTMLElement>(".markdown-image")].map(node => node.dataset.imageRef)).toEqual([
      `file-${btoa("/absolute/before.png").replace(/=+$/, "")}`, `file-${btoa("/absolute/after.png").replace(/=+$/, "")}`,
    ]);
  }
});

it("renders artifact, artifacts-directory and https images, and names the file when one is refused or doesn't load (cas-85bfb)", async () => {
  const { hydrateReplyImages } = await import("./reply-images");
  const lines = ["![After](artifact:art-1)", "![Phone](cas-1/after/phone.png)", "![Remote](http://example.com/x.png)", "![Data](data:image/png;base64,AA)", "![Script](javascript:alert(1))", "![Text](notes.txt)", "![Refused](/etc/shadow.png)", "![Web](https://example.com/x.png)", "![Checkout](/repo/shot.png)", "![Url](file:///repo/shot.png)", "![Angle](</repo/shot (1).png>)", "![Spaces](/repo/my shot.png)", "![Scheme](//evil.test/x.png)"];
  const root = document.createElement("div");
  root.append(...renderMarkdown(document, lines.join("\n\n")));
  const refs = [...root.querySelectorAll<HTMLElement>(".markdown-image")].map(node => node.dataset.imageRef);
  const checkout = `file-${btoa("/repo/shot.png").replace(/=+$/, "")}`;
  expect(refs).toEqual(["art-1", `local-${btoa("cas-1/after/phone.png").replace(/=+$/, "")}`, `file-${btoa("/etc/shadow.png").replace(/=+$/, "")}`, "https://example.com/x.png", checkout, checkout, `file-${btoa("/repo/shot (1).png").replace(/=+$/, "")}`, `file-${btoa("/repo/my shot.png").replace(/=+$/, "")}`]);
  for (const literal of [...lines.slice(2, 6), lines.at(-1)!]) expect(root.textContent).toContain(literal);
  expect([...root.querySelectorAll("img[src]")].map(image => image.getAttribute("src"))).toEqual(["https://example.com/x.png"]);
  const resolve = vi.fn(async (reference: string) => reference === "art-1" || reference === checkout
    ? { ok: true as const, view: { artifact_id: reference, url: `https://machine.test/v1/sessions/s/artifacts/${reference}/content?t=x` } }
    : { ok: false as const, status: 404 });
  hydrateReplyImages([root], resolve);
  expect(resolve).not.toHaveBeenCalledWith("https://example.com/x.png");
  root.querySelector('img[alt="Web"]')!.dispatchEvent(new Event("error"));
  expect(root.textContent).toContain("https://example.com/x.png · Preview unavailable");
  expect(root.textContent).not.toContain("![Web]");
  await vi.waitFor(() => expect([...root.querySelectorAll(".markdown-image img")].map(image => image.getAttribute("src"))).toEqual(
    ["art-1", checkout, checkout].map(reference => `https://machine.test/v1/sessions/s/artifacts/${reference}/content?t=x`)));
  expect(root.querySelector("img")?.getAttribute("loading")).toBe("lazy");
  expect(root.textContent).toContain("/etc/shadow.png · Preview unavailable");
  expect(root.textContent).toContain("cas-1/after/phone.png · Preview unavailable");
  expect(plainTextMarkdown("Ready.\n\n![Desktop after](cas-1/after/desktop.png)")).toBe("Ready. Desktop after");
  const pair = document.createElement("div");
  pair.append(...renderMarkdown(document, "![Before](artifact:art-1)\n\n![After](cas-1/refused.png)"));
  expect(pair.querySelectorAll(".image-compare")).toHaveLength(1);
  hydrateReplyImages([pair], resolve);
  await vi.waitFor(() => expect(pair.querySelector(".image-compare")).toBeNull());
  expect(pair.querySelectorAll(".markdown-image")).toHaveLength(1);
  expect(pair.querySelector(".preview-note")?.textContent).toContain("cas-1/refused.png");
  expect(pair.textContent).not.toContain("![");
});

it("upgrades admitted bare, code and file URL paths while preserving refused markup and fenced source", async () => {
  const { hydrateReplyFiles } = await import("./reply-images");
  const root = document.createElement("div");
  const paths = ["/repo/shot.png", "/Downloads/Report with spaces.pdf", "/repo/docs/report.html", "/repo/notes.md"];
  const fileLinks = [
    "[Shot](file:///repo/shot.png#preview)",
    "[PDF](file://localhost/Downloads/Report%20with%20spaces.pdf#L10-L20)",
    "[Page](file:///repo/docs/report.html)",
    "[Notes](file:///repo/notes.md#L10)",
    "[Refused URL](file:///outside/secret.pdf)",
  ];
  const source = `${paths[0]}\n\n\`${paths[1]}\`\n\n[Report](${paths[2]})\n\n${paths[3]}\n\n\`/repo/missing.png\`\n\n[Refused](/outside/secret.pdf)\n\n${fileLinks.join("\n\n")}\n\n/repo/.env\n\n~~~txt\n/repo/fenced.png\n~~~`;
  root.append(...renderMarkdown(document, source));
  expect(root.querySelectorAll(".reply-file-pending")).toHaveLength(11);
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const mime = ["image/png", "application/pdf", "text/html", "text/markdown"];
  const resolve = vi.fn(async (reference: string) => {
    const path = atob(reference.slice(5).replace(/-/g, "+").replace(/_/g, "/"));
    const index = paths.indexOf(path);
    return index >= 0 ? { ok: true as const, view: { artifact_id: reference, url: "https://machine.test/content?t=opaque", name: path.split("/").at(-1)!, mime: mime[index]! } } : { ok: false as const, status: 404 };
  });
  hydrateReplyFiles([root], resolve);
  expect(resolve).toHaveBeenCalledTimes(11);
  await vi.waitFor(() => expect([...root.querySelectorAll<HTMLElement>(".reply-file-card")].map(card => card.dataset.filePath)).toEqual([...paths, ...paths]));
  expect(root.querySelector(".reply-file-pending")).toBeNull();
  expect(root.querySelector("code.markdown-inline-code")?.textContent).toBe("/repo/missing.png");
  expect(root.textContent).toContain("[Refused](/outside/secret.pdf)");
  expect(root.querySelector('code[title="/outside/secret.pdf"]')?.textContent).toBe("Refused URL");
  expect(root.textContent).toContain("/repo/.env");
  expect(root.querySelector("pre")?.textContent).toBe("/repo/fenced.png");
  for (const path of paths) {
    const name = path.split("/").at(-1)!;
    root.querySelector<HTMLButtonElement>(`[aria-label="Copy path for ${name}"]`)!.click();
    await vi.waitFor(() => expect(writeText).toHaveBeenLastCalledWith(path));
  }
  expect(writeText).toHaveBeenCalledTimes(paths.length);
  expect(root.querySelector('[aria-label="Open report.html"]')).not.toBeNull();
  const media = { "/repo/walk.mp4": "video/mp4", "/repo/walk.webm": "video/webm", "/repo/note.mp3": "audio/mpeg", "/repo/note.opus": "audio/ogg", "/repo/chart.svg": "image/svg+xml", "/repo/shot.avif": "image/avif" };
  root.replaceChildren(...renderMarkdown(document, Object.keys(media).join("\n\n")));
  document.body.append(root);
  hydrateReplyFiles([root], async reference => {
    const path = atob(reference.slice(5).replace(/-/g, "+").replace(/_/g, "/")) as keyof typeof media;
    return { ok: true as const, view: { artifact_id: reference, url: "https://machine.test/content?t=opaque", name: path.slice(6), mime: media[path] } };
  });
  await vi.waitFor(() => expect([...root.querySelectorAll(".reply-file-card commander-media-preview > :is(video, audio, img)")].map(node => node.tagName)).toEqual(["VIDEO", "VIDEO", "AUDIO", "AUDIO", "IMG", "IMG"]));
  root.remove();
});

it("leaves a deck or live HTML fence as source until a machine answers, and keeps the source when the deck is malformed or the machine serves no live page", async () => {
  const { hydrateReplyFences } = await import("./reply-images");
  const root = document.createElement("div");
  const deck = JSON.stringify([{ kind: "diff", source: "-a\n+b", title: "The change" }]);
  root.append(...renderMarkdown(document, `\`\`\`deck Walkthrough\n${deck}\n\`\`\`\n\n\`\`\`deck\n[{"src":"ftp://nowhere"}]\n\`\`\`\n\n\`\`\`html live Explorer\n<h1>Hi</h1>\n\`\`\`\n\n\`\`\`html\n<h1>Plain</h1>\n\`\`\``));
  document.body.append(root);
  const sources = [...root.querySelectorAll<HTMLElement>("pre")];
  expect(sources.map(pre => pre.dataset.fence)).toEqual(["deck", "deck", "live", undefined]);
  expect(root.querySelectorAll("iframe, .rich-deck")).toHaveLength(0);
  hydrateReplyFences([root], async () => ({ ok: false, status: 404 }));
  await vi.waitFor(() => expect(sources.map(pre => pre.dataset.richState)).toEqual([undefined, "fallback", "fallback", undefined]));
  expect(root.querySelector(".rich-deck")!.textContent).toBe("Walkthrough1 itemPlay deck1The change");
  expect(sources.map(pre => pre.hidden)).toEqual([true, false, false, false]);
  expect(root.querySelector("iframe")).toBeNull();
  root.remove();
});

it.each([
  ["deck", '[{"src":"/repo/slide.png"}]', "Play deck", "Try Play again"],
  ["diff", "-before\n+after", "Open in Stage", "Try Open again"],
])("offers Reload only for a missing Stage chunk from a %s fence", async (kind, source, action, retry) => {
  const { hydrateReplyFences } = await import("./reply-images");
  const { VIEWER_UPDATED } = await import("./viewer-chunk");
  const root = document.createElement("div");
  root.append(...renderMarkdown(document, `~~~${kind}\n${source}\n~~~`));
  document.body.append(root);
  if (kind === "deck") hydrateReplyFences([root], async () => undefined);
  const updated = vi.fn();
  document.addEventListener("commander-viewer-updated", updated);
  vi.doMock("./stage");
  const probe = vi.spyOn(globalThis, "fetch");
  try {
    await vi.dynamicImportSettled();
    const button = root.querySelector<HTMLButtonElement>(`button[aria-label^="${action}:"]`)!;
    probe.mockResolvedValue(new Response(null, { status: 503 }));
    button.click();
    await vi.waitFor(() => expect(button.textContent).toBe(retry));
    expect(updated).not.toHaveBeenCalled();

    probe.mockResolvedValue(new Response(null, { status: 404 }));
    button.click();
    await vi.waitFor(() => expect(button.textContent).toBe(VIEWER_UPDATED));
    expect(updated).toHaveBeenCalledTimes(1);
  } finally {
    probe.mockRestore();
    vi.doUnmock("./stage");
    document.removeEventListener("commander-viewer-updated", updated);
    root.remove();
  }
});

it("draws every chart and deck example the supervisor's reply reference teaches", async () => {
  const { readFileSync } = await import("node:fs");
  const { chart } = await import("./rich-chart");
  const { deckCard } = await import("./rich-deck");
  const guide = readFileSync("../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md", "utf8");
  const examples = [...guide.matchAll(/^```(chart|deck)[^\n]*\n([\s\S]*?)\n```$/gm)].map(match => [match[1]!, match[2]!] as const);
  expect(examples.map(([kind]) => kind)).toEqual(["chart", "chart", "chart", "deck"]);
  for (const [kind, source] of examples) {
    const drawn = kind === "chart" ? chart(document, source) : deckCard(document, source, "Deck", async () => undefined);
    expect(drawn.querySelector(kind === "chart" ? "svg" : "li"), source).not.toBeNull();
  }
  expect(deckCard(document, examples[3]![1], "Deck", async () => undefined).querySelectorAll("li")).toHaveLength(5);
  expect(() => deckCard(document, '[{"src":"/repo/out/plan.xlsx"}]', "Deck", async () => undefined)).toThrow();
});
