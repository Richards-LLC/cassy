import type { ConnectionState } from "./connection";

export class FirstConnectionAnnouncer {
  private readonly pending = new Set<string>();

  expect(machineId: string): void {
    this.pending.add(machineId);
  }

  forget(machineId: string): void {
    this.pending.delete(machineId);
  }

  isPending(machineId: string): boolean {
    return this.pending.has(machineId);
  }

  observe(machineId: string, label: string, state: Pick<ConnectionState, "phase" | "degraded">): string | undefined {
    if (!this.pending.has(machineId)) return undefined;
    if (state.phase !== "live" || state.degraded) return undefined;
    this.pending.delete(machineId);
    return `${label} connected`;
  }
}

export interface InstalledMachineIdentity {
  readonly id: string;
  readonly label: string;
}

export interface InstallAnnouncementDeps<M extends InstalledMachineIdentity> {
  readonly announcer: FirstConnectionAnnouncer;
  readonly notify: (text: string) => void;
  readonly startConnection: (machine: M) => void;
}

export function installPairedMachine<M extends InstalledMachineIdentity>(machine: M, deps: InstallAnnouncementDeps<M>): void {
  deps.announcer.expect(machine.id);
  deps.notify(`Access saved — connecting to ${machine.label}…`);
  deps.startConnection(machine);
}
