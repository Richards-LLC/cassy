//! Row, snapshot and style types for rendered pane content.

mod model;
#[cfg(test)]
mod tests;

pub use model::{
    CacheRow, CursorPosition, RowData, STYLE_BLINK, STYLE_BOLD, STYLE_FAINT, STYLE_INVERSE,
    STYLE_INVISIBLE, STYLE_ITALIC, STYLE_STRIKETHROUGH, STYLE_UNDERLINE, StyleRun, TerminalCell,
    TerminalSnapshot,
};
