import { escapeHtml, setHtml, trustedHtml, type SafeHtml } from "./html";

/**
 * The one way to build a labelled control. The kind fixes the keyboard,
 * autofill and correction hints, so a call site cannot leave them out or
 * override them; on a phone or a coarse pointer styles.css keeps every
 * `.field-control` at 16px and 48px or more.
 */

const EXACT = { autocapitalize: "none", autocorrect: "off", spellcheck: "false" } as const;

const TEXT_KINDS = {
  /** Sentences: the keyboard may correct and capitalise. */
  prose: { type: "text", autocomplete: "off" },
  person: { type: "text", autocomplete: "name", autocapitalize: "words", autocorrect: "off", spellcheck: "false" },
  /** A value that must arrive as typed: a name, key, path or code. */
  identifier: { type: "text", autocomplete: "off", ...EXACT },
  count: { type: "text", inputmode: "numeric", autocomplete: "off", ...EXACT },
  search: { type: "search", autocomplete: "off", ...EXACT },
  url: { type: "url", autocomplete: "off", ...EXACT },
  email: { type: "email", autocomplete: "email", ...EXACT },
  /**
   * Written once to the machine and never read back, so browsers and password
   * managers are told not to save or fill it. Paste works.
   */
  secret: { type: "password", autocomplete: "off", ...EXACT, "data-1p-ignore": "", "data-lpignore": "true", "data-bwignore": "true", "data-form-type": "other" },
} as const;

type TextKind = keyof typeof TEXT_KINDS;
type OwnedAttribute = "id" | "name" | "type" | "class" | "required" | "rows" | "aria-label" | "aria-describedby" | "enterkeyhint" | "inputmode" | keyof typeof EXACT | "autocomplete";
type Attributes = Readonly<Record<string, string | boolean | undefined>> & { readonly [Name in OwnedAttribute]?: never };
type Choice = readonly [value: string, label: string];

interface FieldCommon {
  /** The visible text above the control, and its accessible name. */
  readonly label: string;
  readonly name: string;
  readonly id?: string;
  /** Persistent help under the control: a format rule belongs here, never in a placeholder. */
  readonly hint?: string;
  readonly required?: boolean;
  readonly optional?: boolean;
  readonly fieldClass?: string;
  readonly controlClass?: string;
  /** Ids of other text that describes the control, beside its own hint. */
  readonly describedBy?: string;
  readonly attrs?: Attributes;
}

interface TextField<Kind extends TextKind> extends FieldCommon {
  readonly kind: Kind;
  /** The phone keyboard's Enter key: what Enter does in this field. */
  readonly enter: "done" | "enter" | "go" | "next" | "search" | "send";
  /** A textarea of this many rows. */
  readonly lines?: number;
  readonly value?: string;
  /** Hidden from sight only. Each use is a recorded exception in the web-standards audit. */
  readonly hideLabel?: boolean;
}

interface SelectField extends FieldCommon {
  readonly kind: "select";
  readonly options: readonly Choice[];
  readonly value?: string;
}

interface RangeField extends FieldCommon {
  readonly kind: "range";
  readonly value?: string;
  readonly hideLabel?: boolean;
}

interface ChoiceField<Kind extends "radios" | "checkboxes"> extends FieldCommon {
  readonly kind: Kind;
  readonly options: readonly Choice[];
  readonly value?: string | readonly string[];
}

type MarkupSpec = TextField<Exclude<TextKind, "secret">> | SelectField | RangeField | ChoiceField<"radios"> | ChoiceField<"checkboxes">;
type FieldSpec = MarkupSpec | TextField<"secret">;
interface Built<Control extends HTMLElement> { readonly root: HTMLElement; readonly control: Control }

let nextId = 0;

function attributes(pairs: Record<string, string | boolean | undefined>): string {
  return Object.entries(pairs).map(([name, value]) => value === undefined || value === false ? "" : value === true ? ` ${name}` : ` ${name}="${escapeHtml(value)}"`).join("");
}

const classes = (...names: (string | false | undefined)[]): string => names.filter(Boolean).join(" ");

export function fieldMarkup(spec: MarkupSpec): SafeHtml {
  return trustedHtml(markup(spec));
}

function markup(spec: FieldSpec): string {
  const id = spec.id ?? `field-${++nextId}`;
  const hintId = spec.hint ? `${id}-hint` : undefined;
  const describedBy = classes(hintId, spec.describedBy) || undefined;
  const hint = spec.hint ? `<small class="field-hint" id="${hintId}">${escapeHtml(spec.hint)}</small>` : "";
  // `required` already tells a screen reader; a checkbox group has no such attribute, so there the word is read.
  const mark = spec.required ? ` <span class="field-mark"${spec.kind === "checkboxes" ? "" : ' aria-hidden="true"'}>(required)</span>`
    : spec.optional ? ' <span class="field-mark">(optional)</span>' : "";
  const caption = `<span>${escapeHtml(spec.label)}</span>${mark}`;
  const fieldClass = classes("field", spec.fieldClass);
  if (spec.kind === "radios" || spec.kind === "checkboxes") {
    const chosen = [spec.value ?? []].flat();
    const type = spec.kind === "radios" ? "radio" : "checkbox";
    const options = spec.options.map(([value, label]) => `<label class="field-choice"><input${attributes({ type, name: spec.name, class: spec.controlClass, value, checked: chosen.includes(value), required: spec.kind === "radios" && spec.required, ...spec.attrs })}>${escapeHtml(label)}</label>`).join("");
    return `<fieldset${attributes({ class: fieldClass, id, "aria-describedby": describedBy })}><legend class="field-label">${caption}</legend><div class="field-choices">${options}</div>${hint}</fieldset>`;
  }
  const label = `<label${attributes({ class: classes("field-label", spec.kind !== "select" && spec.hideLabel && "sr-only"), for: id })}>${caption}</label>`;
  const shared = { id, name: spec.name, class: classes("field-control", spec.controlClass), required: spec.required, "aria-describedby": describedBy };
  if (spec.kind === "select") {
    const options = spec.options.map(([value, text]) => `<option${attributes({ value, selected: value === spec.value })}>${escapeHtml(text)}</option>`).join("");
    return `<div class="${fieldClass}">${label}<select${attributes({ ...shared, ...spec.attrs })}>${options}</select>${hint}</div>`;
  }
  if (spec.kind === "range") {
    return `<div class="${fieldClass}">${label}<input${attributes({ ...shared, type: "range", value: spec.value, ...spec.attrs })}>${hint}</div>`;
  }
  const { type, ...hints } = TEXT_KINDS[spec.kind];
  const own = { ...shared, ...hints, enterkeyhint: spec.enter };
  const control = spec.lines
    ? `<textarea${attributes({ ...own, rows: String(spec.lines), ...spec.attrs })}>${escapeHtml(spec.value ?? "")}</textarea>`
    : `<input${attributes({ ...own, type, value: spec.value, ...spec.attrs })}>`;
  if (spec.kind === "search") return `<search class="${fieldClass}">${label}${control}${hint}</search>`;
  if (spec.kind !== "secret") return `<div class="${fieldClass}">${label}${control}${hint}</div>`;
  return `<div class="${fieldClass}">${label}<span class="field-row">${control}<button type="button" class="field-reveal" aria-pressed="false" aria-controls="${id}">Show value</button></span>${hint}</div>`;
}

export function field(document: Document, spec: SelectField): Built<HTMLSelectElement>;
export function field(document: Document, spec: TextField<TextKind> & { readonly lines: number }): Built<HTMLTextAreaElement>;
/** For `radios` and `checkboxes` the control is the first choice. */
export function field(document: Document, spec: FieldSpec): Built<HTMLInputElement>;
export function field(document: Document, spec: FieldSpec): Built<HTMLElement> {
  const template = document.createElement("template");
  setHtml(template, trustedHtml(markup(spec)));
  const root = template.content.firstElementChild as HTMLElement;
  const control = root.querySelector<HTMLElement>("input, select, textarea")!;
  const reveal = root.querySelector<HTMLButtonElement>(".field-reveal");
  if (reveal) reveal.onclick = () => {
    const shown = reveal.getAttribute("aria-pressed") !== "true";
    reveal.setAttribute("aria-pressed", String(shown));
    (control as HTMLInputElement).type = shown ? "text" : "password";
  };
  return { root, control };
}
