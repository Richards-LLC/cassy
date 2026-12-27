import { test, expect } from "@playwright/test";

test.describe("Test group", () => {
  test("seed", async ({ page }) => {
    await page.goto("/?fixture=conversation-composer");
    await expect(page.locator("#app")).not.toBeEmpty();
  });
});
