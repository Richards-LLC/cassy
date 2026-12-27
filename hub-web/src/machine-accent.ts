export function machineMonogram(label: string): string {
  const first = label.trim().match(/\p{L}|\p{N}/u)?.[0];
  return first ? first.toLocaleUpperCase() : "?";
}
