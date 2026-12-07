import { vi } from "vitest";

/** Linked synchronous ports for controller tests; browser journeys prove real transfer/navigation. */
export class SceneTestPort {
  onmessage: ((event: MessageEvent) => void) | null = null;
  peer!: SceneTestPort;
  private closed = false;
  postMessage = vi.fn((data: unknown) => {
    if (!this.closed && !this.peer.closed) this.peer.onmessage?.({ data } as MessageEvent);
  });
  start = vi.fn();
  close = vi.fn(() => { this.closed = true; });
}

export function stubSceneChannels() {
  const channels: { port1: SceneTestPort; port2: SceneTestPort }[] = [];
  vi.stubGlobal("MessageChannel", class {
    port1 = new SceneTestPort();
    port2 = new SceneTestPort();
    constructor() {
      this.port1.peer = this.port2;
      this.port2.peer = this.port1;
      channels.push(this);
    }
  });
  return channels;
}
