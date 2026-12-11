import { escapeHtml } from "./cloud-brand";

/**
 * A command as code that wraps only between whole tokens (cas-cee5, journey
 * F31): words split at spaces, and a comma list (the scopes) after each
 * comma. Each piece is unbreakable, so "session:launch" never splits.
 */
export function commandTokensMarkup(command: string): string {
  return command
    .split(" ")
    .map((word) => word.split(/(?<=,)/).map((piece) => `<span class="launch-command-piece">${escapeHtml(piece)}</span>`).join("<wbr>"))
    .join(" ");
}
