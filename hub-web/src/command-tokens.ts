import { escapeHtml } from "./cloud-brand";

export function commandTokensMarkup(command: string): string {
  return command
    .split(" ")
    .map((word) => word.split(/(?<=,)/).map((piece) => `<span class="launch-command-piece">${escapeHtml(piece)}</span>`).join("<wbr>"))
    .join(" ");
}
