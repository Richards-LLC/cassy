import type { Page } from "@playwright/test";

export async function journalRows(page: Page, store: "sends" | "replies") {
  return page.evaluate((store) => new Promise<Array<{ scope: { hub: string; session: string; device: string }; send?: { id: string; text: string; state: string }; reply?: { notification_id: number; message: string } }>>((resolve, reject) => {
    const request = indexedDB.open("cas-commander-delivery-v2", 1);
    request.onupgradeneeded = () => request.transaction?.abort();
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const db = request.result;
      const tx = db.transaction(store, "readonly");
      const read = tx.objectStore(store).getAll();
      tx.oncomplete = () => { db.close(); resolve(read.result); };
      tx.onabort = () => { db.close(); reject(tx.error); };
    };
  }), store);
}

/** From the next load, Commander renders but its journal restore waits for the returned release. */
export async function holdJournalRestore(page: Page): Promise<() => Promise<void>> {
  await page.addInitScript(() => {
    // The first open reads the removals Commander needs before it can render.
    let loadingRemovals = true;
    let released = false;
    const pending: (() => void)[] = [];
    (window as unknown as { releaseJournal: () => void }).releaseJournal = () => { released = true; pending.splice(0).forEach(run => run()); };
    const original = IDBFactory.prototype.open;
    const setter = Object.getOwnPropertyDescriptor(IDBRequest.prototype, "onsuccess")!.set!;
    IDBFactory.prototype.open = function(...args: Parameters<IDBFactory["open"]>) {
      const request = original.apply(this, args);
      if (args[0] !== "cas-commander-delivery-v2") return request;
      if (loadingRemovals) { loadingRemovals = false; return request; }
      Object.defineProperty(request, "onsuccess", { set(callback) {
        setter.call(request, (event: Event) => { const run = () => callback.call(request, event); if (released) run(); else pending.push(run); });
      } });
      return request;
    };
  });
  return () => page.evaluate(() => (window as unknown as { releaseJournal: () => void }).releaseJournal());
}
