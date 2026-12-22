//! Rendered text of terminal output at a given screen size.

use crate::screen::VtParser;

/// Rendered screen lines
#[derive(Debug, Clone)]
pub struct Screen {
    lines: Vec<String>,
}

impl Screen {
    /// Create a screen from raw output with explicit terminal size
    pub fn from_output_with_size(output: &str, cols: u16, rows: u16) -> Self {
        let mut parser = VtParser::new(cols, rows);
        let normalized = normalize_newlines(output);
        parser.process(normalized.as_bytes());
        let lines = parser.into_buffer().text_lines();
        Self { lines }
    }

    /// Get number of lines
    pub fn height(&self) -> usize {
        self.lines.len()
    }

    /// Get a specific line (0-indexed)
    pub fn line(&self, row: usize) -> Option<&str> {
        self.lines.get(row).map(|s| s.as_str())
    }

    /// Get the full text content as a single string
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

/// Convenience function to create a Screen with explicit terminal size
pub fn screen_with_size(output: &str, cols: u16, rows: u16) -> Screen {
    Screen::from_output_with_size(output, cols, rows)
}

fn normalize_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '\n' {
            // Convert lone LF to CRLF for display-like rendering
            if !out.ends_with('\r') {
                out.push('\r');
            }
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::assert::*;

    #[test]
    fn test_screen_from_output() {
        let output = "line1\nline2\nline3";
        let screen = screen_with_size(output, 80, 3);

        assert_eq!(screen.height(), 3);
        assert_eq!(screen.line(0), Some("line1"));
        assert_eq!(screen.line(1), Some("line2"));
        assert_eq!(screen.line(2), Some("line3"));
        assert_eq!(screen.line(3), None);
    }
}
