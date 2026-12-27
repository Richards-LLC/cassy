import { AuthenticationError, HubRequestError } from "./connection";
import { FACTORY_MANAGE_CAPABILITY } from "./pairing-scopes";

export type WriteMode = "create" | "edit" | "delete";
export const WRITE_MODES: readonly WriteMode[] = ["create", "edit", "delete"];

export interface WriteGrantDraft {
  task: string;
  path: string;
  modes: Set<WriteMode>;
  reason: string;
}

export type WriteGrantStage = "editing" | "confirm-grant" | "confirm-revoke" | "sending";

export interface WriteGrantResult {
  readonly tone: "ok" | "error";
  readonly text: string;
  readonly task?: string;
}

export type WriteGrantBody = Readonly<Record<string, unknown>>;
export type WriteGrantSend = (body: WriteGrantBody) => Promise<Readonly<Record<string, unknown>> | undefined>;

interface WriteGrantIssue {
  readonly field: keyof WriteGrantDraft;
  readonly message: string;
}

export class WriteGrantState {
  draft: WriteGrantDraft = { task: "", path: "", modes: new Set(["create", "edit"]), reason: "" };
  stage: WriteGrantStage = "editing";
  result: WriteGrantResult | undefined;

  reset(tasks: readonly { readonly id: string }[]): void {
    this.draft = { task: tasks[0]?.id ?? "", path: "", modes: new Set(["create", "edit"]), reason: "" };
    this.stage = "editing";
    this.result = undefined;
  }

  validate(): WriteGrantIssue | undefined {
    if (!this.draft.task) return { field: "task", message: "Choose the task the grant is for." };
    const path = this.draft.path.trim();
    if (!(path.startsWith("/") || path.startsWith("~/"))) return { field: "path", message: "Enter the folder to grant, as an absolute path or ~/…" };
    if (!this.draft.reason.trim()) return { field: "reason", message: "Say why: the reason is recorded on the task." };
    if (this.draft.modes.size === 0) return { field: "modes", message: "Choose at least one of create, edit or delete." };
    return undefined;
  }

  review(): WriteGrantIssue | undefined {
    const problem = this.validate();
    if (problem) return problem;
    this.result = undefined;
    this.stage = "confirm-grant";
  }

  askRevoke(): WriteGrantIssue | undefined {
    if (!this.draft.task) return { field: "task", message: "Choose the task the grant is for." };
    this.result = undefined;
    this.stage = "confirm-revoke";
  }

  cancel(): void {
    this.stage = "editing";
  }

  modeText(): string {
    return WRITE_MODES.filter((mode) => this.draft.modes.has(mode)).join("+");
  }

  question(): string {
    return this.stage === "confirm-revoke"
      ? `Revoke every write grant for ${this.draft.task}?`
      : `Grant agents on ${this.draft.task} ${this.modeText()} in ${this.draft.path.trim()} until the task closes?`;
  }

  grantBody(): WriteGrantBody {
    return { action: "grant", task: this.draft.task, path: this.draft.path.trim(), mode: this.modeText(), reason: this.draft.reason.trim() };
  }

  revokeBody(): WriteGrantBody {
    return { action: "revoke", task: this.draft.task };
  }
}

const MISSING_MANAGE = `this pairing lacks the ${FACTORY_MANAGE_CAPABILITY} permission. Add it in Paired machines.`;

function refusal(error: unknown): string {
  if (error instanceof AuthenticationError) {
    return error.kind === "scope-mismatch"
      ? MISSING_MANAGE
      : "the pairing is no longer accepted. Pair the machine again.";
  }
  if (!(error instanceof HubRequestError)) return "the machine could not be reached. Check its connection and try again.";
  if (error.status === 403) return MISSING_MANAGE;
  if (error.status === 401) return "the pairing is no longer accepted. Pair the machine again.";
  if (error.detail?.trim()) return error.detail.trim();
  return error.status >= 500 ? "the machine returned an error. Try again." : "the machine refused the request.";
}

export async function sendWriteGrant(state: WriteGrantState, send: WriteGrantSend, kind: "grant" | "revoke"): Promise<void> {
  const body = kind === "grant" ? state.grantBody() : state.revokeBody();
  const task = state.draft.task;
  state.stage = "sending";
  try {
    const answer = await send(body);
    if (kind === "grant") {
      const grant = (answer?.grant ?? {}) as Record<string, unknown>;
      const modes = Array.isArray(grant.modes) ? (grant.modes as string[]).join("+") : state.modeText();
      const path = typeof grant.path === "string" ? grant.path : state.draft.path.trim();
      state.result = { tone: "ok", text: `Write access granted for ${task}: ${path} (${modes}) until the task closes.`, task };
      state.draft.path = "";
      state.draft.reason = "";
    } else {
      const removed = Number(answer?.removed ?? 0);
      state.result = { tone: "ok", text: `Write access revoked for ${task}: ${removed} ${removed === 1 ? "grant" : "grants"} removed.`, task };
    }
  } catch (error) {
    state.result = { tone: "error", text: `Could not ${kind}: ${refusal(error)}` };
  } finally {
    state.stage = "editing";
  }
}

export function focusAfterResult(state: WriteGrantState, sent: "grant" | "revoke"): string {
  return (state.result?.tone === "ok") === (sent === "grant") ? "header:grant-revoke" : "header:grant-review";
}
