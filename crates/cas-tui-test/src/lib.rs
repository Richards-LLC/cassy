#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! TUI Testing Framework
//!
//! Foundation (layer 1). No workspace dependencies are allowed.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-tui-test --lib -E 'test(=assert::tests::test_screen_from_output)'`.
//!
//! A PTY-based testing framework for terminal applications.
//! Provides deterministic terminal execution with fixed size, environment,
//! and locale settings.
//!
//! # Core Components
//!
//! - [`PtyRunner`] - Spawns and controls terminal processes in a PTY (sync)
//! - [`ScreenBuffer`] - Represents terminal display state (grid, cursor, attributes)
//! - [`VtParser`] - Parses VT escape sequences and updates the screen buffer
//!
//! # DSL Modules
//!
//! - [`input`] - Input DSL for composing key/text sequences
//! - [`wait`] - Wait methods with configurable timeouts
//! - [`assert`] - Rendered text of terminal output
//!
//! # Example
//!
//! ```no_run
//! use cas_tui_test::{PtyRunner, input, WaitExt, screen_with_size};
//! use std::time::Duration;
//!
//! let mut runner = PtyRunner::new();
//! runner.spawn("my-tui-app", &[]).unwrap();
//!
//! // Send input using DSL
//! input().line("hello").ctrl_c().execute(&mut runner).unwrap();
//!
//! // Wait for output
//! runner.wait_for_text_timeout("welcome", Duration::from_secs(2)).unwrap();
//!
//! // Check rendered screen content
//! let output = runner.get_output();
//! assert!(screen_with_size(&output.as_str(), 80, 24).text().contains("welcome"));
//! ```

pub mod assert;
pub mod input;
pub mod pty_runner;
pub mod screen;
pub mod wait;

// Re-export PTY runner types
pub use pty_runner::{
    HeadfulConfig, Key, OutputBuffer, PtyRunner, PtyRunnerConfig, PtyRunnerError,
};

// Re-export screen types
pub use screen::{
    Attr, Cell, CellAttrs, Color, CursorPos, FrameMetadata, Pen, ScreenBuffer, TermSize, VtParser,
};

// Re-export input DSL
pub use input::{InputAction, InputSequence, input};

// Re-export wait DSL
pub use wait::{
    DEFAULT_POLL_INTERVAL, DEFAULT_STABLE_DURATION, DEFAULT_TIMEOUT, WaitConfig, WaitError,
    WaitExt, wait_for_regex, wait_for_text, wait_stable,
};

// Re-export rendered screen helpers
pub use assert::{Screen, screen_with_size};
