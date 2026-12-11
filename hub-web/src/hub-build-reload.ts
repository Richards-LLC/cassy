const ATTEMPTED = "commander.build-reload";
const RETRY_MS = 5_000;

export function watchHubBuild(page: { loaded: string; session: Pick<Storage, "getItem" | "setItem">; holdsWords(): boolean; reload(): void }): { observe(build: string): void; pending(): boolean } {
  let target: string | undefined;
  let retry: ReturnType<typeof setInterval> | undefined;
  const attempt = (): boolean => {
    if (!target || page.holdsWords()) return false;
    clearInterval(retry);
    page.session.setItem(ATTEMPTED, target);
    page.reload();
    return true;
  };
  return {
    observe(build) {
      if (build === page.loaded || build === target || page.session.getItem(ATTEMPTED) === build) return;
      target = build;
      if (!attempt()) retry ??= setInterval(attempt, RETRY_MS);
    },
    pending: () => target !== undefined,
  };
}

export function everyDraftKept(memory: ReadonlyMap<string, { text: string }>, disk: ReadonlyMap<string, { text: string }>): boolean {
  return [...memory].every(([key, draft]) => !draft.text.trim() || disk.get(key)?.text === draft.text);
}
