import { test, expect } from "./journey";
import { installSpeechStub, speak } from "./hub-double";
import { ATLAS, PELICAN } from "./world";

test("HUB-J6 reply by voice", async ({ page, journey }) => {
  const emojiRequests: string[] = [];
  page.on("request", request => { if (/chunk-emoji-picker/.test(request.url())) emojiRequests.push(request.url()); });
  await installSpeechStub(page);
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const composer = page.getByRole("textbox", { name: "Your message" });

  await journey.stage("Open the conversation", async () => {
    await journey.open();
    await page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / }).click();
    await expect(page.getByRole("button", { name: "Voice input" })).toBeEnabled();
  });

  await journey.stage("Dictate the reply", async () => {
    await page.getByRole("button", { name: "Voice input" }).click();
    await expect(page.getByRole("button", { name: "Voice input" })).toHaveAttribute("aria-pressed", "true");
    await speak(page, "Hold the release until the Mac build is green");
    await expect(composer).toHaveValue("Hold the release until the Mac build is green");
    await expect(page.getByRole("button", { name: "Voice input" })).toHaveAttribute("aria-pressed", "false");
    await expect(composer).toBeFocused();
    const end = "Hold the release until the Mac build is green".length;
    expect(await composer.evaluate((field: HTMLTextAreaElement) => [field.selectionStart, field.selectionEnd])).toEqual([end, end]);
  });

  await journey.stage("Choose emoji at the caret on a phone", async () => {
    expect(emojiRequests).toHaveLength(0);
    await page.setViewportSize({ width: 390, height: 544 });
    await page.emulateMedia({ reducedMotion: "reduce" });
    const trigger = page.getByRole("button", { name: "Insert emoji", exact: true });
    await trigger.focus(); await page.keyboard.press("Enter");
    const dialog = page.getByRole("dialog", { name: "Insert emoji" });
    const search = dialog.getByRole("searchbox", { name: "Search emoji" });
    await expect(search).toBeFocused();
    expect(emojiRequests.length).toBeGreaterThan(0);
    const bounds = await dialog.boundingBox();
    expect(bounds!.x).toBeGreaterThanOrEqual(0); expect(bounds!.y).toBeGreaterThanOrEqual(0);
    expect(bounds!.y + bounds!.height).toBeLessThanOrEqual(544);
    await search.fill("nothing matches this emoji query");
    await expect(dialog.getByRole("status")).toBeVisible();
    await search.fill("thumbs up: medium skin tone");
    await search.press("ArrowDown");
    await expect(dialog.getByRole("button", { name: "thumbs up: medium skin tone", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(composer).toHaveValue("Hold the release until the Mac build is green👍🏽");
    await expect(composer).toBeFocused();
    await trigger.click();
    await expect(dialog.getByRole("group", { name: "Recent emoji" }).getByRole("button", { name: "thumbs up: medium skin tone", exact: true })).toBeVisible();
    await page.keyboard.press("Escape"); await expect(trigger).toBeFocused();
    await expect(dialog).toHaveCount(0);
    await page.setViewportSize({ width: 1280, height: 800 });
    await expect(page.locator("#conversation-more-menu :is([role^=menuitem], [tabindex='-1'])")).toHaveCount(0);
    await composer.focus();
  });

  await journey.stage("Type a version number", async () => {
    const [field, inter] = await composer.evaluate(async (box: HTMLTextAreaElement) => {
      await document.fonts.ready;
      const width = (from: HTMLElement | null) => {
        const probe = document.createElement("span");
        probe.textContent = "4.13 #5 *7";
        probe.style.position = "absolute";
        probe.style.whiteSpace = "pre";
        if (from) {
          const style = getComputedStyle(from);
          probe.style.font = style.font;
          probe.style.setProperty("font-variant-emoji", style.getPropertyValue("font-variant-emoji"));
        } else probe.style.font = `${getComputedStyle(box).fontSize} Inter`;
        document.body.append(probe);
        const measured = probe.getBoundingClientRect().width;
        probe.remove();
        return measured;
      };
      return [width(box), width(null)];
    });
    expect(Math.abs(field - inter)).toBeLessThan(0.5);
  });

  await journey.stage("Review and send", async () => {
    await page.keyboard.type(".");
    const sent = hub.nextSend();
    await page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }).click();
    expect((await sent).text).toBe("Hold the release until the Mac build is green👍🏽.");
    hub.answerLatest(PELICAN, "Holding. I will ping you when the Mac lane is green.");
    await expect(page.getByRole("log").getByText("Holding. I will ping you when the Mac lane is green.")).toBeVisible();
  });
});
