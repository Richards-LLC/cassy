//! Which lines of a source file are comments, by grammar rather than by prefix,
//! so heredocs, docstrings and other string data never count.

use std::collections::BTreeSet;
use tree_sitter::{Language, Parser};

fn grammar(path: &str) -> Option<Language> {
    Some(match path.rsplit_once('.')?.1 {
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" | "js" | "jsx" | "mjs" | "cjs" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "py" => tree_sitter_python::LANGUAGE.into(),
        "sh" | "bash" | "zsh" => tree_sitter_bash::LANGUAGE.into(),
        _ => return None,
    })
}

pub fn supports(path: &str) -> bool {
    grammar(path).is_some()
}

/// The 1-based lines that hold only comment text. Trailing comments and shebangs are left out.
pub fn comment_lines(path: &str, source: &str) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut parser = Parser::new();
    let Some(grammar) = grammar(path) else {
        return found;
    };
    if parser.set_language(&grammar).is_err() {
        return found;
    }
    let Some(tree) = parser.parse(source, None) else {
        return found;
    };
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if matches!(node.kind(), "comment" | "line_comment" | "block_comment") {
            let (start, end) = (node.start_position(), node.end_position());
            let before = &source.as_bytes()[node.start_byte() - start.column..node.start_byte()];
            let shebang = start.row == 0 && source.starts_with("#!");
            let first = if shebang || !before.trim_ascii().is_empty() {
                start.row + 1
            } else {
                start.row
            };
            let past = if end.column == 0 {
                end.row
            } else {
                end.row + 1
            };
            found.extend((first..past).map(|row| row + 1));
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return found;
            }
        }
    }
}
