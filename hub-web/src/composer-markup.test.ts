// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { CHECKING_VOICE_INPUT, DRAFT_NOT_SAVED_NOTE, DRAFT_TOO_LONG_NOTE, LISTENING_PLACEHOLDER, VOICE_INPUT_UNSUPPORTED, applyDraftNote, applyMicState, composerMarkup, micPresentation, type MicState } from "./composer-markup";
import { COMPOSER_ROLE_PLACEHOLDER, composerPlaceholders, dressComposer, fitComposerPlaceholder, fittingPlaceholder } from "./conversation-shell";

function composer(): { mic: HTMLButtonElement; field: HTMLTextAreaElement } {
  const slot = document.createElement("div");
  slot.innerHTML = composerMarkup("patient-pelican-9");
  dressComposer(slot.querySelector<HTMLElement>(".message")!, "patient-pelican-9", "cas-src");
  document.body.replaceChildren(slot);
  return { mic: slot.querySelector<HTMLButtonElement>("#message-mic")!, field: slot.querySelector<HTMLTextAreaElement>("#message-text")! };
}

const CHECKING: MicState = { mode: "checking", listening: false, detail: "" };
const UNAVAILABLE: MicState = { mode: "typing", listening: false, detail: "" };
const IDLE: MicState = { mode: "speech", listening: false, detail: "" };
const LISTENING: MicState = { mode: "speech", listening: true, detail: "" };

describe("mic states say what they mean (P6, cas-0c80)", () => {
  it("boots in the checking state, quiet and labelled as checking", () => {
    const { mic, field } = composer();
    expect(mic.disabled).toBe(true);
    expect(mic.dataset.micState).toBe("checking");
    expect(mic.getAttribute("aria-label")).toBeTruthy();
    expect(mic.getAttribute("aria-description")).toBe(CHECKING_VOICE_INPUT);
    expect(mic.getAttribute("aria-pressed")).toBe("false");
    expect(field.placeholder).toContain("cas-src");
  });

  it.each([
    ["checking", CHECKING, { disabled: true, label: "Voice input", pressed: "false", listening: false, description: CHECKING_VOICE_INPUT, title: CHECKING_VOICE_INPUT, placeholder: "Message the cas-src supervisor" }],
    ["unavailable", UNAVAILABLE, { disabled: true, label: "Voice input", pressed: "false", listening: false, description: VOICE_INPUT_UNSUPPORTED, title: VOICE_INPUT_UNSUPPORTED, placeholder: "Message the cas-src supervisor" }],
    ["idle", IDLE, { disabled: false, label: "Voice input", pressed: "false", listening: false, description: null, title: "Start listening", placeholder: "Message the cas-src supervisor" }],
    ["listening", LISTENING, { disabled: false, label: "Voice input", pressed: "true", listening: true, description: null, title: "Stop listening", placeholder: LISTENING_PLACEHOLDER }],
  ] as const)("paints %s: class, accessible name and state, and the field placeholder", (name, state, expected) => {
    const { mic, field } = composer();
    applyMicState(mic, state);
    expect(micPresentation(state)).toBe(name);
    expect(mic.dataset.micState).toBe(name);
    expect(mic.disabled).toBe(expected.disabled);
    expect(mic.classList.contains("listening")).toBe(expected.listening);
    expect(mic.getAttribute("aria-label")).toBe(expected.label);
    expect(mic.getAttribute("aria-pressed")).toBe(expected.pressed);
    expect(mic.getAttribute("aria-description")).toBe(expected.description);
    expect(mic.title).toBe(expected.title);
    expect(field.placeholder).toBe(expected.placeholder);
  });

  it("restores the resting placeholder when listening stops, even after a re-dress while listening", () => {
    const { mic, field } = composer();
    applyMicState(mic, LISTENING);
    expect(field.placeholder).toBe(LISTENING_PLACEHOLDER);
    applyMicState(mic, LISTENING);
    expect(field.placeholder).toBe(LISTENING_PLACEHOLDER);
    dressComposer(field.closest<HTMLElement>(".message")!, "patient-pelican-9", "cas-src");
    applyMicState(mic, LISTENING);
    expect(field.placeholder).toBe(LISTENING_PLACEHOLDER);
    applyMicState(mic, IDLE);
    expect(field.placeholder).toContain("cas-src");
    expect(field.dataset.restingPlaceholder).toBeUndefined();
    applyMicState(mic, LISTENING);
    applyMicState(mic, { mode: "typing", listening: false, detail: "Mic permission was not granted. Type your message instead." });

    expect(mic.getAttribute("aria-description")).toBe("Mic permission was not granted. Type your message instead.");
  });

  it("keeps the detail sentence on an idle mic after an error", () => {
    const { mic } = composer();
    applyMicState(mic, { mode: "speech", listening: false, detail: "No speech heard — try again or type." });
    expect(mic.dataset.micState).toBe("idle");
    expect(mic.title).toBe("No speech heard — try again or type.");
    expect(mic.getAttribute("aria-description")).toBe("No speech heard — try again or type.");
  });
});

describe("a long supervisor name keeps the composer one line (3.30.0 journey F9)", () => {
  const LONG = "an-extraordinarily-long-supervisor-name-for-truncation-checks-77";
  it("offers the full wording, then the role; never a project alone or a name cut inside the text (cas-1e0f QA F01/F02, cas-71f4)", () => {
    expect(LONG).toHaveLength(64);
    expect(composerPlaceholders("gabber-studio")[0]).toContain("gabber-studio");
    expect(composerPlaceholders(undefined)).toEqual([COMPOSER_ROLE_PLACEHOLDER]);
    expect(composerPlaceholders(LONG).some((text) => text.includes("…"))).toBe(false);
    const measure = (text: string) => text.length * 8;
    const wordings = ["a deliberately longer fixture candidate", "short fixture"];
    expect(fittingPlaceholder(wordings, 245, measure)).toBe(wordings[1]);
    expect(fittingPlaceholder(wordings, 400, measure)).toBe(wordings[0]);
    expect(fittingPlaceholder(wordings, 10, measure)).toBe(wordings[1]);
  });
  it("keeps a fitted wording when the field is re-dressed while detached, and refits into dictation's restore slot", () => {
    const slot = document.createElement("div");
    slot.innerHTML = composerMarkup("patient-pelican-9");
    const composer = slot.querySelector<HTMLElement>(".message")!;
    dressComposer(composer, "patient-pelican-9", "gabber-studio");
    const field = slot.querySelector<HTMLTextAreaElement>("#message-text")!;
    field.placeholder = COMPOSER_ROLE_PLACEHOLDER;
    dressComposer(composer, "patient-pelican-9", "gabber-studio");
    expect(field.placeholder).toBeTruthy();
    dressComposer(composer, "calm-otter-4", "cas-src");
    expect(field.placeholder).toBe(COMPOSER_ROLE_PLACEHOLDER);
    field.placeholder = composerPlaceholders("gabber-studio")[0];
    dressComposer(composer, "calm-otter-4", "cas-src");
    expect(field.placeholder).toContain("cas-src");
    field.dataset.restingPlaceholder = composerPlaceholders("cas-src")[0]; field.placeholder = "fixture dictation in progress";
    fitComposerPlaceholder(field);
    expect(field.placeholder).toBe("fixture dictation in progress");
    expect(field.dataset.restingPlaceholder).toContain("cas-src");
  });
  it("addresses the project's supervisor, never the codename, in the field and in Send's accessible name (journey F13, cas-71f4)", () => {
    const slot = document.createElement("div");
    slot.innerHTML = composerMarkup(LONG);
    dressComposer(slot.querySelector<HTMLElement>(".message")!, LONG, "forge-tools");
    const field = slot.querySelector<HTMLTextAreaElement>("#message-text")!;
    expect(field.placeholder).toContain("forge-tools");
    expect(field.placeholder).not.toContain("truncation");
    const send = slot.querySelector("#message-send")!;
    expect(send.querySelector(".send-label")?.textContent).toBeTruthy();
    expect(send.getAttribute("aria-label")).toContain("forge-tools");
    dressComposer(slot.querySelector<HTMLElement>(".message")!, LONG);
    expect(field.placeholder).toBe(COMPOSER_ROLE_PLACEHOLDER);
    expect(send.getAttribute("aria-label")).toBeTruthy();
  });
});


describe("a draft too long to keep across a reload says so (cas-adfc)", () => {
  it("is hidden and silent by default, under the cap nothing changes", () => {
    composer();
    const note = document.querySelector<HTMLElement>("#message-draft-note")!;
    expect(note.hidden).toBe(true);
    expect(note.getAttribute("role")).toBe("status");
    applyDraftNote(document, false);
    expect(note.hidden).toBe(true);
    expect(note.textContent).toBe("");
  });

  it("shows the sentence once while over the cap, and clears it when the draft fits again", () => {
    composer();
    const note = document.querySelector<HTMLElement>("#message-draft-note")!;
    const writes: string[] = [];
    new MutationObserver((records) => { for (const record of records) for (const node of record.addedNodes) writes.push(node.textContent ?? ""); }).observe(note, { childList: true });
    applyDraftNote(document, true);
    expect(note.hidden).toBe(false);
    expect(note.textContent).toBe(DRAFT_TOO_LONG_NOTE);
    for (let index = 0; index < 5; index += 1) applyDraftNote(document, true);
    applyDraftNote(document, false);
    expect(note.hidden).toBe(true);
    expect(note.textContent).toBe("");
    return Promise.resolve().then(() => expect(writes.filter((text) => text === DRAFT_TOO_LONG_NOTE)).toHaveLength(1));
  });
});

describe("a draft the browser could not save says so, and the composer is described by it (cas-f657)", () => {
  it("shows the not-saved sentence, and the textarea's aria-describedby includes the note only while it shows", () => {
    const { field } = composer();
    const note = document.querySelector<HTMLElement>("#message-draft-note")!;
    const described = () => (field.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean);
    expect(described()).toEqual(["message-status"]);
    applyDraftNote(document, "not-saved");
    expect(note.hidden).toBe(false);
    expect(note.textContent).toBe(DRAFT_NOT_SAVED_NOTE);
    expect(described()).toEqual(["message-status", "message-draft-note"]);
    applyDraftNote(document, "too-long");
    expect(note.textContent).toBe(DRAFT_TOO_LONG_NOTE);
    expect(described()).toEqual(["message-status", "message-draft-note"]);
    applyDraftNote(document, false);
    expect(note.hidden).toBe(true);
    expect(described()).toEqual(["message-status"]);
  });
});
