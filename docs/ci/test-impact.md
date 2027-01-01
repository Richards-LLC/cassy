# Tests that cover a change

`python3 scripts/ci-test-impact.py lane --base-sha origin/main` prints the commands
a factory worker runs once, on the final commit, through the capped runner. They need
`CAS_ROOT`; outside a factory use `scripts/run-verified-tests.sh nextest run -p <crate> -E '<filter>'`.
The set is:

- the unit suite of every crate the delivery changed directly, or whose embedded
  sources it changed;
- the whole `cas` integration suite that tests a changed crate: `integration_cloud`
  for `cas-cloud` and `cas-project/src/cloud`, `integration_factory` for
  `cas-mcp-server` and `cas-workflow` (`CRATE_SUITES` in the script);
- edited integration suites, tests that name a changed script, and the refusal audits;
- the text and snapshot tests: `integration_contracts`,
  `builtin_archive_portability_test` and `cli::tests`.

The runner accepts named tests only and refuses a name that matches nothing, so a
suite is printed as the modules that hold tests. It builds a crate without the
features `cas` turns on for it. The output lists tests behind such a feature as not
run, with the command that runs them outside the factory.

For `cas` itself the app tests (`*_app_tests`) and `ui` run only when the delivery
changes them, because they cost more than they save (cas-7834). Nothing runs them
for a change elsewhere; run them by hand when a change can reach them.

Selection widens rather than narrows when it is unsure: unknown inputs and build or
test policy changes select the workspace, and an ambiguous module selects its whole
crate. `scripts/cas-test-targets.py` maps source suites to their harness. Run
`python3 scripts/test-ci-test-impact.py` after changing the selector.
