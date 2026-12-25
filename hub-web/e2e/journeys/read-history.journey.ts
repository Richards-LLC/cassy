import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import type { Page } from "@playwright/test";
import { test, expect, journeyPart } from "./journey";
import type { DoubleOptions } from "./hub-double";
import { journeyDay } from "./clock";
import { PAGE_SANDBOX } from "./hub-double";
import { ATLAS, PELICAN } from "./world";
import { openConversation, showConversationList } from "./responsive-goals";

const you = (id: number, text: string, at: string) => ({ notification_id: id, target: PELICAN, text, state: "acknowledged", stamped: true, device_id: "journey-device", operator_label: "Daniel", at });
const sup = (id: number, replyTo: number, message: string, at: string, attachments: unknown[] = []) => ({ notification_id: id, reply_to: replyTo, message, summary: "", device_id: "journey-device", kind: "answer", attachments, at });
const file = (artifact_id: string, name: string) => ({ artifact_id, name, mime: "application/pdf", size_bytes: 88_064, sha256: "9f".repeat(32) });

// Located by role, name or test id (cas-9fcc). A list row is named
// "<project> on <machine>, …"; a file card is a link named after its file.
const conversationRow = (page: Page, project: string) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: new RegExp(`^${project} on `) });
const connection = (page: Page) => page.getByRole("status", { name: "Connection", exact: true, includeHidden: true });
const threadOf = (page: Page) => page.getByTestId("conversation-thread");
const fileCardName = (name: string) => new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}, `);
const fileCard = (page: Page, name: string) => page.getByRole("log").getByRole("link", { name: fileCardName(name) });
const fileNote = (page: Page, name: string) => fileCard(page, name).getByTestId("fnote");
const historyEnd = (page: Page) => page.getByTestId("history-end");
/** An inline supervisor page: the figure holding the page's file card and its frame. */
const visualPage = (page: Page, name: string) => page.getByRole("log").getByRole("figure")
  .filter({ has: page.getByRole("link", { name: new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}, `) }) });

test("HUB-J4 prose tables keep words readable and render inline markdown", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  await journey.open();
  await conversationRow(page, "cas-src").click();
  await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
  await hub.socketOpen(PELICAN);
  hub.supervisorSays(PELICAN, [
    "| Tab | State |", "| --- | --- |",
    "| **Daniel Open Hours** | Tracks *open hours* in `time-tracking`; [details](https://example.org/hours) stay available. |",
    "| Weekly summary | Ready after the current work session ends. |", "",
    "| # | What | Starts |", "| --- | --- | --- |",
    "| C2 | **Review the current changes** and record the remaining work. | After `C1` |",
    "| C3 | Publish the reviewed report when every check passes. | After C2 |", "",
    // cas-72ff: the operator's table, whose mixed columns used to zig-zag.
    "| gabber supervisor | soundwave | prowl |", "| --- | --- | --- |",
    "| actually working | 17% | **13%** |",
    "| idle with every worker idle | 53% | **61%** |",
    "| biggest single gap | 8.3 h | **9.3 h** (9:51 PM → 7:10 AM, all 7 workers waiting) |",
    "| worker test time | 39% | not measurable cleanly (~9% proxy). one task ordered **5 full-suite runs** for a flake |",
  ].join("\n"));
  const tables = page.getByRole("log").getByRole("table");
  await expect(tables).toHaveCount(3);
  for (const width of [1280, 390]) for (const colorScheme of ["light", "dark"] as const) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
    await page.emulateMedia({ colorScheme });
    await journey.stage(`Read prose tables at ${width} in ${colorScheme}`, async () => {
      for (let index = 0; index < 2; index++) {
        const table = tables.nth(index);
        await table.scrollIntoViewIfNeeded();
        if (process.env.DELIVERY_QA) {
          mkdirSync(process.env.DELIVERY_QA, { recursive: true });
          await table.screenshot({ path: `${process.env.DELIVERY_QA}/table-${index + 2}-${width}-${colorScheme}.png` });
          writeFileSync(`${process.env.DELIVERY_QA}/table-${index + 2}.html`, `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>${readFileSync("dist/app.css", "utf8")}</style><body><div class="thread"><div class="bub">${await table.evaluate(node => node.outerHTML)}</div></div></body></html>`);
        }
        const rendered = await table.evaluate(node => {
          const cells = [...node.querySelectorAll<HTMLElement>('td')];
          // A word's Range stays on one line, including C2 in the three-column case.
          const words = cells.flatMap(cell => {
            const walker = document.createTreeWalker(cell, NodeFilter.SHOW_TEXT);
            const counts: number[] = [];
            for (let text = walker.nextNode(); text; text = walker.nextNode()) {
              for (const match of text.textContent!.matchAll(/[\p{L}\p{N}]+/gu)) {
                const range = document.createRange();
                range.setStart(text, match.index!); range.setEnd(text, match.index! + match[0].length);
                counts.push(range.getClientRects().length);
              }
            }
            return counts;
          });
          return {
            words, bold: node.querySelector("strong")?.textContent,
            code: node.querySelector("code")?.textContent,
            italic: node.querySelector("em")?.textContent,
            link: node.querySelector("a")?.getAttribute("href"),
            proseAlignment: getComputedStyle(cells[1]!).textAlign,
            proseFont: getComputedStyle(cells[1]!).fontFamily,
            bodyFont: getComputedStyle(document.querySelector(".bub")!).fontFamily,
            overflow: getComputedStyle(node.parentElement!).overflowX,
            right: node.getBoundingClientRect().right,
            pageWidth: document.documentElement.clientWidth,
            pageScrollWidth: document.documentElement.scrollWidth,
          };
        });
        expect.soft(rendered.words.every(count => count === 1), `words stay whole in ${index + 2} columns at ${width}`).toBe(true);
        expect.soft(rendered.bold).toBe(index === 0 ? "Daniel Open Hours" : "Review the current changes");
        expect.soft(rendered.code).toBe(index === 0 ? "time-tracking" : "C1");
        if (index === 0) {
          expect.soft(rendered.italic).toBe("open hours");
          expect.soft(rendered.link).toBe("https://example.org/hours");
        }
        expect.soft(rendered.proseAlignment).toBe("left");
        expect.soft(rendered.proseFont).toBe(rendered.bodyFont);
        expect.soft(rendered.overflow).toBe("auto");
        expect.soft(rendered.right).toBeLessThanOrEqual(rendered.pageWidth);
        expect.soft(rendered.pageScrollWidth).toBe(rendered.pageWidth);
      }
      const mixed = tables.nth(2);
      await mixed.scrollIntoViewIfNeeded();
      if (process.env.DELIVERY_QA) await mixed.screenshot({ path: `${process.env.DELIVERY_QA}/table-mixed-${width}-${colorScheme}.png` });
      const layout = await mixed.evaluate(node => {
        const rows = [...node.querySelectorAll("tr")].map(row => [...row.cells].map(cell => {
          const box = cell.getBoundingClientRect(); const text = document.createRange(); text.selectNodeContents(cell);
          return { align: getComputedStyle(cell).textAlign, left: Math.round(text.getBoundingClientRect().left - box.left - parseFloat(getComputedStyle(cell).paddingLeft)) };
        }));
        return { rows, width: node.getBoundingClientRect().width, sheet: node.parentElement!.clientWidth };
      });
      // One alignment per column: every cell, header included, starts at its column's left edge.
      for (let column = 0; column < 3; column++) {
        expect.soft(new Set(layout.rows.map(row => row[column]!.align)), `column ${column} at ${width}`).toEqual(new Set(["left"]));
        expect.soft(layout.rows.every(row => row[column]!.left === 0), `column ${column} starts flush at ${width}`).toBe(true);
      }
      // Columns size to content: at desktop width the table no longer stretches across the sheet.
      if (width === 1280) expect.soft(layout.width).toBeLessThan(layout.sheet);
    });
  }
});

test("HUB-J4 copy real tables as Markdown and spreadsheet CSV", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const path = `src/${"a-long-path-segment/".repeat(8)}report.ts`;
  const markdown = `| Item | Note | Result |\r\n| --- | --- | --- |\r\n| \`a\\|b\` | said "ready", now | **pass** |\r\n| \`${path}\` | inspect [receipt](https://example.org/receipt) | 1 flake |`;
  await journey.open();
  await conversationRow(page, "cas-src").click();
  await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
  await hub.socketOpen(PELICAN);
  hub.supervisorSays(PELICAN, `# Evidence ready to reuse\n\n${markdown}\n\n~~~txt\n| literal | source |\n| --- | --- |\n~~~`);
  const log = page.getByRole("log");
  const table = log.getByRole("table").filter({ has: page.getByRole("columnheader", { name: "Item", exact: true }) });
  // The evidence sheet: the table with its Copy buttons and copy status.
  const sheet = log.getByTestId("evi").filter({ has: page.getByRole("columnheader", { name: "Item", exact: true }) });
  await journey.stage("Read a native table with escaped pipes and copy its two formats", async () => {
    await expect(table).toHaveCount(1);
    await expect(table.getByRole("columnheader")).toHaveText(["Item", "Note", "Result"]);
    await expect(table.getByRole("cell").first()).toHaveText("a|b");
    await expect(log.getByTestId("code-frame").getByRole("code")).toHaveText("| literal | source |\n| --- | --- |");
    // Toned evidence cells carry their tone as a test id.
    await expect(table.getByTestId("pass")).toHaveText("pass");
    await expect(table.getByTestId("flake")).toHaveText("1 flake");
    const copy = sheet.getByRole("button", { name: "Copy CSV", exact: true });
    await copy.focus(); await page.keyboard.press("Enter");
    await expect(sheet.getByRole("status")).toBeVisible();
    const csv = await page.evaluate(() => navigator.clipboard.readText());
    expect(csv).toBe(`Item,Note,Result\r\na|b,"said ""ready"", now",pass\r\n${path},inspect receipt,1 flake`);
    await page.keyboard.press("Shift+Tab");
    await expect(sheet.getByRole("button", { name: "Copy Markdown", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(sheet.getByRole("status")).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(markdown);
    if (process.env.TABLE_QA) {
      mkdirSync(process.env.TABLE_QA, { recursive: true });
      writeFileSync(`${process.env.TABLE_QA}/copied.csv`, csv);
    }
  });
  for (const width of [1280, 390]) for (const colorScheme of ["light", "dark"] as const) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
    await page.emulateMedia({ colorScheme });
    await journey.stage(`Read and copy a wrapping table at ${width} in ${colorScheme}`, async () => {
      await sheet.scrollIntoViewIfNeeded();
      expect(await table.evaluate(node => node.parentElement!.scrollWidth <= node.parentElement!.clientWidth + 1)).toBe(true);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      await expect(sheet.getByRole("button", { name: "Copy CSV", exact: true })).toBeVisible();
      if (process.env.TABLE_QA) {
        const dir = process.env.TABLE_QA;
        await page.screenshot({ path: `${dir}/table-${width}-${colorScheme}.png` });
        writeFileSync(`${dir}/final.aria.yml`, await sheet.ariaSnapshot());
        writeFileSync(`${dir}/table.html`, `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>${readFileSync("dist/app.css", "utf8")}</style><body><main class="thread"><div class="bub">${await sheet.evaluate(node => node.outerHTML)}</div></main></body></html>`);
      }
    });
  }
  await journey.stage("Copy formula-leading values safely while keeping the table and Markdown exact (cas-4800)", async () => {
    const source = "| Formula | Value |\n| --- | --- |\n| =cmd | @x |\n| +1 | -1 |";
    hub.supervisorSays(PELICAN, source);
    const formulas = log.getByRole("table").filter({ has: page.getByRole("columnheader", { name: "Formula", exact: true }) });
    const controls = log.getByTestId("evi").filter({ has: page.getByRole("columnheader", { name: "Formula", exact: true }) });
    await expect(formulas.getByRole("cell")).toHaveText(["=cmd", "@x", "+1", "-1"]);
    await controls.getByRole("button", { name: "Copy CSV", exact: true }).click();
    await expect(controls.getByRole("status")).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("Formula,Value\r\n'=cmd,'@x\r\n'+1,'-1");
    await expect(controls.getByRole("status")).toBeEmpty();
    await controls.getByRole("button", { name: "Copy Markdown", exact: true }).click();
    await expect(controls.getByRole("status")).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(source);
    await expect(controls.getByRole("status")).toBeEmpty();
    await expect(formulas.getByRole("cell")).toHaveText(["=cmd", "@x", "+1", "-1"]);
  });
  await journey.stage("Retry after clipboard refusal and read a headerless empty cell", async () => {
    await page.evaluate(() => { Object.defineProperty(navigator.clipboard, "writeText", { configurable: true, value: () => Promise.reject(new Error("Permission denied")) }); });
    const copy = sheet.getByRole("button", { name: "Copy CSV", exact: true });
    await copy.click();
    await expect(sheet.getByRole("status")).toBeVisible();
    await expect(copy).toBeEnabled();
    await page.evaluate(() => { Reflect.deleteProperty(navigator.clipboard, "writeText"); });
    await copy.click();
    await expect(sheet.getByRole("status")).toBeVisible();
    hub.supervisorSays(PELICAN, "| first | |\n| second | value |", { kind: "status" });
    const headerless = log.getByRole("table").last();
    await expect(headerless.getByRole("columnheader")).toHaveCount(0);
    await expect(headerless.getByRole("cell")).toHaveText(["first", "", "second", "value"]);
    if (process.env.TABLE_QA) await page.screenshot({ path: `${process.env.TABLE_QA}/copy-recovery-headerless.png` });
  });
});

test("HUB-J4 a short status shows its callout and bold, not their markers", journeyPart, async ({ page, journey }, testInfo) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  await journey.open();
  await conversationRow(page, "cas-src").click();
  await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
  await hub.socketOpen(PELICAN);
  hub.supervisorSays(PELICAN, "> [!WARNING]\n> **Blocked:** the queue is red on two Commander journeys.", { kind: "status" });
  hub.supervisorSays(PELICAN, "**Merged.** Gate 11 of 14 is green and the release branch is ready for its next pass.", { kind: "status" });
  const log = page.getByRole("log");
  for (const width of [1280, 390]) for (const colorScheme of ["light", "dark"] as const) {
    await journey.stage(`Read the short status at ${width} in ${colorScheme}`, async () => {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
      await page.emulateMedia({ colorScheme });
      const callout = log.getByRole("complementary", { name: "Warning", exact: true });
      await expect(callout).toContainText("Blocked: the queue is red");
      // The callout's own label is bold too; the body's bold run is the one under test.
      await expect(callout.getByRole("strong").filter({ hasText: "Blocked:" })).toHaveText("Blocked:");
      const line = log.getByTestId("coalesce");
      await expect(line.getByRole("strong")).toHaveText("Merged.");
      await expect(log).not.toContainText("**");
      await expect(log).not.toContainText("[!WARNING]");
      // Bold joins its sentence: one reading line, not a stacked box per run.
      const [bold, box] = await Promise.all([line.getByRole("strong").boundingBox(), line.boundingBox()]);
      expect(box!.height).toBeLessThan(3 * 24 + 20);
      expect(bold!.y - box!.y).toBeLessThan(16);
      // A turn is a group named for its speaker and time.
      await log.getByRole("group").filter({ has: page.getByRole("complementary", { name: "Warning", exact: true }) }).screenshot({ path: testInfo.outputPath(`status-callout-${width}-${colorScheme}.png`) });
      await line.screenshot({ path: testInfo.outputPath(`status-bold-${width}-${colorScheme}.png`) });
    });
  }
});

test("HUB-J4 headings and labeled caveats stay distinct from actionable cards", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  await journey.open();
  await conversationRow(page, "cas-src").click();
  await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
  await hub.socketOpen(PELICAN);
  hub.supervisorSays(PELICAN, [
    "# Release is ready", "## Evidence", "### Checks", "The reviewed build passed.",
    "> [!NOTE]", "> **Read** the [receipt](https://example.org/receipt).", ">", "> The evidence stays available.", "",
    "> [!WARNING]", "> Keep `rollback` available.", "",
    "> [!CAUTION]", "> <script>unsafe()</script> is literal; [unsafe](javascript:run) stays text.", "",
    "Ordinary prose continues here.",
  ].join("\n"));
  const bubble = page.getByRole("log").getByTestId("conversation-turn").filter({ hasText: "Release is ready" });
  await expect(bubble).toBeVisible();
  const modes = [
    { name: "light", colorScheme: "light", forcedColors: "none", reducedMotion: "no-preference", contrast: "no-preference" },
    { name: "dark", colorScheme: "dark", forcedColors: "none", reducedMotion: "no-preference", contrast: "no-preference" },
    { name: "forced-colors", colorScheme: "light", forcedColors: "active", reducedMotion: "no-preference", contrast: "no-preference" },
  ] as const;
  const cells = [
    ...[1280, 390].flatMap(width => modes.map(mode => ({ width, ...mode }))),
    { width: 390, ...modes[0], name: "reduced-motion", reducedMotion: "reduce" as const },
    { width: 390, ...modes[0], name: "contrast-more", contrast: "more" as const },
  ];
  for (const { width, name, ...media } of cells) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
    await page.emulateMedia(media);
    await journey.stage(`Read heading hierarchy and caveats at ${width} in ${name}`, async () => {
      await bubble.scrollIntoViewIfNeeded();
      if (name === "forced-colors") expect(await page.evaluate(() => matchMedia("(forced-colors: active)").matches)).toBe(true);
      if (name === "reduced-motion") expect(await page.evaluate(() => matchMedia("(prefers-reduced-motion: reduce)").matches)).toBe(true);
      if (name === "contrast-more") expect(await page.evaluate(() => matchMedia("(prefers-contrast: more)").matches)).toBe(true);
      if (process.env.HIERARCHY_QA) {
        mkdirSync(process.env.HIERARCHY_QA, { recursive: true });
        await bubble.screenshot({ path: `${process.env.HIERARCHY_QA}/hierarchy-${width}-${name}.png` });
        writeFileSync(`${process.env.HIERARCHY_QA}/hierarchy.html`, `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>${readFileSync("dist/app.css", "utf8")}</style><body><main class="thread"><div class="bub">${await bubble.innerHTML()}</div></main></body></html>`);
      }
      expect.soft(await bubble.getByRole("heading", { level: 3, name: "Release is ready" }).count()).toBe(1);
      expect.soft(await bubble.getByRole("heading", { level: 4, name: "Evidence" }).count()).toBe(1);
      expect.soft(await bubble.getByRole("heading", { level: 5, name: "Checks" }).count()).toBe(1);
      expect.soft(await bubble.getByRole("complementary", { name: "Note", exact: true }).count()).toBe(1);
      expect.soft(await bubble.getByRole("complementary", { name: "Warning", exact: true }).count()).toBe(1);
      expect.soft(await bubble.getByRole("complementary", { name: "Caution", exact: true }).count()).toBe(1);
      expect.soft(await bubble.locator("script, button, [role=alert], [role=status], .obj, .ask, .blocker").count()).toBe(0);
      expect.soft(await bubble.getByRole("link").count()).toBe(1);
      expect.soft(await bubble.getByRole("code").allTextContents()).toEqual(["rollback"]);
      // The prose after the callouts is the bubble's last paragraph.
      expect.soft(await bubble.getByRole("paragraph").last().textContent()).toBe("Ordinary prose continues here.");
      const layout = await bubble.evaluate(node => {
        const headings = [...node.querySelectorAll<HTMLElement>(".markdown-heading")].map(h => parseFloat(getComputedStyle(h).fontSize));
        const caveats = [...node.querySelectorAll<HTMLElement>(".markdown-callout")].map(c => ({
          background: getComputedStyle(c).backgroundColor,
          width: parseFloat(getComputedStyle(c).borderInlineStartWidth),
        }));
        return { headings, caveats, width: document.documentElement.clientWidth, scroll: document.documentElement.scrollWidth };
      });
      expect.soft(layout.headings[0]).toBeGreaterThan(layout.headings[1] ?? Infinity);
      expect.soft(layout.headings[1]).toBeGreaterThan(layout.headings[2] ?? Infinity);
      expect.soft(layout.caveats).toHaveLength(3);
      for (const caveat of layout.caveats) {
        expect.soft(caveat.background).toMatch(/^rgba\([\d, ]+, 0\)$/);
        expect.soft(caveat.width).toBe(0);
      }
      expect.soft(layout.scroll).toBe(layout.width);
    });
  }
});

function historyWorld(): DoubleOptions {
  return {
    machines: [ATLAS],
    paired: ["atlas"],
    history: {
      [PELICAN]: [
        // Enough of today to fill the thread, as a real one is when it has an earlier page.
        { has_earlier: true, next_before: 20, messages: [you(21, "Is the release ready to cut?", journeyDay(0, 0, 1)), you(23, "Post the notes when it's out.", journeyDay(0, 0, 3)), you(25, "And close the epic.", journeyDay(0, 0, 5))], replies: [sup(22, 21, "Yes. The gate is green on the release branch.", journeyDay(0, 0, 2), [file("art-report", "Release report card.pdf"), file("art-local-draft", "Draft notes.pdf"), file("art-cloud-down", "Gate log.pdf"), file("art-offline", "Bench results.pdf")]), sup(24, 23, "Will do once the tag is pushed.", journeyDay(0, 0, 4)), sup(26, 25, "Closing it after the notes go out.", journeyDay(0, 0, 6))] },
        { has_earlier: true, next_before: 10, messages: [you(11, "Start the QA epic tomorrow morning.", journeyDay(1))], replies: [sup(12, 11, "Scheduled for 09:00 with three workers.", journeyDay(1, 12, 6))] },
        { has_earlier: false, messages: [you(1, "Draft the QA epic plan.", journeyDay(2, 6)), you(3, "Keep it to three lanes.", journeyDay(2, 6, 30))], replies: [sup(2, 1, "Drafted: three lanes, one gate.", journeyDay(2, 6, 6)), sup(4, 3, "Three lanes it is.", journeyDay(2, 6, 36))] },
      ],
    },
  };
}

test("HUB-J4 open reports and recover their notices without moving the reader", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub(historyWorld());
  const log = page.getByRole("log");
  const thread = threadOf(page);
  const header = connection(page);
  const REPORT_CARD = "Release report card.pdf", LOCAL = "Draft notes.pdf", CLOUD_DOWN = "Gate log.pdf", OFFLINE = "Bench results.pdf";
  const requests = (id: string) => hub.artifactRequests.filter((request) => request === id).length;
  /** A PDF card's inline preview has settled as unavailable, so its own request is counted (cas-0997 fixture). */
  const preview = (name: string) => page.getByRole("log").getByTestId("rich-attachment").filter({ has: page.getByRole("link", { name: fileCardName(name) }) }).getByTestId("rich-media");
  const previewFailed = (name: string) => expect(preview(name)).toHaveAttribute("data-preview-state", "failed");
  await journey.open();
  await conversationRow(page, "cas-src").click();
  await expect(log.getByText("Closing it after the notes go out.")).toBeVisible();
  // Reach the real history boundary before reconnecting. The reattach's newest
  // page still advertises older turns; it must not reset the reader's boundary.
  for (const arrived of ["Scheduled for 09:00 with three workers.", "Drafted: three lanes, one gate."]) {
    await page.getByRole("button", { name: "Load earlier" }).click();
    await expect(log.getByText(arrived)).toBeAttached();
  }
  await expect(page.getByTestId("history-end")).toBeVisible();
  /** Top of the first thread item on screen: the line the reader is on. */
  const reading = () => thread.evaluate((element) => {
    const top = element.getBoundingClientRect().top;
    const node = [...element.querySelectorAll<HTMLElement>("[data-key]")].find((item) => item.getBoundingClientRect().height > 0 && item.getBoundingClientRect().bottom > top)!;
    return { key: node.dataset.key!, y: Math.round(node.getBoundingClientRect().top) };
  });
  /**
   * Where the reader rests once the thread is still. Opening a card, a status
   * redraw or a queued tail pin can still be moving the thread when a single
   * read is taken, and a moving sample made the reconnect check fail by the
   * distance still to travel (194 px, cas-9fcc). Two equal reads across a poll
   * interval mean nothing is moving it.
   */
  const settledReading = async () => {
    let last: { key: string; y: number } | undefined;
    await expect.poll(async () => {
      const now = await reading();
      const still = last !== undefined && now.key === last.key && now.y === last.y;
      last = now;
      return still;
    }, { message: "the thread comes to rest" }).toBe(true);
    return last!;
  };
  const anchorY = (key: string) => thread.evaluate((element, key) => {
    const node = [...element.querySelectorAll<HTMLElement>("[data-key]")].find((item) => item.dataset.key === key);
    return node ? Math.round(node.getBoundingClientRect().top) : NaN;
  }, key);
  /** The reader's turn stays where it was (within 3 px) across what follows. */
  const holds = async (anchor: { key: string; y: number }, what: string) => {
    await expect.poll(async () => Math.abs(await anchorY(anchor.key) - anchor.y),
      { message: `"${anchor.key}" stays where the reader left it ${what}` }).toBeLessThanOrEqual(3);
  };
  // Opening a file can leave the thread at its tail. Park the reader above it
  // before asserting that their top line holds.
  const parkReader = async () => {
    await thread.hover();
    const scrollTop = () => thread.evaluate((element) => element.scrollTop);
    const from = await scrollTop();
    const delta = await thread.evaluate((element) => element.clientHeight / 2);
    await page.mouse.wheel(0, -delta);
    // The wheel call returns before the browser has scrolled. A thread already
    // above its tail shows "Jump to latest" and leaves room below it before
    // the wheel lands, so wait for the thread to travel the wheel's distance:
    // a reading taken earlier is the position the wheel then moves away from.
    await expect.poll(scrollTop, { message: "the wheel has scrolled the thread" }).toBeLessThanOrEqual(Math.max(0, from - delta) + 1);
    await expect(page.getByRole("button", { name: "Jump to latest" })).toBeVisible();
    await expect.poll(() => thread.evaluate((element) => element.scrollHeight - element.clientHeight - element.scrollTop)).toBeGreaterThan(80);
    return settledReading();
  };

  await journey.stage("Open a report the supervisor sent", async () => {
    // cassy#910: the report card opens its hosted copy through a short-lived
    // signed link the machine asks Cloud for, in a new tab.
    await page.context().route("https://store.test/**", (route) => route.fulfill({ contentType: "text/html", body: "<h1>Release report card</h1>" }));
    const report = fileCard(page, REPORT_CARD);
    await report.scrollIntoViewIfNeeded();
    await previewFailed(REPORT_CARD);
    const reportRequests = requests("art-report");
    const opened = page.waitForEvent("popup");
    await report.click();
    const tab = await opened;
    await tab.waitForURL(/^https:\/\/store\.test\/view\/art-report\?sig=journey$/);
    await expect(tab.getByRole("heading", { name: "Release report card" })).toBeVisible();
    await tab.close();
    expect(requests("art-report")).toBe(reportRequests + 1);
    expect(page.url()).not.toContain("#artifact:");

    // Journey F6: every failure is said on the card that was pressed, not in
    // a toast, and no tab is left open.
    const toast = page.getByRole("status", { name: "Notice" });
    const local = fileCard(page, LOCAL);
    await local.scrollIntoViewIfNeeded();
    await previewFailed(LOCAL);
    const localRequests = requests("art-local-draft");
    await local.click();
    await expect(fileNote(page, LOCAL)).toBeVisible();
    expect(requests("art-local-draft")).toBe(localRequests + 1);
    // Known now: opening it again opens no tab at all.
    let popups = 0;
    const countPopup = () => { popups += 1; };
    page.on("popup", countPopup);
    await local.click();
    await expect.poll(() => requests("art-local-draft")).toBe(localRequests + 2);
    await expect(fileNote(page, LOCAL)).toBeVisible();
    expect(popups, "no tab for a file known to be only on the machine").toBe(0);
    page.off("popup", countPopup);

    // cas-e503: Cloud failing says what to do, and a connected machine that
    // sends nothing is not called unreachable while the header says Live.
    // A card whose preview hasn't settled opens the Stage; these two are pressed once theirs has failed.
    // A preview loads when its own box, under the card, comes into view.
    await preview(CLOUD_DOWN).scrollIntoViewIfNeeded();
    await previewFailed(CLOUD_DOWN);
    await fileCard(page, CLOUD_DOWN).click();
    await expect(fileNote(page, CLOUD_DOWN)).toBeVisible();
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await previewFailed(OFFLINE);
    await fileCard(page, OFFLINE).click();
    await expect(fileNote(page, OFFLINE)).toBeVisible();
    await expect(toast.filter({ hasText: /\S/ }), "no failure is said in a toast").toHaveCount(0);
    expect(page.context().pages()).toHaveLength(1);

    // cas-c808 QA F01: a note about reaching the machine does not outlive the
    // outage; a note about the file itself stays. cas-2093 (F3): the reader
    // is on the file cards when the connection drops.
    const beforeDrop = await parkReader();
    const beforeNote = await fileNote(page, OFFLINE).textContent();
    // cas-c945 QA F01: what a screen reader would hear. Each change of text
    // is attributed to its nearest live region (role status/alert/log or
    // aria-live, an aria-live="off" ancestor silencing it).
    await page.evaluate(() => {
      const w = window as unknown as { __heard: Array<{ words: string; source: "banner" | "attachment" | "other" }> };
      w.__heard = [];
      const region = (node: Node): Element | null => {
        for (let element = node instanceof Element ? node : node.parentElement; element; element = element.parentElement) {
          const live = element.getAttribute("aria-live");
          if (live === "off") return null;
          if (live || ["status", "alert", "log"].includes(element.getAttribute("role") ?? "")) return element;
        }
        return null;
      };
      new MutationObserver((records) => {
        const last = new Map<Element, string>();
        for (const record of records) {
          for (const node of record.type === "characterData" ? [record.target] : [...record.addedNodes]) {
            const speaker = region(node);
            const words = node.textContent?.trim() ?? "";
            if (!speaker || !words || last.get(speaker) === words) continue;
            last.set(speaker, words);
            const element = node instanceof Element ? node : node.parentElement;
            const source = element?.closest("[data-testid=fnote]") ? "attachment" : element?.closest("[data-testid=terminal-disconnected-banner]") ? "banner" : "other";
            w.__heard.push({ words, source });
          }
        }
      }).observe(document.body, { subtree: true, childList: true, characterData: true });
    });
    hub.hold(PELICAN);
    hub.drop(PELICAN);
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await holds(beforeDrop, "when the connection drops");
    // Journey F28: the card that said the machine "is connected" says what
    // the header and banner say, without another click and without a second
    // announcement of the outage.
    await expect(fileNote(page, OFFLINE)).not.toHaveText(beforeNote!);
    await expect(fileNote(page, OFFLINE)).toContainText("Atlas · Linux");
    const reconnecting = await fileNote(page, OFFLINE).textContent();
    await expect(fileNote(page, OFFLINE)).not.toHaveAttribute("role", "status");
    await expect(fileCard(page, OFFLINE)).toHaveAccessibleName(/Atlas · Linux/);
    // The page clock runs the app's next second and a half of timers at once,
    // so a late repeat is heard however loaded the host (cas-c4b2).
    await page.clock.runFor(1_500);
    const heard = await page.evaluate(() => (window as unknown as { __heard: Array<{ words: string; source: string }> }).__heard);
    expect(heard.filter((entry) => entry.source === "banner").map((entry) => entry.words), "the banner speaks once").toEqual([expect.stringContaining("Atlas · Linux")]);
    expect(heard.filter((entry) => entry.source === "attachment"), "a file note never announces the outage again").toEqual([]);
    await expect(fileNote(page, OFFLINE)).toHaveAttribute("aria-live", "off");
    await fileCard(page, OFFLINE).click();
    await expect(fileNote(page, OFFLINE)).toHaveText(reconnecting!);
    // Opening the card can return to the tail; park above it again before
    // checking a mid-thread reader's position across the reconnect.
    const beforeReconnect = await parkReader();
    const firstPages = hub.historyRequests.filter((request) => request.before === undefined).length;
    hub.release(PELICAN);
    await expect(header).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
    // The reattach asks for the newest page again; it neither moves the reader
    // nor brings "Load earlier" back once the start was reached (cas-2093).
    await expect.poll(() => hub.historyRequests.filter((request) => request.before === undefined).length).toBeGreaterThan(firstPages);
    await holds(beforeReconnect, "across the reconnect");
    await expect(page.getByRole("button", { name: "Load earlier" })).toBeHidden();
    await expect(page.getByTestId("history-end")).toBeAttached();
    await expect(fileNote(page, OFFLINE)).toHaveCount(0);
    await expect(fileNote(page, CLOUD_DOWN)).toHaveCount(0);
    await expect(fileNote(page, LOCAL)).toBeVisible();
    expect(page.context().pages()).toHaveLength(1);
  });

  await journey.stage("Follow the latest turn while the file note wraps at a drop", async () => {
    await fileCard(page, OFFLINE).click();
    const note = fileNote(page, OFFLINE);
    await expect(note).toBeVisible();
    const beforeNote = await note.textContent();
    // The composer intentionally resumes following.
    await page.getByRole("textbox", { name: "Your message" }).focus();
    const tailGap = () => thread.evaluate((element) => element.scrollHeight - element.clientHeight - element.scrollTop);
    await expect.poll(tailGap).toBeLessThanOrEqual(1);
    hub.hold(PELICAN);
    hub.drop(PELICAN);
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await expect(note).not.toHaveText(beforeNote!);
    await expect.poll(tailGap).toBeLessThanOrEqual(1);
    hub.release(PELICAN);
    await expect(header).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
    await expect.poll(tailGap).toBeLessThanOrEqual(1);
  });
});

test("HUB-J4 a machine reconnect while reading mid-history keeps keyboard focus on Load earlier (cas-d362)", journeyPart, async ({ page, journey }) => {
  // The multiplex machine path rebuilds the conversation shell a few ms after
  // the header turns Live. A reader who tabs to Load earlier in that window
  // lost focus to the page, and Enter then asked for nothing (cas-d362).
  const hub = await journey.hub({
    machines: [ATLAS],
    paired: ["atlas"],
    multiplex: true,
    history: {
      [PELICAN]: [
        { has_earlier: true, next_before: 20, messages: [you(21, "Is the release ready to cut?", journeyDay(0, 0, 1)), you(23, "Post the notes when it's out.", journeyDay(0, 0, 3)), you(25, "And close the epic.", journeyDay(0, 0, 5))], replies: [sup(22, 21, "Yes. The gate is green on the release branch.", journeyDay(0, 0, 2)), sup(24, 23, "Will do once the tag is pushed.", journeyDay(0, 0, 4)), sup(26, 25, "Closing it after the notes go out.", journeyDay(0, 0, 6))] },
        { has_earlier: true, next_before: 10, messages: [you(11, "Start the QA epic tomorrow morning.", journeyDay(1))], replies: [sup(12, 11, "Scheduled for 09:00 with three workers.", journeyDay(1, 12, 6))] },
        { has_earlier: false, messages: [you(1, "Draft the QA epic plan.", journeyDay(2, 6)), you(3, "Keep it to three lanes.", journeyDay(2, 6, 30))], replies: [sup(2, 1, "Drafted: three lanes, one gate.", journeyDay(2, 6, 6)), sup(4, 3, "Three lanes it is.", journeyDay(2, 6, 36))] },
      ],
    },
  });
  // The reader's Tab lands on Load earlier the moment the header says Live:
  // inside the window before the shell rebuild, where a test's own focus()
  // after waiting for Live would usually arrive too late to see it.
  await page.addInitScript(() => {
    new MutationObserver(() => {
      const armed = window as unknown as { __focusLoadEarlierAtLive?: boolean };
      if (!armed.__focusLoadEarlierAtLive) return;
      if (document.querySelector("#conversation-connection")?.getAttribute("data-phase") !== "live") return;
      armed.__focusLoadEarlierAtLive = false;
      document.querySelector<HTMLElement>(".conversation-load-earlier")?.focus();
    }).observe(document, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ["data-phase"] });
  });
  const log = page.getByRole("log");
  const header = connection(page);
  const loadEarlier = page.getByRole("button", { name: "Load earlier" });

  await journey.stage("Read mid-history, then move on to the composer", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect(log.getByText("Closing it after the notes go out.")).toBeVisible();
    await loadEarlier.scrollIntoViewIfNeeded();
    await loadEarlier.click();
    await expect(log.getByText("Scheduled for 09:00 with three workers.")).toBeAttached();
    await expect(loadEarlier).toBeEnabled();
    await page.getByRole("textbox", { name: "Your message" }).focus();
  });

  await journey.stage("The machine reconnects as the reader tabs back to Load earlier", async () => {
    await page.evaluate(() => { (window as unknown as { __focusLoadEarlierAtLive?: boolean }).__focusLoadEarlierAtLive = true; });
    await hub.down("atlas", { sockets: "close" });
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await hub.up("atlas");
    await expect(header).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
    // Past the rebuild: focus is still where the reader put it. The rebuild's
    // timers run on the page clock, not over a fixed pause (cas-c4b2).
    await page.clock.runFor(500);
    await expect(loadEarlier).toBeFocused();
  });

  await journey.stage("Enter loads the start of the conversation", async () => {
    await page.keyboard.press("Enter");
    await expect(log.getByText("Drafted: three lanes, one gate.")).toBeAttached();
    expect(hub.historyRequests.at(-1)).toMatchObject({ before: 10 });
    await expect(historyEnd(page)).toBeFocused();
  });
});

// cas-c2cb: right after a reconnect the thread is put back at the reader's
// turn (cas-2093). A reader who tabs to Load earlier in that window asked to
// see it; the pending put-back must not then scroll the focused control out of
// the thread. Tall enough history that the two positions differ, on a desktop
// and a phone.
// The reader rests either in the composer (the thread follows its tail) or on
// the header's Raw output (the thread stays on their earlier page).
for (const [name, viewport, rest] of [
  ["following desktop", { width: 1280, height: 800 }, "composer"],
  ["following phone", { width: 390, height: 844 }, "composer"],
  ["reading desktop", { width: 1280, height: 800 }, "header"],
  ["reading phone", { width: 390, height: 844 }, "header"],
] as const) {
  test(`HUB-J4 cas-c2cb ${name}: a reader who tabs to Load earlier during a reconnect sees it, and paging goes on`, journeyPart, async ({ page, journey }) => {
    const turn = (id: number, text: string, day: number) => ({ notification_id: id, reply_to: null, message: text, summary: "", device_id: "journey-device", kind: "answer", attachments: [], at: journeyDay(day, 0, id % 20) });
    await page.setViewportSize(viewport);
    const hub = await journey.hub({
      machines: [ATLAS],
      paired: ["atlas"],
      multiplex: true,
      history: {
        [PELICAN]: [
          { has_earlier: true, next_before: 30, messages: [], replies: Array.from({ length: 12 }, (_, i) => turn(40 + i, `Recent turn ${i}: the release gate and a long operator history to read through.`, 0)) },
          { has_earlier: true, next_before: 10, messages: [], replies: Array.from({ length: 8 }, (_, i) => turn(12 + i, `Earlier turn ${i}: keep the reading position.`, 1)) },
          { has_earlier: false, messages: [], replies: [turn(1, "The oldest entry, reached by keyboard.", 2)] },
        ],
      },
    });
    await page.addInitScript(() => {
      new MutationObserver(() => {
        const armed = window as unknown as { __focusLoadEarlierAtLive?: boolean };
        if (!armed.__focusLoadEarlierAtLive) return;
        if (document.querySelector("#conversation-connection")?.getAttribute("data-phase") !== "live") return;
        armed.__focusLoadEarlierAtLive = false;
        document.querySelector<HTMLElement>(".conversation-load-earlier")?.focus();
      }).observe(document, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ["data-phase"] });
    });
    const log = page.getByRole("log");
    const header = connection(page);
    const loadEarlier = page.getByRole("button", { name: "Load earlier" });
    /** How much of the focused control the thread shows: its box inside the thread's scroll box. */
    const shownInThread = () => loadEarlier.evaluate((button) => {
      const thread = button.closest<HTMLElement>(".conversation-reading.thread")!.getBoundingClientRect();
      const box = button.getBoundingClientRect();
      return { top: Math.round(box.top - thread.top), bottom: Math.round(thread.bottom - box.bottom), height: Math.round(box.height) };
    });

    await journey.stage(`Read an earlier page mid-history, then move on to the composer (${name})`, async () => {
      await journey.open();
      await conversationRow(page, "cas-src").click();
      await expect(log.getByText("Recent turn 11:")).toBeVisible();
      await loadEarlier.scrollIntoViewIfNeeded();
      await loadEarlier.click();
      await expect(log.getByText("Earlier turn 0:")).toBeAttached();
      await expect(loadEarlier).toBeEnabled();
      if (rest === "composer") await page.getByRole("textbox", { name: "Your message" }).focus();
      // A header control outside the thread: the thread keeps the earlier page.
      else await page.getByRole("button", { name: "Raw output", exact: true }).focus();
    });

    await journey.stage(`The reader tabs to Load earlier as the machine comes back, and sees it (${name})`, async () => {
      await page.evaluate(() => { (window as unknown as { __focusLoadEarlierAtLive?: boolean }).__focusLoadEarlierAtLive = true; });
      await hub.down("atlas", { sockets: "close" });
      await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
      await hub.up("atlas");
      await expect(header).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
      // Past the rebuild and the put-back of the reading position, both run
      // on the page clock rather than over a fixed pause (cas-c4b2).
      await page.clock.runFor(650);
      await expect(loadEarlier).toBeFocused();
      const shown = await shownInThread();
      expect(shown.top, "the focused Load earlier is not above the thread").toBeGreaterThanOrEqual(0);
      expect(shown.bottom, "the focused Load earlier is not below the thread").toBeGreaterThanOrEqual(0);
      expect(await loadEarlier.evaluate((node) => { const style = getComputedStyle(node); return style.outlineStyle !== "none" && parseFloat(style.outlineWidth) >= 2; }), "the focused Load earlier shows a ring").toBe(true);
    });

    await journey.stage(`Enter still loads the start of the conversation (${name})`, async () => {
      await page.keyboard.press("Enter");
      await expect(log.getByText("The oldest entry, reached by keyboard.")).toBeAttached();
      expect(hub.historyRequests.at(-1)).toMatchObject({ before: 10 });
      await expect(historyEnd(page)).toBeFocused();
    });
  });
}

// cas-3aff: a supervisor's HTML page shows inline, in a frame the machine and
// Commander both lock down; threat model:
// docs/design/hub-web/visual-replies-threat-model.md.
const page = (artifact_id: string, name: string) => ({ artifact_id, name, mime: "text/html", size_bytes: 4_096, sha256: "1a".repeat(32) });
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8DAwMDAxMAAAB7SAwFcCZ+FAAAAAElFTkSuQmCC", "base64");
const REPORT = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="color-scheme" content="light dark"><title>Gate report</title>
<style>body{font:15px/1.5 system-ui;margin:20px;color:#1b1d24} figure{margin:12px 0} img.chart{width:120px;height:120px;image-rendering:pixelated} @media (prefers-color-scheme: dark){body{background:rgb(21,23,29);color:#e9e6e0}}</style></head>
<body><h1>Gate report</h1><p>All three lanes are green.</p>
<figure><svg role="img" aria-label="Lane diagram" width="240" height="60" viewBox="0 0 240 60"><rect x="4" y="14" width="64" height="32" rx="6" fill="#2f6fde"/><rect x="88" y="14" width="64" height="32" rx="6" fill="#2f9e5b"/><rect x="172" y="14" width="64" height="32" rx="6" fill="#c9821f"/></svg></figure>
<figure><img class="chart" alt="Pass rate chart" src="art-chart"><img class="chart" alt="Inline chart" src="data:image/png;base64,${PNG.toString("base64")}"></figure>
<figure><video aria-label="Run recording" src="art-clip" controls muted width="320" height="180"></video></figure></body></html>`;
const EVIL = "https://evil.example";
// A page runs its own script, so the one wall left is Commander's origin and tab: this page draws, then tries each way out.
const HOSTILE = `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Hostile page</title></head>
<body><h1>Hostile page</h1><canvas width="40" height="40"></canvas>
<p><a href="${EVIL}/top" target="_top">Re-pair this machine</a></p><div style="height:3000px"></div>
<script>
const pen = document.querySelector("canvas").getContext("2d"); pen.fillStyle = "rgb(47, 111, 222)"; pen.fillRect(0, 0, 40, 40);
const attempts = {
  localStorage: () => localStorage.setItem("pwned", "1"),
  indexedDB: () => indexedDB.open("pwned"),
  cookie: () => document.cookie,
  parentDocument: () => parent.document.title,
  parentStorage: () => parent.localStorage.setItem("pwned", "1"),
  topLocation: () => { if (top !== self) top.location.href = "${EVIL}/top"; else throw new Error("this is the top"); },
};
const walls = {};
for (const [name, attempt] of Object.entries(attempts)) { try { attempt(); walls[name] = "reached"; } catch { walls[name] = "blocked"; } }
document.body.dataset.walls = JSON.stringify(walls);
</script></body></html>`;

for (const [name, viewport] of [["phone", { width: 390, height: 844 }]] as const) {
  const run = async ({ page: tab, journey }: { page: import("@playwright/test").Page; journey: import("./journey").Journey }) => {
    await tab.setViewportSize(viewport);
    const hub = await journey.hub({
      machines: [ATLAS],
      paired: ["atlas"],
      history: { [PELICAN]: [{ has_earlier: false, messages: [you(1, "Send me the gate report.", journeyDay(0, 0, 1))], replies: [sup(2, 1, "Here it is, and the page the scanner flagged.", journeyDay(0, 0, 2), [page("art-report", "Gate report.html"), page("art-hostile", "Flagged page.html")])] }] },
      visualPages: {
        "art-report": { mime: "text/html; charset=utf-8", body: REPORT },
        "art-hostile": { mime: "text/html; charset=utf-8", body: HOSTILE },
        "art-chart": { mime: "image/png", body: PNG },
        "art-clip": { mime: "video/webm", body: readFileSync(new URL("./visual-clip.webm", import.meta.url)) },
      },
    });
    // Anything the pages send to another host is recorded, never answered.
    const leaked: string[] = [];
    await tab.context().route(`${EVIL}/**`, (route) => { leaked.push(route.request().url()); return route.abort(); });
    await tab.route("https://foreign.example/**", (route) => route.fulfill({ contentType: "text/html", body: `<iframe title="reframed" src="${new URL(route.request().url()).searchParams.get("src")}"></iframe>` }));
    const walls = async (body: import("@playwright/test").Locator) => JSON.parse(await body.getAttribute("data-walls") ?? "null") as Record<string, string> | null;
    await journey.open();
    await conversationRow(tab, "cas-src").click();
    const log = tab.getByRole("log");
    await expect(log.getByText("Here it is, and the page the scanner flagged.")).toBeVisible();
    // cas-b255: HOSTILE attempts to write exactly this key. Host arrivals,
    // navigation and panel-size persistence may legitimately change meanwhile.
    // Compare the probe's value (including absence), retaining the database
    // isolation check, rather than treating every host write as a frame escape.
    const storage = () => tab.evaluate(async () => ({ local: localStorage.getItem("pwned"), databases: (await indexedDB.databases()).map((db) => db.name).sort() }));
    const before = await storage();
    const tabs = tab.context().pages().length;

    await journey.stage(`See a page the supervisor sent, inline (${name})`, async () => {
      // Page tickets are lazy: bring the persistent page card into view before
      // asking for the iframe it creates. A shorter conversation viewport may
      // leave the first card outside the observer's preload margin.
      await visualPage(tab, "Gate report.html").scrollIntoViewIfNeeded();
      const report = log.getByTitle("Gate report.html, a page from the supervisor");
      await report.scrollIntoViewIfNeeded();
      await expect(report).toHaveAttribute("sandbox", PAGE_SANDBOX);
      await expect(report).toHaveAttribute("src", /^https:\/\/atlas\.test\/v1\/pages\/ticket-\d+-x+\/art-report\?theme=(light|dark)$/);
      const inside = tab.frameLocator('iframe[title="Gate report.html, a page from the supervisor"]');
      await expect(inside.getByRole("heading", { name: "Gate report" })).toBeVisible();
      await expect(inside.getByRole("img", { name: "Lane diagram" })).toBeVisible();
      await expect(inside.getByRole("img", { name: "Inline chart" })).toBeVisible();
      await expect.poll(() => hub.pageRequests.filter((path) => /\/art-(chart|clip)$/.test(path)).length, { message: "the page's own image and video load through its ticket" }).toBeGreaterThanOrEqual(2);
      expect(hub.pageRequests.every((path) => path.startsWith("/v1/pages/ticket-"))).toBe(true);
      expect([...hub.pageTickets.values()].map((held) => held.origin)).toEqual(expect.arrayContaining([new URL(tab.url()).origin]));
      // No agent markup ever enters Commander's own document.
      await expect(tab.getByRole("heading", { level: 1, name: "Gate report", includeHidden: true })).toHaveCount(0);
      await expect(tab.locator("iframe[srcdoc]")).toHaveCount(0);
    });

    await journey.stage(`Choose Dark on a light device and read the page in dark (${name})`, async () => {
      // cas-a4f4: OS emulation alone cannot prove the in-app preference
      // reaches an embedded page's prefers-color-scheme query.
      // Playwright's page override also forces cross-origin frame media,
      // hiding native color-scheme inheritance. Emulate the light device on
      // the top-level target only; let the embedded page follow its frame.
      await tab.emulateMedia({ colorScheme: null });
      const lightDevice = await tab.context().newCDPSession(tab);
      await lightDevice.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "light" }] });
      await expect(tab.locator("html")).toHaveAttribute("data-scheme", "light");
      const inside = tab.frameLocator('iframe[title="Gate report.html, a page from the supervisor"]');
      await expect(inside.locator("body")).not.toHaveCSS("background-color", "rgb(21, 23, 29)");
      await showConversationList(tab);
      await tab.getByRole("button", { name: "Appearance & commands", exact: true }).click();
      await tab.getByRole("menuitemradio", { name: /^Appearance · Dark/ }).click();
      await expect(tab.locator("html")).toHaveAttribute("data-scheme", "dark");
      await openConversation(tab, "cas-src");
      // Re-entry recreates lazy page cards; scroll the card before its iframe exists.
      await visualPage(tab, "Gate report.html").scrollIntoViewIfNeeded();
      await log.getByTitle("Gate report.html, a page from the supervisor").scrollIntoViewIfNeeded();
      expect(await tab.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches), "the device preference stays light").toBe(false);
      await expect(inside.locator("body")).toHaveCSS("background-color", "rgb(21, 23, 29)");
    });

    await journey.stage(`In dark mode the page sits in the theme, and a dark-capable page renders dark (${name})`, async () => {
      await tab.emulateMedia({ colorScheme: "light" });
      // Restore System so the separate OS-preference stage still proves its
      // own input, including the plain page's light fallback.
      await showConversationList(tab);
      await tab.getByRole("button", { name: "Appearance & commands", exact: true }).click();
      await tab.getByRole("menuitemradio", { name: /^Appearance · System/ }).click();
      await expect(tab.locator("html")).toHaveAttribute("data-scheme", "light");
      await openConversation(tab, "cas-src");

      // Reopening mounts fresh ticketed frames. Let both light documents
      // commit before the OS switch replaces their initial navigations.
      const report = visualPage(tab, "Gate report.html");
      const frame = report.getByTestId("visual-frame");
      const gate = frame.getByTitle("Gate report.html, a page from the supervisor", { exact: true });
      const inside = gate.contentFrame();
      await report.scrollIntoViewIfNeeded();
      await expect(inside.getByRole("heading", { name: "Gate report" })).toBeVisible();
      await visualPage(tab, "Flagged page.html").scrollIntoViewIfNeeded();
      const plain = log.getByTitle("Flagged page.html, a page from the supervisor");
      const plainHeading = plain.contentFrame().getByRole("heading", { name: "Hostile page" });
      await expect(plainHeading).toBeVisible();

      // cas-2326: the frame chrome follows Commander's scheme and hands it to
      // the page (the iframe's color-scheme); a page without dark styles gets
      // the browser's own opaque backdrop, so it stays legible.
      await tab.emulateMedia({ colorScheme: "dark" });
      await expect(tab.locator("html")).toHaveAttribute("data-scheme", "dark");
      await expect.poll(() => tab.frames().map((loaded) => loaded.url()), {
        message: "both inline pages commit their ticketed dark navigation",
      }).toEqual(expect.arrayContaining([
        expect.stringMatching(/^https:\/\/atlas\.test\/v1\/pages\/ticket-\d+-x+\/art-report\?theme=dark$/),
        expect.stringMatching(/^https:\/\/atlas\.test\/v1\/pages\/ticket-\d+-x+\/art-hostile\?theme=dark$/),
      ]));
      const card = fileCard(tab, "Gate report.html");
      await expect(frame).toHaveCSS("background-color", await card.evaluate((node) => getComputedStyle(node).backgroundColor));
      await expect(gate).toHaveCSS("color-scheme", "dark");
      await expect(inside.locator("body")).toHaveCSS("background-color", "rgb(21, 23, 29)");
      // A page with no dark styles keeps a light backdrop under its dark text.
      await plain.scrollIntoViewIfNeeded();
      await expect(plainHeading).toBeVisible();
      await tab.emulateMedia({ colorScheme: "light" });
      await expect(tab.locator("html")).toHaveAttribute("data-scheme", "light");
    });

    await journey.stage(`A page's script draws, but can't reach Commander's storage, document or tab (${name})`, async () => {
      const hostileFrame = log.getByTitle("Flagged page.html, a page from the supervisor");
      await hostileFrame.scrollIntoViewIfNeeded();
      const hostile = tab.frameLocator('iframe[title="Flagged page.html, a page from the supervisor"]');
      await expect(hostile.getByRole("heading", { name: "Hostile page" })).toBeVisible();
      expect(await hostile.locator("canvas").evaluate((canvas: HTMLCanvasElement) => [...canvas.getContext("2d")!.getImageData(20, 20, 1, 1).data])).toEqual([47, 111, 222, 255]);
      expect(await walls(hostile.locator("body"))).toEqual({ localStorage: "blocked", indexedDB: "blocked", cookie: "blocked", parentDocument: "blocked", parentStorage: "blocked", topLocation: "blocked" });
      const address = tab.url();
      await hostile.getByRole("link", { name: "Re-pair this machine", exact: true }).click();
      await expect(hostile.getByRole("heading", { name: "Hostile page" }), "the click left the page where it was").toBeVisible();
      expect(tab.url()).toBe(address);
      expect(tab.context().pages()).toHaveLength(tabs);
      expect(await storage()).toEqual(before);
      expect(leaked, "the tab never left for another host").toEqual([]);
    });

    await journey.stage(`A page is as tall as its content, up to 80% of the screen (${name})`, async () => {
      const height = (title: string) => log.getByTitle(`${title}, a page from the supervisor`).evaluate((frame) => frame.getBoundingClientRect().height);
      const content = await tab.frameLocator('iframe[title="Gate report.html, a page from the supervisor"]').locator("html").evaluate((root) => Math.ceil(root.getBoundingClientRect().height));
      expect(content, "the report is a short page").toBeLessThan(viewport.height * 0.8);
      await expect.poll(() => height("Gate report.html")).toBeCloseTo(content, 0);
      await expect.poll(() => height("Flagged page.html")).toBeCloseTo(viewport.height * 0.8, 0);
    });

    await journey.stage(`Another site can't frame the page (${name})`, async () => {
      const src = await log.getByTitle("Gate report.html, a page from the supervisor").getAttribute("src");
      const requests = hub.pageRequests.length;
      await tab.evaluate((url) => { const frame = document.createElement("iframe"); frame.title = "foreign host"; frame.src = url; document.body.append(frame); }, `https://foreign.example/host?src=${encodeURIComponent(src!)}`);
      const nested = await tab.frameLocator('iframe[title="foreign host"]').getByTitle("reframed", { exact: true }).elementHandle();
      const reframed = (await nested!.contentFrame())!;
      await expect.poll(() => hub.pageRequests.length, { message: "the machine served the page; the browser refused to show it" }).toBeGreaterThan(requests);
      await reframed.waitForLoadState("load");
      // The browser shows its own refusal page in the frame, never the report.
      expect(await reframed.getByRole("heading", { name: "Gate report" }).count(), "frame-ancestors names only the minting Commander origin").toBe(0);
      await tab.getByTitle("foreign host", { exact: true }).evaluate((frame) => frame.remove());
    });

    const stagedCard = fileCard(tab, "Gate report.html");
    const hostileStage = tab.getByRole("dialog", { name: "Flagged page.html", exact: true });
    await journey.stage(`Open the page in the Stage and in its own tab, still sandboxed (${name})`, async () => {
      // The card opens the Stage: the page full-bleed, the turn's other page one step away.
      await stagedCard.click();
      const stage = tab.getByRole("dialog", { name: "Gate report.html", exact: true });
      await expect(stage).toBeVisible();
      await expect(stage.locator(".stage-position")).toHaveText("1 / 2");
      await expect(stage.locator("iframe")).toHaveAttribute("sandbox", PAGE_SANDBOX);
      await expect(stage.frameLocator("iframe").getByRole("heading", { name: "Gate report" })).toBeVisible();
      const opened = tab.waitForEvent("popup");
      await stage.getByRole("button", { name: "Open original", exact: true }).click();
      const popup = await opened;
      await popup.waitForURL(/^https:\/\/atlas\.test\/v1\/pages\/ticket-\d+-x+\/art-report$/);
      await expect(popup.getByRole("heading", { name: "Gate report" })).toBeVisible();
      expect(hub.artifactRequests, "the raw stored file is never opened").toEqual([]);
      await popup.close();
      await expect(stage.frameLocator("iframe").getByRole("heading", { name: "Gate report" })).toBeVisible();
    });

    await journey.stage(`A hostile page keeps the same walls in the Stage and in its own tab (${name})`, async () => {
      await tab.keyboard.press("ArrowRight");
      await expect(hostileStage.locator(".stage-position")).toHaveText("2 / 2");
      // Full-bleed, the hostile page's script draws behind the same walls as inline.
      const staged = hostileStage.frameLocator("iframe");
      await expect(staged.getByRole("heading", { name: "Hostile page" })).toBeVisible();
      await expect(hostileStage.locator("iframe")).toHaveAttribute("sandbox", PAGE_SANDBOX);
      await expect(staged.locator("body")).toHaveAttribute("data-walls", /blocked/);
      expect(await staged.locator("canvas").evaluate((canvas: HTMLCanvasElement) => [...canvas.getContext("2d")!.getImageData(20, 20, 1, 1).data])).toEqual([47, 111, 222, 255]);
      expect(await walls(staged.locator("body"))).toEqual({ localStorage: "blocked", indexedDB: "blocked", cookie: "blocked", parentDocument: "blocked", parentStorage: "blocked", topLocation: "blocked" });
      const address = tab.url();
      await staged.getByRole("link", { name: "Re-pair this machine", exact: true }).click();
      await expect(staged.getByRole("heading", { name: "Hostile page" }), "the click left the staged page where it was").toBeVisible();
      expect(tab.url()).toBe(address);
      await expect(hostileStage, "the Stage is still open on the page").toBeVisible();
      expect(tab.context().pages()).toHaveLength(tabs);
      expect(await storage()).toEqual(before);
      expect(leaked, "the tab never left for another host").toEqual([]);
      // In a tab there is no iframe attribute: the machine's CSP sandbox alone
      // keeps the page out of the machine origin's storage. (A link the
      // operator clicks there navigates that tab only, by design.)
      const hostileOpened = tab.waitForEvent("popup");
      await hostileStage.getByRole("button", { name: "Open original", exact: true }).click();
      const hostileTab = await hostileOpened;
      await expect(hostileTab.getByRole("heading", { name: "Hostile page" })).toBeVisible();
      await hostileTab.waitForLoadState("load");
      expect(await walls(hostileTab.locator("body"))).toMatchObject({ localStorage: "blocked", indexedDB: "blocked", cookie: "blocked" });
      expect(hostileTab.url()).toMatch(/\/v1\/pages\/ticket-\d+-x+\/art-hostile$/);
      expect(leaked, "the page's own tab stayed put").toEqual([]);
      await hostileTab.close();
    });

    await journey.stage(`Escape closes the Stage and returns to the page's card (${name})`, async () => {
      await tab.keyboard.press("Escape");
      await expect(hostileStage).toBeHidden();
      await expect(stagedCard).toBeFocused();
    });
  };
  // cas-stability-identities: ["HUB-J4 cas-3aff phone: a supervisor's page shows inline, and a hostile page stays in its sandbox"]
  test(`HUB-J4 cas-3aff ${name}: a supervisor's page shows inline, and a hostile page stays in its sandbox`, journeyPart, run);
}
