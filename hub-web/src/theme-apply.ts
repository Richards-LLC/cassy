import { parseSolvedTheme, themeLook, themeProperties, type SolvedTheme } from "./theme";
import { paintThemeCss } from "./theme-css";

export { parseSolvedTheme };

export function applyTheme(root: HTMLElement, theme: SolvedTheme, plain = false): void {
  for (const [name, value] of Object.entries(themeProperties(theme))) root.style.setProperty(name, value);
  if (!plain) paintThemeCss(themeLook(theme));
  else paintThemeCss(themeLook({ ...theme, css: undefined, parts: theme.parts && Object.fromEntries(Object.entries(theme.parts).map(([part, { skin: _skin, ...knobs }]) => [part, knobs])) }));
}
