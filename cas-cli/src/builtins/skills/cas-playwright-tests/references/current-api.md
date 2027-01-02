---
metadata:
  managed_by: cas
---

# Current Playwright authoring APIs

## Locators and evidence

- Use getByRole(role, { name, description }) when accessible descriptions distinguish same-named controls; prefer a container when that represents the contract.
- within() selects the containing match: page.getByRole('cell', { name: fixture.id }).within(page.getByRole('row')). Scope its controls from the resulting row.
- ariaSnapshotJSON() provides structured evidence for final.aria.json. Retained evidence may include full copy; assertions still prove structure/state or independent fixture values.
- getByRef('e2') consumes the current AI-mode snapshot's reference. Refresh snapshots after changes and translate exploratory refs into durable semantic locators before committing a spec.
- Use .visible() for hidden retained matches and the public upload/drop/passkey APIs for those behaviors; let actionability wait for non-inert controls rather than forcing clicks.

## Fixtures and persisted outcomes

Select live fixtures from server state using the UI's actual prerequisites, including required payload/version fields; missing data fails with a seed instruction. Seed through the current product write path; prefer a documented no-model-spend operation over retired seed endpoints. Arm response observation before navigation/action, match the resource id and query, and wait for the page's own read before interacting. Compare rendered lists to that captured payload, not a second query with different ordering.

For Cancel/Save, read the original value, seed a run-unique marker and verify server read-back. At 390 and 1440 pixels, record backend non-GET requests across edit → blur → Cancel and await the app's settled discard state; assert no write, no edited marker, and unchanged UI/server seed. For Save, assert the expected write count/method/status, rendered value and independent server read-back; reload at the second viewport and assert ARIA structure with fixture-derived values. Restore the original in finally and verify restoration, including after failed assertions.

## Media and timers

For Chromium microphone journeys, use launchOptions.args `['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream']` and permissions `['microphone']`; drive the real recorder/transcription endpoint and assert composer text or its documented stable refusal code.

On a hermetic timer page, install `await page.clock.install()` before goto, then `await page.clock.fastForward('02:01')` and `fastForward('12:00')` across product thresholds. Assert each state transition, count mocked refreshes to prove manual retry reads again, then make the fixture ready. Keep real network completion event-driven.

## Async jobs

For a flow that starts a background job, read the job id from the submit response and grade the job on its server status; open the result screen only after a terminal status.

```ts
test.setTimeout(15 * 60_000); // the poll must fit inside the test timeout
const submitted = page.waitForResponse((r) => r.request().method() === 'POST'
  && new URL(r.url()).pathname === '/api/jobs');  // armed before the click
await page.getByRole('button', { name: 'Run audit' }).click();
const { jobId } = await (await submitted).json();
await expect.poll(async () => {
  const res = await page.request.get(`${apiURL}/api/jobs/${jobId}`);
  return res.ok() ? (await res.json()).status : `http_${res.status()}`;
}, { timeout: 10 * 60_000, intervals: [10_000] })
  .toMatch(/^(complete|failed)$/); // every terminal status, copied from the backend
```

Matching every terminal status ends the wait early on failure. Copy the names from the backend code: a guessed `completed` for a real `analysis_complete` polls until the timeout. Then assert success separately: the final status plus the domain result. For a UI completion promise, also observe the page's own terminal poll. To prove polling cannot block input, hold every poll request until the input assertion completes, then release in finally; a fixed delay proves only that delay.

## Locks

Declare { lock: 'shared-fixture' } only for deliberately shared resources that cannot be isolated. -exclusive- runs while no other test in that Playwright run executes. Outside fullyParallel, a declared lock may hold the whole file, including tests without that lock; account for lost parallelism. Locks coordinate within one invocation across workers/files/projects, not a distributed mutex across independent CI runs/shard machines. Give those runs unique ports/accounts/data or use external coordination.

## Upgrade compatibility

Description-only skip/fixme/fail/slow overloads are additions; boolean and callback conditions remain. Skip policy is separate from API compatibility. Check useDefineForClassFields constructor initialization, RFC 6265 cookie behavior, appended request params and globally empty sharded selections where the project uses them. An empty shard is valid if other shards execute required tests; a globally empty required suite is not.

In 1.66:

- retries also accepts per-error rules; policy stays retries: 0.
- Leave locateOnlyVisible off: it changes what strictness, counts and nth() see. Use .visible() on the one locator that needs it.
- locator.waitForFunction() now awaits an async predicate, so one that resolves false keeps waiting.
- ARIA snapshots add `[required]`; review each changed expectation instead of bulk-updating.
- A project can own its webServer, which starts only when that project is selected.

After upgrading, generate init-agents and init-skills for the project's harness in scratch, inspect the diff and retain this policy layer. Do not commit an upstream healer that edits assertions or hides product bugs.

Sources: [release notes](https://playwright.dev/docs/release-notes), [test locks](https://playwright.dev/docs/test-parallel#test-locks), [reporters](https://playwright.dev/docs/test-reporters), [agents](https://playwright.dev/docs/test-agents), [clock](https://playwright.dev/docs/clock), [tagged types](https://github.com/microsoft/playwright/blob/v1.66.1/packages/playwright/types/test.d.ts).
