use serde::{Deserialize, Serialize};

// =============================================================================
// Terminal Row Data (for incremental updates)
// =============================================================================

/// A single terminal row with pre-rendered style runs.
///
/// Style runs are a compact representation where consecutive cells with
/// the same styling are grouped together, reducing bandwidth.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RowData {
    /// Row index (0-indexed from top of visible area).
    pub row: u16,
    /// Style runs for this row (consecutive cells with same style).
    pub runs: Vec<StyleRun>,
}

/// A cached row for scrollback caching beyond the viewport.
///
/// Used in `PaneSnapshot.cache_rows` to provide extra rows that clients
/// can cache for smoother scrolling.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CacheRow {
    /// Absolute row position in the scrollback buffer.
    pub screen_row: u32,
    /// Text content of the row.
    pub text: String,
    /// Style runs for rendering (same format as RowData).
    pub style_runs: Vec<StyleRun>,
}

/// A run of text with consistent styling.
///
/// Instead of sending per-cell data, we group consecutive cells that share
/// the same foreground, background, and style flags into a single run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StyleRun {
    /// Text content (UTF-8 string of consecutive cells).
    pub text: String,
    /// Foreground color RGB.
    pub fg: (u8, u8, u8),
    /// Background color RGB.
    pub bg: (u8, u8, u8),
    /// Style flags (bold, italic, etc.) - uses STYLE_* constants.
    pub flags: u32,
}

impl StyleRun {
    /// Create a new style run with default colors.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            fg: (204, 204, 204), // Default light gray
            bg: (0, 0, 0),       // Default black
            flags: 0,
        }
    }

    /// Create a style run with full styling.
    pub fn with_style(
        text: impl Into<String>,
        fg: (u8, u8, u8),
        bg: (u8, u8, u8),
        flags: u32,
    ) -> Self {
        Self {
            text: text.into(),
            fg,
            bg,
            flags,
        }
    }
}

/// Complete terminal state snapshot for playback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TerminalSnapshot {
    /// Grid of cells in row-major order.
    pub cells: Vec<TerminalCell>,
    /// Cursor position.
    pub cursor: CursorPosition,
    /// Terminal columns.
    pub cols: u16,
    /// Terminal rows.
    pub rows: u16,
}

/// A single terminal cell.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TerminalCell {
    /// Unicode codepoint (0 for empty).
    pub codepoint: u32,
    /// Foreground color RGB.
    pub fg: (u8, u8, u8),
    /// Background color RGB.
    pub bg: (u8, u8, u8),
    /// Style flags (bold, italic, etc.).
    pub flags: u32,
    /// Character width (1 or 2 for wide chars).
    pub width: u8,
}

impl Default for TerminalCell {
    fn default() -> Self {
        Self {
            codepoint: 0,
            fg: (204, 204, 204),
            bg: (0, 0, 0),
            flags: 0,
            width: 1,
        }
    }
}

/// Cursor position in the terminal.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CursorPosition {
    /// Column (0-indexed).
    pub x: u16,
    /// Row (0-indexed).
    pub y: u16,
}

// Style flag constants - must match ghostty-web's CellFlags enum
/// Bold text style.
pub const STYLE_BOLD: u32 = 1 << 0;
/// Italic text style.
pub const STYLE_ITALIC: u32 = 1 << 1;
/// Underline text style.
pub const STYLE_UNDERLINE: u32 = 1 << 2;
/// Strikethrough text style.
pub const STYLE_STRIKETHROUGH: u32 = 1 << 3;
/// Inverse/reverse video style.
pub const STYLE_INVERSE: u32 = 1 << 4;
/// Invisible text style.
pub const STYLE_INVISIBLE: u32 = 1 << 5;
/// Blink text style.
pub const STYLE_BLINK: u32 = 1 << 6;
/// Faint/dim text style.
pub const STYLE_FAINT: u32 = 1 << 7;

impl TerminalSnapshot {
    /// Create an empty snapshot with given dimensions.
    pub fn empty(cols: u16, rows: u16) -> Self {
        let cell_count = (cols as usize) * (rows as usize);
        Self {
            cells: vec![TerminalCell::default(); cell_count],
            cursor: CursorPosition { x: 0, y: 0 },
            cols,
            rows,
        }
    }
}
