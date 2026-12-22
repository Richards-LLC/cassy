//! Component system for Cassy CLI output
//!
//! Two-tier architecture:
//! - **Renderable**: Static output (tables, status displays)
//! - **Component**: Interactive Elm Architecture (select menus, wizards)
//!
//! The **Formatter** handles all styled output, auto-detecting TTY/piped/NO_COLOR
//! and using the ActiveTheme for consistent colors.
//!
//! The **Program** runner drives interactive components with a crossterm event loop.

pub mod formatter;
pub mod header;
pub mod key_value;
pub mod program;
#[cfg(test)]
mod snapshot_tests;
pub mod spinner;
pub mod status_line;
pub mod table;
#[cfg(any(test, feature = "test-support"))]
pub mod test_helpers;
pub mod traits;

pub use formatter::{
    Formatter, OutputMode, Verdict, ascii_fallback, locale_is_utf8, terminal_width,
    to_crossterm_color,
};
pub use header::{Header, Level};
pub use key_value::KeyValue;
pub use program::{ProgramConfig, clear_inline, render_inline_view, rerender_inline, run};
pub use spinner::{Spinner, SpinnerMsg, SpinnerStyle};
pub use status_line::{Status, StatusLine};
pub use table::{Align, Border, Table, Width};
pub use traits::{Action, Component, Renderable};
