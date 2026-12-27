/**
 * Escape-by-default HTML. `html` escapes every interpolation, so a
 * value the types call a number but a hub sent as a string cannot carry markup;
 * only another `html` result or an explicit `trustedHtml` passes through raw.
 * Quote every attribute: escaping covers quoted values only.
 */

const ESCAPES: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };

export function escapeHtml(value: string): string {
  return value.replace(/[&<>"']/g, (character) => ESCAPES[character]!);
}

export class SafeHtml {
  constructor(readonly markup: string) {}
  toString(): string { return this.markup; }
}

export const trustedHtml = (markup: string): SafeHtml => new SafeHtml(markup);

function part(value: unknown): string {
  if (value instanceof SafeHtml) return value.markup;
  if (Array.isArray(value)) return value.map(part).join("");
  return value === null || value === undefined || value === false ? "" : escapeHtml(String(value));
}

export function html(strings: TemplateStringsArray, ...values: unknown[]): SafeHtml {
  return new SafeHtml(strings.reduce((markup, text, index) => markup + text + (index < values.length ? part(values[index]) : ""), ""));
}

export function setHtml(target: Element, markup: SafeHtml): void {
  target.innerHTML = markup.markup;
}
