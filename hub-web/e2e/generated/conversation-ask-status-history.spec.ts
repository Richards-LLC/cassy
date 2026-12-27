import { test, expect } from "@playwright/test";


test.describe("Conversation question", () => {
  test("Collapsed gate updates expand and collapse without losing the pending ask", async ({ page }) => {
    const showFullUpdate = page.getByRole("button", { name: "Show full update" });
    const showLess = page.getByRole("button", { name: "Show less" });
    const pendingAsk = page.getByRole("region", { name: "Waiting on you: question from patient-pelican-9" });
    const blocker = page.getByRole("group", { name: "Blocker from patient-pelican-9" });
    const condensedProgress = page.locator('.coalesce[data-count="2"][data-expanded="false"]').filter({ hasText: "gate 11 of 14 targets green" });

    await page.goto("/?fixture=conversation-ask");
    await expect(condensedProgress).toBeVisible();
    await expect(showFullUpdate).toBeVisible();
    await expect(pendingAsk).toBeVisible();

    await showFullUpdate.click();
    await expect(page.getByText("Gate started · 0 of 14 targets")).toBeVisible();
    await expect(page.getByText("gate 11 of 14 targets green")).toBeVisible();
    await expect(showLess).toBeVisible();
    await expect(pendingAsk).toBeVisible();

    await showLess.click();
    await expect(condensedProgress).toBeVisible();
    await expect(showFullUpdate).toBeVisible();
    await expect(pendingAsk).toBeVisible();
    await expect(blocker).toBeVisible();
  });
});
