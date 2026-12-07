// The fixture pages (theme specimen, visual QA) apply a solved theme straight onto
// the page. The properties are theme.ts's, the same ones the app paints, so a
// capture shows what Commander would paint.
import { parseSolvedTheme, themeLook, themeProperties, type SolvedTheme } from "./theme";
import { paintThemeCss } from "./theme-css";

export { parseSolvedTheme };

export function applyTheme(root: HTMLElement, theme: SolvedTheme, plain = false): void {
  for (const [name, value] of Object.entries(themeProperties(theme))) root.style.setProperty(name, value);
  // Parts and the theme's own CSS; `plain` leaves out the theme's CSS and the parts' skins, as the rendered-contrast check needs: it blames whatever they paint behind the text.
  if (!plain) paintThemeCss(themeLook(theme));
  else paintThemeCss(themeLook({ ...theme, css: undefined, parts: theme.parts && Object.fromEntries(Object.entries(theme.parts).map(([part, { skin: _skin, ...knobs }]) => [part, knobs])) }));
}
