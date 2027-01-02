import { SESSION_ENDED_GUIDANCE } from "./conversation-shell";
import { isComposingKey } from "./form-submit";
import type { HubSession, Scope } from "./types";

export function supervisorTarget(session: HubSession | undefined): string | undefined {
  const target = session?.supervisor.trim();
  return target || undefined;
}

export function supervisorMessage(target: string, text: string, clientRef?: string, inReplyTo?: number): Record<string, unknown> {
  return {
    SendMessage: {
      ...(clientRef ? { client_ref: clientRef } : {}),
      ...(inReplyTo === undefined ? {} : { in_reply_to: inReplyTo }),
      target,
      text,
      summary: "Cassy Cloud message",
      urgent: false,
      attribution: {
        device_id: null,
        credential_id: null,
        device_label: null,
        operator_label: null,
        controller_origin: null,
        request_id: null,
      },
    },
  };
}

export interface ComposerKeyEvent {
  readonly key: string;
  readonly shiftKey: boolean;
  readonly altKey: boolean;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly isComposing: boolean;
  readonly keyCode?: number;
}

export function sendsOnEnter(event: ComposerKeyEvent): boolean {
  if (event.key !== "Enter") return false;
  if (isComposingKey(event)) return false;
  return !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey;
}

export type SupervisorSendBlock =
  | "empty"
  | "no-session"
  | "ended"
  | "no-supervisor"
  | "checking-hub"
  | "unsupported-hub"
  | "missing-scope";

export type SupervisorSendPlan =
  | { kind: "send" }
  | { kind: "blocked"; block: SupervisorSendBlock; reason: string };

export interface SupervisorSendContext {
  readonly ended?: boolean;
  readonly text: string;
  readonly machineLabel: string | undefined;
  readonly session: string | undefined;
  readonly supervisor: string | undefined;
  readonly daemonAttach: boolean | undefined;
  readonly scopes: readonly Scope[];
  readonly leaseHeldByMe: boolean;
  readonly leaseControllerLabel: string | undefined;
}

export function sendBlockTone(block: SupervisorSendBlock): "info" | "error" {
  return block === "missing-scope" ? "info" : "error";
}

export function planSupervisorSend(context: SupervisorSendContext): SupervisorSendPlan {
  if (!context.machineLabel || !context.session) {
    return { kind: "blocked", block: "no-session", reason: "Choose a paired machine and a live session before sending a message." };
  }
  if (context.ended) return { kind: "blocked", block: "ended", reason: SESSION_ENDED_GUIDANCE };
  if (context.daemonAttach === undefined) {
    return { kind: "blocked", block: "checking-hub", reason: "Checking this machine's message support. Commander retries when the connection returns." };
  }
  if (!context.daemonAttach) {
    return {
      kind: "blocked",
      block: "unsupported-hub",
      reason: "This hub is too old to accept Cassy Cloud messages. Upgrade the hub, then reconnect this machine.",
    };
  }
  if (!context.supervisor) {
    return { kind: "blocked", block: "no-supervisor", reason: "This session has no supervisor to message." };
  }
  if (!context.scopes.includes("message-send")) {
    return {
      kind: "blocked",
      block: "missing-scope",
      reason: `This browser can read this conversation but not send messages. Ask whoever runs ${context.machineLabel} for a link that can send, then open it here.`,
    };
  }
  if (context.text.trim().length === 0) {
    return { kind: "blocked", block: "empty", reason: "Type a message before sending it to the supervisor." };
  }
  return { kind: "send" };
}

/** The newest composer draft still on its way into each conversation's journal. */
export class SubmittingDrafts {
  private readonly newest = new Map<string, { readonly draft: string }>();

  /**
   * The composer keeps its draft until the journal accepts it, so Enter pressed
   * again meanwhile is the same message: `undefined` means do not send it.
   * Otherwise returns the callback that ends this submission.
   */
  begin(thread: string, text: string, fileIds: readonly string[]): (() => void) | undefined {
    const draft = JSON.stringify([text.trim(), fileIds]);
    if (this.newest.get(thread)?.draft === draft) return undefined;
    const submission = { draft };
    this.newest.set(thread, submission);
    return () => { if (this.newest.get(thread) === submission) this.newest.delete(thread); };
  }
}
