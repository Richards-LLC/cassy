### Changed — Developer builds

- **Daemon tests run beside the daemon** — Was: about 660 factory daemon tests lived in `cas-factory-runtime` but could only run from `cas-cli`, through a generator and its 209 generated files. Now: they run in `cas-factory-runtime`. The ones that need the whole installed program are ordinary hand-written tests in `cas-cli/src/factory_app_tests/`, and the generator is gone.
- **A relaunched daemon test must really run** — Was: a daemon test that starts itself again in a child process passed when the child matched no test. Now: it fails unless the child ran that exact test and passed.
