import { field } from "./field";
import type { FleetTask } from "./fleet-ops";
import { bindForm, fieldFeedback } from "./form-submit";
import { WRITE_MODES, type WriteGrantState } from "./write-grant";

export interface WriteAccessHandlers {
  reviewed(): void;
  confirm(): void;
  cancel(): void;
}

export interface WriteAccessContext {
  readonly state: WriteGrantState;
  readonly tasks: readonly FleetTask[];
  readonly on: WriteAccessHandlers;
  readonly where?: string;
}

export const WRITE_ACCESS_TITLE = "Write access outside the worktree";
const WRITE_ACCESS_TITLE_ID = "write-grant-title";
const WRITE_ACCESS_QUESTION_ID = "write-grant-question";

function button(document: Document, text: string, className: string, focusKey: string, onclick: (() => void) | null): HTMLButtonElement {
  const node = document.createElement("button");
  node.type = "button";
  node.className = className;
  node.textContent = text;
  node.dataset.fleetFocus = focusKey;
  node.onclick = onclick;
  return node;
}

export function writeAccessPanel(document: Document, context: WriteAccessContext): HTMLElement {
  const { state, on } = context;
  const panel = document.createElement("form");
  panel.className = "fleet-ops-panel write-grant";
  panel.dataset.testid = "write-grant";
  panel.setAttribute("aria-labelledby", WRITE_ACCESS_TITLE_ID);
  panel.dataset.closeLabel = "Close write access";
  const title = document.createElement("h3");
  title.id = WRITE_ACCESS_TITLE_ID;
  title.className = "write-grant-title";
  title.textContent = WRITE_ACCESS_TITLE;
  const lead = document.createElement("p");
  lead.className = "write-grant-lead";
  lead.dataset.testid = "write-grant-lead";
  lead.textContent = "Lets the agents on one task write to a folder outside their worktree until the task closes.";
  panel.append(title);
  if (context.where) {
    const where = document.createElement("p");
    where.className = "write-grant-where";
    where.textContent = context.where;
    panel.append(where);
  }
  panel.append(lead);

  if (state.stage === "confirm-grant" || state.stage === "confirm-revoke" || state.stage === "sending") {
    const confirm = document.createElement("div");
    confirm.className = "fleet-ops-confirm write-grant-confirm";
    confirm.setAttribute("role", "alertdialog");
    confirm.setAttribute("aria-label", state.stage === "confirm-revoke" ? "Confirm revoke" : "Confirm write access");
    const question = document.createElement("p");
    question.id = WRITE_ACCESS_QUESTION_ID;
    question.textContent = state.question();
    confirm.setAttribute("aria-describedby", question.id);
    const cancel = button(document, "Cancel", "write-grant-cancel btn btn-secondary btn-sm", "header:grant-cancel", () => on.cancel());
    const go = button(document, state.stage === "confirm-revoke" ? "Revoke" : "Grant", `write-grant-go btn btn-sm ${state.stage === "confirm-revoke" ? "btn-destructive" : "primary btn-primary"}`, "header:grant-go", () => on.confirm());
    if (state.stage === "sending") {
      go.disabled = true;
      cancel.disabled = true;
    }
    confirm.append(question, cancel, go);
    panel.append(confirm);
  } else {
    const task = field(document, {
      kind: "select", label: "Task", name: "task", required: true, controlClass: "write-grant-task",
      options: context.tasks.map(item => [item.id, `${item.title?.trim() || "Untitled task"} · ${item.id}`] as const),
    });
    task.control.value = state.draft.task;
    task.control.dataset.fleetFocus = "header:grant-task";
    task.control.onchange = () => { state.draft.task = task.control.value; };

    const path = field(document, {
      kind: "identifier", label: "Folder", name: "path", enter: "go", required: true, value: state.draft.path,
      hint: "A folder outside the worktree, such as ~/notes/requests.", controlClass: "write-grant-path",
    });
    path.control.dataset.fleetFocus = "header:grant-path";
    path.control.oninput = () => { state.draft.path = path.control.value; };

    const modes = field(document, {
      kind: "checkboxes", label: "Allow", name: "mode", required: true, controlClass: "write-grant-mode",
      options: WRITE_MODES.map(mode => [mode, mode] as const), value: [...state.draft.modes],
    });
    const boxes = [...modes.root.querySelectorAll<HTMLInputElement>("input")];
    WRITE_MODES.forEach((mode, index) => {
      const box = boxes[index]!;
      box.dataset.fleetFocus = `header:grant-mode:${mode}`;
      box.onchange = () => {
        if (box.checked) state.draft.modes.add(mode);
        else state.draft.modes.delete(mode);
      };
    });

    const reason = field(document, {
      kind: "prose", label: "Reason", name: "reason", enter: "go", required: true, value: state.draft.reason,
      hint: "Recorded on the task.",
    });
    reason.control.dataset.fleetFocus = "header:grant-reason";
    reason.control.oninput = () => { state.draft.reason = reason.control.value; };

    const actions = document.createElement("div");
    actions.className = "write-grant-actions";
    const review = button(document, "Review grant", "write-grant-review primary btn btn-primary btn-sm", "header:grant-review", null);
    review.type = "submit";
    const revoke = button(document, "Revoke…", "write-grant-revoke btn btn-secondary btn-sm", "header:grant-revoke", () => {
      const issue = state.askRevoke();
      if (issue) fieldFeedback(task.control).show(issue.message);
      else on.reviewed();
    });
    actions.append(review, revoke);
    panel.append(task.root, path.root, modes.root, reason.root, actions);
    const feedback = { task: fieldFeedback(task.control), path: fieldFeedback(path.control), modes: fieldFeedback(modes.control), reason: fieldFeedback(reason.control) };
    modes.root.addEventListener("change", feedback.modes.clear);
    bindForm(panel, () => {
      const issue = state.review();
      if (issue) feedback[issue.field].show(issue.message);
      else on.reviewed();
    });
  }

  if (state.result) {
    const line = document.createElement("p");
    line.className = `write-grant-result fleet-ops-note fleet-ops-note--${state.result.tone === "ok" ? "ok" : "error"}`;
    line.setAttribute("role", "status");
    line.setAttribute("aria-label", "Write access result");
    const at = state.result.task ? state.result.text.indexOf(state.result.task) : -1;
    if (at < 0) line.textContent = state.result.text;
    else {
      const id = document.createElement("span");
      id.className = "write-grant-id";
      id.textContent = state.result.task!;
      line.append(state.result.text.slice(0, at), id, state.result.text.slice(at + state.result.task!.length));
    }
    panel.append(line);
    if (state.result.tone === "error") panel.oninput = panel.onchange = () => {
      state.result = undefined;
      line.remove();
    };
  }
  return panel;
}
