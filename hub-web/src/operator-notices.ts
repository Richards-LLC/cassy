import { deliveryNoticeAttention, type AttentionContent } from "./attention";
import type { OperatorReply } from "./types";

export const NOTICE_KIND = "delivery_stall";

export function isOperatorNotice(reply: Pick<OperatorReply, "notice">): boolean {
  return reply.notice !== undefined && reply.notice !== null;
}

export function noticeSessionPrefix(machineId: string, session: string): string {
  return `notice:${machineId}:${session}:`;
}

export function noticeFingerprint(machineId: string, session: string, notificationId: number, subject?: number): string {
  return `${noticeSessionPrefix(machineId, session)}${subject ?? notificationId}`;
}

export type NoticePlan =
  | { action: "raise"; fingerprint: string; content: AttentionContent }
  | { action: "resolve"; fingerprint: string }
  | { action: "none"; fingerprint: string };

export function planNotice(machineId: string, session: string, reply: OperatorReply, known: (fingerprint: string) => boolean): NoticePlan {
  const notice = reply.notice!;
  const fingerprint = noticeFingerprint(machineId, session, reply.notification_id, notice.subject);
  if (notice.resolved) return { action: "resolve", fingerprint };
  if (known(fingerprint)) return { action: "none", fingerprint };
  return {
    action: "raise",
    fingerprint,
    content: {
      ...deliveryNoticeAttention(reply.summary ?? "", reply.message),
      fingerprint,
    },
  };
}

export function noticeTime(at: string | undefined, now: number = Date.now()): string | undefined {
  if (!at) return undefined;
  const parsed = Date.parse(at);
  if (!Number.isFinite(parsed)) return undefined;
  return new Date(Math.min(parsed, now)).toISOString();
}

export class NoticePersistence {
  private readonly writes = new Map<string, Promise<void>>();

  keep(key: string, reply: OperatorReply, persist: () => Promise<void>, current: () => Promise<boolean>, acknowledge: () => void): Promise<void> {
    if (!isOperatorNotice(reply) || !Number.isSafeInteger(reply.notification_id) || reply.notification_id <= 0) return Promise.resolve();
    const pending = (this.writes.get(key) ?? Promise.resolve()).then(async () => {
      if (!await current()) return;
      await persist();
      if (await current()) acknowledge();
    }).catch(() => {  });
    this.writes.set(key, pending);
    void pending.then(() => { if (this.writes.get(key) === pending) this.writes.delete(key); });
    return pending;
  }
}
