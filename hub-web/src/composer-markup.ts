import { escapeHtml } from "./cloud-brand";
import { fieldMarkup } from "./field";

export const MIC_GLYPH = '<svg class="mic-glyph" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><rect x="8" y="3" width="8" height="12" rx="4"></rect><path d="M5 11a7 7 0 0 0 14 0M12 18v3M9 21h6"></path></svg>';

export function composerMarkup(supervisor: string | undefined): string {
  return `<form class="message"><h2>Talk to ${escapeHtml(supervisor ?? "supervisor")}</h2>${fieldMarkup({ kind: "prose", id: "message-text", name: "message", label: "Your message", hideLabel: true, enter: "send", lines: 2, describedBy: "message-status", attrs: { "aria-required": "true", placeholder: "Speak or type a message, then review it before sending" } })}<div class="composer-actions"><button id="message-mic" class="btn btn-secondary btn-icon btn-lg" type="button" disabled data-mic-state="checking" aria-label="Voice input" aria-description="Checking voice input support…" title="Checking voice input support…" aria-pressed="false">${MIC_GLYPH}</button><button id="message-emoji" class="btn btn-secondary btn-icon btn-lg" type="button" aria-label="Insert emoji" aria-haspopup="dialog" aria-expanded="false" title="Insert emoji"><svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><circle cx="12" cy="12" r="9"></circle><path d="M8 14a4 4 0 0 0 8 0M8 9h.01M16 9h.01" stroke-linecap="round"></path></svg></button><input id="message-files" type="file" accept="image/*,*/*" multiple hidden><button id="message-keyboard" type="button">Keyboard</button><button id="message-send" type="submit" class="primary btn btn-primary btn-lg">Send message</button></div><p id="message-status" class="message-status" role="status" data-testid="message-status" hidden></p><p id="message-draft-note" class="message-draft-note" role="status" hidden></p><p id="message-delivery" class="message-delivery" role="status" hidden></p></form>`;
}

export const DRAFT_TOO_LONG_NOTE = "This draft is too long to keep if the page reloads. Send it, or copy it somewhere safe, before you leave.";

export const DRAFT_NOT_SAVED_NOTE = "This browser couldn't save this draft (its storage is full or blocked), so it won't survive a reload. Send it, or copy it somewhere safe, before you leave.";

export type DraftNoteReason = false | "too-long" | "not-saved";

export function applyDraftNote(root: ParentNode, reason: DraftNoteReason | boolean): void {
  const note = root.querySelector<HTMLElement>("#message-draft-note");
  if (!note) return;
  const why = reason === true ? "too-long" : reason;
  const field = root.querySelector<HTMLElement>("#message-text");
  const describedBy = (field?.getAttribute("aria-describedby") ?? "").split(/\s+/).filter((id) => id && id !== note.id);
  if (!why) {
    note.hidden = true; note.textContent = "";
    if (field) field.setAttribute("aria-describedby", describedBy.join(" "));
    return;
  }
  if (field) field.setAttribute("aria-describedby", [...describedBy, note.id].join(" "));
  const sentence = why === "not-saved" ? DRAFT_NOT_SAVED_NOTE : DRAFT_TOO_LONG_NOTE;
  if (!note.hidden && note.textContent === sentence) return;
  note.textContent = sentence;
  note.hidden = false;
}

export interface MicState {
  mode: "checking" | "typing" | "speech";
  listening: boolean;
  detail: string;
}

export const CHECKING_VOICE_INPUT = "Checking voice input support…";
export const VOICE_INPUT_UNSUPPORTED = "Voice input is not supported in this browser. Type your message instead.";

export const LISTENING_PLACEHOLDER = "Listening — speak, then review";

export type MicPresentation = "checking" | "unavailable" | "idle" | "listening";

export function micPresentation(state: MicState): MicPresentation {
  if (state.mode === "checking") return "checking";
  if (state.mode === "typing") return "unavailable";
  return state.listening ? "listening" : "idle";
}

const MIC_NAME = "Voice input";

export function applyMicState(mic: HTMLButtonElement, state: MicState): void {
  const presentation = micPresentation(state);
  const unavailable = presentation === "checking" || presentation === "unavailable";
  const listening = presentation === "listening";
  const reason = presentation === "checking" ? CHECKING_VOICE_INPUT : state.detail || VOICE_INPUT_UNSUPPORTED;
  mic.disabled = unavailable;
  mic.dataset.micState = presentation;
  mic.classList.toggle("listening", listening);
  mic.setAttribute("aria-pressed", String(listening));
  mic.setAttribute("aria-label", MIC_NAME);
  mic.title = unavailable ? reason : listening ? "Stop listening" : state.detail || "Start listening";
  if (unavailable || state.detail) mic.setAttribute("aria-description", reason);
  else mic.removeAttribute("aria-description");
  const field = mic.closest(".message")?.querySelector<HTMLTextAreaElement>("#message-text");
  if (!field) return;
  if (listening) {
    if (field.placeholder !== LISTENING_PLACEHOLDER) field.dataset.restingPlaceholder = field.placeholder;
    field.placeholder = LISTENING_PLACEHOLDER;
  } else if (field.dataset.restingPlaceholder !== undefined) {
    if (field.placeholder === LISTENING_PLACEHOLDER) field.placeholder = field.dataset.restingPlaceholder;
    delete field.dataset.restingPlaceholder;
  }
}
