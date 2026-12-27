import { test, expect } from "@playwright/test";


test.describe("Conversation composer", () => {
  test("Composer preserves and edits the seeded draft", async ({ page }) => {
    await page.goto("/?fixture=conversation-composer");
    await expect(page.getByRole("heading", { name: "cas-src", exact: true })).toBeVisible();
    const message = page.getByRole("textbox", { name: "Your message" });
    await expect(message).toHaveValue("Cut 3.26.0 once the gate is green, then post the release notes.");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor" })).toBeVisible();
    const attachment = page.getByRole("button", { name: /Attach a file/ });
    await expect(attachment).toHaveCount(0);
    const conversationLog = page.getByRole("log");
    await expect(conversationLog).toBeVisible();
    const originalLog = await conversationLog.textContent();

    await message.fill("Please verify the gate first.");
    await expect(message).toHaveValue("Please verify the gate first.");
    await expect(message).toBeEditable();
    await expect(conversationLog).toHaveText(originalLog);
    await expect(conversationLog).toBeVisible();

    await message.fill("");
    await expect(message).toBeEmpty();
    await expect(conversationLog).toHaveText(originalLog);
    await expect(attachment).toHaveCount(0);
  });
});
