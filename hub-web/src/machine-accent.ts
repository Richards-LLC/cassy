/** The single letter inside a machine's avatar. The avatar's colour is the theme's action colour, never a per-machine hue, so a theme repaints every machine alike. */
export function machineMonogram(label: string): string {
  const first = label.trim().match(/\p{L}|\p{N}/u)?.[0];
  return first ? first.toLocaleUpperCase() : "?";
}
