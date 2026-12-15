import { test, expect } from "@playwright/test";

// cas-239c: on a phone, task tags in a narrow table cell wrap onto two lines;
// stacked tags must keep a visible gap instead of their borders colliding.
test("phone: wrapped task tags in a table cell never touch", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/?fixture=conversation-task-links");
  const tags = page.locator(".evi .reply-task");
  await expect(tags).toHaveCount(4);
  const boxes = await tags.evaluateAll((nodes) => nodes.map((node) => {
    const box = node.getBoundingClientRect();
    return { label: node.textContent ?? "", top: box.top, bottom: box.bottom, left: box.left, right: box.right };
  }));
  expect(boxes.some((box) => box.bottom - box.top > 30), "a tag wraps in the narrow cell").toBe(true);
  for (const [i, a] of boxes.entries()) for (const b of boxes.slice(i + 1)) {
    const sideBySide = a.right <= b.left || b.right <= a.left;
    const gap = Math.max(b.top - a.bottom, a.top - b.bottom);
    if (!sideBySide) expect(gap, `${a.label} and ${b.label} keep a gap`).toBeGreaterThanOrEqual(2);
  }
});

test.describe("touch", () => {
  test.use({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 } });

  // cas-239c review: a tap anywhere inside a tag's visible border opens that tag,
  // never a neighbour stacked above or below it.
  test("phone: a tap inside each task tag reaches that tag", async ({ page }) => {
    await page.goto("/?fixture=conversation-task-links");
    expect(await page.evaluate(() => matchMedia("(pointer: coarse)").matches)).toBe(true);
    const tags = page.locator(".thread .reply-task");
    await expect(tags).toHaveCount(8);
    const misses = await tags.evaluateAll((nodes) => nodes.flatMap((node) => {
      const box = node.getBoundingClientRect();
      const x = box.left + box.width / 2;
      return [box.top + 1, box.top + box.height / 2, box.bottom - 1]
        .filter((y) => document.elementFromPoint(x, y)?.closest(".reply-task") !== node)
        .map((y) => `${node.textContent} at y=${Math.round(y - box.top)}`);
    }));
    expect(misses).toEqual([]);
  });
});
