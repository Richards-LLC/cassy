import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  isLandscapePhone,
  isPhoneLayout,
  LANDSCAPE_PHONE_MEDIA_QUERY,
  PHONE_MAX_SHORT_AXIS_REM,
  PHONE_MAX_WIDTH_REM,
  PHONE_MEDIA_QUERY,
  ROOT_FONT_PX,
} from "./viewport";

const pixel7 = { width: 412, height: 915, coarsePointer: true };
const pixel7Landscape = { width: 915, height: 412, coarsePointer: true };
const laptop = { width: 1400, height: 900, coarsePointer: false };

describe("Cassy Cloud phone detection", () => {
  it("treats a phone as a phone in both orientations", () => {
    expect(isPhoneLayout(pixel7)).toBe(true);
    expect(isPhoneLayout(pixel7Landscape)).toBe(true);
  });

  it("leaves a laptop and a short desktop window on the desktop layout", () => {
    expect(isPhoneLayout(laptop)).toBe(false);
    expect(isPhoneLayout({ width: 1280, height: 400, coarsePointer: false })).toBe(false);
    expect(isPhoneLayout({ width: 1280, height: 800, coarsePointer: true })).toBe(false);
  });

  it("keeps the documented breakpoint exactly where it was for narrow viewports", () => {
    const breakpoint = PHONE_MAX_WIDTH_REM * ROOT_FONT_PX;
    expect(breakpoint).toBe(848);
    expect(isPhoneLayout({ width: breakpoint, height: 1000, coarsePointer: false })).toBe(true);
    expect(isPhoneLayout({ width: breakpoint + 1, height: 1000, coarsePointer: false })).toBe(false);
  });

  it("names landscape only when the short axis is the one that ran out", () => {
    expect(isLandscapePhone(pixel7Landscape)).toBe(true);
    expect(isLandscapePhone(pixel7)).toBe(false);
    expect(isLandscapePhone(laptop)).toBe(false);
    const shortAxis = PHONE_MAX_SHORT_AXIS_REM * ROOT_FONT_PX;
    expect(shortAxis).toBe(480);
    expect(isLandscapePhone({ width: 915, height: shortAxis, coarsePointer: true })).toBe(true);
    expect(isLandscapePhone({ width: 915, height: shortAxis + 1, coarsePointer: true })).toBe(false);
  });

  it("states the same rule in the media queries the stylesheet uses", () => {
    expect(PHONE_MEDIA_QUERY).toBe("(max-width: 53rem), (max-height: 30rem) and (pointer: coarse)");
    expect(LANDSCAPE_PHONE_MEDIA_QUERY).toBe("(max-height: 30rem) and (pointer: coarse)");
    const styles = readFileSync(new URL("./styles.css", import.meta.url), "utf8");
    const shellBreakpoint = /@media ([^{}]+)\s*\{\s*\.conversation-shell \{ display: block;/.exec(styles)?.[1]?.trim();
    expect(shellBreakpoint).toBe(PHONE_MEDIA_QUERY);
  });
});
