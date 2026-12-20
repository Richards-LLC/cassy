#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Code analysis and indexing for CAS (Coding Agent System).
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-types`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-code --lib -E 'test(=parser::rust::tests::cases::test_parse_function)'`.
//!
//! This crate provides code parsing, symbol extraction, and indexing
//! capabilities for semantic code search across multiple languages.
//!
//! Parsers cover Rust, TypeScript, JavaScript, Python, Go and Elixir.
//!
//! # Example
//!
//! ```rust,ignore
//! use cas_code::parser::MultiLanguageParser;
//! use std::path::Path;
//!
//! let mut parser = MultiLanguageParser::new()?;
//! let result = parser.parse_file(
//!     Path::new("src/main.rs"),
//!     source_code,
//!     "my-repo"
//! )?;
//!
//! for symbol in result.symbols {
//!     println!("{}: {} ({})",
//!         symbol.kind,
//!         symbol.qualified_name,
//!         symbol.line_start
//!     );
//! }
//! ```

pub mod analyzer;
pub mod error;
pub mod parser;
pub mod types;

// Re-export main types
pub use analyzer::{ChunkConfig, ChunkType, CodeChunk, CodeChunker};
pub use error::{CodeError, Result};
pub use parser::{LanguageParser, MultiLanguageParser, RustParser};
pub use types::{
    CodeFile, CodeMemoryLink, CodeMemoryLinkType, CodeRelationType, CodeRelationship, CodeSymbol,
    Import, Language, ParseResult, SymbolKind,
};
