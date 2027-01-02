---
name: cas-playwright-tests
description: Use when writing or reviewing Playwright browser tests, journeys, config, locators or auth state; failures use cas-playwright-debug, evidence uses cas-qa-craft.
metadata:
  managed_by: cas
---

# Playwright tests

Use [guarded agent-browser](../cas-browser-audit/SKILL.md) for quick exploration, simple smoke
checks and compact interactive snapshots. Use Playwright for committed regression and CI tests,
tracing, interception, complex waits, multi-engine coverage, screenshots, PDFs and flows that
need auth setup or form submissions. Follow the existing suite and evidence requirements below.

## Faith contract

1. Write the title as a user-visible promise. End with assertions proving that exact outcome: rendered state, a persisted record through its consumer, or a delivered message. A click or request alone does not prove the result; grade a background job on its server status ([async jobs](references/current-api.md#async-jobs)).
2. Sabotage the guarded behavior through the real consumer: revert the fix, delete the guarded line or return a wrong fixture value. Keep that red run's trace; restore the build and retain green proof. An unrelated timeout is not sabotage evidence.
3. Make green honest: retries zero, failOnFlakyTests true, no swallowed errors or soft returns. Missing required data fails; declared optional lanes skip visibly with reasons. Check the aggregate required executed count and every unexplained skip using the project's report guard; expected failures execute and unexpected passes fail.
4. Use seeded data and apply [Test hygiene](../cas-writing-tests/SKILL.md#test-hygiene) item 4 to timing. Banned: networkidle, waitForTimeout, strictness-silencing .first(), swallowed catches and isVisible() branching that avoids required assertions.
5. Retain trace, video and final ARIA on failure; journey/evidence projects retain successful captures too. Keep full structured/HTML journey reports; the failures console reporter only trims terminal noise. Follow `cas-qa-craft` for the evidence bundle.

## Build the spec

1. Verify the latest stable package and supported Node runtime; upgrade the lock and matching browser binaries first.
2. Use the project's canonical config/projects and testMatch allowlist, not per-ticket configs. Apply [configuration.md](references/configuration.md) for retries, reports, required coverage, headless operation and targets. Before trusting or rewriting a suite, inventory routes, API paths and test ids against current pages, redirects/middleware, backend handlers and attribute setters. Mark each spec CURRENT / STALE / DEAD, its kind (journey/regression/one-off) and action (keep/rewrite/delete/fold), with file:line receipts. Resolve parameter segments; a catch-all alone proves no page. Runtime-set selectors stay UNSURE until their setters are found.
3. Validate resolved frontend and API origins against a reviewed local/staging allowlist before contexts, login, setup or cleanup. Production is forbidden. Gate remote mutations and cleanup separately; forbidOnly merely rejects focused tests.
4. Choose hermetic or live. Hermetic tests install a context-wide deny-by-default network allowlist before navigation/popups, block bypassing Service Workers and account for WebSockets/other channels. Live tests use reserved QA identities and explicit mutation permission; keep them out of the hermetic PR lane.
5. Reuse auth state through one storageState project per persona, routed by an `@as-<persona>` title tag ([personas](references/configuration.md#personas-and-gated-lanes)), with a fresh context/page per test. Namespace mutating accounts/data by run, worker and shard; prefer isolation over locks. For Firebase/Nuxt/Quasar, load [nuxt-quasar-firebase.md](references/nuxt-quasar-firebase.md).
6. Use role/label locators, then a stable test id, scoped to a semantic container. Assert fixture-derived values, state and structure. Load [locators-and-accessibility.md](references/locators-and-accessibility.md) for Quasar teleports, accessibility and the single allowed CSS assertion category.
7. Load the page fresh at each viewport, capture at that viewport, and verify keyboard/recovery paths. Seed → planner → generator → independent check is the agent flow: someone other than the generator reads the final assertion against the title, then runs the spec red under sabotage and green restored. Start the test-agent server with `npx playwright run-test-mcp-server --headless`; it is headed by default. Generate official agents/skills in scratch and diff them against this policy.
8. Run the named affected selection. Classify failures against base and tip using the same seed/runtime/target before calling a regression. Diagnostics belong to `cas-playwright-debug`; measured suite audits belong to `cas-test-audit`.

## Fast by design

Reuse storageState, not mutable pages. Default to hermetic fixtures, fullyParallel and independent test data; shard independent tests. Put expensive pass evidence in the journey project. Gate spend-bearing and deployed-target tests by tag in config so they run only when an env var opts in ([gated lanes](references/configuration.md#personas-and-gated-lanes)). Do not install a second full-suite gate.

Load [current-api.md](references/current-api.md) for live fixtures, Cancel/Save proof, media, timers and authoring APIs. Locks coordinate a single run; independent invocations need unique resources or external coordination. A worker's hermetic stack takes its ports from `CAS_PORT_BASE`, never fixed numbers ([ports](references/configuration.md#network-and-target-policy)).

The healer may diagnose one named failure only in scratch with a reviewed patch: locator/wait fixes may ship after rerun, assertion/expected-value changes never do. Correct tests exposing product defects stay red and get a bug owner; do not suppress them.
