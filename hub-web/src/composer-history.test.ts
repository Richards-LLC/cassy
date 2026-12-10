// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from "vitest";
import { bindComposerHistory } from "./composer-history";
import { composerMarkup } from "./composer-markup";
import { ConversationHistory } from "./conversation-history";
import { watchMenu } from "./menu";

beforeEach(() => { document.body.innerHTML = composerMarkup("supervisor"); });

function composer() {
  const history = new ConversationHistory();
  history.hydrateSend({ notification_id: 1, target: "supervisor", text: "Older message", state: "delivered", stamped: true, device_id: "phone", at: "2026-12-10T13:00:00Z" });
  history.submit("newer", "supervisor", "Latest message");
  history.receive({ notification_id: 2, reply_to: null, message: "Supervisor response", summary: "", device_id: "phone" });
  history.hold("held", "supervisor", "Not sent yet");
  const threads = new Map([["atlas:one", history]]);
  const field = document.querySelector<HTMLTextAreaElement>("textarea")!;
  field.dataset.threadKey = "atlas:one";
  const read = (thread: string) => threads.get(thread);
  bindComposerHistory(field, read);
  bindComposerHistory(field, read); // Shell updates may bind an existing composer again.
  const press = (key: string, options: KeyboardEventInit = {}) => {
    const event = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...options });
    field.dispatchEvent(event);
    return event;
  };
  const draft = (text: string) => { field.value = text; field.dispatchEvent(new Event("input", { bubbles: true })); };
  return { field, threads, history, press, draft };
}

it("walks operator messages oldest to newest and restores the exact draft through input", () => {
  const { field, history, press, draft } = composer();
  draft("  unfinished draft  ");
  const input = vi.fn(); document.addEventListener("input", input, { once: true });
  expect(press("ArrowUp").defaultPrevented).toBe(true);
  expect(field.value).toBe("Latest message");
  expect(input).toHaveBeenCalledOnce();
  // A new send arriving on another device must not move an active history walk.
  history.submit("incoming", "supervisor", "New arrival");
  press("ArrowUp"); expect(field.value).toBe("Older message");
  press("ArrowUp"); expect(field.value).toBe("Older message");
  press("ArrowDown"); expect(field.value).toBe("Latest message");
  press("ArrowDown"); expect(field.value).toBe("  unfinished draft  ");
  expect(field.selectionStart).toBe(field.value.length);
  expect(field.selectionEnd).toBe(field.value.length);
  expect(press("ArrowDown").defaultPrevented).toBe(false);
  press("ArrowUp"); expect(field.value).toBe("New arrival");
  draft("edited recall");
  press("ArrowUp"); press("ArrowDown"); expect(field.value).toBe("edited recall");
  // Sending clears the field programmatically rather than dispatching input.
  press("ArrowUp"); field.value = "";
  press("ArrowUp"); press("ArrowDown"); expect(field.value).toBe("");
});

it("leaves multiline caret movement and selections alone until the first or last line", () => {
  const { field, history, press, draft } = composer();
  draft("first\nmiddle\nlast\n");
  for (const [key, caret] of [["ArrowUp", 8], ["ArrowDown", 8], ["ArrowUp", field.value.length], ["ArrowDown", 0]] as const) {
    field.setSelectionRange(caret, caret);
    expect(press(key).defaultPrevented).toBe(false);
    expect(field.value).toBe("first\nmiddle\nlast\n");
  }
  field.setSelectionRange(0, 5);
  expect(press("ArrowUp").defaultPrevented).toBe(false);
  field.setSelectionRange(2, 2);
  press("ArrowUp"); expect(field.value).toBe("Latest message");
  press("ArrowDown"); expect(field.value).toBe("first\nmiddle\nlast\n");
  expect(field.selectionStart).toBe(field.value.length);
  history.submit("multiline", "supervisor", "Previous\nmultiline message");
  field.setSelectionRange(0, 0);
  press("ArrowUp"); expect(field.value).toBe("Previous\nmultiline message");
  expect(press("ArrowUp").defaultPrevented).toBe(false);
  field.setSelectionRange(0, 0);
  expect(press("ArrowDown").defaultPrevented).toBe(false);
  field.setSelectionRange(field.value.length, field.value.length);
  press("ArrowDown"); expect(field.value).toBe("first\nmiddle\nlast\n");
});

it("preserves composition, modified arrows, emoji picking and menu navigation", () => {
  const { field, press } = composer();
  for (const options of [{ isComposing: true }, { keyCode: 229 }, { shiftKey: true }, { altKey: true }, { ctrlKey: true }, { metaKey: true }]) {
    expect(press("ArrowUp", options).defaultPrevented).toBe(false);
    expect(field.value).toBe("");
  }
  const prevented = (event: KeyboardEvent) => event.preventDefault();
  field.addEventListener("keydown", prevented, { capture: true });
  press("ArrowUp"); expect(field.value).toBe("");
  field.removeEventListener("keydown", prevented, { capture: true });
  const emoji = document.getElementById("message-emoji")!;
  for (const attribute of ["aria-expanded", "aria-busy"]) {
    emoji.setAttribute(attribute, "true");
    expect(press("ArrowUp").defaultPrevented).toBe(false);
    expect(field.value).toBe("");
    emoji.removeAttribute(attribute);
  }
  const menu = document.createElement("div"); document.body.append(menu);
  const stop = watchMenu(menu, field, () => {});
  expect(press("ArrowUp").defaultPrevented).toBe(false);
  expect(field.value).toBe("");
  stop();
  press("ArrowUp"); expect(field.value).toBe("Latest message");
});

it("uses only the open thread's history and discards its previous recall cursor", () => {
  const { field, threads, press, draft } = composer();
  press("ArrowUp"); press("ArrowUp"); expect(field.value).toBe("Older message");
  const other = new ConversationHistory();
  other.submit("other", "supervisor", "Other thread message");
  threads.set("studio:two", other);
  field.dataset.threadKey = "studio:two"; draft("Other draft");
  press("ArrowUp"); expect(field.value).toBe("Other thread message");
  press("ArrowDown"); expect(field.value).toBe("Other draft");
  field.dataset.threadKey = "empty:thread"; draft("");
  expect(press("ArrowUp").defaultPrevented).toBe(false);
  expect(press("ArrowDown").defaultPrevented).toBe(false);
  expect(field.value).toBe("");
});
