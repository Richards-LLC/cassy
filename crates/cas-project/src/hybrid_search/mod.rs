//! Full-text search using Tantivy
//!
//! This module provides comprehensive search capabilities for Cassy:
//!
//! - **BM25 Search** - Traditional text search using Tantivy
//! - **Hybrid Search** - Combines BM25 with semantic embeddings
//! - **Reranking** - Optional ML-powered result reranking
//!
//! # Search Features
//!
//! - Feedback boosting (higher score for helpful entries)
//! - Recency boosting (exponential decay based on age)
//! - Importance boosting (based on priority/stability scores)
//! - Tag and type filtering
//! - Multi-type search (entries, tasks, rules, skills)
//!
//! # Usage
//!
//! ```rust,ignore
//! use cas::search::{SearchIndex, SearchOptions, HybridSearch, HybridSearchOptions};
//!
//! // BM25-only search
//! let index = SearchIndex::open(&index_dir)?;
//! let opts = SearchOptions {
//!     query: "rust testing".to_string(),
//!     limit: 10,
//!     ..Default::default()
//! };
//! let results = index.search(&opts, &entries)?;
//!
//! // Hybrid search (BM25 + semantic)
//! let hybrid = HybridSearch::open(&cas_root)?;
//! let opts = HybridSearchOptions {
//!     base: opts,
//!     enable_semantic: true,
//!     bm25_weight: 0.3,
//!     semantic_weight: 0.7,
//!     ..Default::default()
//! };
//! let results = hybrid.search(&opts, &entries)?;
//! ```
//!
//! # Score Normalization
//!
//! The [`scorer`] module provides utilities for normalizing and combining
//! scores from different search methods, including Reciprocal Rank Fusion (RRF).

// Dead code check enabled - all items used

// Background indexing
pub mod background;
pub use background::{BackgroundIndexer, IndexingConfig, IndexingResult};

pub mod artifacts;

// Query and results caching
pub mod cache;

// Cassy-specific code search (wires up generic CodeSearch with concrete types)
pub mod code;

// Entity/temporal/graph search modules (Cassy-specific)
pub mod entity_search;
pub mod graph;
pub use cas_core::search::temporal;

// Re-export generic types from cas-search
pub use cas_search::{
    CodeSearch, CodeSearchOptions, CodeSearchResult, CodeSearchStats, GrepMatch, GrepOptions,
    GrepSearch,
};

pub use cache::{CacheStats, SearchCache, SearchCacheStats};
pub use code::{CasCodeSearch, code_search_available, open_code_search, open_code_search_fast};
pub use entity_search::{EntityQuery, EntitySearch, EntitySearchResult};

pub mod hybrid;
pub mod scorer;
pub mod semantic;

pub use hybrid::{HistoryFilter, HybridSearch, HybridSearchOptions};
pub use semantic::{SemanticChannel, open_semantic_channel};

pub mod filter_grammar;
pub mod frontmatter;
mod id_utils;
mod legacy_index;
mod search_index_impl;
mod search_index_query;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::{Index, IndexReader};

pub use id_utils::extract_id_patterns;
pub use legacy_index::{
    DAEMON_REPAIR_BUDGET, DOCTOR_REPAIR_BUDGET, LegacyIndexState, LegacyRepairLimits,
    LegacyRepairOutcome, LegacyRepairResult, inspect_legacy_index, repair_legacy_index,
    repair_legacy_index_bounded,
};

/// Document type for unified search
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocType {
    Entry,
    Task,
    Rule,
    Skill,
    Spec,
    CodeSymbol,
    CodeFile,
    /// A distilled project-knowledge page (`.cas/knowledge/<type>/<slug>.md`)
    KnowledgePage,
    /// An indexed git commit (`history_commits`). The `id` is its full SHA.
    HistoryCommit,
    /// An indexed GitHub issue/PR/comment or CHANGELOG section
    /// (`history_docs`). Declared here with `HistoryCommit` so the history
    /// channel's two row classes are distinguishable from the first response
    /// that can carry either; the table itself lands in M6.
    HistoryDoc,
    /// A durable factory artifact under `[factory] artifacts_root/<project-key>/<task-id>/`.
    Artifact,
}

impl DocType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DocType::Entry => "entry",
            DocType::Task => "task",
            DocType::Rule => "rule",
            DocType::Skill => "skill",
            DocType::Spec => "spec",
            DocType::CodeSymbol => "code_symbol",
            DocType::CodeFile => "code_file",
            DocType::KnowledgePage => "knowledge_page",
            DocType::HistoryCommit => "history_commit",
            DocType::HistoryDoc => "history_doc",
            DocType::Artifact => "artifact",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "entry" | "entries" | "memory" | "memories" => Some(DocType::Entry),
            "task" | "tasks" => Some(DocType::Task),
            "rule" | "rules" => Some(DocType::Rule),
            "skill" | "skills" => Some(DocType::Skill),
            "spec" | "specs" | "specification" | "specifications" => Some(DocType::Spec),
            "code_symbol" | "codesymbol" | "symbol" | "symbols" => Some(DocType::CodeSymbol),
            "code_file" | "codefile" | "file" | "files" | "code" => Some(DocType::CodeFile),
            "knowledge_page" | "knowledgepage" | "knowledge" | "page" | "pages" => {
                Some(DocType::KnowledgePage)
            }
            "history_commit" | "historycommit" | "commit" | "commits" => {
                Some(DocType::HistoryCommit)
            }
            "history_doc" | "historydoc" | "history" => Some(DocType::HistoryDoc),
            "artifact" | "artifacts" => Some(DocType::Artifact),
            _ => None,
        }
    }
}

/// Default memory budget for BM25 index writer (50MB)
pub const DEFAULT_WRITER_MEMORY: usize = 50_000_000;

/// Expected number of fields in the current schema version.
///
/// The field count is part of the on-disk path so an older binary can never
/// mistake the current index for its own and delete it while rebuilding.
/// Bump this when adding new fields to trigger a one-time migration.
pub const EXPECTED_FIELD_COUNT: usize = 15;

const TANTIVY_INDEX_PREFIX: &str = "tantivy-v";
const LEGACY_TANTIVY_INDEX_NAME: &str = "tantivy";

/// Canonical location of the unified Tantivy index below a Cassy root.
///
/// Every reader and writer must use this resolver. Keeping the path derivation
/// here prevents the background daemon from silently creating a sibling index.
/// The schema version in the directory name isolates mixed-version processes:
/// an older binary still using `index/tantivy` cannot remove this directory.
pub fn tantivy_index_dir(cas_dir: &Path) -> PathBuf {
    cas_dir
        .join("index")
        .join(format!("{TANTIVY_INDEX_PREFIX}{EXPECTED_FIELD_COUNT}"))
}

/// Location used by releases before the versioned resolver was introduced.
pub fn legacy_tantivy_index_dir(cas_dir: &Path) -> PathBuf {
    cas_dir.join("index").join(LEGACY_TANTIVY_INDEX_NAME)
}

/// Durable marker set when a legacy index had to be rebuilt rather than moved.
/// The background indexer consumes it by re-queueing all entry rows once.
pub fn tantivy_rebuild_marker(cas_dir: &Path) -> PathBuf {
    cas_dir
        .join("index")
        .join(format!(".{TANTIVY_INDEX_PREFIX}{EXPECTED_FIELD_COUNT}-rebuild"))
}

/// Resolve the rebuild marker from an already-resolved canonical index path.
pub fn tantivy_rebuild_marker_for_index(index_dir: &Path) -> PathBuf {
    index_dir
        .parent()
        .map(|index_parent| {
            index_parent.join(format!(
                ".{TANTIVY_INDEX_PREFIX}{EXPECTED_FIELD_COUNT}-rebuild"
            ))
        })
        .unwrap_or_else(|| PathBuf::from(format!(".{TANTIVY_INDEX_PREFIX}{EXPECTED_FIELD_COUNT}-rebuild")))
}

/// Search index backed by Tantivy
pub struct SearchIndex {
    index: Index,
    // On-disk location; `None` for an in-memory index.
    index_dir: Option<PathBuf>,
    schema: Schema,
    id_field: Field,
    content_field: Field,
    tags_field: Field,
    type_field: Field,
    title_field: Field,
    doc_type_field: Field,
    // Code-specific fields
    language_field: Field,
    kind_field: Field,
    file_path_field: Field,
    // Memory frontmatter fields (cas-7b1e)
    module_field: Field,
    track_field: Field,
    problem_type_field: Field,
    severity_field: Field,
    root_cause_field: Field,
    mem_date_field: Field,
    // Configuration
    writer_memory: usize,
    // Cached IndexReader (auto-reloads on commit via ReloadPolicy)
    cached_reader: Mutex<Option<IndexReader>>,
    // Cached QueryParser (index + fields don't change)
    cached_query_parser: Mutex<Option<QueryParser>>,
    // Last canonical task-store snapshot written to the shared index.
    task_snapshot: Arc<Mutex<Option<Vec<(String, i64)>>>>,
}

impl Clone for SearchIndex {
    fn clone(&self) -> Self {
        Self {
            index: self.index.clone(),
            index_dir: self.index_dir.clone(),
            schema: self.schema.clone(),
            id_field: self.id_field,
            content_field: self.content_field,
            tags_field: self.tags_field,
            type_field: self.type_field,
            title_field: self.title_field,
            doc_type_field: self.doc_type_field,
            language_field: self.language_field,
            kind_field: self.kind_field,
            file_path_field: self.file_path_field,
            module_field: self.module_field,
            track_field: self.track_field,
            problem_type_field: self.problem_type_field,
            severity_field: self.severity_field,
            root_cause_field: self.root_cause_field,
            mem_date_field: self.mem_date_field,
            writer_memory: self.writer_memory,
            // Readers and parsers are cheap, instance-local caches. Rebuilding
            // them avoids sharing synchronization state between CasCore clones.
            cached_reader: Mutex::new(None),
            cached_query_parser: Mutex::new(None),
            task_snapshot: Arc::clone(&self.task_snapshot),
        }
    }
}

/// Options for search queries
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// The search query
    pub query: String,
    /// Maximum number of results
    pub limit: usize,
    /// Filter by tags (OR logic)
    pub tags: Vec<String>,
    /// Filter by entry types
    pub types: Vec<String>,
    /// Filter by document types (entry, task, rule, skill, artifact, code_symbol)
    pub doc_types: Vec<DocType>,
    /// Include archived entries
    pub include_archived: bool,
    // Code-specific filters (only apply when doc_types includes CodeSymbol)
    /// Filter by programming language (rust, typescript, python, go, elixir)
    pub language: Option<String>,
    /// Filter by symbol kind (function, struct, trait, etc.)
    pub kind: Option<String>,
    /// Filter by file path pattern (glob-style, e.g., "src/**/*.rs")
    pub file_path: Option<String>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            limit: 10,
            tags: Vec::new(),
            types: Vec::new(),
            doc_types: Vec::new(), // Empty = all types
            include_archived: false,
            language: None,
            kind: None,
            file_path: None,
        }
    }
}

/// A search result with scoring information
#[derive(Debug, Clone)]
pub struct SearchResult {
    /// Document ID
    pub id: String,
    /// Document type (entry, task, rule, skill)
    pub doc_type: DocType,
    /// Final score after all boosts
    pub score: f64,
    /// Raw BM25 score
    pub bm25_score: f64,
    /// Score after boosts applied
    pub boosted_score: f64,
}

#[cfg(test)]
mod tests {
    use crate::hybrid_search::*;
    use crate::types::{Entry, Task};

    fn create_test_entry(id: &str, content: &str) -> Entry {
        Entry {
            id: id.to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    /// The incident: one handle stays open (the MCP server or daemon) while
    /// short-lived handles (hooks, CLI runs) write between its own writes, on
    /// an index that an older binary already left a stranded file in.
    #[test]
    fn interleaved_writers_strand_no_segment_files_and_keep_every_document() {
        use std::time::{Duration, SystemTime};

        let temp = tempfile::tempdir().expect("tempdir");
        let index_dir = temp.path().join("tantivy");
        let reader = SearchIndex::open(&index_dir).expect("reader handle");
        let stranded = index_dir.join("0123456789abcdef0123456789abcdef.store");
        std::fs::File::create(stranded)
            .expect("plant stranded file")
            .set_modified(SystemTime::now() - Duration::from_secs(7200))
            .expect("backdate stranded file");
        let rounds = 40;

        std::thread::scope(|scope| {
            let (start, reads) = std::sync::mpsc::sync_channel(0);
            let dir = &index_dir;
            let writers = scope.spawn(move || {
                let long_lived = SearchIndex::open(dir).expect("long-lived handle");
                for round in 0..rounds {
                    start.send(()).unwrap();
                    let short_lived = SearchIndex::open(dir).expect("short-lived handle");
                    for (owner, handle) in [("short", &short_lived), ("long", &long_lived)] {
                        handle
                            .index_entry(&Entry::new(
                                format!("{owner}-{round:03}"),
                                format!("interleaved writer document {owner} {round}"),
                            ))
                            .expect("index entry");
                    }
                }
            });
            let mut seen = 0;
            for () in reads {
                let count = reader
                    .count_documents(DocType::Entry)
                    .expect("search during writes");
                assert!(count >= seen, "reader lost documents: {seen} then {count}");
                seen = count;
            }
            writers.join().expect("writers");
        });

        let index = Index::open_in_dir(&index_dir).expect("open index");
        let managed = index.directory().list_managed_files();
        for entry in std::fs::read_dir(&index_dir).unwrap() {
            let name = PathBuf::from(entry.unwrap().file_name());
            if name
                .to_string_lossy()
                .split_once('.')
                .is_some_and(|(id, _)| id.len() == 32)
            {
                assert!(managed.contains(&name), "unlisted segment file: {name:?}");
            }
        }
        let reopened = SearchIndex::open(&index_dir).expect("reopen index");
        assert_eq!(
            reopened.count_documents(DocType::Entry).expect("count"),
            rounds * 2
        );
        let segments = reopened.segment_count().expect("segment count");
        assert!(
            segments <= 15,
            "{} one-document commits left {segments} searchable segments",
            rounds * 2
        );
    }

    /// The reader's handle resolves symlinks when it opens; a writer that
    /// followed the link again later would write into whatever it names now.
    #[cfg(unix)]
    #[test]
    fn a_redirected_symlink_does_not_move_writes_to_another_index() {
        let temp = tempfile::tempdir().expect("tempdir");
        let [first, second] = ["first", "second"].map(|name| temp.path().join(name));
        for index_dir in [&first, &second] {
            SearchIndex::open(index_dir).expect("create index");
        }
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&first, &link).expect("link to the first index");
        let linked = SearchIndex::open(&link).expect("open through the link");
        std::fs::remove_file(&link).expect("remove link");
        std::os::unix::fs::symlink(&second, &link).expect("redirect the link");

        linked
            .index_entry(&Entry::new(
                "doc".to_string(),
                "written through the first handle".to_string(),
            ))
            .expect("index entry");

        let count = |index_dir: &Path| {
            SearchIndex::open(index_dir)
                .expect("reopen index")
                .count_documents(DocType::Entry)
                .expect("count")
        };
        assert_eq!((count(&first), count(&second)), (1, 0));
        assert_eq!(linked.count_documents(DocType::Entry).expect("count"), 1);
    }

    #[test]
    fn test_index_and_search() {
        let index = SearchIndex::in_memory().unwrap();

        let entries = vec![
            create_test_entry("001", "Rust is a systems programming language"),
            create_test_entry("002", "Python is good for data science"),
            create_test_entry("003", "JavaScript runs in browsers"),
        ];

        for entry in &entries {
            index.index_entry(entry).unwrap();
        }

        let opts = SearchOptions {
            query: "programming".to_string(),
            limit: 10,
            ..Default::default()
        };

        let results = index.search(&opts, &entries).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].id, "001");
    }

    #[test]
    fn unknown_field_like_tokens_are_literal_terms_in_unified_search() {
        let index = SearchIndex::in_memory().unwrap();
        let entry = create_test_entry(
            "001",
            "test colon handling 12:49 https://example.invalid/path foo::bar",
        );
        index.index_entry(&entry).unwrap();

        for query in [
            "test colon handling 12:49",
            "https://example.invalid/path",
            "foo::bar",
        ] {
            let results = index
                .search_unified(&SearchOptions {
                    query: query.to_string(),
                    limit: 10,
                    ..Default::default()
                })
                .unwrap_or_else(|error| panic!("{query:?} must parse as literal text: {error}"));
            assert!(
                results.iter().any(|result| result.id == "001"),
                "expected literal query {query:?} to match the indexed entry"
            );
        }
    }

    #[test]
    fn natural_language_apostrophes_in_task_search_gh_1534() {
        let index = SearchIndex::in_memory().unwrap();
        let task = Task {
            id: "cas-apostrophe".into(),
            title: "viral idea narrates request back you're looking for idea echo workers tasks 90s".into(),
            ..Default::default()
        };
        index.index_task(&task).unwrap();
        for query in [task.title.as_str(), "you're", "title:\"you're looking\"", "'looking for' AND echo", "workers' tasks", "'90s"] {
            let results = index.search_unified(&SearchOptions {
                query: query.into(), doc_types: vec![DocType::Task], ..Default::default()
            }).unwrap_or_else(|error| panic!("{query:?}: {error}"));
            assert!(results.iter().any(|result| result.id == task.id), "{query:?}");
        }
    }

    #[test]
    fn unified_search_keeps_registered_fields_strict() {
        let index = SearchIndex::in_memory().unwrap();
        let entry = create_test_entry("001", "a searchable entry");
        index.index_entry(&entry).unwrap();

        let results = index
            .search_unified(&SearchOptions {
                query: "doc_type:entry".to_string(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "001");

        assert!(
            index
                .search_unified(&SearchOptions {
                    query: "doc_type:".to_string(),
                    limit: 10,
                    ..Default::default()
                })
                .is_err(),
            "registered fields must retain Tantivy's strict syntax validation"
        );
    }

    #[test]
    fn test_extract_id_patterns() {
        // Single ID
        let (ids, remaining) = extract_id_patterns("cas-8cb5");
        assert_eq!(ids, vec!["cas-8cb5"]);
        assert_eq!(remaining, "");

        // Multiple IDs
        let (ids, remaining) = extract_id_patterns("cas-8cb5 cas-4a23 cas-c6a3");
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"cas-8cb5".to_string()));
        assert!(ids.contains(&"cas-4a23".to_string()));
        assert!(ids.contains(&"cas-c6a3".to_string()));
        assert_eq!(remaining, "");

        // Mixed query with IDs and text
        let (ids, remaining) = extract_id_patterns("find cas-1234 and cas-5678 about rust");
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"cas-1234".to_string()));
        assert!(ids.contains(&"cas-5678".to_string()));
        assert_eq!(remaining, "find and about rust");

        // Rule IDs
        let (ids, _remaining) = extract_id_patterns("rule-041 rule-003");
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"rule-041".to_string()));
        assert!(ids.contains(&"rule-003".to_string()));

        // No IDs
        let (ids, remaining) = extract_id_patterns("search for rust programming");
        assert!(ids.is_empty());
        assert_eq!(remaining, "search for rust programming");

        // Case insensitive
        let (ids, _) = extract_id_patterns("CAS-ABCD cas-1234");
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"cas-abcd".to_string()));
        assert!(ids.contains(&"cas-1234".to_string()));

        // Cloud-reserved proposal task IDs use exactly 16 lowercase hex digits.
        let (ids, remaining) = extract_id_patterns("open cas-0123456789abcdef now");
        assert_eq!(ids, vec!["cas-0123456789abcdef"]);
        assert_eq!(remaining, "open now");

        let (ids, remaining) =
            extract_id_patterns("cas-0123456789abcdeg cas-0123456789ABCDEF cas-0123456789abcdef0");
        assert!(ids.is_empty());
        assert_eq!(
            remaining,
            "cas-0123456789abcdeg cas-0123456789ABCDEF cas-0123456789abcdef0"
        );
    }

    #[test]
    fn test_unified_search_with_id_patterns() {
        let index = SearchIndex::in_memory().unwrap();

        // Create test tasks
        let task1 = Task {
            id: "cas-1234".to_string(),
            title: "Test task one".to_string(),
            description: "First task description".to_string(),
            ..Default::default()
        };
        let task2 = Task {
            id: "cas-5678".to_string(),
            title: "Test task two".to_string(),
            description: "Second task description".to_string(),
            ..Default::default()
        };

        index.index_task(&task1).unwrap();
        index.index_task(&task2).unwrap();

        // Search by single ID
        let opts = SearchOptions {
            query: "cas-1234".to_string(),
            limit: 10,
            ..Default::default()
        };
        let results = index.search_unified(&opts).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "cas-1234");
        assert_eq!(results[0].score, 1.0); // Exact ID match

        // Search by multiple IDs
        let opts = SearchOptions {
            query: "cas-1234 cas-5678".to_string(),
            limit: 10,
            ..Default::default()
        };
        let results = index.search_unified(&opts).unwrap();
        assert_eq!(results.len(), 2);

        // Search by ID with doc_type filter
        let opts = SearchOptions {
            query: "cas-1234".to_string(),
            limit: 10,
            doc_types: vec![DocType::Task],
            ..Default::default()
        };
        let results = index.search_unified(&opts).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].doc_type, DocType::Task);
    }
}
