import type { WorkRowsContext } from "./work-rows-view";
import { WorkEventStream, type WorkEvent, type WorkEventDetail, type WorkEventsPage, type WorkEventSupport } from "./work-events";

export interface WorkEventTransport {
  workEvents(session: string): WorkEventSupport;
  requestWorkEvents(session: string, options?: { before?: string; agent?: string; limit?: number }): string | undefined;
  requestWorkEventDetail(session: string, eventId: string): string | undefined;
}

export interface WorkPictureDeps {
  transport(machineId: string): WorkEventTransport | undefined;
  repaintThread(machineId: string, session: string): void;
  repaintTimeline(): void;
  storage?: Pick<Storage, "getItem" | "setItem" | "removeItem">;
  setInterval?: (run: () => void, ms: number) => number;
  clearInterval?: (handle: number) => void;
}

export const SHOW_WORK_KEY = "commander.showWork";
export const PULL_REFRESH_MS = 10_000;

interface Watch { machineId: string; session: string; agent?: string }

function streamKey(machineId: string, session: string, agent?: string): string {
  return `${machineId}\u0000${session}\u0000${agent ?? ""}`;
}

export class WorkPicture {
  private readonly streams = new Map<string, WorkEventStream>();
  private readonly invalidated = new Set<WorkEventStream>();
  private readonly open = new Map<string, boolean>();
  private show: boolean;
  private thread: Watch | undefined;
  private timeline: Watch | undefined;
  private poll: number | undefined;

  constructor(private readonly deps: WorkPictureDeps) {
    this.show = deps.storage?.getItem(SHOW_WORK_KEY) === "1";
  }

  get showWork(): boolean { return this.show; }

  setShowWork(on: boolean): void {
    if (on === this.show) return;
    this.show = on;
    try { this.deps.storage?.setItem(SHOW_WORK_KEY, on ? "1" : "0"); } catch {  }
    if (on && this.thread) this.readNewest(this.thread);
    this.syncPoll();
    if (this.thread) this.deps.repaintThread(this.thread.machineId, this.thread.session);
  }

  supported(machineId: string, session: string): boolean {
    return (this.deps.transport(machineId)?.workEvents(session) ?? "none") !== "none";
  }

  timelineSupported(machineId: string, session: string): boolean {
    return this.deps.transport(machineId)?.workEvents(session) === "live";
  }

  stream(machineId: string, session: string, agent?: string): WorkEventStream {
    const key = streamKey(machineId, session, agent);
    let stream = this.streams.get(key);
    if (!stream) { stream = new WorkEventStream(agent); this.streams.set(key, stream); }
    return stream;
  }

  threadWork(machineId: string, session: string): readonly WorkEvent[] | undefined {
    if (!this.show || !this.supported(machineId, session)) return undefined;
    return this.stream(machineId, session).events;
  }

  watchThread(machineId: string | undefined, session: string | undefined): void {
    const previous = this.thread;
    this.thread = machineId && session ? { machineId, session } : undefined;
    const arrived = this.thread !== undefined && (previous?.machineId !== machineId || previous?.session !== session);
    if (this.thread && this.show && (arrived || !this.stream(machineId!, session!).loaded)) this.readNewest(this.thread);
    this.syncPoll();
  }

  watchTimeline(watch: Watch | undefined): void {
    this.timeline = watch;
    if (watch) this.readNewest(watch);
    this.syncPoll();
  }

  coverHistory(machineId: string, session: string, oldestTurnAt: number | undefined): void {
    if (!this.show || oldestTurnAt === undefined) return;
    const stream = this.stream(machineId, session);
    if (!stream.loaded || !stream.hasEarlier || stream.pending("older") || stream.cursor === undefined) return;
    const oldest = stream.oldestAt;
    if (oldest !== undefined && oldest <= oldestTurnAt) return;
    this.readOlder({ machineId, session });
  }

  readOlder(watch: Watch): void {
    const stream = this.stream(watch.machineId, watch.session, watch.agent);
    if (stream.pending("older") || stream.cursor === undefined) return;
    stream.requested(this.deps.transport(watch.machineId)?.requestWorkEvents(watch.session, { before: stream.cursor, ...(watch.agent ? { agent: watch.agent } : {}) }), "older");
  }

  rows(machineId: string, session: string, agent?: string): WorkRowsContext {
    const stream = this.stream(machineId, session, agent);
    const prefix = streamKey(machineId, session, agent);
    const savedKey = (key: string): string | undefined => key.startsWith("changes:") || key.startsWith("change:")
      ? `commander.workDisclosure:${JSON.stringify([prefix, key])}` : undefined;
    return {
      detail: (eventId) => stream.detail(eventId),
      requestDetail: (eventId) => {
        const state = stream.detail(eventId)?.state;
        if (state === "loading" || state === "offline") return;
        stream.requested(this.deps.transport(machineId)?.requestWorkEventDetail(session, eventId), { detail: eventId });
      },
      isOpen: (key) => {
        const current = this.open.get(`${prefix}\u0000${key}`);
        if (current !== undefined) return current;
        const saved = savedKey(key);
        try { if (saved && this.deps.storage?.getItem(saved) === "1") return true; } catch {  }
        return false;
      },
      setOpen: (key, open) => {
        this.open.set(`${prefix}\u0000${key}`, open);
        const saved = savedKey(key);
        try { if (saved) {
          if (open) this.deps.storage?.setItem(saved, "1");
          else this.deps.storage?.removeItem(saved);
        } } catch {  }
      },
    };
  }


  page(machineId: string, session: string, page: WorkEventsPage): void {
    for (const stream of this.sessionStreams(machineId, session)) {
      if (!stream.owns(page.request_id)) continue;
      const gap = stream.accept(page);
      if (gap !== undefined && this.visibleWatch(machineId, session, stream)) stream.requested(this.deps.transport(machineId)?.requestWorkEvents(session, { before: gap, ...(stream.agent ? { agent: stream.agent } : {}) }), "gap");
      this.refreshInvalidated(machineId, session, stream);
      this.repaint(machineId, session, stream);
      return;
    }
  }

  detail(machineId: string, session: string, detail: WorkEventDetail): void {
    for (const stream of this.sessionStreams(machineId, session)) {
      if (stream.acceptDetail(detail)) { this.repaint(machineId, session, stream); return; }
    }
  }

  failed(machineId: string, session: string, requestId: string, reason: string): void {
    for (const stream of this.sessionStreams(machineId, session)) {
      if (stream.failed(requestId, reason)) {
        this.refreshInvalidated(machineId, session, stream);
        this.repaint(machineId, session, stream);
        return;
      }
    }
  }

  appended(machineId: string, session: string): void {
    for (const watch of this.watching()) {
      if (watch.machineId === machineId && watch.session === session) {
        this.invalidated.add(this.stream(machineId, session, watch.agent));
        this.readNewest(watch);
      }
    }
  }

  disconnected(machineId: string, session: string): void {
    for (const stream of this.sessionStreams(machineId, session)) {
      stream.abandon();
      this.invalidated.delete(stream);
    }
  }

  reattached(machineId: string, session: string): void {
    for (const stream of this.sessionStreams(machineId, session)) {
      stream.reconnected();
      this.repaint(machineId, session, stream);
    }
    this.appended(machineId, session);
    this.syncPoll();
  }


  private watching(): Watch[] {
    const watches: Watch[] = [];
    if (this.thread && this.show) watches.push(this.thread);
    if (this.timeline) watches.push(this.timeline);
    return watches;
  }

  private sessionStreams(machineId: string, session: string): WorkEventStream[] {
    const prefix = `${machineId}\u0000${session}\u0000`;
    return [...this.streams].filter(([key]) => key.startsWith(prefix)).map(([, stream]) => stream);
  }

  private readNewest(watch: Watch): void {
    const stream = this.stream(watch.machineId, watch.session, watch.agent);
    if (stream.pending("newest")) return;
    if (watch.agent && !this.timelineSupported(watch.machineId, watch.session)) return;
    const request = this.deps.transport(watch.machineId)?.requestWorkEvents(watch.session, watch.agent ? { agent: watch.agent } : {});
    stream.requested(request, "newest");
    if (request !== undefined) this.invalidated.delete(stream);
  }

  private refreshInvalidated(machineId: string, session: string, stream: WorkEventStream): void {
    if (!this.invalidated.has(stream) || stream.pending("newest")) return;
    const watch = this.visibleWatch(machineId, session, stream);
    if (watch) this.readNewest(watch);
    else this.invalidated.delete(stream);
  }

  private visibleWatch(machineId: string, session: string, stream: WorkEventStream): Watch | undefined {
    return this.watching().find(watch => watch.machineId === machineId && watch.session === session && watch.agent === stream.agent);
  }

  private repaint(machineId: string, session: string, stream: WorkEventStream): void {
    if (stream.agent === undefined) this.deps.repaintThread(machineId, session);
    else if (this.timeline && this.timeline.machineId === machineId && this.timeline.session === session && this.timeline.agent === stream.agent) this.deps.repaintTimeline();
  }

  private syncPoll(): void {
    const pulled = this.watching().filter((watch) => this.deps.transport(watch.machineId)?.workEvents(watch.session) === "pull");
    if (pulled.length === 0) {
      if (this.poll !== undefined) (this.deps.clearInterval ?? clearInterval)(this.poll);
      this.poll = undefined;
      return;
    }
    if (this.poll !== undefined) return;
    this.poll = (this.deps.setInterval ?? ((run, ms) => window.setInterval(run, ms)))(() => {
      for (const watch of this.watching()) {
        if (this.deps.transport(watch.machineId)?.workEvents(watch.session) === "pull") this.readNewest(watch);
      }
    }, PULL_REFRESH_MS);
  }
}
