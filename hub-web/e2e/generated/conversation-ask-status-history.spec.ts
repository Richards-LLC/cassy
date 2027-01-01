import { test, expect } from "@playwright/test";


test.describe("Conversation question", () => {
  test("Both gate updates remain visible alongside the pending ask", async ({ page }) => {
    const pendingAsk = page.getByRole("region", { name: "Waiting on you: question from patient-pelican-9" });
    const blocker = page.getByRole("group", { name: "Blocker from patient-pelican-9" });

    await page.goto("/?fixture=conversation-ask");
    await expect(page.getByText("Gate started · 0 of 14 targets")).toBeVisible();
    await expect(page.getByText("gate 11 of 14 targets green")).toBeVisible();
    await expect(pendingAsk).toBeVisible();
    await expect(blocker).toBeVisible();
  });
});
