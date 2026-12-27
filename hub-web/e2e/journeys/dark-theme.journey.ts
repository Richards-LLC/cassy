import { readFileSync } from "node:fs";
import { phoneLayout, phoneDark } from "./responsive-goals";
import { test, expect, journeyPart } from "./journey";
import { ATLAS, OTTER, PELICAN, STUDIO } from "./world";
import { journeyNow } from "./clock";
import { HubDouble } from "./hub-double";
import { FOREST, SUPERVISOR, ThemeDouble, roles } from "./theme-double";
import { ROSE, TEAM_THEMES } from "./theme-library-seeds";
import type { Page } from "@playwright/test";

// A row is named "<project> on <machine>, …"; the row's own controls are not.
const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
const commandPalette = (page: Page) => page.getByRole("dialog", { name: "Commands" });
const appearanceRow = (page: Page, scheme: string) => commandPalette(page).getByRole("menuitemradio", { name: `Appearance · ${scheme}` });

test("HUB-J10 switch to dark and keep reading", async ({ page, journey }) => {
  if (await phoneLayout(page)) { await phoneDark(page, journey); return; }
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });

  await journey.stage("Open the conversation in the light theme", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000, message: "Light-stage dark-theme conversation socket never opened before the supervisor status message" }).toBe(true);
    hub.supervisorSays(PELICAN, "Status: the Linux lane is green; the Mac lane is still running.", { kind: "status" });
  });

  await journey.stage("Choose the dark appearance", async () => {
    // Ctrl+K lands in the list search; the appearance lives behind the list's Appearance & commands button.
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    // The row in effect says so (F20): System, with a check and "Current".
    const current = appearanceRow(page, "system");
    await expect(current).toHaveAttribute("aria-checked", "true");
    for (const scheme of ["light", "dark"]) await expect(appearanceRow(page, scheme)).toHaveAttribute("aria-checked", "false");
    await expect(current).toHaveAttribute("data-palette-scheme", "system");
    await expect(current.getByTestId("palette-command-hint")).toBeVisible();
    // cas-865c: every Appearance row fits the palette at 1280×720.
    for (const scheme of ["system", "light", "dark"]) await expect(appearanceRow(page, scheme)).toBeInViewport({ ratio: 1 });
    await page.getByRole("menuitemradio", { name: /^Appearance · Dark/ }).click();
    await expect(page.locator("html")).toHaveAttribute("data-scheme", "dark");
  });

  await journey.stage("Keep reading in dark", async () => {
    await expect(page.getByRole("log").getByText("Status: the Linux lane is green; the Mac lane is still running.")).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Your message" })).toBeVisible();
  });

  await journey.stage("The choice survives a reload", async () => {
    await page.reload();
    await expect(page.locator("html")).toHaveAttribute("data-scheme", "dark");
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await expect(appearanceRow(page, "dark")).toHaveAttribute("aria-checked", "true");
    await page.keyboard.press("Escape");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(page.getByRole("log").getByText("Status: the Linux lane is green; the Mac lane is still running.")).toBeVisible();
  });
});

// cas-66fb: the forced-colours walk is its own part with its own deadline. On
// the end of the four stages above, under the four-worker journey load, every
// action ran several times slower than alone (an Evaluate 0.5-1 s, a Hover
// 1.9 s), and the whole test used its 60 s before this stage's screenshot.
// It opens the same conversation, with the same status line and the same
// stored Dark choice, and checks exactly what it checked as the final stage.
test("HUB-J10 high contrast keeps the open conversation and Send marked (cas-66fb)", journeyPart, async ({ page, journey }) => {
  // As in the main test, the phone's appearance walk is phoneDark's.
  if (await phoneLayout(page)) return;
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  await journey.stage("Open the conversation in dark", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000, message: "Contrast-stage dark-theme conversation socket never opened before the supervisor status message" }).toBe(true);
    hub.supervisorSays(PELICAN, "Status: the Linux lane is green; the Mac lane is still running.", { kind: "status" });
    await expect(page.getByRole("log").getByText("Status: the Linux lane is green; the Mac lane is still running.")).toBeVisible();
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await page.getByRole("menuitemradio", { name: /^Appearance · Dark/ }).click();
    await expect(page.locator("html")).toHaveAttribute("data-scheme", "dark");
  });

  await journey.stage("High contrast keeps the open conversation and Send marked", async () => {
    // Windows high contrast (forced colours) drops author tints and fills; the
    // open row must still read as selected and Send as a button (cas-ac7d).
    const row = conversationRow(page);
    const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
    const sidebar = page.getByRole("complementary", { name: "Supervisor conversations" });
    const bg = (locator: typeof row) => locator.evaluate((element) => getComputedStyle(element).backgroundColor);
    // CSSOM can serialize equivalent forced-colour pixels in different color
    // spaces; compare the browser-rendered pixel, not the string.
    const bgPixel = (locator: typeof row) => locator.evaluate((element) => {
      const context = document.createElement("canvas").getContext("2d");
      if (!context) throw new Error("A 2D canvas is required to compare rendered background colors");
      context.fillStyle = getComputedStyle(element).backgroundColor;
      context.fillRect(0, 0, 1, 1);
      return Array.from(context.getImageData(0, 0, 1, 1).data);
    });
    // Changing the emulated color scheme can leave the shared button
    // background transition active; sample only after that transition settles.
    const waitForBackgroundTransition = () => expect.poll(() => row.evaluate((element) =>
      element.getAnimations().some((animation) =>
        (animation as CSSTransition).transitionProperty === "background-color",
      ),
    )).toBe(false);
    for (const colorScheme of ["dark", "light"] as const) {
      await page.emulateMedia({ colorScheme, forcedColors: "active" });
      await waitForBackgroundTransition();
      expect(await page.evaluate(() => matchMedia("(forced-colors: active)").matches)).toBe(true);
      await expect(row).toHaveAttribute("aria-current", "true");
      expect(await bg(row), `${colorScheme}: the open row is filled`).not.toBe(await bg(sidebar));
      expect(await bg(row), `${colorScheme}: the open row fill is opaque`).not.toMatch(/rgba\(.*, 0\)|transparent/);
      const sendStyle = await send.evaluate((element) => { const style = getComputedStyle(element); return { background: style.backgroundColor, border: style.borderTopStyle, color: style.color }; });
      expect(sendStyle.border, `${colorScheme}: Send has an edge`).toBe("solid");
      expect(sendStyle.background, `${colorScheme}: Send is filled`).not.toBe(sendStyle.color);
      expect(sendStyle.background).not.toMatch(/rgba\(.*, 0\)|transparent/);
      // Pointer and keyboard on the open row keep its fill (a hover or focus
      // rule must not swap in the author tint under HighlightText).
      const filled = await bgPixel(row);
      await row.hover();
      await waitForBackgroundTransition();
      expect(await bgPixel(row), `${colorScheme}: the open row keeps its fill under the pointer`).toEqual(filled);
      await row.focus();
      await waitForBackgroundTransition();
      expect(await bgPixel(row), `${colorScheme}: the open row keeps its fill with focus`).toEqual(filled);
      await page.mouse.move(700, 300);
      // The coalesced status line's 10px clamp spacer is a border; forced
      // colours must not paint it as a bar in the text colour (journey F11).
      const spacer = await page.getByRole("log").getByTestId("coalesce").evaluate((element) => {
        const style = getComputedStyle(element);
        return { width: style.borderBottomWidth, border: style.borderBottomColor, fill: style.backgroundColor, text: style.color };
      });
      expect(spacer.width, `${colorScheme}: the clamp spacer is still there`).toBe("10px");
      expect(spacer.border, `${colorScheme}: the spacer is the box's own fill`).toBe(spacer.fill);
      expect(spacer.border, `${colorScheme}: the spacer is not a bar in the text colour`).not.toBe(spacer.text);
    }
    await page.emulateMedia({ colorScheme: "dark", forcedColors: null });
  });
});

test("HUB-J10 printing from dark keeps dark ink on the white page (cas-66a2)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const status = "Status: the Linux lane is green; the Mac lane is still running.";
  const reply = page.getByRole("log").getByText(status);
  const title = page.locator(".conversation-identity h1");
  const message = page.getByRole("textbox", { name: "Your message" });
  const choose = async (scheme: "Dark" | "Light") => {
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await page.getByRole("menuitemradio", { name: new RegExp(`^Appearance · ${scheme}`) }).click();
    await expect(page.locator("html")).toHaveAttribute("data-scheme", scheme.toLowerCase());
  };
  const printed = async (colorScheme: "dark" | "light") => {
    await page.emulateMedia({ media: "print", colorScheme });
    const inks = await Promise.all([reply, title, message].map((locator) => locator.evaluate((element) => getComputedStyle(element).color)));
    const root = await page.evaluate(() => getComputedStyle(document.documentElement).colorScheme);
    await page.emulateMedia({ media: "screen", colorScheme });
    return { inks, root };
  };
  const luminance = (colour: string) => {
    expect(colour).toMatch(/^rgb\(/);
    const [r, g, b] = (colour.match(/[\d.]+/g) ?? []).slice(0, 3).map((part) => { const c = Number(part) / 255; return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (ink: string, ground: string) => { const [hi, lo] = [luminance(ink), luminance(ground)].sort((a, b) => b - a); return (hi + 0.05) / (lo + 0.05); };
  const paper = "rgb(255, 255, 255)";
  // The Raw output transcript paints each cell's own ink inline. Printed, the
  // ink must agree with the well behind it and with the bare paper under it,
  // which is all there is when the browser leaves backgrounds out.
  const rawOutputPrinted = async (colorScheme: "dark" | "light") => {
    await page.getByRole("button", { name: "Raw output", exact: true }).click();
    const drawer = page.getByRole("dialog", { name: "Raw output" });
    await expect(drawer.getByRole("log", { name: "Raw output" })).toContainText("The supervisor is ready.");
    await page.emulateMedia({ media: "print", colorScheme });
    const line = drawer.locator(".transcript-line span").filter({ hasText: /\S/ }).first();
    const ink = await line.evaluate((span) => getComputedStyle(span).color);
    const well = await line.evaluate((span) => getComputedStyle(span.closest(".transcript")!).backgroundColor);
    await page.emulateMedia({ media: "screen", colorScheme });
    await page.keyboard.press("Escape");
    await expect(drawer).toBeHidden();
    return { ink, well };
  };

  await journey.stage("Open the conversation in dark", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000, message: "Print-stage dark-theme conversation socket never opened before the supervisor status message" }).toBe(true);
    hub.supervisorSays(PELICAN, status, { kind: "status" });
    await expect(reply).toBeVisible();
    await choose("Dark");
  });

  await journey.stage("Printing from dark keeps dark ink on the white page", async () => {
    const fromDark = await printed("dark");
    const rawFromDark = await rawOutputPrinted("dark");
    await choose("Light");
    const fromLight = await printed("light");
    const rawFromLight = await rawOutputPrinted("light");
    expect(fromDark.root, "a print from dark asks for the light colour scheme").toBe("light");
    expect(fromDark.inks, "reply, title and message carry the same ink as a print from light").toEqual(fromLight.inks);
    expect(contrast(fromDark.inks[0], paper), "the reply reads on white paper").toBeGreaterThanOrEqual(4.5);
    expect(rawFromDark.ink, "Raw output carries the same ink as a print from light").toBe(rawFromLight.ink);
    expect(contrast(rawFromDark.ink, rawFromDark.well), "Raw output reads on its well").toBeGreaterThanOrEqual(4.5);
    expect(contrast(rawFromDark.ink, paper), "Raw output reads on bare paper").toBeGreaterThanOrEqual(4.5);
  });
});

// cas-6a6f: the hub's theme store is shared by every window paired to the machine.
const html = (page: Page) => page.locator("html");
const FOREST_CANVAS = "rgb(238, 242, 234)";
const canvas = (page: Page) => page.evaluate(() => getComputedStyle(document.body).backgroundColor);
const logoTileStart = (page: Page) => page.getByTestId("conversation-list-heading")
  .locator(".cloud-brand-mark defs > linearGradient:first-child > stop:first-child");
// A window hears ThemeChanged only once its event stream is open.
const eventsOpen = (page: Page) => expect.poll(() => page.evaluate(() => (window as unknown as { __journeyEventStreamOpens: Record<string, number> }).__journeyEventStreamOpens["atlas.test"] ?? 0)).toBeGreaterThan(0);
const openCommands = (page: Page) => page.getByRole("button", { name: "Appearance & commands" }).click();
const appearanceSheet = (page: Page) => page.getByRole("dialog", { name: "Appearance" });
const teamLibrary = (page: Page) => appearanceSheet(page).getByRole("region", { name: "Team theme library" });
const teamCard = (page: Page, name: string) => teamLibrary(page).getByRole("button", { name, exact: true });
async function deleteTeamTheme(page: Page, name: string): Promise<void> {
  await teamCard(page, name).click();
  await page.getByRole("dialog", { name: `Preview ${name}` }).getByRole("button", { name: "Delete", exact: true }).click();
  await page.getByRole("dialog", { name: `Delete ${name}` }).getByRole("button", { name: "Delete theme" }).click();
}
// Every transition on the element, as the distinct durations it computes.
const durations = (page: Page, selector: string) => page.locator(selector).first().evaluate((element) => [...new Set(getComputedStyle(element).transitionDuration.split(",").map((part) => part.trim()))]);

test("HUB-J10 browse and preview a team theme before applying it", journeyPart, async ({ page, journey }, info) => {
  const noBrowserFirst = { why: "no headless browser found", fix: "install Chromium or set CAS_THEME_BROWSER" };
  const photoTheme = { ...ROSE, background: { id: "f46ca0905813b778", media_type: "image/png" } };
  const theme = new ThemeDouble("atlas", { entries: TEAM_THEMES, candidate: photoTheme, noBrowserFirst });
  await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  const sheet = appearanceSheet(page);
  const library = sheet.getByRole("region", { name: "Team theme library" });
  const gallery = library.getByRole("list");
  // The hub photographs the specimen page in each theme at the desktop size. It holds no picture of the last
  // entry, as a machine without a browser holds none of a theme saved before pictures were.
  const unpictured = TEAM_THEMES.at(-1)!.name;
  await page.setViewportSize({ width: 1280, height: 800 });
  for (const entry of TEAM_THEMES.filter(entry => entry.name !== unpictured)) {
    const sides = (scheme: "light" | "dark") => { const [canvas, surface, ink, action, link] = entry.palette![scheme]; return roles(canvas!, surface!, ink!, action!, link!); };
    const solved = entry.name === ROSE.name ? ROSE : { ...FOREST, name: entry.name, light: sides("light"), dark: sides("dark") };
    await page.route("**/preview-theme.json", route => route.fulfill({ json: solved }));
    const shot = async (scheme: "light" | "dark") => {
      await page.goto(`theme-specimen.html?scheme=${scheme}&theme=served`);
      await expect(html(page)).toHaveAttribute("data-theme-specimen", "ready");
      return page.screenshot({ type: "jpeg", quality: 80 });
    };
    theme.photographed(entry.name, { light: await shot("light"), dark: await shot("dark") });
    await page.unroute("**/preview-theme.json");
  }
  for (const [layout, viewport] of [["phone", { width: 390, height: 844 }], ["desktop", { width: 1280, height: 800 }]] as const) {
    for (const scheme of ["light", "dark"] as const) {
      await journey.stage(`Compare team themes on ${layout} in ${scheme}`, async () => {
        const asked = theme.picturesAsked.length;
        await page.setViewportSize(viewport);
        await page.emulateMedia({ colorScheme: scheme, reducedMotion: "reduce" });
        await journey.open();
        await expect(html(page)).toHaveAttribute("data-scheme", scheme);
        await expect(conversationRow(page)).toBeVisible();
        await openCommands(page);
        await commandPalette(page).locator('[data-palette-action="appearance"]').click();
        const swatches = gallery.getByRole("button");
        await expect(swatches).toHaveCount(TEAM_THEMES.length);
        await expect(swatches.nth(0)).toHaveAccessibleName(ROSE.name);
        for (const entry of TEAM_THEMES) {
          const swatch = swatches.and(page.getByRole("button", { name: entry.name, exact: true }));
          await expect(swatch).toHaveAccessibleDescription(entry.description);
          await expect(swatch.locator('[data-role="canvas"]')).toHaveAttribute("data-chip", entry.palette![scheme][0]!);
        }
        // Every card asks once, for the scheme on screen, and shows what the hub holds in a 16:9 frame.
        await expect.poll(() => theme.picturesAsked.slice(asked)).toHaveLength(TEAM_THEMES.length);
        expect(theme.picturesAsked.slice(asked).sort()).toEqual(TEAM_THEMES.map(entry => `${entry.name}:${scheme}`).sort());
        for (const entry of TEAM_THEMES) {
          const card = gallery.getByRole("button", { name: entry.name, exact: true });
          const frame = card.locator(".appearance-thumb");
          const box = (await frame.boundingBox())!;
          expect(box.width / box.height).toBeCloseTo(16 / 9, 1);
          const picture = frame.locator("img");
          if (entry.name === unpictured) {
            await expect(picture).toHaveCount(0);
            await expect(frame).toHaveAttribute("data-chip", entry.palette![scheme][0]!);
          } else {
            await expect(picture).toBeVisible();
            await expect.poll(() => picture.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(1280);
            expect((await picture.boundingBox())!.width).toBeCloseTo(box.width, 0);
          }
          // A description is two lines at most on its card, however long it is.
          const lines = await card.locator(".appearance-description").evaluate(text => ({ shown: text.clientHeight, whole: text.scrollHeight, line: parseFloat(getComputedStyle(text).lineHeight) }));
          expect(lines.shown).toBeLessThanOrEqual(Math.ceil(lines.line * 2));
          if (entry.name === ROSE.name) expect(lines.whole).toBeGreaterThan(lines.shown);
        }
        // Nine picture cards are taller than a screen: the gallery starts in view and scrolls with the sheet.
        await library.evaluate(element => element.scrollIntoView({ block: "start" }));
        // Scrolling to an edge can leave a fractional pixel outside the dialog.
        await expect(swatches.nth(0)).toBeInViewport({ ratio: 0.998 });
        await page.screenshot({ path: info.outputPath(`team-theme-library-${layout}-${scheme}.png`) });
      });
    }
  }
  await journey.stage("Preview and confirm Rose after hours", async () => {
    const rose = gallery.getByRole("button", { name: ROSE.name, exact: true });
    // Choosing the other scheme in the sheet swaps the pictures for that scheme's.
    const picture = rose.locator(".appearance-thumb img");
    const dark = (await picture.getAttribute("src"))!;
    await sheet.getByRole("radio", { name: "Light", exact: true }).check();
    await expect(html(page)).toHaveAttribute("data-scheme", "light");
    await expect(picture).toHaveAttribute("src", /^blob:/);
    await expect(picture).not.toHaveAttribute("src", dark);
    expect(theme.picturesAsked.at(-1)).toMatch(/:light$/);
    await sheet.getByRole("radio", { name: "System", exact: true }).check();
    await expect(picture).toHaveAttribute("src", dark);
    await rose.press("Enter");
    const preview = page.getByRole("dialog", { name: `Preview ${ROSE.name}` });
    // The preview carries the whole description the card cut short.
    const story = preview.getByText(TEAM_THEMES[0]!.description, { exact: true });
    await expect(story).toBeVisible();
    expect(await story.evaluate(text => text.scrollHeight <= text.clientHeight)).toBe(true);
    await expect(preview.getByRole("status")).toContainText(noBrowserFirst.why);
    await expect(preview.getByRole("status")).toContainText(noBrowserFirst.fix);
    await expect(preview.getByRole("button", { name: "Apply theme" })).toHaveCount(0);
    await page.screenshot({ path: info.outputPath("team-theme-preview-unavailable.png") });
    await preview.getByRole("button", { name: "Retry preview" }).click();
    await expect(preview.getByRole("img")).toBeVisible();
    expect(theme.current).toBeNull();
    await preview.getByRole("button", { name: "Back" }).click();
    await expect(rose).toBeFocused();
    await rose.press("Enter");
    await preview.getByRole("button", { name: "Apply theme" }).click();
    await expect(html(page)).toHaveAttribute("data-theme", "custom");
    await expect(rose).toBeFocused();
    expect(theme.current?.choice).toEqual({ custom: photoTheme });
    expect(theme.current?.author).toEqual({ name: "operator", role: "operator" });
  });
  const newName = "🌹".repeat(40);
  const other = TEAM_THEMES[1]!.name;
  const background = () => html(page).evaluate(node => getComputedStyle(node).getPropertyValue("--theme-background-image"));
  const captureLibrary = async (when: "before" | "after") => {
    for (const [layout, viewport] of [["phone", { width: 390, height: 844 }], ["desktop", { width: 1280, height: 800 }]] as const) {
      await page.setViewportSize(viewport);
      await sheet.getByTestId("appearance-verdict").evaluate(element => element.scrollIntoView({ block: "start" }));
      await page.screenshot({ path: info.outputPath(`team-theme-library-${layout}-dark-${when}.png`) });
    }
  };
  await journey.stage("Rename the applied photo theme without disturbing its look", async () => {
    await expect.poll(background).toContain("blob:");
    const applied = theme.current!;
    const appliedBackground = await background();
    await captureLibrary("before");
    const rose = gallery.getByRole("button", { name: ROSE.name, exact: true });
    const occupied = gallery.getByRole("button", { name: other, exact: true });
    await rose.click();
    await page.getByRole("button", { name: "Rename", exact: true }).click();
    const rename = page.getByRole("dialog", { name: `Rename ${ROSE.name}` });
    const name = rename.getByRole("textbox", { name: "New name" });
    await expect(name).toBeFocused();
    await name.fill(`${newName}🌹`);
    await rename.getByRole("button", { name: "Save name" }).click();
    await expect(rename.getByRole("alert")).toContainText("1 to 40 characters");
    await name.fill(other);
    await name.press("Enter");
    await expect(rename.getByRole("alert")).toContainText("already uses that name");
    await expect(name).toHaveValue(other);
    await rename.getByRole("button", { name: "Cancel" }).click();
    await page.getByRole("button", { name: "Back", exact: true }).click();
    await expect(rose).toBeVisible();
    await expect(occupied).toBeVisible();
    expect(theme.current).toEqual(applied);

    await rose.click();
    await page.getByRole("button", { name: "Rename", exact: true }).click();
    await name.fill(newName);
    await rename.getByRole("button", { name: "Save name" }).click();
    const renamed = gallery.getByRole("button", { name: newName, exact: true });
    await expect(renamed).toBeFocused();
    await expect(renamed).toHaveAccessibleDescription(TEAM_THEMES[0]!.description);
    await expect(renamed.locator('[data-role="canvas"]')).toHaveAttribute("data-chip", ROSE.dark.canvas.toUpperCase());
    await expect(sheet.getByTestId("appearance-verdict")).toContainText(newName);
    expect(theme.current).toEqual({ ...applied, choice: { custom: { ...photoTheme, name: newName } } });
    expect(await background()).toBe(appliedBackground);
  });
  await journey.stage("Confirm deletion of a different saved theme", async () => {
    const victim = gallery.getByRole("button", { name: other, exact: true });
    await victim.click();
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    const confirm = page.getByRole("dialog", { name: `Delete ${other}` });
    await expect(confirm.getByRole("button", { name: "Cancel" })).toBeFocused();
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await page.getByRole("button", { name: "Back", exact: true }).click();
    await expect(victim).toBeVisible();
    await victim.click();
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    await confirm.getByRole("button", { name: "Delete theme" }).click();
    await expect(library.getByRole("status")).toContainText(`Deleted ${other}`);
    await expect(gallery.getByRole("button")).toHaveCount(TEAM_THEMES.length - 1);
    await expect(victim).toHaveCount(0);
    await expect(sheet.getByTestId("appearance-verdict")).toContainText(newName);
    await captureLibrary("after");
  });
  await journey.stage("Reload the saved library and applied photo theme", async () => {
    await page.reload();
    await expect(conversationRow(page)).toBeVisible();
    await expect.poll(background).toContain("blob:");
    await openCommands(page);
    await commandPalette(page).locator('[data-palette-action="appearance"]').click();
    await expect(sheet.getByTestId("appearance-verdict")).toContainText(newName);
    await expect(gallery.getByRole("button")).toHaveCount(TEAM_THEMES.length - 1);
    await expect(gallery.getByRole("button", { name: newName, exact: true })).toBeVisible();
    await expect(gallery.getByRole("button", { name: other, exact: true })).toHaveCount(0);
  });
});

test("HUB-J10 a theme set in one window repaints the other and reverts (cas-6a6f)", journeyPart, async ({ page, journey, browser, baseURL }) => {
  if (await phoneLayout(page)) return;
  const unrelated = TEAM_THEMES[1]!;
  const theme = new ThemeDouble("atlas", { entries: [TEAM_THEMES[0]!, unrelated], candidate: ROSE });
  await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  const second = await browser.newContext({ baseURL, viewport: page.viewportSize() ?? undefined, colorScheme: "light" });
  try {
    const other = await second.newPage();
    const openAppearance = async (tab: Page) => {
      await openCommands(tab);
      await commandPalette(tab).locator('[data-palette-action="appearance"]').click();
    };
    await other.clock.install({ time: journeyNow() });
    await page.emulateMedia({ colorScheme: "light" });
    await journey.stage("Two windows open the same machine", async () => {
      const peer = new HubDouble(other, { machines: [ATLAS], paired: ["atlas"], theme });
      await peer.install();
      await other.goto("./");
      await peer.seedPaired();
      await other.goto("./");
      await journey.open();
      for (const tab of [page, other]) {
        await expect(conversationRow(tab)).toBeVisible();
        await eventsOpen(tab);
        await expect(html(tab)).not.toHaveAttribute("data-colourway");
      }
    });

    await journey.stage("A first agent theme is one click from undone, here and in the other window", async () => {
      theme.agentSets(FOREST, SUPERVISOR);
      for (const tab of [page, other]) {
        await expect(html(tab)).toHaveAttribute("data-theme", "custom");
        await expect(tab.getByTestId("theme-chip").getByRole("button", { name: "Revert" })).toBeVisible();
      }
      await page.getByTestId("theme-chip").getByRole("button", { name: "Revert" }).click();
      for (const tab of [page, other]) {
        await expect(html(tab)).not.toHaveAttribute("data-theme");
        await expect(tab.getByTestId("theme-chip")).not.toContainText(SUPERVISOR.name);
      }
    });

    await journey.stage("A light and dark pair of stills follows the scheme, through a reload, until Revert", async () => {
      const pair = { light: { id: "f46ca0905813b778", media_type: "image/png" }, dark: { id: "0a1b2c3d4e5f6071", media_type: "image/png" } };
      theme.agentSets({ ...FOREST, css: ":root .conversation-shell { background: var(--theme-background-image) center / cover no-repeat; }", background: pair }, SUPERVISOR);
      const applied = theme.current;
      const shown = () => page.locator(".conversation-shell").evaluate(async (shell) => {
        const url = getComputedStyle(shell).backgroundImage.match(/^url\("(blob:.*)"\)$/)?.[1];
        return url ? btoa(String.fromCharCode(...new Uint8Array(await (await fetch(url)).arrayBuffer()))) : "";
      });
      const still = (scheme: "light" | "dark") => theme.image(pair[scheme].id)!.toString("base64");
      expect(still("light")).not.toBe(still("dark"));
      for (const scheme of ["light", "dark", "light"] as const) {
        await page.emulateMedia({ colorScheme: scheme });
        await expect(html(page)).toHaveAttribute("data-scheme", scheme);
        await expect.poll(shown).toBe(still(scheme));
      }
      await page.reload();
      await expect.poll(shown).toBe(still("light"));
      expect(theme.current, "no scheme change applied the theme again").toBe(applied);
      await page.getByTestId("theme-chip").getByRole("button", { name: "Revert" }).click();
      await expect(html(page)).not.toHaveAttribute("data-theme");
      await expect.poll(shown).toBe("");
      await eventsOpen(page);
    });

    await journey.stage("Choosing a colourway in one window repaints the other", async () => {
      await openCommands(page);
      await commandPalette(page).locator('[data-palette-colourway="moss"]').click();
      for (const tab of [page, other]) await expect(html(tab)).toHaveAttribute("data-colourway", "moss");
      expect(theme.current?.author.name).toBe("operator");
      // cas-ada6: the operator's own look keeps the header chip, named "you".
      for (const tab of [page, other]) {
        await expect(tab.getByTestId("theme-chip")).toBeVisible();
        await expect(tab.getByTestId("theme-chip")).toContainText("you");
      }
    });

    await journey.stage("An agent's theme repaints both and names its author", async () => {
      theme.agentSets(FOREST, SUPERVISOR);
      for (const tab of [page, other]) {
        await expect(html(tab)).toHaveAttribute("data-theme", "custom");
        await expect(html(tab)).not.toHaveAttribute("data-colourway");
        await expect.poll(() => canvas(tab)).toBe(FOREST_CANVAS);
        await expect(logoTileStart(tab)).toHaveCSS("stop-color", "rgb(47, 107, 74)");
        await expect(tab.getByTestId("theme-chip")).toContainText(SUPERVISOR.name);
      }
    });

    await journey.stage("Appearance follows library saves and a deletion from the phone without changing the applied look", async () => {
      let catalogReads = 0;
      page.on("request", request => {
        if (request.method() === "GET" && new URL(request.url()).pathname === "/v1/theme/library") catalogReads++;
      });
      await openAppearance(page);
      const sheet = appearanceSheet(page);
      const verdict = sheet.getByRole("status", { name: "Current theme" });
      const unrelatedCard = teamCard(page, unrelated.name);
      await expect(unrelatedCard).toBeVisible();
      const initialReads = catalogReads;
      const applied = theme.current!;
      theme.changeLibrarySave({ status: "pending" });
      await expect(verdict).toContainText("Team library save queued.");
      await expect.poll(() => canvas(page)).toBe(FOREST_CANVAS);
      expect(catalogReads).toBe(initialReads);
      const savedName = "Forest night (c54a2f31)";
      const savedCard = teamCard(page, savedName);
      theme.changeLibrarySave({ status: "saved", name: savedName });
      await expect(verdict).toContainText(`Saved to the team library as ${savedName}.`);
      await expect(savedCard).toBeVisible();

      await other.setViewportSize({ width: 390, height: 844 });
      await openAppearance(other);
      const phoneSheet = appearanceSheet(other);
      const phoneVerdict = phoneSheet.getByRole("status", { name: "Current theme" });
      await expect(phoneVerdict).toContainText(`Saved to the team library as ${savedName}.`);
      // Only the DELETE response can update the phone's state during this edit.
      const stateRoute = "https://atlas.test/v1/theme";
      await other.route(stateRoute, route => route.request().method() === "GET" ? route.abort() : route.fallback());
      await deleteTeamTheme(other, savedName);
      await expect(teamLibrary(other).getByRole("status")).toContainText(`Deleted ${savedName}`);
      await expect(phoneVerdict).not.toContainText("Saved to the team library");
      await other.unroute(stateRoute);

      await expect(verdict).not.toContainText("Saved to the team library");
      await expect(savedCard).toHaveCount(0);
      await expect(unrelatedCard).toBeVisible();
      await expect(teamCard(other, unrelated.name)).toBeVisible();
      await expect(teamCard(other, savedName)).toHaveCount(0);
      await expect.poll(() => canvas(page)).toBe(FOREST_CANVAS);
      expect(theme.current).toEqual(applied);
      await phoneSheet.getByRole("button", { name: "Close appearance" }).click();
      await sheet.getByRole("button", { name: "Close appearance" }).click();
    });

    await journey.stage("Revert in one window repaints the other", async () => {
      await page.getByTestId("theme-chip").getByRole("button", { name: "Revert" }).click();
      for (const tab of [page, other]) {
        await expect(html(tab)).toHaveAttribute("data-colourway", "moss");
        await expect(html(tab)).not.toHaveAttribute("data-theme");
        await expect(tab.getByTestId("theme-chip")).toBeVisible();
        await expect(tab.getByTestId("theme-chip")).toContainText("you");
        await expect(tab.getByTestId("theme-chip")).not.toContainText(SUPERVISOR.name);
      }
    });

    await journey.stage("A directly applied theme disappears after the peer returns from another theme's rename", async () => {
      await openAppearance(page);
      await openAppearance(other);
      await teamCard(other, ROSE.name).click();
      await other.getByRole("dialog", { name: `Preview ${ROSE.name}` }).getByRole("button", { name: "Apply theme" }).click();
      const peerVerdict = appearanceSheet(page).getByRole("status", { name: "Current theme" });
      await expect(peerVerdict).toContainText(ROSE.name);
      await expect(peerVerdict).not.toContainText("Saved to the team library");
      await expect(teamCard(page, ROSE.name)).toBeVisible();
      const applied = theme.current!;
      expect(applied.library_id).toBeTruthy();
      const background = await canvas(page);
      await teamCard(page, unrelated.name).click();
      const preview = page.getByRole("dialog", { name: `Preview ${unrelated.name}` });
      await preview.getByRole("button", { name: "Rename" }).click();
      const rename = page.getByRole("dialog", { name: `Rename ${unrelated.name}` });
      const name = rename.getByRole("textbox", { name: "New name" });
      const draft = `${unrelated.name} new`;
      await name.fill(draft);
      // The list's theme chip is replaced when the desktop ingests the revision.
      const chip = await page.getByTestId("theme-chip").locator(".theme-chip-name").elementHandle();
      await deleteTeamTheme(other, ROSE.name);
      await chip.waitForElementState("hidden", { timeout: 5_000 });
      await expect(name).toHaveValue(draft);
      await rename.getByRole("button", { name: "Cancel" }).click();
      await preview.getByRole("button", { name: "Back" }).click();

      for (const tab of [page, other]) {
        await expect(teamCard(tab, ROSE.name)).toHaveCount(0);
        await expect(teamCard(tab, unrelated.name)).toBeVisible();
        await expect(appearanceSheet(tab).getByRole("status", { name: "Current theme" })).toContainText(ROSE.name);
        await expect.poll(() => canvas(tab)).toBe(background);
      }
      expect(theme.current).toEqual({ ...applied, library_id: undefined });
    });

    await journey.stage("Appearance keeps an operator's history choice applied when its library save is refused", async () => {
      await appearanceSheet(page).getByRole("button", { name: "Close appearance" }).click();
      await openAppearance(page);
      const sheet = appearanceSheet(page);
      await sheet.getByRole("button", { name: `Apply ${FOREST.name}` }).click();
      await expect.poll(() => theme.current?.author.role).toBe("operator");
      const message = "Cloud limits library theme specs to 64 KiB of JSON";
      theme.changeLibrarySave({ status: "refused", message });
      const verdict = sheet.getByRole("status", { name: "Current theme" });
      await expect(verdict).toContainText(message);
      await expect(verdict).toContainText(FOREST.name);
      await expect.poll(() => canvas(page)).toBe(FOREST_CANVAS);
    });

    await journey.stage("The phone explains a failed history update after the library deletion", async () => {
      const savedName = "Forest night (c54a2f31)";
      theme.changeLibrarySave({ status: "saved", name: savedName });
      const applied = theme.current!;
      const phoneSheet = appearanceSheet(other);
      const verdict = phoneSheet.getByRole("status", { name: "Current theme" });
      await expect(verdict).toContainText(`Saved to the team library as ${savedName}.`);
      const warning = "The team theme was deleted, but this machine could not update its theme history. theme state could not be saved";
      theme.failNextDeleteHistory(warning);
      await deleteTeamTheme(other, savedName);

      await expect(teamLibrary(other).getByRole("status")).toHaveText(warning);
      await expect(verdict).not.toContainText("Saved to the team library");
      await expect(verdict).toContainText(FOREST.name);
      await expect(teamCard(other, savedName)).toHaveCount(0);
      await expect(teamCard(other, unrelated.name)).toBeVisible();
      expect(theme.current).toEqual(applied);
    });
  } finally {
    await second.close();
  }
});

test("HUB-J10 reduced motion zeroes every duration, an agent theme's too (cas-6a6f)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const theme = new ThemeDouble("atlas");
  theme.agentSets(FOREST, SUPERVISOR);
  await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  await journey.stage("Reduced motion zeroes every duration, an agent theme's too", async () => {
    await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" });
    await journey.open();
    await expect(html(page)).toHaveAttribute("data-theme", "custom");
    await openCommands(page);
    await commandPalette(page).locator('[data-palette-action="appearance"]').click();
    await expect(appearanceSheet(page)).toBeVisible();
    const row = ".palette-command", button = ".appearance-actions button";
    expect(await durations(page, row), "the agent's standard pace moves chrome in 120ms").toEqual(["0.12s"]);
    expect(await durations(page, button)).toEqual(["0.12s"]);
    await page.emulateMedia({ reducedMotion: "reduce" });
    for (const selector of [row, button]) expect(await durations(page, selector), `${selector} stands still`).toEqual(["0s"]);
  });
});

const DRIFT = `.conversation-shell::before { content: ""; position: fixed; z-index: -1; inset: 0; pointer-events: none; background: var(--bg-active); animation: journey-drift 60s linear infinite; }
@keyframes journey-drift { to { transform: translateX(-50%); } }
.obj.t-a :is(.obj-body, .obj-foot) { background: rgb(1, 2, 3) !important; }`;
const drifting = (page: Page) => page.evaluate(() => document.getAnimations().filter((animation) => (animation as CSSAnimation).animationName === "journey-drift").length);

test("HUB-J10 an agent theme's own CSS moves the backdrop inside the rails (cas-46e0)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const theme = new ThemeDouble("atlas");
  theme.agentSets({ ...FOREST, css: DRIFT }, SUPERVISOR);
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  await journey.stage("An agent theme's own CSS moves the backdrop inside the rails", async () => {
    await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" });
    await journey.open();
    await conversationRow(page).click();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000, message: "the conversation socket never opened before the supervisor's question" }).toBe(true);
    hub.supervisorSays(PELICAN, "Fix the gate in this patch or send it back for review?", { kind: "ask", options: ["Fix the gate", "Send for review"] });
    const card = page.getByRole("log").locator(".obj.t-a .obj-body");
    await expect(card).toBeVisible();
    await expect.poll(() => drifting(page), { message: "the theme's backdrop animates" }).toBe(1);
    await expect(card, "the open needs-you card keeps its amber fill").toHaveCSS("background-color", "rgb(244, 183, 64)");
    await page.emulateMedia({ reducedMotion: "reduce" });
    await expect.poll(() => drifting(page), { message: "reduced motion holds the backdrop" }).toBe(0);
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await expect.poll(() => drifting(page)).toBe(1);
    await eventsOpen(page);
    theme.agentSets({ ...FOREST, name: "Forest still", css: DRIFT, motion: { ...FOREST.motion, pace: "still" } }, SUPERVISOR);
    await expect(html(page)).toHaveAttribute("data-theme-pace", "still");
    expect(await drifting(page), "pace still holds the backdrop").toBe(0);
  });
});

test("HUB-J10 Ctrl+Alt+0 restores the default with the hub unreachable (cas-6a6f)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const theme = new ThemeDouble("atlas");
  theme.agentSets(FOREST, SUPERVISOR);
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  await journey.stage("Ctrl+Alt+0 restores the default with the hub unreachable", async () => {
    await page.emulateMedia({ colorScheme: "light" });
    await journey.open();
    await expect(html(page)).toHaveAttribute("data-theme", "custom");
    await hub.down("atlas", { sockets: "close" });
    await page.keyboard.press("Control+Alt+0");
    await expect(html(page)).not.toHaveAttribute("data-theme");
    await expect(html(page)).not.toHaveAttribute("data-colourway");
    expect(theme.current?.author.name, "the unreachable hub kept the agent's theme").toBe(SUPERVISOR.name);
    // The machine comes back: the choice made while it was away reaches it.
    await hub.up("atlas");
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    await expect.poll(() => theme.current?.id, { timeout: 30_000 }).toBe("colourway:slate");
    await expect(html(page)).not.toHaveAttribute("data-theme");
  });
});

test("HUB-J10 an agent theme and the Appearance sheet run under the hosted policy (cas-6a6f)", journeyPart, async ({ page, journey, baseURL }) => {
  if (await phoneLayout(page)) return;
  const origin = new URL(baseURL!).origin;
  await page.addInitScript(() => {
    const violations: Array<{ directive: string; blocked: string }> = [];
    (window as unknown as { themeCspViolations: typeof violations }).themeCspViolations = violations;
    addEventListener("securitypolicyviolation", (event) => violations.push({ directive: event.effectiveDirective, blocked: event.blockedURI }));
  });
  // The hosted hub's policy, as the rich-content journey applies it to the static bundle.
  await page.route(`${origin}/commander/`, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, headers: { ...response.headers(), "content-security-policy": "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; media-src 'self'; font-src 'self'; connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:*; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; worker-src 'self'; manifest-src 'self'" } });
  });
  const theme = new ThemeDouble("atlas");
  theme.agentSets(FOREST, SUPERVISOR);
  await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  await journey.stage("An agent theme and the Appearance sheet run under the hosted policy", async () => {
    await page.emulateMedia({ colorScheme: "light" });
    await journey.open();
    await expect(html(page)).toHaveAttribute("data-theme", "custom");
    await expect.poll(() => canvas(page), { message: "the adopted sheet paints under style-src 'self'" }).toBe(FOREST_CANVAS);
    await page.getByTestId("theme-chip").getByRole("button", { name: /^Theme: / }).click();
    await expect(appearanceSheet(page)).toBeVisible();
    await expect(appearanceSheet(page).getByTestId("appearance-verdict")).toContainText(SUPERVISOR.name);
    expect(await page.evaluate(() => (window as unknown as { themeCspViolations: unknown[] }).themeCspViolations)).toEqual([]);
  });
});

// cas-a4b12: a theme's scene is script an agent wrote, framed behind the panels.
const sceneTheme = (name: string, scene: string) => ({ ...FOREST, name, scene });
const CLAW_CLIP = readFileSync(new URL("../../scenes/claw-clip.html", import.meta.url), "utf8");
const MERGE_CAT = readFileSync(new URL("../../scenes/merge-cat.html", import.meta.url), "utf8");
const sceneFrame = (page: Page) => page.locator("iframe.scene-frame");
const insideScene = (page: Page) => page.frameLocator("iframe.scene-frame").frameLocator("iframe").locator("html");
const sceneAnimations = (page: Page) => insideScene(page).evaluate(() => document.getAnimations().filter((animation) => animation.playState === "running").length);
// A scene that answers each heartbeat after burning `ms` of its own time, as a heavy one would.
const heavyScene = (ms: number) => `<!doctype html><script>addEventListener("message", function hello(event) {
  if (event.source !== parent || event.data?.scene !== "hello" || event.data.version !== 1 || event.ports.length !== 1) return;
  removeEventListener("message", hello);
  const port = event.ports[0]; port.onmessage = ({data}) => {
    if (data?.scene !== "ping") return;
    const t = Date.now(); while (Date.now() - t < ${ms}) {}
    port.postMessage({ scene: "pong", frames: 1, work: ${ms} });
  }; port.start();
});</script>`;

test("HUB-J10 a merge sends the scene's cat walking and evening darkens its sky (cas-8319)", journeyPart, async ({ page, journey }, testInfo) => {
  test.skip(await phoneLayout(page), "the desktop scene capture owns this fixture walk");
  const theme = new ThemeDouble("atlas");
  theme.agentSets(sceneTheme("Cat at dusk", MERGE_CAT), SUPERVISOR);
  const progress = { total: 3, merged: 0, merges_per_hour: 0, last_merged_at: null as string | null };
  const world = {
    agents: [],
    tasks: [{ id: "cas-cat", title: "Cat scene", status: "awaiting_merge", epic_id: "cas-scene", delivery_state: undefined as "merged" | undefined, updated_at: new Date(journeyNow()).toISOString() }],
    epics: [{ id: "cas-scene", progress }], focused_epic: "cas-scene", spawnNames: [],
  };
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme, fleet: { [PELICAN]: world } });
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" });
  const afternoon = new Date(journeyNow()); afternoon.setUTCHours(12, 0, 0, 0);
  await page.clock.setSystemTime(afternoon);
  const cat = page.frameLocator("iframe.scene-frame").frameLocator("iframe").locator("#cat");
  const position = () => cat.evaluate(node => getComputedStyle(node).transform);
  const signalMerge = async () => {
    progress.merged++;
    progress.last_merged_at = new Date(journeyNow()).toISOString();
    world.tasks[0]!.delivery_state = "merged";
    await hub.emitMachineEvent("atlas", "fleet_changed", PELICAN);
    await expect(page.getByText(`${progress.merged} of ${progress.total} merged`, { exact: true })).toBeVisible();
  };
  let scenePolicy: string | undefined;
  page.on("response", response => {
    if (new URL(response.url()).pathname.endsWith("/scene")) scenePolicy = response.headers()["content-security-policy"];
  });
  let resting: string;
  await journey.stage("The scene receives only an anonymous count and the local afternoon bucket", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(page.getByTestId("status-task").filter({ hasText: "cas-cat" })).toBeVisible();
    await expect(insideScene(page)).toHaveAttribute("data-time", "afternoon");
    await expect(insideScene(page)).toHaveAttribute("data-needs-you", "0");
    await expect(sceneFrame(page)).toHaveAttribute("sandbox", "allow-scripts allow-same-origin");
    expect(scenePolicy).toBe(`sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; worker-src blob:; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors ${new URL(page.url()).origin} 'self'`);
    await expect(insideScene(page)).not.toHaveClass(/\bwalking\b/);
    resting = await position();
    await testInfo.attach("scene-before-merge.png", { body: await sceneFrame(page).screenshot(), contentType: "image/png" });
  });
  await journey.stage("A scene posting commands to its parent changes nothing", async () => {
    const commander = () => page.evaluate(() => ({
      url: location.href, scheme: document.documentElement.dataset.scheme,
      theme: document.documentElement.style.cssText,
      storage: Object.fromEntries(Object.keys(localStorage).map(key => [key, localStorage.getItem(key)])),
    }));
    const before = await commander();
    const operations = [...hub.operations];
    await cat.evaluate(() => {
      for (const message of [
        { scene: "state", dark: true, paused: true, still: true },
        { scene: "signal", version: 1, type: "merge-landed" },
        { scene: "signal", version: 1, type: "needs-you", count: 99 },
        { action: "theme_changed", colourway: "moss", revision: 99 },
        { action: "request_merge", task_id: "cas-cat" },
        { scene: "pong", frames: 60, work: 0 },
        { scene: "pong", frames: 1, work: 999, action: "request_merge" },
      ]) for (let i = 0; i < 3; i++) parent.postMessage(message, "*");
    });
    await page.evaluate(() => new Promise<void>(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
    expect(await commander()).toEqual(before);
    expect(hub.operations).toEqual(operations);
    await expect(sceneFrame(page)).toHaveCount(1);
    await expect(insideScene(page)).not.toHaveClass(/\bwalking\b/);
  });
  await journey.stage("A real status refresh observes the merge and the cat walks", async () => {
    await signalMerge();
    await expect(insideScene(page)).toHaveClass(/\bwalking\b/);
    await expect.poll(position, { message: "the cat moves after Commander's merge signal" }).not.toBe(resting);
    // Capture a deterministic point in the scene's real animation, also when CI omits stage recording.
    await cat.evaluate(node => { for (const animation of node.getAnimations()) { animation.pause(); animation.currentTime = 3000; } });
    await testInfo.attach("scene-merge-landed.png", { body: await sceneFrame(page).screenshot(), contentType: "image/png" });
    await cat.evaluate(node => { for (const animation of node.getAnimations()) animation.play(); });
  });
  await journey.stage("Evening changes the sky and reduced motion stills the cat", async () => {
    const before = await page.frameLocator("iframe.scene-frame").frameLocator("iframe").locator("body").evaluate(node => getComputedStyle(node).backgroundImage);
    await expect.poll(() => sceneAnimations(page)).toBeGreaterThan(0);
    await page.evaluate(() => {
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(insideScene(page)).toHaveClass(/\bpaused\b/);
    expect(await sceneAnimations(page)).toBe(0);
    await signalMerge();
    expect(await sceneAnimations(page)).toBe(0);
    const evening = new Date(journeyNow()); evening.setUTCHours(18, 0, 0, 0);
    await page.clock.setSystemTime(evening);
    await page.evaluate(() => {
      Reflect.deleteProperty(document, "hidden");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(insideScene(page)).not.toHaveClass(/\bpaused\b/);
    await expect.poll(() => sceneAnimations(page)).toBeGreaterThan(0);
    await expect(insideScene(page)).toHaveAttribute("data-time", "evening");
    const after = await page.frameLocator("iframe.scene-frame").frameLocator("iframe").locator("body").evaluate(node => getComputedStyle(node).backgroundImage);
    expect(after).not.toBe(before);
    await page.emulateMedia({ reducedMotion: "reduce" });
    await expect(insideScene(page)).toHaveClass(/\bstill\b/);
    expect(await sceneAnimations(page)).toBe(0);
    const still = await position();
    await signalMerge();
    expect(await sceneAnimations(page)).toBe(0);
    expect(await position()).toBe(still);
    await testInfo.attach("scene-evening-still.png", { body: await sceneFrame(page).screenshot(), contentType: "image/png" });
  });
});

test("HUB-J10 an agent's scene plays behind the panels, follows the screen and stills on request (cas-a4b12)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const theme = new ThemeDouble("atlas");
  theme.answer("PUT", "/v1/theme", { colourway: "moss" });
  theme.agentSets(sceneTheme("Blustery day", CLAW_CLIP), SUPERVISOR);
  await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" });

  await journey.stage("An agent's scene plays behind the panels", async () => {
    await journey.open();
    const frame = sceneFrame(page);
    await expect(frame).toHaveCount(1);
    await expect(frame).toHaveAttribute("sandbox", "allow-scripts allow-same-origin");
    await expect(frame).toHaveAttribute("aria-hidden", "true");
    await expect(frame).toHaveCSS("pointer-events", "none");
    await expect(frame).toHaveCSS("z-index", "-1");
    await expect(insideScene(page)).toHaveClass(/\bready\b/);
    await expect.poll(() => sceneAnimations(page), { message: "the scene's own animations run" }).toBeGreaterThan(0);
    // The page lets the scene show; nothing in front of the frame takes a click meant for the panel.
    await expect(html(page)).toHaveAttribute("data-scene", "");
    await expect(page.locator("body")).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
    await expect(page.getByTestId("theme-chip")).toContainText(SUPERVISOR.name);
    await expect(page.getByTestId("theme-chip")).not.toContainText("scene paused");
    await conversationRow(page).click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
  });

  await journey.stage("The scene follows dark and the narrow screen", async () => {
    await expect(insideScene(page)).not.toHaveClass(/\bdark\b/);
    await page.emulateMedia({ colorScheme: "dark" });
    await expect(insideScene(page)).toHaveClass(/\bdark\b/);
    await expect(insideScene(page)).not.toHaveClass(/\blite\b/);
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(insideScene(page)).toHaveClass(/\blite\b/);
    await expect(sceneFrame(page)).toHaveCount(1);
    await page.setViewportSize({ width: 1280, height: 720 });
    await expect(insideScene(page)).not.toHaveClass(/\blite\b/);
  });

  await journey.stage("Reduced motion stills the scene", async () => {
    await expect.poll(() => sceneAnimations(page)).toBeGreaterThan(0);
    await page.evaluate(() => {
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(insideScene(page)).toHaveClass(/\bpaused\b/);
    expect(await sceneAnimations(page)).toBe(0);
    await page.evaluate(() => {
      Reflect.deleteProperty(document, "hidden");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(insideScene(page)).not.toHaveClass(/\bpaused\b/);
    await expect.poll(() => sceneAnimations(page)).toBeGreaterThan(0);
    await page.emulateMedia({ reducedMotion: "reduce" });
    await expect(insideScene(page)).toHaveClass(/\bstill\b/);
    expect(await sceneAnimations(page), "a still scene runs no animation").toBe(0);
    await expect(sceneFrame(page)).toHaveCount(1);
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await expect(insideScene(page)).not.toHaveClass(/\bstill\b/);
    await expect.poll(() => sceneAnimations(page)).toBeGreaterThan(0);
  });

  await journey.stage("Revert takes the scene away", async () => {
    await page.getByTestId("theme-chip").getByRole("button", { name: "Revert" }).click();
    await expect(html(page)).toHaveAttribute("data-colourway", "moss");
    await expect(sceneFrame(page)).toHaveCount(0);
    await expect(html(page)).not.toHaveAttribute("data-scene");
  });
});

// cas-38fff165: Tank Mode hides Commander so the whole scene shows. The echo, beside the scene's own listener on the
// same port, marks the document with what Commander told it and counts heartbeats, so the walk can step the clock.
const SCENE_ECHO = `<script>addEventListener("message", event => {
  const port = event.ports[0], root = document.documentElement;
  if (event.source !== parent || !port) return;
  port.addEventListener("message", ({ data }) => {
    if (data?.scene === "state") root.classList.toggle("ambient", data.ambient === true);
    else if (data?.scene === "ping") root.dataset.pings = String(Number(root.dataset.pings ?? 0) + 1);
  });
});</script>`;

test("HUB-J10 Tank Mode shows the whole scene and wakes on input, a new request or the scene going (cas-38fff165)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const theme = new ThemeDouble("atlas");
  // Bundled assets give the held response its longer load time.
  theme.agentSets(Object.assign(sceneTheme("Blustery day", CLAW_CLIP + SCENE_ECHO), { scene_assets: { reef: { id: "1234567890abcdef", media_type: "application/octet-stream", bytes: 14 } } }), SUPERVISOR);
  const hub = await journey.hub({ machines: [ATLAS, STUDIO], paired: ["atlas", "studio"], theme });
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" });
  const app = page.locator("#app");
  const rows = page.getByRole("navigation", { name: "Choose a supervisor" });
  const needsYou = page.getByRole("region", { name: "Needs you" });
  const shortcut = (project: string) => needsYou.getByRole("button", { name: new RegExp(`^${project}`) });
  const otherRow = rows.getByRole("button", { name: /^gabber-studio on / });
  const search = page.getByRole("searchbox", { name: "Search conversations" });
  const thread = page.getByTestId("conversation-thread");
  const exit = page.getByRole("button", { name: /Exit Tank Mode$/ });
  const toggle = page.getByTestId("theme-chip").getByRole("button", { name: "Tank Mode" });
  const draft = page.getByRole("textbox", { name: "Your message" });
  const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
  const hidden = async () => {
    await expect(html(page)).toHaveAttribute("data-ambient", "");
    await expect(app).toHaveCSS("opacity", "0");
    await expect(app).toHaveAttribute("inert", "");
    await expect(insideScene(page)).toHaveClass(/\bambient\b/);
    await expect(exit).toBeFocused();
  };
  const back = async (scene = true) => {
    await expect(html(page)).not.toHaveAttribute("data-ambient");
    await expect(app).toHaveCSS("opacity", "1");
    await expect(app).not.toHaveAttribute("inert");
    await expect(exit).toHaveCount(0);
    if (scene) await expect(insideScene(page)).not.toHaveClass(/\bambient\b/);
  };
  // The scene's watchdog reads the same clock, so idle time passes a heartbeat at a time, each one heard.
  let reef = 0;
  const idleFor = async (seconds: number) => {
    for (let second = 0; second < seconds; second++) {
      const heard = await insideScene(page).getAttribute("data-pings");
      await page.clock.fastForward(1000);
      await expect(insideScene(page)).not.toHaveAttribute("data-pings", heard ?? "");
    }
  };

  await journey.stage("Commander stays while the scene is still loading", async () => {
    let release!: () => void;
    const held = new Promise<void>(resolve => { release = resolve; });
    await page.route("**/v1/scenes/**/wrapper", async route => { await held; await route.fallback(); });
    await journey.open();
    await expect(sceneFrame(page)).toHaveCount(1);
    await page.keyboard.press("Control+Alt+a");
    await expect(html(page)).not.toHaveAttribute("data-ambient");
    await expect(app).not.toHaveAttribute("inert");
    await expect(toggle).toBeHidden();
    release();
    await expect(insideScene(page)).toHaveClass(/\bready\b/);
  });

  // Each stage ends on its screenshot: this one is the page before Tank Mode, the next one the page in it.
  await journey.stage("The look control offers Tank Mode while a scene plays", async () => {
    // Both conversations are visited, so each one's supervisor can ask from here on.
    await otherRow.click();
    await expect.poll(() => hub.hasSocket(OTTER), { timeout: 15_000, message: "Tank Mode second conversation socket never opened" }).toBe(true);
    await conversationRow(page).click();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000, message: "Tank Mode conversation socket never opened" }).toBe(true);
    await expect(insideScene(page)).toHaveClass(/\bready\b/);
    await expect(toggle).toBeVisible();
    await expect(toggle).toHaveAccessibleDescription(/Ctrl\+Alt\+A/);
    await draft.fill("Half a thought");
  });

  await journey.stage("Ctrl+Alt+A hides Commander and the scene has the whole page", async () => {
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    await expect(draft).toHaveValue("Half a thought");
  });

  await journey.stage("A held key wakes Commander once, with the draft and focus where they were", async () => {
    await page.keyboard.down("Enter");
    await back();
    await expect(draft).toBeFocused();
    // Another key goes down and up while Enter is still held: Enter stays spent until its own release.
    await page.keyboard.down("ArrowLeft");
    for (let repeat = 0; repeat < 3; repeat++) await page.keyboard.down("Enter");
    await page.keyboard.up("ArrowLeft");
    for (let repeat = 0; repeat < 3; repeat++) await page.keyboard.down("Enter");
    await page.keyboard.up("Enter");
    await expect(draft, "the held key that woke Commander sent nothing").toHaveValue("Half a thought");
    expect(hub.sends).toHaveLength(0);
  });

  await journey.stage("The look control starts it and a double-click wakes without pressing what is under it", async () => {
    await toggle.click();
    await hidden();
    const box = (await send.boundingBox())!;
    await page.mouse.dblclick(box.x + box.width / 2, box.y + box.height / 2);
    await back();
    await expect(draft, "neither click reached Send").toHaveValue("Half a thought");
    expect(hub.sends).toHaveLength(0);
    await expect(toggle).toBeFocused();
    // Over another conversation's row, which opens on its press alone when no click follows it.
    await toggle.click();
    await hidden();
    const row = (await otherRow.boundingBox())!;
    await page.mouse.dblclick(row.x + row.width / 2, row.y + row.height / 2);
    await back();
    await expect(toggle).toBeFocused();
    await expect(send, "the second press opened no other conversation").toBeVisible();
    await expect(draft).toHaveValue("Half a thought");
    expect(hub.sends).toHaveLength(0);
  });

  await journey.stage("Idle time chosen in Appearance starts it", async () => {
    await page.getByTestId("theme-chip").getByRole("button", { name: /^Theme: Blustery day/ }).click();
    const sheet = page.getByRole("dialog", { name: "Appearance" });
    const idle = sheet.getByRole("group", { name: "Tank Mode when idle" });
    await expect(idle.getByRole("radio", { name: "Off" }), "idle Tank Mode is off until chosen").toBeChecked();
    await idle.getByRole("radio", { name: "1 minute" }).check();
    await sheet.getByRole("button", { name: "Close appearance" }).click();
    await expect(sheet).toBeHidden();
    await idleFor(30);
    await back();
    await idleFor(31);
    await hidden();
    await page.keyboard.press("Escape");
    await back();
  });

  await journey.stage("A reply and a failure notice from behind the scene are both there on waking", async () => {
    await page.route("**/chunk-launch-*.js", route => route.abort("failed"));
    await page.getByRole("button", { name: "New session", exact: true }).click();
    const notice = page.locator("#toast");
    const dismiss = notice.getByRole("button", { name: "Dismiss notice" });
    await expect(dismiss).toBeVisible();
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    hub.supervisorSays(PELICAN, "The reef build is green.", { kind: "status" });
    const unread = conversationRow(page).getByLabel("1 unread");
    await expect(unread, "a reply behind the scene is not read").toHaveCount(1);
    const box = (await dismiss.boundingBox())!;
    await page.mouse.dblclick(box.x + box.width / 2, box.y + box.height / 2);
    await back();
    await expect(thread).toContainText("The reef build is green.");
    await expect(unread, "on screen again, it is read").toHaveCount(0);
    await expect(notice).toContainText("Could not open New session.");
    await dismiss.click();
    await expect(notice).toBeHidden();
  });

  await journey.stage("A reply stays unread behind Team or in a hidden tab until its conversation is on screen", async () => {
    const unread = conversationRow(page).getByLabel("1 unread");
    await page.getByRole("tab", { name: "Team" }).click();
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    hub.supervisorSays(PELICAN, "The kelp build is green.", { kind: "status" });
    await expect(unread).toHaveCount(1);
    await page.keyboard.press("Escape");
    await back();
    await expect(thread).toBeHidden();
    await expect(unread, "Commander is back on Team, not on the conversation").toBeVisible();
    await page.getByRole("tab", { name: "Conversation" }).click();
    await expect(thread).toContainText("The kelp build is green.");
    await expect(unread).toHaveCount(0);
    await page.evaluate(() => {
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    hub.supervisorSays(PELICAN, "The tide build is green.", { kind: "status" });
    await expect(unread).toHaveCount(1);
    await page.evaluate(() => {
      Reflect.deleteProperty(document, "hidden");
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(unread).toHaveCount(0);
  });

  await journey.stage("The shortcut and a modifier alone each wake Commander", async () => {
    for (const key of ["Control+Alt+a", "Shift"]) {
      await page.keyboard.press("Control+Alt+a");
      await hidden();
      await page.keyboard.press(key);
      await back();
    }
  });

  await journey.stage("A new request wakes Commander onto it", async () => {
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    reef = hub.supervisorSays(PELICAN, "Ship the reef tonight or hold it?", { kind: "ask", options: ["Ship it", "Hold it"] });
    await back();
    await expect(shortcut("cas-src")).toContainText("Ship the reef tonight or hold it?");
    await expect(shortcut("cas-src")).toBeFocused();
  });

  await journey.stage("A request already waiting stays in sight and idle never hides it", async () => {
    await idleFor(61);
    await back();
    // A search that leaves nobody waiting on screen takes the Needs you section away, not the request.
    await search.fill("gabber");
    await expect(needsYou).toHaveCount(0);
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    await expect(exit).toHaveAccessibleName("1 waiting on you · Exit Tank Mode");
    // Past the moment the button shows itself for: the count holds it in sight.
    await idleFor(3);
    await expect(exit).toHaveCSS("opacity", "1");
  });

  await journey.stage("A request that takes another's place wakes Commander with the count unchanged", async () => {
    // One history page, as the daemon sends it: the first request is settled and a second one is open.
    const kelp = { notification_id: reef + 1, reply_to: null, message: "Plant the kelp now or after the tide?", summary: "", device_id: "journey-device", attachments: [], session: PELICAN, at: new Date(journeyNow()).toISOString(), kind: "ask", options: ["Now", "After the tide"] };
    hub.send(PELICAN, { ConversationHistory: { request_id: "tank-mode-settled", messages: [], replies: [kelp], open_attention: [kelp], has_earlier: false } });
    await back();
    await expect(shortcut("cas-src")).toContainText("Plant the kelp now or after the tide?");
    await expect(shortcut("cas-src").getByLabel("1 waiting")).toBeVisible();
    await expect(shortcut("cas-src")).toBeFocused();
    await expect(search, "the search that hid the request gave way").toHaveValue("");
  });

  await journey.stage("Another conversation's request wakes Commander onto its own shortcut", async () => {
    // A search that hides the asking conversation gives way to its request.
    await search.fill("cas-src");
    await expect(otherRow).toBeHidden();
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    hub.supervisorSays(OTTER, "Feed the otters before the demo?", { kind: "ask", options: ["Feed them", "After"] });
    await back();
    await expect(needsYou.getByRole("button")).toHaveCount(2);
    await expect(shortcut("gabber-studio")).toContainText("Feed the otters before the demo?");
    await expect(shortcut("gabber-studio"), "focus is on the conversation that asked, not the first one waiting").toBeFocused();
    await expect(search).toHaveValue("");
  });

  await journey.stage("On a phone a request leaves another conversation's thread for its shortcut", async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(send).toBeVisible();
    await expect(rows).toBeHidden();
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    hub.supervisorSays(OTTER, "Otters fed. Start the demo?", { kind: "ask", options: ["Start", "Wait"] });
    await back();
    await expect(send).toBeHidden();
    await expect(shortcut("gabber-studio")).toBeVisible();
    await expect(shortcut("gabber-studio")).toBeFocused();
  });

  await journey.stage("On a phone the open conversation's request lands on its thread, or on its shortcut when Team hides the thread", async () => {
    await conversationRow(page).click();
    await expect(send).toBeVisible();
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    hub.supervisorSays(PELICAN, "Tide is in. Plant now?", { kind: "ask", options: ["Plant", "Wait"] });
    await back();
    await expect(thread).toContainText("Tide is in. Plant now?");
    await expect(thread).toBeFocused();
    await expect(send, "the conversation stays open").toBeVisible();
    await page.getByRole("tab", { name: "Team" }).click();
    await expect(thread).toBeHidden();
    await page.keyboard.press("Control+Alt+a");
    await hidden();
    hub.supervisorSays(PELICAN, "Kelp is planted. Open the gate?", { kind: "ask", options: ["Open", "Keep shut"] });
    await back();
    await expect(shortcut("cas-src")).toBeVisible();
    await expect(shortcut("cas-src").getByLabel("3 waiting")).toBeVisible();
    await expect(shortcut("cas-src")).toBeFocused();
    await expect(rows, "the draft is kept").toContainText("Half a thought");
    expect(hub.sends).toHaveLength(0);
  });

  await journey.stage("On a phone a tap wakes it and reduced motion drops the fade", async () => {
    await expect(app).not.toHaveCSS("transition-duration", "0s");
    await page.emulateMedia({ reducedMotion: "reduce" });
    await expect(app).toHaveCSS("transition-duration", "0s");
    await toggle.click();
    await hidden();
    await expect(insideScene(page)).toHaveClass(/\bstill\b/);
    await page.mouse.click(195, 300);
    await back();
    await expect(toggle).toBeFocused();
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await page.setViewportSize({ width: 1280, height: 720 });
  });

  await journey.stage("Losing the scene wakes Commander and Tank Mode is no longer offered", async () => {
    await toggle.click();
    await hidden();
    // Forced colours draws no scene: turned on mid-mode it is the scene going out of sight.
    await page.emulateMedia({ forcedColors: "active" });
    await back(false);
    await expect(sceneFrame(page)).toBeHidden();
    await expect(toggle).toBeHidden();
    await page.emulateMedia({ forcedColors: "none" });
    await toggle.click();
    await hidden();
    theme.agentSets({ ...FOREST, name: "Plain forest" }, SUPERVISOR);
    await back(false);
    await expect(sceneFrame(page)).toHaveCount(0);
    await expect(toggle).toBeHidden();
    await expect(page.locator("body"), "focus is on a control, not dropped on the page").not.toBeFocused();
    await page.keyboard.press("Control+Alt+a");
    await expect(html(page)).not.toHaveAttribute("data-ambient");
    await expect(app).toHaveCSS("opacity", "1");
  });
});

test("HUB-J10 a scene that hangs, overruns or wanders off is taken away and the header says so (cas-a4b12)", journeyPart, async ({ page, journey }) => {
  if (await phoneLayout(page)) return;
  const theme = new ThemeDouble("atlas");
  theme.agentSets(sceneTheme("Stuck scene", "<!doctype html><script>while (true) {}</script>"), SUPERVISOR);
  await journey.hub({ machines: [ATLAS], paired: ["atlas"], theme });
  // After the hub double, whose own routes would otherwise answer first.
  const elsewhere: string[] = [];
  await page.route("https://elsewhere.test/**", (route) => { elsewhere.push(route.request().url()); return route.fulfill({ contentType: "text/html", body: "<p>elsewhere</p>" }); });
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "no-preference" });
  const paused = page.getByTestId("theme-chip");

  await journey.stage("A scene that stops answering is taken away while the panels stay usable", async () => {
    await journey.open();
    await expect(sceneFrame(page)).toHaveCount(1);
    // Its loop never ends; the panels answer all the same, and after three silent seconds the frame goes.
    await conversationRow(page).click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(paused).toContainText("scene paused", { timeout: 15_000 });
    await expect(sceneFrame(page)).toHaveCount(0);
    await expect(html(page)).not.toHaveAttribute("data-scene");
    await expect(paused).toContainText(SUPERVISOR.name);
    await expect(html(page)).toHaveAttribute("data-theme", "custom");
  });

  await journey.stage("A scene that overruns its frame budget is taken away", async () => {
    await eventsOpen(page);
    theme.agentSets(sceneTheme("Heavy scene", heavyScene(600)), SUPERVISOR);
    await expect(paused).toContainText("Heavy scene");
    await expect(paused).toContainText("scene paused", { timeout: 20_000 });
    await expect(sceneFrame(page)).toHaveCount(0);
  });

  await journey.stage("A scene that navigates itself away is taken away", async () => {
    theme.agentSets(sceneTheme("Wandering scene", `<!doctype html><script>addEventListener("message", () => { location.href = "https://elsewhere.test/"; }, { once: true });</script>`), SUPERVISOR);
    await expect(paused).toContainText("Wandering scene");
    await expect(paused).toContainText("scene paused", { timeout: 15_000 });
    await expect(sceneFrame(page)).toHaveCount(0);
    expect(elsewhere, "the wrapper prevents the foreign navigation").toEqual([]);
  });

  await page.evaluate(() => {
    const received: unknown[] = [];
    Object.assign(window, { attackPorts: received });
    addEventListener("message", event => { if (event.data?.attackPort === true) received.push(event.data); });
  });
  const refuseNavigation = async (name: string, attack: string) => {
    theme.agentSets(sceneTheme(name, `<!doctype html><script>
      addEventListener("message", event => { if (event.ports.length) top.postMessage({attackPort:true}, "*"); });
      ${attack}</script>`), SUPERVISOR);
    await expect(paused).toContainText(name);
    await expect(paused).toContainText("scene paused", { timeout: 15_000 });
    await expect(sceneFrame(page)).toHaveCount(0);
    expect(elsewhere, "neither attack reaches the foreign receiver").toEqual([]);
    expect(await page.evaluate(() => (window as unknown as { attackPorts: unknown[] }).attackPorts)).toEqual([]);
  };
  await journey.stage("Parsing navigation cannot receive a port or signals at a foreign destination", () => refuseNavigation(
    "Parsing navigation", 'location.href = "https://elsewhere.test/parsing"; while (true) {}',
  ));
  await journey.stage("Load-handler navigation cannot receive a port or signals at a foreign destination", () => refuseNavigation(
    "Load-handler navigation", 'addEventListener("load", () => { location.href = "https://elsewhere.test/onload"; });',
  ));

  await journey.stage("Foreign window and port pongs cannot keep a silent scene alive", async () => {
    theme.agentSets(sceneTheme("Forged heartbeat", `<!doctype html><script>
      setInterval(() => top.postMessage({scene:"pong",frames:60,work:0}, "*"), 100);
      addEventListener("message", function hello(event) {
        if (event.source !== parent || event.data?.scene !== "hello") return;
        removeEventListener("message", hello);
        const port = event.ports[0];
        setInterval(() => port.postMessage({scene:"pong",frames:60,work:0,origin:"foreign"}), 100);
      });</script>`), SUPERVISOR);
    await expect(paused).toContainText("Forged heartbeat");
    await expect(paused).toContainText("scene paused", { timeout: 15_000 });
    await expect(sceneFrame(page)).toHaveCount(0);
    expect(elsewhere).toEqual([]);
  });
});
