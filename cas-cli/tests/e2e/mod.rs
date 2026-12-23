//! End-to-end workflow tests for CAS
//!
//! Tests complete user workflows from start to finish using real CAS instances.
//!
//! Note: Many tests were removed when CLI commands were consolidated into MCP-only.
//! Remaining tests cover cloud sync and the factory TUI.

mod cloud_sync;
mod factory_tui_headful;
