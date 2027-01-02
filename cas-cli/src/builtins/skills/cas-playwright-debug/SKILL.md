---
name: cas-playwright-debug
description: Use when a Playwright test fails, flakes or times out and needs trace evidence, a root cause or a measured flake diagnosis; authoring/configuration uses cas-playwright-tests.
metadata:
  managed_by: cas
---

# Playwright debugging

Read retained evidence before editing. Use the current stable locked install and matching browsers under the project's supported runtime; [cas-playwright-tests](../cas-playwright-tests/SKILL.md) owns configuration, targets, locators and test-agent policy.

## Read the failure

Shortest path from a failed spec to its cause, run from the package that owns the config. Use the project's own test wrapper where it has one and pass it the same selection.

```bash
npx playwright test tests/x.spec.ts:42 --project=<name> --trace=retain-on-failure
npx playwright trace open <trace.zip path printed by the failure>
npx playwright trace actions --errors-only      # gives the failed action's number
npx playwright trace action <id>                # expected, received, call log
# fix the cause, then replay only what failed
npx playwright test tests/x.spec.ts:42 --last-failed --project=<name>
npx playwright trace close
```

Skip the first command when the failure already has a retained trace. Copy that trace to task artifacts before any rerun: a new run clears the output directory. `--last-failed` reads `.last-run.json` there, so it needs the same config and output directory. Always keep the `spec:line`: without that file, `--last-failed` alone runs every test. Confirm the rerun reports a non-zero passed count.

Go further only when the action does not explain the failure, one bounded query at a time. Snapshot queries default to the before phase; pass `--phase after` to see what a failed assertion saw:

```bash
npx playwright trace snapshot <id> --phase after -- snapshot --depth=4
npx playwright trace snapshot <id> --phase after -- eval "document.querySelector('[role=status]').textContent"
npx playwright trace screenshot <id>
npx playwright trace requests --failed
npx playwright trace console --errors-only
npx playwright trace errors
npx playwright trace attachments
```

The action records params, call log, source and available phases (before/action/after). Use --grep to narrow actions/requests; inspect error-context.md beside the trace. Retain captures in task artifacts.

For obsolete routes/selectors, apply the authoring skill's source inventory before rerunning. Missing network facts fail setup; repair observation against the current endpoint rather than grading a blind walk.

Classify the failed action: locator ambiguity/missing match; actionability including inert controls; wrong contract value; missing/wrong-origin route/auth; or shared-resource interference. Compare base/tip under the same seed, runtime and target before calling a regression. When correct assertions expose a product bug, file it and keep the failure; an assertion rewrite cannot repair the product.

## Step through a named failure

--debug=cli keeps the config's headless setting, so it needs no display or xvfb on macOS or Linux. Plain --debug, --headed and --ui open a window: never use them on macOS, and on Linux only under xvfb-run -a. Run it in the background with a log, which prints the session name.

```bash
mkdir -p target
npx playwright test tests/x.spec.ts:42 --project=<name> --debug=cli > target/pw-debug.log 2>&1 &
npx playwright cli attach tw-XXXXXX
npx playwright cli -s=tw-XXXXXX pause-at x.spec.ts:57
npx playwright cli -s=tw-XXXXXX find "Published" --max-results=5
npx playwright cli -s=tw-XXXXXX snapshot --depth=4
npx playwright cli -s=tw-XXXXXX step-over
npx playwright cli -s=tw-XXXXXX console
npx playwright cli -s=tw-XXXXXX resume
```

Use the session id after attach; snapshot refs expire after changes. Translate generated action code into the canonical semantic locator policy rather than pasting a fragile ref. Resume/close only the owned run. cli kill-all stops sessions globally: use it only in an isolated scratch home where every session is yours. PLAYWRIGHT_DASHBOARD=1 with cli show is an optional dashboard branch, also isolated under xvfb on these hosts.

## Page-level depth: chrome-devtools

Reach for the chrome-devtools tool (`cas tools`, headless and isolated) when the question is performance traces, Core Web Vitals, network timing or console detail on a live page; Playwright stays the journey driver and trace reader. When one journey needs both, give them one Chrome: start it headless with a scratch profile and attach each side to it.

```bash
mkdir -p target
google-chrome --headless --remote-debugging-port=9333 --user-data-dir="$(mktemp -d)" about:blank > target/chrome.log 2>&1 &
# Playwright: --cdp-endpoint=http://127.0.0.1:9333   chrome-devtools: --browser-url=http://127.0.0.1:9333
```

Never attach to a profile that holds the operator's sessions.

## Measure a flake

```bash
npx playwright test tests/x.spec.ts:42 --repeat-each=20 --workers=4 --shuffle 1729 --add-reporter failures
```

Record failures/executions, seed, workers and the original failure signature. A single pass or failure cannot prove/disprove contention. Inspect shared identities, ports, mutable data and order-dependent setup; fix isolation first. For trace/runtime hangs, compare base/runtime controls and a labelled trace-off diagnostic without claiming it satisfies evidence requirements.

Banned fixes: retries, raised timeouts, sleeps/waitForTimeout, networkidle, strictness-silencing .first(), swallowed catches, skipped product failures and weakened assertions. Repeated diagnostics retain failures; they never turn a failed CI run green.

Done when retained evidence names the cause, the fix preserves the title's promise, the affected selection passes and the chosen repeated/order-varied diagnostic reports its actual result. Use the project's existing integration owner for broad proof.

Sources: [coding agents](https://playwright.dev/docs/getting-started-cli), [release notes](https://playwright.dev/docs/release-notes), [test locks](https://playwright.dev/docs/test-parallel#test-locks).
