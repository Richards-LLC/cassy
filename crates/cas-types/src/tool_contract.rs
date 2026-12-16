//! The tool instructions every Cassy surface states the same way (cas-b538).
//!
//! The CLAUDE.md block, the MCP server instructions and the launch contracts
//! used to name different tool lists, and the worker test rule differed
//! between AGENTS.md and the H-03 refusal. Each surface now renders from these
//! constants, and `cas integrate doctor` compares project instruction files
//! against them.

/// Cassy MCP tools a factory worker (and an interactive session) loads before
/// first use, in load order.
pub const WORKER_TOOLS: &[&str] = &["task", "memory", "search", "coordination"];

/// Cassy MCP tools a factory supervisor loads: the worker set plus `factory`.
pub const SUPERVISOR_TOOLS: &[&str] = &["task", "memory", "search", "coordination", "factory"];

/// The tools the MCP server publishes as always loaded for `role`
/// (`CAS_AGENT_ROLE`): a supervisor's set, otherwise the worker set. A client
/// with tool search starts every other Cassy tool deferred (cas-2c0f).
pub fn always_loaded_tools(role: &str) -> &'static [&'static str] {
    if role.eq_ignore_ascii_case("supervisor") {
        SUPERVISOR_TOOLS
    } else {
        WORKER_TOOLS
    }
}

/// The worker test rule as a literal, defining [`WORKER_TEST_RULE`]. The H-03
/// pre-tool hook enforces it by refusing every raw worker cargo build or test;
/// the capped `cas factory worker-check` runner it names enforces the builder
/// cap, host-pressure admission and one run per checkout (cas-23114).
#[macro_export]
macro_rules! worker_test_rule {
    () => {
        "Workers compile and test Rust only through the capped runner, at a clean commit: `cas factory worker-check --cas-root \"$CAS_ROOT\" -- -p <crate> --lib` (`--tests` when tests changed) compiles one crate; `cas factory worker-check --cas-root \"$CAS_ROOT\" -- nextest run -p <crate> [--lib|--test <harness>] -E 'test(<module::name>)'` runs named tests. Each run waits for the builder cap and host-pressure admission, runs one at a time per checkout and records a receipt (commit, crate, filter, pass count). Raw cargo builds and tests are refused; branch CI runs the full suite before merge."
    };
}

/// The worker test rule, worded once for the H-03 refusal, the cas-worker
/// discipline reference and the `cas integrate doctor` check of project
/// instruction files.
pub const WORKER_TEST_RULE: &str = worker_test_rule!();
