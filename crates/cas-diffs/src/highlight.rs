//! Syntax highlighting for diff lines using syntect.
//!
//! Converts source code lines into styled [`ratatui::text::Span`]s with
//! proper syntax colors. Supports composing syntax highlighting with
//! inline diff span boundaries for overlay rendering.

use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

/// Syntax highlighter backed by syntect.
///
/// Wraps a [`SyntaxSet`] and a theme, providing methods to convert source
/// lines into ratatui [`Span`]s with appropriate foreground colors.
///
/// # Language detection
///
/// Language is detected from the filename extension using syntect's built-in
/// mapping. If the extension is unknown, lines are returned as unstyled plain
/// text.
pub struct SyntaxHighlighter {
    syntax_set: SyntaxSet,
    theme: syntect::highlighting::Theme,
}

impl SyntaxHighlighter {
    /// Create a highlighter with the default syntax set and `base16-ocean.dark`
    /// theme.
    pub fn new() -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let theme_set = ThemeSet::load_defaults();
        let theme = theme_set.themes["base16-ocean.dark"].clone();
        Self { syntax_set, theme }
    }

    /// Create a highlighter with a specific theme name.
    ///
    /// Falls back to `base16-ocean.dark` if the theme name is not found in the
    /// default theme set.
    pub fn with_theme(theme_name: &str) -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let theme_set = ThemeSet::load_defaults();
        let theme = theme_set
            .themes
            .get(theme_name)
            .cloned()
            .unwrap_or_else(|| theme_set.themes["base16-ocean.dark"].clone());
        Self { syntax_set, theme }
    }

    /// Highlight a single line of source code, returning styled spans.
    ///
    /// The language is detected from `filename` using extension lookup with
    /// fallback mappings for languages not in syntect's default bundle
    /// (TypeScript, TOML, Elixir, etc.). If the language cannot be determined,
    /// the line is returned as a single unstyled span.
    pub fn highlight_line(&self, line: &str, filename: &str) -> Vec<Span<'static>> {
        let syntax = self.find_syntax(filename);

        let mut h = HighlightLines::new(syntax, &self.theme);
        let regions = match h.highlight_line(line, &self.syntax_set) {
            Ok(r) => r,
            Err(_) => return vec![Span::raw(line.to_owned())],
        };

        syntect_regions_to_spans(&regions)
    }

    /// Access the underlying syntax set (useful for language detection checks).
    pub fn syntax_set(&self) -> &SyntaxSet {
        &self.syntax_set
    }

    /// Find the best syntax for a filename, with fallback mappings for
    /// languages not in syntect's default bundle.
    fn find_syntax(&self, filename: &str) -> &SyntaxReference {
        // Try direct extension lookup first (avoids disk IO from find_syntax_for_file)
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");

        if let Some(syn) = self.syntax_set.find_syntax_by_extension(ext) {
            return syn;
        }

        // Fallback mappings for common languages missing from syntect defaults
        let fallback_ext = match ext {
            "ts" | "tsx" | "mts" | "cts" => Some("js"),
            "jsx" => Some("js"),
            "ex" | "exs" | "heex" | "leex" => Some("rb"),
            "toml" => Some("yaml"),
            "svelte" | "vue" => Some("html"),
            "mjs" | "cjs" => Some("js"),
            "mdx" => Some("md"),
            "zsh" | "fish" | "bash" => Some("sh"),
            _ => None,
        };

        if let Some(fb) = fallback_ext {
            if let Some(syn) = self.syntax_set.find_syntax_by_extension(fb) {
                return syn;
            }
        }

        // Handle special filenames (no extension)
        let basename = Path::new(filename)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        let name_fallback = match basename {
            "Cargo.toml" | "Pipfile" | "pyproject.toml" => Some("yaml"),
            "Makefile" | "GNUmakefile" => Some("Makefile"),
            "Dockerfile" => Some("Dockerfile"),
            "Gemfile" | "Rakefile" | "Podfile" => Some("rb"),
            ".bashrc" | ".bash_profile" | ".zshrc" | ".profile" => Some("sh"),
            _ => None,
        };

        if let Some(fb) = name_fallback {
            if let Some(syn) = self.syntax_set.find_syntax_by_extension(fb) {
                return syn;
            }
        }

        self.syntax_set.find_syntax_plain_text()
    }
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert syntect highlight regions to ratatui spans.
fn syntect_regions_to_spans(
    regions: &[(syntect::highlighting::Style, &str)],
) -> Vec<Span<'static>> {
    regions
        .iter()
        .filter(|(_, text)| !text.is_empty())
        .map(|(style, text)| {
            let fg = Color::Rgb(style.foreground.r, style.foreground.g, style.foreground.b);
            let mut modifier = Modifier::empty();
            if style.font_style.contains(FontStyle::BOLD) {
                modifier |= Modifier::BOLD;
            }
            if style.font_style.contains(FontStyle::ITALIC) {
                modifier |= Modifier::ITALIC;
            }
            if style.font_style.contains(FontStyle::UNDERLINE) {
                modifier |= Modifier::UNDERLINED;
            }
            Span::styled(
                (*text).to_owned(),
                Style::default().fg(fg).add_modifier(modifier),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_unknown_language_returns_plain() {
        let hl = SyntaxHighlighter::new();
        let spans = hl.highlight_line("some random text", "file.xyznotreal");
        assert!(!spans.is_empty());
        // Should still produce spans (plain text syntax)
        let full: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(full.contains("some random text"));
    }

    #[test]
    fn fallback_mapping_covers_missing_extensions() {
        let hl = SyntaxHighlighter::new();
        // These extensions are not in syntect's defaults but should get
        // syntax highlighting via our fallback mapping
        let fallback_cases = [
            ("ts", "js"),       // TypeScript -> JavaScript
            ("tsx", "js"),      // TSX -> JavaScript
            ("ex", "rb"),       // Elixir -> Ruby
            ("toml", "yaml"),   // TOML -> YAML
            ("svelte", "html"), // Svelte -> HTML
        ];
        for (missing_ext, fallback_ext) in &fallback_cases {
            let syn = hl.find_syntax(&format!("test.{missing_ext}"));
            let fallback_syn = hl
                .syntax_set
                .find_syntax_by_extension(fallback_ext)
                .unwrap();
            assert_eq!(
                syn.name, fallback_syn.name,
                ".{missing_ext} should map to {fallback_ext} syntax"
            );
        }
    }

    #[test]
    fn with_theme_fallback() {
        for hl in [SyntaxHighlighter::new(), SyntaxHighlighter::with_theme("nonexistent-theme")] {
            let spans = hl.highlight_line("fn main() {}", "test.rs");
            assert!(!spans.is_empty());
            assert!(spans.iter().any(|span| span.style.fg.is_some()));
        }
    }
}
