// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { imageCompare } from "./image-compare";
import { imagePlaceholder } from "./reply-images";

afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); });

function mountCompare() {
  const before = imagePlaceholder(document, "Before: desktop", "art-before", "![Before: desktop](artifact:art-before)");
  const after = imagePlaceholder(document, "After: desktop", "art-after", "![After: desktop](artifact:art-after)");
  const compare = imageCompare(before, after);
  document.body.append(compare);
  const stage = compare.querySelector<HTMLElement>(".image-compare-stage")!;
  const handle = compare.querySelector<HTMLElement>(".image-compare-handle")!;
  const slider = compare.querySelector<HTMLInputElement>(".image-compare-slider")!;
  const toggle = compare.querySelector<HTMLButtonElement>(".image-compare-toolbar button")!;
  const beforePane = compare.querySelector<HTMLElement>('.image-compare-pane[data-side="before"]');
  const afterPane = compare.querySelector<HTMLElement>('.image-compare-pane[data-side="after"]');
  return { compare, before, after, stage, handle, slider, toggle, beforePane, afterPane };
}

it("slides left-to-right from 0% Before to 100% After across range input and pointer drag", () => {
  const { stage, handle, slider } = mountCompare();
  expect(slider.value).toBe("50");
  expect(stage.style.getPropertyValue("--compare-position")).toBe("50%");
  expect(slider.getAttribute("aria-valuetext")).toBe("50% After, 50% Before");

  for (const [value, valuetext] of [
    ["0", "0% After, 100% Before"],
    ["100", "100% After, 0% Before"],
    ["25", "25% After, 75% Before"],
  ] as const) {
    slider.value = value;
    slider.dispatchEvent(new Event("input"));
    expect(stage.style.getPropertyValue("--compare-position")).toBe(`${value}%`);
    expect(slider.getAttribute("aria-valuetext")).toBe(valuetext);
  }

  vi.spyOn(stage, "getBoundingClientRect").mockReturnValue(new DOMRect(100, 0, 200, 100));
  handle.setPointerCapture = vi.fn();
  const pointerEvent = (type: string, clientX: number) =>
    Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX }), { pointerId: 1 }) as unknown as PointerEvent;
  handle.onpointerdown?.(pointerEvent("pointerdown", 100));
  expect(slider.value).toBe("0");
  expect(stage.style.getPropertyValue("--compare-position")).toBe("0%");
  expect(slider.getAttribute("aria-valuetext")).toBe("0% After, 100% Before");

  handle.onpointermove?.(pointerEvent("pointermove", 250));
  expect(slider.value).toBe("75");
  expect(stage.style.getPropertyValue("--compare-position")).toBe("75%");
  expect(slider.getAttribute("aria-valuetext")).toBe("75% After, 25% Before");

  handle.onpointermove?.(pointerEvent("pointermove", 300));
  expect(slider.value).toBe("100");
  expect(stage.style.getPropertyValue("--compare-position")).toBe("100%");
  expect(slider.getAttribute("aria-valuetext")).toBe("100% After, 0% Before");
  handle.onpointerup?.(pointerEvent("pointerup", 300));
});

it("labels Before and After panes outside the image buttons in swipe and side-by-side layouts", () => {
  const { compare, before, after, slider, toggle, beforePane, afterPane } = mountCompare();
  expect(beforePane?.contains(before)).toBe(true);
  expect(afterPane?.contains(after)).toBe(true);
  expect(beforePane?.querySelector(".image-compare-badge")?.textContent).toBe("Before");
  expect(afterPane?.querySelector(".image-compare-badge")?.textContent).toBe("After");
  // Badges live on the pane, never inside .markdown-image, so refusal unwrapping leaves clean image buttons.
  expect(before.querySelector(".image-compare-badge")).toBeNull();
  expect(after.querySelector(".image-compare-badge")).toBeNull();

  expect(compare.dataset.layout).toBe("swipe");
  expect(toggle.getAttribute("aria-pressed")).toBe("false");
  expect(slider.disabled).toBe(false);

  toggle.click();
  expect(compare.dataset.layout).toBe("side");
  expect(toggle.getAttribute("aria-pressed")).toBe("true");
  expect(slider.disabled).toBe(true);
  expect(beforePane?.querySelector(".image-compare-badge")?.textContent).toBe("Before");
  expect(afterPane?.querySelector(".image-compare-badge")?.textContent).toBe("After");

  toggle.click();
  expect(compare.dataset.layout).toBe("swipe");
  expect(toggle.getAttribute("aria-pressed")).toBe("false");
  expect(slider.disabled).toBe(false);
});

it("offers four ways to compare, one at a time: swipe with nothing pressed, 2-up, onion skin and difference", () => {
  const { compare, stage, slider } = mountCompare();
  const modes = [...compare.querySelectorAll<HTMLButtonElement>(".image-compare-modes button")];
  const state = () => [compare.dataset.layout, modes.filter(mode => mode.getAttribute("aria-pressed") === "true").map(mode => mode.textContent).join(), slider.disabled];
  expect(modes.map(mode => mode.textContent)).toEqual(["2-up", "Onion skin", "Difference"]);
  expect(state()).toEqual(["swipe", "", false]);

  // Onion skin keeps the slider: it fades After over Before instead of moving a divider.
  modes[1]!.click();
  expect(state()).toEqual(["onion", "Onion skin", false]);
  expect(slider.getAttribute("aria-valuetext")).toBe("After at 50% over Before");
  slider.value = "30"; slider.dispatchEvent(new Event("input"));
  expect(stage.style.getPropertyValue("--compare-position")).toBe("30%");
  expect(slider.getAttribute("aria-valuetext")).toBe("After at 30% over Before");

  // Difference and 2-up show both pictures whole, so there is nothing to slide.
  modes[2]!.click();
  expect(state()).toEqual(["difference", "Difference", true]);
  modes[0]!.click();
  expect(state()).toEqual(["side", "2-up", true]);

  // Pressing the mode again returns to swipe, at the position the slider kept.
  modes[0]!.click();
  expect(state()).toEqual(["swipe", "", false]);
  expect(slider.getAttribute("aria-valuetext")).toBe("30% After, 70% Before");
});
