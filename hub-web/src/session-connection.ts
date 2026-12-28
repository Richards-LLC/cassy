import type { AttachSnapshot, ConnectionSnapshot } from "./connection-state";

export function sessionConnection(
  machine: ConnectionSnapshot | undefined,
  attach: AttachSnapshot | undefined,
  wasLive: boolean,
  responding = false,
): ConnectionSnapshot | undefined {
  if (!machine) return machine;
  if (machine.phase !== "live") {
    if (responding && attach?.phase === "live" && machine.phase !== "idle"
      && !machine.fatal && !machine.authFailure && !machine.networkAccessHelp && !machine.degraded) return attach;
    return machine;
  }
  if (!attach || attach.phase === "live" || attach.phase === "idle") return machine;
  if (attach.fatal === true || attach.authFailure) return attach;
  if (wasLive) return { ...attach, phase: "backoff" };
  return firstAttachRetry(attach, wasLive) ? { ...attach, phase: openingPhase(attach) } : attach;
}

export const FIRST_ATTACH_QUIET_FAILURES = 1;

export function firstAttachRetry(attach: AttachSnapshot | undefined, wasLive: boolean): boolean {
  if (!attach || wasLive || attach.fatal === true || attach.authFailure) return false;
  if (attach.phase !== "failed" && attach.phase !== "backoff") return false;
  const failures = attach.phase === "failed" ? attach.attempt + 1 : attach.attempt;
  return failures <= FIRST_ATTACH_QUIET_FAILURES;
}

function openingPhase(attach: AttachSnapshot): ConnectionSnapshot["phase"] {
  return attach.stage === "live" || attach.stage === "idle" ? "attaching" : attach.stage;
}

export function machineConnection(
  machine: ConnectionSnapshot | undefined,
  sessions: ReadonlyArray<{ attach: AttachSnapshot | undefined; wasLive: boolean; responding?: boolean }>,
): ConnectionSnapshot | undefined {
  if (!machine) return machine;
  if (machine.phase !== "live") {
    const speaking = sessions.find(({ attach, responding }) => responding && attach?.phase === "live");
    const effective = speaking && sessionConnection(machine, speaking.attach, speaking.wasLive, speaking.responding);
    if (effective?.phase !== "live") return machine;
    machine = effective;
  }
  const answering = sessions.some(({ attach, responding }) => responding === true && attach?.phase === "live");
  for (const { attach, wasLive } of sessions) {
    if (!wasLive && attach && (firstAttachInProgress(attach) || firstAttachRetry(attach, wasLive))) continue;
    if (wasLive && attach && sessionOnlyReconnect(attach)) continue;
    if (answering && attach && attach.phase !== "live" && attach.fatal !== true && !attach.authFailure) continue;
    const effective = sessionConnection(machine, attach, wasLive);
    if (effective && effective.phase !== "live") return effective;
  }
  return machine;
}

function firstAttachInProgress(attach: AttachSnapshot): boolean {
  return attach.fatal !== true && !attach.authFailure && attach.phase !== "failed" && attach.phase !== "backoff" && attach.phase !== "live";
}

function sessionOnlyReconnect(attach: AttachSnapshot): boolean {
  return attach.sessionOnly === true && attach.fatal !== true && !attach.authFailure && attach.phase !== "live" && attach.phase !== "idle";
}
