import type { Scheme } from "./scheme";
import { PHONE_MEDIA_QUERY } from "./viewport";

export interface ThemeLook { css: string; still: boolean }

const COMPOSITED = new Set(["transform", "translate", "rotate", "scale", "opacity", "animation-timing-function"]);
let sheet: CSSStyleSheet | undefined;
let backgroundUrls: Record<Scheme, string> | undefined;

function dropCostlyKeyframes(owner: CSSStyleSheet | CSSGroupingRule): void {
  for (let index = owner.cssRules.length - 1; index >= 0; index--) {
    const rule = owner.cssRules[index];
    if (rule instanceof CSSKeyframesRule) {
      if ([...rule.cssRules].some(frame => [...(frame as CSSKeyframeRule).style].some(name => !COMPOSITED.has(name)))) owner.deleteRule(index);
    } else if (rule instanceof CSSGroupingRule) dropCostlyKeyframes(rule);
  }
}

export function paintThemeCss(look: ThemeLook | undefined): void {
  const root = document.documentElement;
  if (typeof CSSStyleSheet !== "function" || !("adoptedStyleSheets" in document) || (!look && !sheet)) return;
  if (!sheet) {
    sheet = new CSSStyleSheet();
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    const hidden = () => root.toggleAttribute("data-theme-hidden", document.hidden);
    document.addEventListener("visibilitychange", hidden);
    hidden();
  }
  sheet.replaceSync(look?.css ?? "");
  if (look && matchMedia(PHONE_MEDIA_QUERY).matches) dropCostlyKeyframes(sheet);
  root.toggleAttribute("data-theme-css", look !== undefined);
  if (look?.still) root.dataset.themePace = "still";
  else delete root.dataset.themePace;
}

/** Sets the image of each scheme; styles.css shows the page's own as `--theme-background-image`. */
export function paintThemeBackground(urls: Record<Scheme, string> | undefined): void {
  const style = document.documentElement.style;
  for (const scheme of ["light", "dark"] as const) {
    const old = backgroundUrls?.[scheme], url = urls?.[scheme];
    if (old?.startsWith("blob:")) URL.revokeObjectURL(old);
    if (url) style.setProperty(`--theme-background-image-${scheme}`, `url("${url}")`);
    else style.removeProperty(`--theme-background-image-${scheme}`);
  }
  backgroundUrls = urls;
}
