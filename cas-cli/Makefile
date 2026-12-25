# CAS CLI Makefile
# Local development and testing utilities
#
# ## Testing Strategy
#
# This project uses a multi-layered testing approach:
# - Unit tests: `make test` or `make unit`
# - Integration tests: `make integration`
# - Coverage reports: `make coverage` or `make coverage-html`
#
# ## UI Testing Policy
#
# The `src/ui/` module (TUI components) is EXCLUDED from automated testing.
# Reasons:
# 1. TUI code relies heavily on terminal state and user interaction
# 2. ratatui widgets require mocked terminal backends for testing
# 3. Visual correctness is better verified through manual testing
# 4. ROI on UI unit tests is low for this CLI tool
#
# UI code is excluded from coverage metrics via `--exclude-files "src/ui/*"`.
# Manual testing checklist for UI changes:
# - [ ] TUI renders correctly in different terminal sizes
# - [ ] Keyboard navigation works (j/k, arrow keys, Enter, Esc)
# - [ ] Color scheme is readable in light/dark terminals
# - [ ] Status line updates correctly
# - [ ] No visual artifacts or flickering

.PHONY: test test-full test-clean-env test-real-store-untouched coverage coverage-html clean build build-full release release-fast test-release-panic test-release-panic-release test-release-panic-release-fast check check-full lint dev-build dev-test timings benchmark-build check-build-regression

CARGO ?= cargo

# Run all tests
test:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run --workspace --no-fail-fast
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh test -p cas --doc

# Run full test matrix
test-full:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --all-features --no-fail-fast
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh test -p cas --all-features --doc

# Run tests with output
test-verbose:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --no-capture

# Reproduce the clean-CI environment shape locally (cas-43ce / GH #136).
#
# Every factory worker shell exports CAS_* identity variables. A test that
# accidentally reads one passes here and fails only on a clean CI runner —
# that is exactly how the GH #136 tests shipped red, and this command
# surfaced it in seconds. Run it before pushing when your diff touches
# agent resolution, coordination, messaging or anything else that reads the
# environment.
#
# The variable list is enumerated from the live environment rather than
# hardcoded, because a hardcoded one drifts: the list in the worker guide
# had gone stale in both directions (missing CAS_CLOUD_TOKEN among others,
# stripping two variables that no longer exist).
#
# NOTE: this MUST stay an explicit rule — the `test-%` pattern rule below
# would otherwise match `test-clean-env` and run `cargo test -p cas clean-env`.
#
# Scope it, as always. Default is one binary; override for another:
#   make test-clean-env
#   make test-clean-env CLEAN_ENV_ARGS='--lib cloud::config'
CLEAN_ENV_ARGS ?= --test integration_factory factory_mcp_ops_test::
test-clean-env:
	@stripped=$$(env | sed -n 's/^\(CAS_[A-Za-z0-9_]*\)=.*/\1/p' | sort); \
	if [ -n "$$stripped" ]; then \
		echo "Stripping $$(echo "$$stripped" | wc -l) CAS_* variable(s): $$(echo $$stripped)"; \
	else \
		echo "No CAS_* variables set — already in the clean-CI shape."; \
	fi; \
	unset_args=$$(echo "$$stripped" | sed 's/^/-u /'); \
	env $$unset_args CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas $(CLEAN_ENV_ARGS)

# Run specific test module
test-%:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas $* --no-capture

# Generate coverage report (requires cargo-tarpaulin)
# Install: cargo install cargo-tarpaulin
coverage:
	$(CARGO) tarpaulin --all-features --workspace --timeout 300 \
		--ignore-tests \
		--exclude-files "src/ui/*" \
		--out Stdout

# Generate HTML coverage report
coverage-html:
	$(CARGO) tarpaulin --all-features --workspace --timeout 300 \
		--ignore-tests \
		--exclude-files "src/ui/*" \
		--out Html \
		--output-dir target/coverage
	@echo "Coverage report: target/coverage/tarpaulin-report.html"

# Generate coverage with specific modules
coverage-hooks:
	$(CARGO) tarpaulin --all-features --timeout 300 \
		--ignore-tests \
		--files "src/hooks/*" \
		--out Stdout

coverage-search:
	$(CARGO) tarpaulin --all-features --timeout 300 \
		--ignore-tests \
		--files "src/search/*" \
		--out Stdout

coverage-tracing:
	$(CARGO) tarpaulin --all-features --timeout 300 \
		--ignore-tests \
		--files "src/tracing/*" \
		--out Stdout

coverage-extraction:
	$(CARGO) tarpaulin --all-features --timeout 300 \
		--ignore-tests \
		--files "src/extraction/*" \
		--out Stdout

coverage-mcp:
	$(CARGO) tarpaulin --all-features --timeout 300 \
		--ignore-tests \
		--files "src/mcp/*" \
		--out Stdout

# Build debug
build:
	$(CARGO) build -p cas

# Build debug with all features
build-full:
	$(CARGO) build -p cas --all-features

# Build without the optional MCP proxy
dev-build:
	$(CARGO) build -p cas --no-default-features

# Build release
release:
	$(CARGO) build -p cas --release --all-features

# Build faster release profile for CI/pre-release checks
release-fast:
	$(CARGO) build -p cas --profile release-fast

# Run A2/A3/B3 panic-isolation tests under release profiles (EPIC cas-c351).
# Verifies the MCP panic catcher survives release-mode LTO + inlining and
# that the release-fast profile has not re-introduced panic=abort.
#
# Split into one target per profile so CI can run the two profiles as parallel
# jobs (they are two independent full LTO builds; in series they were a 30-min
# step). `test-release-panic` still runs both, so the local command documented
# in CLAUDE.md is unchanged.
test-release-panic: test-release-panic-release test-release-panic-release-fast

test-release-panic-release:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --release --lib mcp_app_tests::system_dispatch_panic::
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --release --test integration_cloud search_utf8_regression_test::

test-release-panic-release-fast:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --cargo-profile release-fast --lib mcp_app_tests::system_dispatch_panic::
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --cargo-profile release-fast --test integration_cloud search_utf8_regression_test::

# Prove a test run writes nothing into a real CAS store (cas-78c8 / GH #156).
#
# Arms the CAS_TEST_PROTECTED_DBS tripwire and diffs every table's row count in
# ~/.cas/cas.db and the project store before and after the run. Scope it like
# any other test command; the default is the suite most likely to leak.
#
#   make test-real-store-untouched
#   make test-real-store-untouched REAL_STORE_ARGS='--test integration_cli mcp_protocol_test::'
REAL_STORE_ARGS ?= -p cas --test integration_cli --test mcp_tools_test -E 'test(mcp_protocol_test::) or test(cli_test::) or binary(mcp_tools_test)'
test-real-store-untouched:
	../scripts/check-real-store-untouched.sh $(REAL_STORE_ARGS)

# Run a scoped suite through the silent-success guard (cas-a967 / GH #173).
#
# Three test runs in this repo exited 0 while executing ZERO tests on
# 2026-08-07: a wrong package name (`-p cas-cli` — the crate is `cas`), a
# relative $ZIG path panicking ghostty_vt_sys's build script, and a stale
# module filter printing "test result: ok. 0 passed; ... 3929 filtered out".
# Exit code alone cannot tell any of those apart from success.
#
# This target runs the scoped suite and then checks the harness actually
# reported and that the passed count is nonzero. Use it for the final-proof
# run you intend to quote in a close note:
#
#   make -C cas-cli test-scoped SCOPED_ARGS='--proof -p cas --lib my_module'
#   make -C cas-cli test-scoped SCOPED_ARGS='--proof -p cas --test integration_cli'
#
# NOTE: like test-clean-env, this MUST stay an explicit rule — the `test-%`
# pattern rule above would otherwise match it and run `cargo test -p cas scoped`.
SCOPED_ARGS ?= -p cas --lib
test-scoped:
	../scripts/run-scoped-tests.sh $(SCOPED_ARGS)

# Prove the GH #173 guard itself still fails every silent-success shape.
test-scoped-selftest:
	../scripts/test-run-scoped-tests.sh
	../scripts/test-run-verified-tests.sh

# Prove factory pushes stay scoped while epic/main/tag gates retain the full
# matrix, including macOS, and reject the retired sccache cache protocol.
#
# Every scripts/test-*.sh suite that guards the release path runs here. A
# release guard whose own self-test runs in no lane drifts silently and only
# surfaces mid-release with a tag already pushed: that is how the publish-path
# preflight shipped unable to pass (cas-069d), and how this target's own
# migration-snapshot suite went stale for five days (cas-66ee). Keep this list
# exhaustive — if you add a scripts/test-*.sh, wire it into a lane here.
test-ci-tiers:
	cd .. && python3 scripts/check-crate-architecture.py
	cd .. && python3 scripts/test-ci-archive-measure.py
	cd .. && python3 scripts/test-check-crate-architecture.py
	cd .. && python3 scripts/test-check-test-inventory-parity.py
	cd .. && python3 scripts/test-compare-compile-scorecard.py
	cd .. && python3 scripts/test-release-breakup-contracts.py
	cd .. && python3 scripts/test-script-mktemp.py
	cd .. && bash scripts/test-cassy-actions-runner-registration.sh
	cd .. && bash scripts/test-prune-cassy-actions-cache.sh
	cd .. && bash scripts/test-cassy-actions-cache-job-lock.sh
	cd .. && bash scripts/test-heavy-suite-archive.sh
	cd .. && bash scripts/test-check-release-pr-admission.sh
	cd .. && python3 scripts/test-model-boundary.py
	cd .. && python3 scripts/test-test-audit.py
	cd .. && node --test scripts/test-walk-kit.mjs
	cd .. && bash scripts/test-cas-image-generate.sh
	cd .. && bash scripts/test-check-changelog-lint.sh
	cd .. && python3 scripts/test-codex-cargo-admission.py -v
	cd .. && python3 scripts/test-factory-client-terminal.py --if-available --out target/ci-factory-client-terminal
	cd .. && python3 scripts/test-journey-bundles.py
	cd .. && node --test scripts/test-opencode-slack-policy.mjs
	cd .. && python3 scripts/test-release-budget-breach.py
	cd .. && python3 scripts/test-release-precheck.py
	cd .. && python3 scripts/test-release-report-post.py
	cd .. && python3 scripts/test-release-report.py
	cd .. && node scripts/test-verified-web-runners.mjs
	cd .. && python3 scripts/test_factory_model_history.py
	cd .. && node --test scripts/visual-qa.test.mjs
	cd .. && node --test scripts/visual-qa-enter-transition.test.mjs
	cd .. && node --test scripts/visual-qa-entrypoint.test.mjs
	cd .. && node --test scripts/visual-qa-readiness.test.mjs
	cd .. && node --test scripts/visual-qa-secrets.test.mjs
	cd .. && python3 scripts/test-qa-candidate-build.py
	cd .. && python3 scripts/test-ci-queue-flakes.py
	cd .. && python3 scripts/test-full-gate-receipts.py
	cd .. && python3 scripts/test-sow-delivery-report.py
	cd .. && python3 scripts/test-accounting-journals.py
	cd .. && python3 scripts/test-regenerate-generated-artifacts.py
	cd .. && python3 scripts/test-check-communication-slos.py
	cd .. && python3 scripts/test-assembly-proof.py
	cd .. && python3 scripts/test-proof-target.py
	cd .. && python3 scripts/test-assembly-memory.py
	cd .. && python3 scripts/test-worker-memory.py
	cd .. && python3 scripts/test-ci-script-tests-for-diff.py
	cd .. && python3 scripts/test-ci-step-watchdog.py
	cd .. && node --test scripts/terminal-qa.test.mjs
	cd .. && python3 scripts/test-release-scratch.py
	cd .. && python3 scripts/test-release-env.py
	cd .. && python3 scripts/test-release-test-env.py
	cd .. && python3 scripts/test-review-pr-body.py
	cd .. && bash scripts/test-hitl-loop-template.sh
	cd .. && python3 scripts/test-fast-release-rows.py
	cd .. && python3 scripts/test-doc-fragments.py
	cd .. && python3 scripts/test-check-call-shapes.py
	cd .. && python3 scripts/test-check-assignee-matching.py
	cd .. && python3 scripts/test-check-agent-role-reads.py
	cd .. && python3 scripts/test-check-removed-terms.py
	cd .. && python3 scripts/test-live-check-peer-collab.py
	cd .. && python3 scripts/test-text-ablation.py
	cd .. && python3 scripts/test-hub-web-gate.py
	cd .. && python3 scripts/test-release-portable.py
	cd .. && ./scripts/test-workflow-run-interpolation.sh
	cd .. && python3 scripts/test-check-workflow-job-graph.py
	cd .. && python3 scripts/test-check-doc-identifiers.py
	cd .. && ./scripts/test-run-verified-tests.sh
	cd .. && python3 scripts/test-resolve-ci-base.py
	cd .. && ./scripts/test-classify-fast-admission.sh
	cd .. && ./scripts/test-ci-test-tiers.sh
	cd .. && ./scripts/test-self-hosted-rust-setup.sh
	cd .. && ./scripts/test-bootstrap-zig.sh
	cd .. && python3 scripts/test-release-learning.py
	cd .. && python3 scripts/test-release-binary-artifact.py
	cd .. && ./scripts/test-check-operator-launch.sh
	cd .. && ./scripts/test-release.sh
	cd .. && ./scripts/test-release-publish.sh
	cd .. && ./scripts/test-verify-hub-dist.sh
	cd .. && python3 scripts/test-deploy-hub-release.py
	cd .. && ./scripts/test-install-on-publish.sh
	cd .. && ./scripts/test-hub-pin.sh
	cd .. && ./scripts/test-release-published-receipt.sh
	cd .. && python3 scripts/test-release-completion.py
	cd .. && ./scripts/test-release-latency-receipt.sh
	cd .. && ./scripts/test-codemap-latency-receipt.sh
	cd .. && ./scripts/test-detect-pending-release.sh
	cd .. && ./scripts/test-find-release-prebuild.sh
	cd .. && ./scripts/test-check-release-runner-trust.sh
	cd .. && ./scripts/test-check-release-preflight.sh
	cd .. && ./scripts/test-journeys.sh
	cd .. && python3 scripts/test-journey-receipt.py
	cd .. && python3 scripts/test-journey-background.py
	cd .. && node --test scripts/test-verified-web-tests.mjs
	cd .. && ./scripts/test-check-release-host.sh
	cd .. && ./scripts/test-cas-install.sh
	cd .. && ./scripts/test-check-release-migration-snapshots.sh
	cd .. && ./scripts/test-check-scoped-test-surface.sh

# Type check
check:
	$(CARGO) check -p cas

# Type check full matrix
check-full:
	$(CARGO) check -p cas --all-features

# Lint with clippy
lint:
	$(CARGO) clippy -p cas --all-features -- -D warnings

# Format code
fmt:
	$(CARGO) fmt

# Clean build artifacts
clean:
	$(CARGO) clean

# Install development tools
install-tools:
	$(CARGO) install cargo-tarpaulin
	$(CARGO) install cargo-nextest

# Run tests with nextest (faster parallel execution)
test-nextest:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --all-features

# Watch for changes and run tests
watch:
	$(CARGO) watch -s '../scripts/run-verified-tests.sh nextest run -p cas'

# Integration tests only
integration:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh test -p cas --all-features --test "*" -- --test-threads=1

# Unit tests only (lib tests)
unit:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --lib

# Run library tests without the optional MCP proxy
dev-test:
	CARGO="$(CARGO)" ../scripts/run-verified-tests.sh nextest run -p cas --lib --no-default-features

# Generate cargo timing report
timings:
	$(CARGO) build -p cas --timings

# Benchmark build times and write history/build-benchmark-latest.{md,env}
benchmark-build:
	../scripts/benchmark-build.sh

# Check build-time regression against history/build-benchmark-baseline.env
check-build-regression:
	../scripts/check-build-regression.sh
