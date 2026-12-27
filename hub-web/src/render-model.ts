export type RenderDecision = "shell" | "regions" | "defer";

const FIELD_SEPARATOR = "\u0001";

export interface ShellSignatureParts {
  readonly machineId: string | undefined;
  readonly session: string | undefined;
  readonly machineIds: readonly string[];
  readonly sessionKeys: readonly string[];
  readonly catalogLoaded: boolean;
  readonly supervisor: string | undefined;
  readonly compatibility: string | undefined;
  readonly pairingView: string;
}

export function shellSignature(parts: ShellSignatureParts): string {
  return [
    parts.machineId ?? "",
    parts.session ?? "",
    parts.machineIds.join(","),
    parts.sessionKeys.join(","),
    parts.catalogLoaded ? "loaded" : "loading",
    parts.supervisor ?? "",
    parts.compatibility ?? "",
    parts.pairingView,
  ].join(FIELD_SEPARATOR);
}

export function isEditableElement(element: { tagName?: string; isContentEditable?: boolean } | null | undefined): boolean {
  if (!element) return false;
  if (element.isContentEditable === true) return true;
  const tag = element.tagName?.toUpperCase();
  return tag === "TEXTAREA" || tag === "INPUT" || tag === "SELECT";
}

export interface RenderDecisionInput {
  readonly signatureChanged: boolean;
  readonly composing: boolean;
  readonly pairingStepChanged?: boolean;
  readonly focusInPairingDialog?: boolean;
}

export function renderDecision(input: RenderDecisionInput): RenderDecision {
  if (!input.signatureChanged) return "regions";
  if (!input.composing) return "shell";
  return input.pairingStepChanged && input.focusInPairingDialog ? "shell" : "defer";
}
