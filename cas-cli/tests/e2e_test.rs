#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! E2E test runner
//!
//! Run with: cargo test --test e2e_test

mod e2e;
mod fixtures;

#[path = "../../crates/cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;
