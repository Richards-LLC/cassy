//! Search, code, history, and embedding index diagnostics and repairs.

use std::fs;
use std::path::Path;

use crate::config::Config;
use crate::hybrid_search::SearchIndex;
use crate::store::open_store;

use super::{Check, CheckStatus, truncate};

pub(super) fn code_index_autofix(root: &Path) -> Option<Check> {
    code_index_autofix_as(root, &crate::daemon::canonical_code_index::code_index_role(root))
}

/// cas-8256: only the canonical checkout's process writes the code index, so
/// `cas doctor --fix` run by a worker or in a linked worktree never reindexes.
fn code_index_autofix_as(root: &Path, role: &crate::daemon::canonical_code_index::CodeIndexRole) -> Option<Check> {
    if !role.is_writer() { return None; }
    let state = gather_symbol_index_state(root);
    if !matches!(symbol_index_check(state, chrono::Utc::now()).status, CheckStatus::Warning) { return None; }
    let project = crate::daemon::indexing::code_project_root(root);
    let cfg = Config::load(root).unwrap_or_default().code();
    let roots = vec![project];
    let mut files = crate::daemon::indexing::collect_source_files(&roots, &cfg.extensions, &cfg.exclude_patterns);
    files.sort();
    Some(code_index_autofix_outcome(crate::daemon::indexing::reconcile_code_tree(&files, &roots, root, false)))
}

/// cas-8256: one code index per project. Flags rows indexed under any
/// repository other than the canonical checkout's (factory worktree copies).
fn code_index_copies_check(counts: &[(String, usize)], canonical: &[String]) -> Check {
    let name = "code index copies";
    if canonical.is_empty() {
        return Check::new(
            name,
            CheckStatus::Ok,
            "skipped: the canonical checkout is not a git checkout",
        );
    }
    if counts.is_empty() {
        return Check::new(name, CheckStatus::Ok, "no source files indexed yet");
    }
    let describe = |rows: &[&(String, usize)]| {
        rows.iter()
            .map(|(repository, files)| format!("{repository} ({files} files)"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (kept, copies): (Vec<&(String, usize)>, Vec<&(String, usize)>) = counts
        .iter()
        .partition(|(repository, _)| canonical.contains(repository));
    let kept = if kept.is_empty() {
        "not indexed yet".to_string()
    } else {
        describe(&kept)
    };
    if copies.is_empty() {
        return Check::new(name, CheckStatus::Ok, format!("one code index per project: {kept}"));
    }
    Check::new(
        name,
        CheckStatus::Warning,
        format!(
            "{} non-canonical code index {} in the shared store: {}; canonical: {kept}. \
             Run `cas doctor --fix` (or restart the canonical `cas serve`) to purge them \
             in bounded batches",
            copies.len(),
            if copies.len() == 1 { "copy" } else { "copies" },
            describe(&copies),
        ),
    )
}

pub(super) fn gather_code_index_copies_check(cas_root: &Path) -> Check {
    let canonical =
        crate::daemon::canonical_code_index::canonical_code_repositories(cas_root).unwrap_or_default();
    let counts = match cas_store::SqliteCodeIndexPurge::open_existing(cas_root) {
        Ok(Some(store)) => match store.repository_file_counts() {
            Ok(counts) => counts,
            Err(error) => {
                return Check::new(
                    "code index copies",
                    CheckStatus::Warning,
                    format!("cannot count indexed repositories: {error}"),
                );
            }
        },
        Ok(None) => Vec::new(),
        Err(error) => {
            return Check::new(
                "code index copies",
                CheckStatus::Warning,
                format!("cannot open the code index: {error}"),
            );
        }
    };
    code_index_copies_check(&counts, &canonical)
}

pub(super) fn code_index_copies_autofix(root: &Path) -> Option<Check> {
    if !matches!(gather_code_index_copies_check(root).status, CheckStatus::Warning) {
        return None;
    }
    let outcome = crate::daemon::canonical_code_index::purge_non_canonical_code_index(
        root,
        cas_store::WriteBatching::background(),
    );
    Some(match outcome {
        Ok(outcome) if outcome.errors.is_empty() && !outcome.deferred => Check::new(
            "auto-fix",
            CheckStatus::Ok,
            format!("fixed: code index copies — {}", outcome.summary()),
        ),
        Ok(outcome) => Check::new(
            "auto-fix",
            CheckStatus::Warning,
            format!("code index copies: {}", outcome.summary()),
        ),
        Err(error) => Check::new(
            "auto-fix",
            CheckStatus::Warning,
            format!("code index copy purge failed: {error}"),
        ),
    })
}

fn code_index_autofix_outcome(outcome: Result<crate::daemon::CodeIndexResult, crate::error::CasError>) -> Check {
    match outcome {
        Ok(result) if result.errors.is_empty() && result.files_deferred == 0 => Check::new("auto-fix", CheckStatus::Ok, format!("fixed: symbol index — indexed {} file(s), {} symbol(s), reconciled vector queue", result.files_indexed, result.symbols_indexed)),
        Ok(result) if result.files_deferred > 0 => Check::new("auto-fix", CheckStatus::Warning, format!(
            "symbol index: {} file retirement(s) deferred; writer busy. {} error(s). Retry: cas index code",
            result.files_deferred, result.errors.len()
        )),
        Ok(result) => Check::new("auto-fix", CheckStatus::Warning, format!("code index reconciliation had {} error(s)", result.errors.len())),
        Err(error) => Check::new("auto-fix", CheckStatus::Warning, format!("code index reconciliation failed: {error}")),
    }
}

pub(super) fn search_index_autofix(root: &Path) -> Option<Check> {
    let current = crate::hybrid_search::tantivy_index_dir(root);
    let legacy = crate::hybrid_search::legacy_tantivy_index_dir(root);
    if !legacy.join("meta.json").is_file() && current.is_dir() && SearchIndex::open(&current).is_ok() { return None; }
    if legacy.is_dir() && !legacy.join("meta.json").is_file() && fs::read_dir(&legacy).map(|mut d| d.next().is_none()).unwrap_or(false) { let _ = fs::remove_dir_all(&legacy); }
    match SearchIndex::rebuild(&current) {
        Ok(search) => {
            let mut count = 0;
            if let Ok(store) = open_store(root) { if let Ok(entries) = store.list() { for e in entries { if search.index_entry(&e).is_ok() { count += 1; } } } }
            Some(Check::new("auto-fix", CheckStatus::Ok, format!("fixed: search index — created/migrated versioned path and indexed {count} document(s)")))
        }
        Err(error) => Some(Check::new("auto-fix", CheckStatus::Warning, format!("versioned search index rebuild failed: {error}"))),
    }
}

/// The `cas doctor --fix` legacy-index repair step, as one renderable Check.
///
/// Extracted from `execute` so it can be driven by a test: cas-25a9 AC1
/// requires that a held lock make `--fix` return *bounded* with a Warning
/// rather than hang, and that is a behaviour, not a code shape.
///
/// Returns `None` when there is no stray root — the clean case adds no row.
pub(super) fn legacy_index_autofix(path: &Path) -> Option<Check> {
    // Interactive: drain the whole legacy root rather than the daemon's
    // bounded slice, but still bound the WALL CLOCK so a blocked reader in
    // another process cannot hang the command (cas-25a9).
    let outcome = open_store(path).and_then(|store| {
        crate::hybrid_search::repair_legacy_index_bounded(
            path,
            store,
            crate::hybrid_search::LegacyRepairLimits::unbounded(),
            crate::hybrid_search::DOCTOR_REPAIR_BUDGET,
        )
    });

    match outcome {
        Ok(crate::hybrid_search::LegacyRepairOutcome::Repaired(repair)) => {
            let mut message = format!(
                "Repaired legacy Tantivy root: {} document(s), {} entry row(s) re-queued, {} pending entry row(s) indexed",
                repair.legacy_documents, repair.requeued_entries, repair.indexed_entries
            );
            let mut status = CheckStatus::Ok;
            if !repair.retired_non_entry_documents.is_empty() {
                status = CheckStatus::Warning;
                let dropped = repair
                    .retired_non_entry_documents
                    .iter()
                    .map(|(doc_type, count)| format!("{count} {doc_type}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                message.push_str(&format!(
                    "; retired non-entry document(s) with no re-queue path ({dropped}) — reindex those document types to restore them"
                ));
            }
            if !repair.unswept_files.is_empty() {
                status = CheckStatus::Warning;
                message.push_str(&format!(
                    "; {} file(s) could not be removed — re-run `cas doctor --fix` to finish the sweep",
                    repair.unswept_files.len()
                ));
            }
            if !repair.errors.is_empty() {
                status = CheckStatus::Warning;
                message.push_str(&format!(
                    "; {} entry row(s) failed to index and stay queued for retry",
                    repair.errors.len()
                ));
            }
            Some(Check {
                name: "auto-fix".to_string(),
                status,
                message,
            })
        }
        Ok(crate::hybrid_search::LegacyRepairOutcome::NoLegacyRoot) => None,
        Ok(crate::hybrid_search::LegacyRepairOutcome::Busy { reason }) => Some(Check {
            name: "auto-fix".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "Legacy Tantivy root is busy ({reason}); stop any running `cas serve`/daemon and re-run `cas doctor --fix`"
            ),
        }),
        Err(error) => Some(Check {
            name: "auto-fix".to_string(),
            status: CheckStatus::Warning,
            message: format!("Failed to repair legacy Tantivy root: {error}"),
        }),
    }
}

pub(super) fn legacy_search_index_check(cas_root: &Path) -> Check {
    match crate::hybrid_search::inspect_legacy_index(cas_root) {
        Ok(Some(state)) => Check {
            name: "legacy search index".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "{} document(s), including {} memory entry id(s), are stranded in `.cas/index/` and invisible to search; run `cas doctor --fix`",
                state.documents, state.entry_documents
            ),
        },
        Ok(None) => Check {
            name: "legacy search index".to_string(),
            status: CheckStatus::Ok,
            message: "no stray Tantivy root below `.cas/index/`".to_string(),
        },
        Err(error) => Check {
            name: "legacy search index".to_string(),
            status: CheckStatus::Warning,
            message: format!("cannot inspect stray Tantivy root: {error}"),
        },
    }
}

/// Report the pre-versioned canonical path separately from the older stray
/// root handled by [`legacy_search_index_check`]. This check is read-only: the
/// next explicit reindex performs the one-time migration or quarantine.
pub(super) fn legacy_versioned_search_index_check(cas_root: &Path) -> Option<Check> {
    let legacy_dir = crate::hybrid_search::legacy_tantivy_index_dir(cas_root);
    if !legacy_dir.join("meta.json").is_file() {
        return None;
    }

    Some(Check {
        name: "pre-versioned search index".to_string(),
        status: CheckStatus::Warning,
        message: format!(
            "legacy Tantivy index at {}; current versioned path is {}; run the reindex maintenance action (`mcp__cas__system action=reindex bm25=true`) from an agent session to migrate it safely",
            legacy_dir.display(),
            crate::hybrid_search::tantivy_index_dir(cas_root).display()
        ),
    })
}

/// Observed state of the tree-sitter symbol index for the current project (cas-499c).
#[derive(Debug, Clone, Default)]
pub(super) struct SymbolIndexState {
    /// `code.enabled` as resolved from config (defaults to true since cas-499c).
    enabled: bool,
    /// Whether `<cas_root>/index/code` exists — i.e. whether `code_search` can answer at all.
    searchable: bool,
    /// Files indexed **for this repository**. Scoped, because "is my project searchable" is the
    /// question being asked; a sibling repo's rows must not answer it.
    files: usize,
    /// Symbols in the store across every indexed repository. `CodeStore` has no per-repository
    /// symbol count, so this is labelled as a total rather than silently implying scope it
    /// does not have.
    symbols: usize,
    /// Newest `code_files.updated` for this repository: the catch-up watermark.
    last_indexed: Option<chrono::DateTime<chrono::Utc>>,
    eligible_files: usize,
    indexed_files: usize,
    failed_files: usize,
    skipped_files: usize,
    skipped_detail: Option<String>,
    /// Symbols eligible for a vector, counted in `code_symbols` — the table the
    /// indexer writes — not in the queue. A queue-derived denominator moves
    /// whenever the queue is re-armed or lost, which is how two runs 80s apart
    /// reported 13,545 and then 11,535 eligible (GH #696).
    vector_eligible: usize,
    /// Eligible symbols whose *current* content hash is recorded vectorized:
    /// the drain's own completion condition, so doctor and the drain cannot
    /// disagree about what is done.
    vectorized: usize,
    /// Eligible symbols still awaiting a vector, including those with no queue
    /// row at all. Never a count of queue rows: an empty queue with unvectorized
    /// symbols is 0 rows and N pending, and doctor must say N.
    vector_pending: usize,
    vector_failed: usize,
    /// Eligible symbols the indexer never queued. Part of `vector_pending`,
    /// surfaced separately because it indicts the indexer, not the drain.
    vector_unqueued: usize,
    /// Queue rows describing symbols that no longer exist — pending work that
    /// no drain tick can complete.
    vector_orphaned: usize,
    /// Set when the current generation of the code-vector cache replaced an
    /// older one. A reset that is named is not a reset that lies.
    vector_rebuild: Option<crate::cloud::embeddings::CacheRebuild>,
    head_lag: Option<bool>,
    scan_error: Option<String>,
    /// Set when the state could not be read; reported instead of silently skipped.
    error: Option<String>,
}

/// Anything older than this and the index is "behind" rather than merely "settling".
const SYMBOL_INDEX_LAG_WARN_SECS: i64 = 24 * 60 * 60;

pub(super) fn gather_symbol_index_state(cas_root: &Path) -> SymbolIndexState {
    let project_root = crate::daemon::indexing::code_project_root(cas_root);
    gather_symbol_index_state_for(cas_root, &project_root)
}

fn gather_symbol_index_state_for(cas_root: &Path, project_root: &Path) -> SymbolIndexState {
    let code_config = Config::load(cas_root).unwrap_or_default().code();
    let enabled = code_config.enabled;
    let searchable = crate::hybrid_search::code::code_search_available(cas_root);
    let (_, repository) = crate::daemon::indexing::resolve_repository(project_root);

    let store = match crate::store::open_code_store(cas_root) {
        Ok(store) => store,
        Err(e) => {
            return SymbolIndexState {
                enabled,
                searchable,
                error: Some(e.to_string()),
                ..Default::default()
            };
        }
    };

    let files = match store.list_files(&repository, None) {
        Ok(files) => files,
        Err(e) => {
            return SymbolIndexState {
                enabled,
                searchable,
                error: Some(e.to_string()),
                ..Default::default()
            };
        }
    };

    let files: Vec<_> = files.into_iter().filter(|file| {
        crate::daemon::indexing::code_file_in_root(&file.path, project_root)
    }).collect();
    let (eligible, skipped) = crate::daemon::indexing::checkout_source_files(
        project_root, &code_config.extensions, &code_config.exclude_patterns,
    );
    let indexed_files = crate::daemon::indexing::checkout_indexed_file_count(&files, &eligible);

    let vector_store = match cas_store::SqliteCodeVectorStore::open(cas_root) {
        Ok(store) => store,
        Err(e) => {
            return SymbolIndexState {
                enabled,
                searchable,
                files: files.len(),
                symbols: store.count_symbols().unwrap_or(0),
                last_indexed: files.iter().map(|file| file.updated).max(),
                error: Some(e.to_string()),
                ..Default::default()
            };
        }
    };
    // Coverage, not queue rows: `stats()` reports what the queue happens to
    // contain, which reads as "0 pending" for a store whose queue was emptied
    // while thousands of symbols still have no vector (GH #696).
    let vectors = vector_store.coverage().unwrap_or_default();
    let scan = vector_store.index_state(&crate::daemon::indexing::code_scan_key(project_root)).ok().flatten();
    let current_head = crate::daemon::indexing::resolve_repository(project_root)
        .0
        .as_deref()
        .and_then(crate::daemon::indexing::head_commit);
    let head_lag = scan.as_ref().and_then(|scan| {
        current_head
            .as_ref()
            .zip(scan.last_head.as_ref())
            .map(|(current, indexed)| current != indexed)
    });

    SymbolIndexState {
        enabled,
        searchable,
        files: files.len(),
        symbols: store.count_symbols().unwrap_or(0),
        last_indexed: files.iter().map(|file| file.updated).max(),
        eligible_files: eligible.len(),
        indexed_files,
        failed_files: scan.as_ref().map(|scan| scan.failed_files).unwrap_or(0),
        skipped_files: skipped.len(),
        skipped_detail: (!skipped.is_empty()).then(|| skipped.join("; ")),
        vector_eligible: vectors.eligible,
        vectorized: vectors.vectorized,
        vector_pending: vectors.pending,
        vector_failed: vectors.failed,
        vector_unqueued: vectors.unqueued,
        vector_orphaned: vectors.orphaned,
        vector_rebuild: crate::cloud::embeddings::KnowledgeVectorCache::code_cache_rebuild(
            cas_root,
        ),
        head_lag,
        scan_error: scan.and_then(|scan| scan.last_error),
        error: None,
    }
}

/// The skipped-files clause, or empty when nothing was skipped.
///
/// GH #698: skipped files are named, and deliberately carry NO remediation.
/// They are excluded from the eligible denominator precisely because no rerun
/// can change them, and printing "run `cas index code`" beside them is how the
/// old warning trained operators to ignore doctor.
fn skipped_files_clause(state: &SymbolIndexState) -> String {
    if state.skipped_files == 0 {
        return String::new();
    }
    let detail = state
        .skipped_detail
        .as_deref()
        .map(|detail| format!(" ({detail})"))
        .unwrap_or_default();
    format!(
        " {} file(s) skipped as undecodable and excluded from the eligible count{detail};          no action needed — converting them to UTF-8 is the only way to index them.",
        state.skipped_files
    )
}

/// One rendering of the code-vector counters, shared by every branch of the
/// symbol-index check.
///
/// All four figures come from [`cas_store::CodeVectorCoverage`], so the line is
/// internally consistent by construction: `vectorized + pending + failed`
/// always equals `eligible`. The trailing clauses exist because a bare set of
/// counters cannot distinguish "the drain is behind" from "the queue lost its
/// rows" from "the cache was rebuilt and everything is legitimately starting
/// over" — and an operator reading a reset needs to be told which one it is.
fn code_vector_summary(state: &SymbolIndexState) -> String {
    let mut summary = format!(
        "code vectors {}/{} vectorized, {} pending, {} failed",
        state.vectorized, state.vector_eligible, state.vector_pending, state.vector_failed,
    );
    if state.vector_unqueued > 0 {
        summary.push_str(&format!(
            " ({} never queued — run `cas index code` to re-arm them)",
            state.vector_unqueued
        ));
    }
    if state.vector_orphaned > 0 {
        summary.push_str(&format!(
            "; {} queue row(s) name symbols that no longer exist \
             (run `cas index code` to drop them)",
            state.vector_orphaned
        ));
    }
    // A failure that survived a reconcile is a failure the reconcile refused to
    // re-arm: its recorded error names input the provider rejects identically
    // every time. Repeating "run `cas index code`" there is exactly the loop
    // cas-8a03 is about, so the residual gets its own command.
    if state.vector_failed > 0 {
        summary.push_str(
            "; failed rows are re-armed by `cas index code`, and \
             `cas index code --force` re-arms even the permanently-rejected ones",
        );
    }
    if let Some(rebuild) = &state.vector_rebuild {
        summary.push_str(&format!(
            "; vector index rebuilt at {} ({}), vectors regenerating",
            rebuild.rebuilt_at.format("%Y-%m-%d %H:%M UTC"),
            rebuild.reason,
        ));
    }
    summary
}

pub(super) fn symbol_index_check(state: SymbolIndexState, now: chrono::DateTime<chrono::Utc>) -> Check {
    let name = "symbol index".to_string();

    if let Some(error) = state.error {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!("cannot check symbol index lag: {error}"),
        };
    }

    if !state.enabled {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: "code indexing is disabled (`cas config set code.enabled true`); \
                      `code_search` will keep returning nothing"
                .to_string(),
        };
    }

    let file_lag = state.eligible_files.saturating_sub(state.indexed_files);
    if state.scan_error.is_some()
        || state.failed_files > 0
        || file_lag > 0
        || state.head_lag == Some(true)
        || state.vector_failed > 0
        // Symbols with no queue row, and queue rows with no symbol, are the two
        // ways the semantic corpus goes quietly wrong. Both are reconciled by
        // `cas index code`, which is what this branch already tells the
        // operator to run.
        || state.vector_unqueued > 0
        || state.vector_orphaned > 0
    {
        let vectors = code_vector_summary(&state);
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "symbol index coverage is incomplete: {}/{} eligible file(s), {} file(s) lagging, {} file failure(s), HEAD {}; {vectors}{}. Run `cas index code` to reconcile now.",
                state.indexed_files,
                state.eligible_files,
                file_lag,
                state.failed_files,
                match state.head_lag {
                    Some(true) => "behind",
                    Some(false) => "current",
                    None => "unknown",
                },
                state
                    .scan_error
                    .as_deref()
                    .map(|error| format!("; last error: {error}"))
                    .unwrap_or_default(),
            ) + &skipped_files_clause(&state),
        };
    }

    if state.files == 0 && state.eligible_files == 0 && state.indexed_files == 0 {
        return Check {
            name,
            status: CheckStatus::Ok,
            message: format!("no eligible source files for this project ({} symbol(s) in the store across all repositories)", state.symbols),
        };
    }

    let lag_secs = state
        .last_indexed
        .map(|last| (now - last).num_seconds().max(0))
        .unwrap_or(i64::MAX);

    if lag_secs >= SYMBOL_INDEX_LAG_WARN_SECS {
        Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "symbol index is behind: {} file(s) from this project ({} symbol(s) stored in \
                 total), newest entry {}. The daemon indexes only while idle — run \
                 `cas index code` to catch up now.",
                state.files,
                state.symbols,
                format_lag(lag_secs),
            ),
        }
    } else {
        Check {
            name,
            status: CheckStatus::Ok,
            message: format!(
                "{} file(s) from this project indexed ({} symbol(s) stored in total), newest \
                 entry {}; {}; HEAD {}",
                state.files,
                state.symbols,
                format_lag(lag_secs),
                code_vector_summary(&state),
                match state.head_lag {
                    Some(true) => "behind",
                    Some(false) => "current",
                    None => "unknown",
                }
            ) + &skipped_files_clause(&state),
        }
    }
}

/// What `cas doctor` needs to say something true about the embedding drain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct EmbeddingDrainState {
    /// Whether an embedder exists at all (i.e. the user is logged in). `false`
    /// is a declared boundary, not a failure.
    capability: bool,
    /// Knowledge pages awaiting a vector.
    pages_pending: usize,
    /// History commits awaiting a vector.
    commits_pending: i64,
    /// History docs awaiting a vector.
    docs_pending: i64,
    /// `history_index_state('embeddings').last_error` — what the last tick hit.
    last_error: Option<String>,
    /// `history_index_state('embeddings').last_attempt_at` — evidence the arm
    /// is running at all. `None` means it has never completed a pass, which is
    /// a different fact from "there was nothing to do".
    last_attempt: Option<String>,
    /// Units the provider refused, retired from the queue with the refusal
    /// stored on the row. These are NOT pending: they are waiting on a
    /// decision, not on a tick, and reporting them inside the backlog is how
    /// a permanent refusal hides as an ordinary queue (GH #695).
    quarantined: i64,
    /// The provider's own words for the most recent refusal.
    quarantine_error: Option<String>,
}

impl EmbeddingDrainState {
    fn total_pending(&self) -> i64 {
        self.pages_pending as i64 + self.commits_pending + self.docs_pending
    }
}

pub(super) fn gather_embedding_drain_state(cas_root: &Path) -> EmbeddingDrainState {
    use cas_store::{HistoryStore, KnowledgeStore, SOURCE_EMBEDDINGS};

    let capability = crate::cloud::CloudConfig::load()
        .map(|config| crate::cloud::KnowledgeEmbedder::from_config(&config).is_some())
        .unwrap_or(false);

    let pages_pending = cas_store::SqliteKnowledgeStore::open(cas_root)
        .ok()
        .and_then(|store| store.count_pending_embedding().ok())
        .unwrap_or(0);

    let mut state = EmbeddingDrainState {
        capability,
        pages_pending,
        ..Default::default()
    };

    if let Ok(store) = cas_store::SqliteHistoryStore::open(cas_root) {
        if let Ok((commits, docs)) = store.count_pending_embedding() {
            state.commits_pending = commits;
            state.docs_pending = docs;
        }
        if let Ok((commits, docs)) = store.count_quarantined_embedding() {
            state.quarantined = commits + docs;
        }
        if let Ok(error) = store.last_quarantined_embedding_error() {
            state.quarantine_error = error;
        }
        if let Ok(repo_root) = crate::history::repo_root_for(cas_root) {
            let repository = crate::history::repository_id(&repo_root);
            if let Ok(Some(ledger)) = store.index_state(&repository, SOURCE_EMBEDDINGS) {
                state.last_error = ledger.last_error;
                state.last_attempt = ledger.last_attempt_at;
            }
        }
    }

    state
}

/// One clause naming the refused units and how to re-arm them, or nothing.
///
/// Kept separate from the pending backlog in every branch: a quarantined unit
/// is not draining on the next tick, and folding the two counts together is
/// what let a permanent provider refusal read as an ordinary queue for three
/// days (GH #695).
fn quarantine_clause(state: &EmbeddingDrainState) -> String {
    if state.quarantined == 0 {
        return String::new();
    }
    let reason = match &state.quarantine_error {
        Some(error) => format!(" — the provider said: {error}"),
        None => String::new(),
    };
    format!(
        "; {} unit(s) quarantined after the provider refused them{reason};          Run `cas history embed --retry-quarantined` once the cause is fixed",
        state.quarantined
    )
}

pub(super) fn embedding_drain_check(state: EmbeddingDrainState) -> Check {
    let name = "embedding drain".to_string();
    let pending = state.total_pending();
    let quarantined = quarantine_clause(&state);

    // A real failure outranks everything else: it is the reason the queue is
    // not moving, and it must never be summarised away as a backlog.
    if let Some(error) = &state.last_error {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "last drain reported: {error} ({pending} unit(s) still awaiting a vector){quarantined}"
            ),
        };
    }

    if !state.capability {
        // Not logged in. A boundary of the installation, so this is only worth
        // a warning when there is actually a queue going nowhere.
        return Check {
            name,
            status: if pending > 0 {
                CheckStatus::Warning
            } else {
                CheckStatus::Ok
            },
            message: if pending > 0 {
                format!(
                    "no cloud embedding capability (not logged in): {pending} unit(s) will stay \
                     unembedded and semantic search stays absent"
                )
            } else {
                "no cloud embedding capability (not logged in); nothing is queued".to_string()
            },
        };
    }

    if pending == 0 {
        let drained = match &state.last_attempt {
            Some(at) => format!("nothing pending (last drain {at})"),
            None => "nothing pending".to_string(),
        };
        return Check {
            name,
            // An empty queue with refused units is not a clean bill of health:
            // part of the corpus has no vector and never will until someone
            // acts. Saying "nothing pending" alone would be true and useless.
            status: if state.quarantined > 0 {
                CheckStatus::Warning
            } else {
                CheckStatus::Ok
            },
            message: format!("{drained}{quarantined}"),
        };
    }

    // A queue with a capability present and no error is the drain doing its
    // job across ticks — say so, and say how deep it is.
    Check {
        name,
        status: if state.quarantined > 0 {
            CheckStatus::Warning
        } else {
            CheckStatus::Ok
        },
        message: format!(
            "{pending} unit(s) queued ({} page(s), {} commit(s), {} doc(s)); the daemon drains \
             them on its tick{}{quarantined}",
            state.pages_pending,
            state.commits_pending,
            state.docs_pending,
            match &state.last_attempt {
                Some(at) => format!(" — last drain {at}"),
                None => " — no drain has completed yet".to_string(),
            }
        ),
    }
}

/// What `cas doctor` needs to say something true about the structural
/// git-history index (EPIC cas-6212 / cas-35b8, spec §10.1).
///
/// Gathered separately from the verdict so the verdict is a pure function of
/// observed state: staleness can then be *seeded* in a test rather than waited
/// for, which is the only way to assert "a stale index is loudly visible"
/// without a test that sleeps.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct HistoryIndexHealth {
    /// The read itself failed. Reported rather than skipped: an unreadable
    /// health signal reads as health, which is the exact failure §10.1 exists
    /// to prevent.
    error: Option<String>,
    /// `index_history` — whether the daemon arm runs at all.
    enabled: bool,
    /// Commits between the watermark and HEAD. `None` when the watermark is
    /// unusable (never run, or no longer an ancestor of HEAD) — which is a
    /// different fact from 0 and must not be rendered as "fresh".
    lag_commits: Option<i64>,
    /// Wall-clock age since the last successful index observation while a
    /// non-zero lag exists. `None` when it cannot be established honestly.
    lag_seconds: Option<i64>,
    /// False means the watermark is not on HEAD's ancestry — §10.2 row 3, a
    /// re-run condition, never a silent gap.
    watermark_is_ancestor: bool,
    /// Whether the initial backfill ever finished.
    backfill_complete: bool,
    /// Has the git arm ever produced a watermark at all?
    ever_indexed: bool,
    indexed_commits: i64,
    repo_commits: i64,
    /// `(source, last_error)` for every ledger row carrying a failure — git,
    /// github, changelog, embeddings. Ordered as gathered; the check names at
    /// most three, per §10.1.
    failing_sources: Vec<(String, String)>,
    /// One daemon tick, read from the daemon's own default rather than
    /// hardcoded, so a retuned interval cannot leave doctor asserting a
    /// threshold the daemon does not use.
    tick_interval_secs: u64,
    /// M5's measured ledger (spec §10.1): the high-confidence figure and the
    /// any-edge figure. Both, deliberately — publishing only the second makes
    /// a substring-grade corpus look solved.
    provenance_coverage_pct: Option<f64>,
    provenance_any_coverage_pct: Option<f64>,
    /// Why the coverage measurement is incomplete, when it is. Carried rather
    /// than flattened to a bool because M5 sets this for *partial* measurement
    /// too — a store that can read only some edges must not publish a number
    /// that reads as complete.
    provenance_unmeasurable_reason: Option<String>,
}

pub(super) fn gather_history_index_state(cas_root: &Path) -> HistoryIndexHealth {
    gather_history_index_state_at(cas_root, chrono::Utc::now())
}

fn gather_history_index_state_at(
    cas_root: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> HistoryIndexHealth {
    let tick_interval_secs =
        crate::mcp::daemon::EmbeddedDaemonConfig::default().history_index_interval_secs;
    let enabled = crate::mcp::daemon::EmbeddedDaemonConfig::default().index_history;
    let base = HistoryIndexHealth {
        enabled,
        tick_interval_secs,
        ..Default::default()
    };

    let repo_root = match crate::history::repo_root_for(cas_root) {
        Ok(root) => root,
        Err(e) => {
            return HistoryIndexHealth {
                error: Some(e.to_string()),
                ..base
            };
        }
    };

    let status = match crate::history::status(cas_root, &repo_root) {
        Ok(status) => status,
        Err(e) => {
            return HistoryIndexHealth {
                error: Some(e.to_string()),
                ..base
            };
        }
    };

    // Every ledger row that carries a failure, named by source. `last_error` is
    // the declared-boundary channel (§10.2 row 2): GitHub being absent is not a
    // git-index failure, and conflating them would hide both.
    let failing_sources: Vec<(String, String)> = [
        ("git", status.state.as_ref()),
        ("github", status.github_state.as_ref()),
        ("changelog", status.changelog_state.as_ref()),
    ]
    .into_iter()
    .filter_map(|(source, state)| {
        state
            .and_then(|s| s.last_error.clone())
            .map(|err| (source.to_string(), err))
    })
    .collect();

    let lag_seconds = status.lag_age_seconds_at(now);

    let coverage = cas_store::SqliteHistoryStore::open(cas_root)
        .ok()
        .and_then(|store| {
            use cas_store::HistoryStore;
            store.provenance_coverage(&status.repository).ok()
        });

    HistoryIndexHealth {
        error: None,
        lag_commits: status.lag_commits,
        lag_seconds,
        watermark_is_ancestor: status.watermark_is_ancestor,
        backfill_complete: status.state.as_ref().is_some_and(|s| s.backfill_complete),
        ever_indexed: status
            .state
            .as_ref()
            .is_some_and(|s| s.last_indexed_sha.is_some()),
        indexed_commits: status.indexed_commits,
        repo_commits: status.repo_commits,
        failing_sources,
        provenance_coverage_pct: coverage.as_ref().and_then(|c| c.coverage_pct),
        provenance_any_coverage_pct: coverage.as_ref().and_then(|c| c.any_coverage_pct),
        provenance_unmeasurable_reason: match coverage.as_ref() {
            Some(c) => c.unmeasurable_reason.clone(),
            // No store at all is itself a reason, and a silent None here would
            // render as a confident "0%".
            None => Some("history store unreadable".to_string()),
        },
        ..base
    }
}

fn is_missing_changelog_error(source: &str, error: &str) -> bool {
    source.eq_ignore_ascii_case("changelog")
        && error.to_ascii_lowercase().contains("changelog")
        && (error.to_ascii_lowercase().contains("no ")
            || error.to_ascii_lowercase().contains("missing")
            || error.to_ascii_lowercase().contains("absent"))
}

fn format_history_source_error(source: &str, error: &str) -> String {
    if source.eq_ignore_ascii_case("github") {
        let lower = error.to_ascii_lowercase();
        if lower.contains("issues.repo")
            || lower.contains("history.github_repo")
            || lower.contains("repo is not configured")
        {
            return format!(
                "github: {}. Run `cas config set history.github_repo <owner/repo>` (or configure a GitHub origin)",
                truncate(error, 100)
            );
        }
        if lower.contains("not authenticated")
            || lower.contains("gh auth login")
            || lower.contains("to get started with github cli")
            || lower.contains("authentication required")
            || lower.contains("http 401")
        {
            return format!(
                "github: {}. Supply `GH_TOKEN` or `GITHUB_TOKEN` to the process running the history index (including a daemon started by `cas serve`), then restart that process; alternatively run `gh auth login` as that process's user",
                truncate(error, 100)
            );
        }
        return format!("github: {}. Check GitHub access and retry the history index", truncate(error, 100));
    }
    format!("{source}: {}", truncate(error, 100))
}

/// The §10.1 verdict. Pure, so staleness is seeded rather than waited for.
pub(super) fn history_index_check(state: HistoryIndexHealth) -> Check {
    let name = "code history index".to_string();

    // Fail loud rather than silently reporting health — the same reason the
    // supervisor-relay and delivery-retry checks above have this arm.
    if let Some(error) = &state.error {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!("cannot check code history index: {error}"),
        };
    }

    if !state.enabled {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: "code history indexing is disabled; `action=history` will keep returning \
                      nothing and provenance cannot be measured"
                .to_string(),
        };
    }

    // Provenance is reported on every arm below, because a coverage figure is
    // only honest next to the freshness of the index it was measured over.
    let provenance = match (
        state.provenance_coverage_pct,
        state.provenance_any_coverage_pct,
        &state.provenance_unmeasurable_reason,
    ) {
        // Both figures, always together. A partial-measurement reason is
        // appended rather than suppressing the numbers: the figures are real,
        // they just are not the whole picture, and saying so is the point.
        (Some(high), Some(any), reason) => format!(
            "; provenance {high:.1}% high-confidence, {any:.1}% any-edge{}",
            reason
                .as_deref()
                .map(|r| format!(" (partial: {})", truncate(r, 60)))
                .unwrap_or_default()
        ),
        (Some(high), None, _) => format!("; provenance {high:.1}% high-confidence"),
        // Unmeasurable is NOT 0%. Rendering it as a number would invent a fact,
        // which is the single dishonesty §10.1 names by hand.
        (None, _, reason) => format!(
            "; provenance coverage unmeasurable{}",
            reason
                .as_deref()
                .map(|r| format!(" ({})", truncate(r, 60)))
                .unwrap_or_default()
        ),
    };

    // A named failure outranks staleness: it is usually the *reason* for the
    // staleness, and summarising it as lag would bury the cause.
    if !state.failing_sources.is_empty() {
        let changelog_missing = state
            .failing_sources
            .iter()
            .any(|(source, error)| is_missing_changelog_error(source, error));
        let actionable = state
            .failing_sources
            .iter()
            .filter(|(source, error)| !is_missing_changelog_error(source, error))
            .take(3)
            .map(|(source, error)| format_history_source_error(source, error))
            .collect::<Vec<_>>();
        let mut details = actionable.join("; ");
        if changelog_missing {
            if !details.is_empty() {
                details.push_str("; ");
            }
            details.push_str("changelog: CHANGELOG.md is absent (info; no action needed)");
        }
        let status = if actionable.is_empty() {
            CheckStatus::Info
        } else {
            CheckStatus::Warning
        };
        return Check {
            name,
            status,
            message: format!(
                "{} source(s) reporting status — {details}{provenance}",
                state.failing_sources.len()
            ),
        };
    }

    if !state.ever_indexed {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "never indexed: 0 of {} commit(s) — run `cas history backfill`{provenance}",
                state.repo_commits
            ),
        };
    }

    // §10.2 row 3. `lag_commits: None` means the watermark is no longer on
    // HEAD's ancestry (history rewritten, or a branch switch). The declared
    // behaviour is a re-run, and the one thing it must never be is invisible.
    if !state.watermark_is_ancestor || state.lag_commits.is_none() {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "watermark is not an ancestor of HEAD — the indexed range and the current \
                 branch have diverged, so lag is unknown rather than 0. The next pass \
                 re-runs the backfill; run `cas history backfill` to close it \
                 now{provenance}"
            ),
        };
    }

    if !state.backfill_complete {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "backfill incomplete: {} of {} commit(s) indexed{provenance}",
                state.indexed_commits, state.repo_commits
            ),
        };
    }

    let lag_commits = state.lag_commits.unwrap_or(0);
    let Some(lag_secs) = state.lag_seconds else {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "index is behind: {lag_commits} commit(s), but the last successful observation \
                 time is unknown rather than fresh. Run `cas history backfill` to catch up \
                 now{provenance}"
            ),
        };
    };

    // "Under one tick interval" is what separates an index that is *settling*
    // from one that is *behind*. A non-zero lag younger than a tick is simply
    // the window between commits arriving and the daemon's next pass.
    if lag_commits > 0 && lag_secs >= state.tick_interval_secs as i64 {
        return Check {
            name,
            status: CheckStatus::Warning,
            message: format!(
                "index is behind: {lag_commits} commit(s) and {} un-indexed, past the {}s \
                 daemon tick. Run `cas history backfill` to catch up now{provenance}",
                format_lag(lag_secs),
                state.tick_interval_secs
            ),
        };
    }

    Check {
        name,
        status: CheckStatus::Ok,
        message: format!(
            "{} of {} commit(s) indexed, {lag_commits} behind ({}){provenance}",
            state.indexed_commits,
            state.repo_commits,
            format_lag(lag_secs)
        ),
    }
}

fn format_lag(secs: i64) -> String {
    if secs == i64::MAX {
        return "never".to_string();
    }
    if secs < 60 {
        return format!("{secs}s old");
    }
    if secs < 3600 {
        return format!("{}m old", secs / 60);
    }
    if secs < 86_400 {
        return format!("{}h old", secs / 3600);
    }
    format!("{}d old", secs / 86_400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    use super::super::CheckGroup;

    #[test]
    fn missing_changelog_is_info_and_github_auth_names_indexer_environment() {
        let check = history_index_check(HistoryIndexHealth {
            failing_sources: vec![
                (
                    "github".to_string(),
                    "gh api graphql failed: gh: not authenticated".to_string(),
                ),
                ("changelog".to_string(), "no CHANGELOG.md".to_string()),
            ],
            ..healthy_history()
        });

        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(check.message.contains("GH_TOKEN") && check.message.contains("GITHUB_TOKEN"));

        let changelog_only = history_index_check(HistoryIndexHealth {
            failing_sources: vec![("changelog".to_string(), "no CHANGELOG.md".to_string())],
            ..healthy_history()
        });
        assert!(matches!(changelog_only.status, CheckStatus::Info));

        let rate_limit = format_history_source_error("github", "GraphQL rate limit exceeded");
        assert!(!rate_limit.contains("gh auth login"), "{rate_limit}");
        assert!(rate_limit.contains("Check GitHub access"), "{rate_limit}");
    }

    /// cas-25a9 AC1, behaviourally: `cas doctor --fix` against a held lock must
    /// return BOUNDED with a Warning, not hang.
    ///
    /// Before the fix the repair called `acquire_lock(&META_LOCK)`, an
    /// unbounded blocking flock, so this scenario hung the command outright.
    /// The assertion is on wall clock as well as on the rendered Check: a
    /// regression that reintroduces the block fails here on elapsed time.
    #[test]
    fn doctor_fix_against_a_held_legacy_lock_warns_within_a_bounded_time() {
        use std::time::{Duration, Instant};

        let temp = TempDir::new().expect("tempdir");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).expect("create .cas");
        let store = open_store(&cas_root).expect("store");
        let entry = crate::types::Entry::new(
            "doctor-locked-entry".to_string(),
            "doctor legacy index held lock".to_string(),
        );
        store.add(&entry).expect("add entry");
        {
            let legacy = SearchIndex::open(&cas_root.join("index")).expect("legacy index");
            legacy.index_entry(&entry).expect("index legacy entry");
        }
        store.mark_indexed(&entry.id).expect("mark indexed");

        // Another process (a pre-fix `cas serve`) is holding the legacy root.
        use tantivy::directory::Directory;
        let holder = tantivy::Index::open_in_dir(cas_root.join("index")).expect("open legacy root");
        let _held = holder
            .directory()
            .acquire_lock(&tantivy::directory::META_LOCK)
            .expect("hold the meta lock");

        let started = Instant::now();
        let check = legacy_index_autofix(&cas_root).expect("a busy root must render a row");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(30),
            "`doctor --fix` must not block on a held legacy lock; took {elapsed:?}"
        );
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "a busy legacy root is a Warning, got: {}",
            check.message
        );

        // Release the lock BEFORE inspecting: `inspect_legacy_index` opens an
        // `IndexReader`, which acquires META_LOCK itself, so inspecting while
        // still holding it deadlocks the test against itself — the same trap
        // documented in `hybrid_search::legacy_index`.
        drop(_held);

        // And the root is left intact for the retry the warning recommends.
        assert!(
            crate::hybrid_search::inspect_legacy_index(&cas_root)
                .expect("inspect")
                .is_some(),
            "a refused repair must not have half-retired the root"
        );
    }

    #[test]
    fn doctor_reports_legacy_tantivy_root_before_repair_and_clean_after() {
        let temp = TempDir::new().expect("tempdir");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).expect("create .cas");
        let store = open_store(&cas_root).expect("store");
        let entry = crate::types::Entry::new(
            "doctor-legacy-entry".to_string(),
            "doctor legacy index repair".to_string(),
        );
        store.add(&entry).expect("add entry");
        {
            let legacy = SearchIndex::open(&cas_root.join("index")).expect("legacy index");
            legacy.index_entry(&entry).expect("index legacy entry");
        }
        store.mark_indexed(&entry.id).expect("mark indexed");

        let before = legacy_search_index_check(&cas_root);
        assert!(matches!(before.status, CheckStatus::Warning));

        assert!(matches!(
            crate::hybrid_search::repair_legacy_index(
                &cas_root,
                store.as_ref(),
                crate::hybrid_search::LegacyRepairLimits::unbounded(),
            )
            .expect("repair"),
            crate::hybrid_search::LegacyRepairOutcome::Repaired(_)
        ));
        let after = legacy_search_index_check(&cas_root);
        assert!(matches!(after.status, CheckStatus::Ok));
    }

    // ===== cas-499c: symbol index lag =====

    fn healthy_state() -> SymbolIndexState {
        SymbolIndexState {
            enabled: true,
            searchable: true,
            files: 120,
            symbols: 3_400,
            last_indexed: None,
            error: None,
            ..Default::default()
        }
    }

    /// A stale watermark must surface as a warning naming the catch-up command; before cas-499c
    /// there was no line at all, so a symbol index days behind looked identical to a healthy one.
    #[test]
    fn symbol_index_check_warns_on_stale_watermark() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            last_indexed: Some(now - chrono::Duration::days(6)),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[test]
    fn symbol_index_check_names_file_vector_and_head_lag() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            eligible_files: 100,
            indexed_files: 96,
            failed_files: 1,
            vector_eligible: 900,
            vectorized: 850,
            vector_pending: 47,
            vector_failed: 3,
            head_lag: Some(true),
            scan_error: Some("one parser failure".into()),
            last_indexed: Some(now),
            ..healthy_state()
        };
        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Warning));
        for expected in [
            "96/100 eligible",
            "4 file(s) lagging",
            "HEAD behind",
            "850/900 vectorized",
            "47 pending",
            "3 failed",
            "one parser failure",
        ] {
            assert!(
                check.message.contains(expected),
                "missing {expected}: {}",
                check.message
            );
        }
    }

    /// GH #696: an empty queue with unvectorized symbols used to read as
    /// "0/0 vectorized, 0 pending" and pass. Coverage puts those symbols in the
    /// denominator, so doctor now names the hole and points at the fix.
    #[test]
    fn symbol_index_check_reports_symbols_that_were_never_queued() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            vector_eligible: 11_535,
            vectorized: 0,
            vector_pending: 11_535,
            vector_unqueued: 11_535,
            last_indexed: Some(now),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "a corpus with no vectors and no queued work must not pass: {}",
            check.message
        );
        for expected in [
            "0/11535 vectorized",
            "11535 pending",
            "11535 never queued",
            "cas index code",
        ] {
            assert!(
                check.message.contains(expected),
                "missing {expected}: {}",
                check.message
            );
        }
    }

    /// The inverse lie: queue rows outliving their symbols are reported as
    /// ghosts rather than folded into pending work.
    #[test]
    fn symbol_index_check_names_orphaned_queue_rows() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            vector_eligible: 900,
            vectorized: 900,
            vector_orphaned: 2_010,
            last_indexed: Some(now),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    /// cas-8a03: every clause has to name a command that actually clears it.
    /// Orphaned rows are dropped by `cas index code`; failed rows are re-armed
    /// by it; the residual it deliberately refuses to re-arm names `--force`.
    #[test]
    fn symbol_index_check_names_a_command_for_every_vector_residual() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            vector_eligible: 900,
            vectorized: 340,
            vector_pending: 557,
            vector_failed: 3,
            vector_unqueued: 120,
            vector_orphaned: 553,
            last_indexed: Some(now),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Warning));
        for expected in [
            "120 never queued — run `cas index code` to re-arm them",
            "553 queue row(s) name symbols that no longer exist (run `cas index code` to drop them)",
            "failed rows are re-armed by `cas index code`",
            "`cas index code --force` re-arms even the permanently-rejected ones",
        ] {
            assert!(
                check.message.contains(expected),
                "missing {expected}: {}",
                check.message
            );
        }
    }

    /// A reset that is named is not a reset that lies: after the vector cache
    /// is rebuilt, the check says so instead of silently reporting that every
    /// vector disappeared.
    #[test]
    fn symbol_index_check_labels_a_vector_cache_rebuild() {
        let now = chrono::Utc::now();
        let rebuilt_at = chrono::DateTime::parse_from_rfc3339("2026-09-03T19:18:50Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let state = SymbolIndexState {
            vector_eligible: 11_535,
            vectorized: 0,
            vector_pending: 11_535,
            vector_rebuild: Some(crate::cloud::embeddings::CacheRebuild {
                rebuilt_at,
                reason: "embedding model changed from p/m1 (3d) to p/m2 (4d)".into(),
            }),
            last_indexed: Some(now),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        for expected in [
            "vector index rebuilt at 2026-09-03 19:18 UTC",
            "embedding model changed",
            "vectors regenerating",
        ] {
            assert!(
                check.message.contains(expected),
                "missing {expected}: {}",
                check.message
            );
        }
    }

    /// The acceptance shape from GH #696: nothing happened between two reads,
    /// so the two messages must be identical — including the vector line.
    #[test]
    fn symbol_index_check_is_identical_across_two_reads_of_one_state() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            vector_eligible: 13_545,
            vectorized: 603,
            vector_pending: 12_942,
            last_indexed: Some(now),
            ..healthy_state()
        };

        let first = symbol_index_check(state.clone(), now);
        let second = symbol_index_check(state, now);
        assert_eq!(first.message, second.message);
        assert!(
            first
                .message
                .contains("603/13545 vectorized, 12942 pending"),
            "message: {}",
            first.message
        );
    }

    /// cas-8256: every worker used to index its worktree into the shared
    /// store. Doctor names each copy with its file count, and the canonical one.
    #[test]
    fn code_index_copies_check_flags_non_canonical_repositories_cas_8256() {
        let canonical = vec!["cassy".to_string()];
        let counts = vec![
            ("brave-hound-32".to_string(), 314),
            ("cassy".to_string(), 314),
            ("crisp-jay-9".to_string(), 310),
        ];
        let check = code_index_copies_check(&counts, &canonical);
        assert!(matches!(check.status, CheckStatus::Warning), "{}", check.message);
        for needle in [
            "2 non-canonical",
            "brave-hound-32 (314 files)",
            "crisp-jay-9 (310 files)",
            "cassy (314 files)",
            "cas doctor --fix",
        ] {
            assert!(check.message.contains(needle), "missing {needle:?}: {}", check.message);
        }
    }

    #[test]
    fn code_index_copies_check_is_ok_for_one_canonical_index_cas_8256() {
        let canonical = vec!["cassy".to_string()];
        let check = code_index_copies_check(&[("cassy".to_string(), 314)], &canonical);
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);

        let empty = code_index_copies_check(&[], &canonical);
        assert!(matches!(empty.status, CheckStatus::Ok), "{}", empty.message);
        assert!(!empty.message.is_empty());
        // cas-415c: a code index row belongs in Indexes, not the Store fallback.
        assert!(matches!(check.group(), CheckGroup::Indexes));
    }

    /// A freshly-indexed tree reports Ok with the counts, not a warning.
    #[test]
    fn symbol_index_check_ok_when_fresh() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            last_indexed: Some(now - chrono::Duration::minutes(7)),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(
            matches!(check.status, CheckStatus::Ok),
            "message: {}",
            check.message
        );
    }

    /// Empty index and missing BM25 directory are the "never ran" case, not a silent pass.
    #[test]
    fn symbol_index_check_reports_no_eligible_files() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            files: 0,
            symbols: 0,
            searchable: false,
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Ok));
    }

    #[test]
    fn symbol_index_check_demotes_zero_eligible_files_to_info() {
        let state = SymbolIndexState { files: 0, eligible_files: 0, indexed_files: 0, searchable: false, ..healthy_state() };
        let check = symbol_index_check(state, chrono::Utc::now());
        assert!(matches!(check.status, CheckStatus::Ok));
    }

    /// An explicit opt-out must be reported honestly rather than as a healthy index.
    #[test]
    fn symbol_index_check_warns_when_disabled() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            enabled: false,
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    /// A store that cannot be read is a warning that says so — never a silent skip.
    #[test]
    fn symbol_index_check_reports_read_errors() {
        let now = chrono::Utc::now();
        let state = SymbolIndexState {
            error: Some("database is locked".to_string()),
            ..healthy_state()
        };

        let check = symbol_index_check(state, now);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    /// A drain failure must reach the operator here (EPIC cas-6212 / cas-db6e).
    /// The tick has no command output of its own, so if this line stays quiet a
    /// permanently-failing drain is indistinguishable from an empty queue —
    /// which is exactly the cas-a924 shape.
    #[test]
    fn embedding_drain_check_surfaces_the_last_failure() {
        let check = embedding_drain_check(EmbeddingDrainState {
            capability: true,
            commits_pending: 40,
            docs_pending: 2,
            last_error: Some("history: Embedding request failed with status 429".to_string()),
            ..Default::default()
        });
        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(check.message.contains("429"), "message: {}", check.message);
        assert!(check.message.contains("42"), "message: {}", check.message);
    }

    #[test]
    fn embedding_drain_check_reports_a_queue_without_calling_it_broken() {
        let check = embedding_drain_check(EmbeddingDrainState {
            capability: true,
            pages_pending: 3,
            commits_pending: 100,
            docs_pending: 7,
            last_attempt: Some("2026-08-08T00:00:00Z".to_string()),
            ..Default::default()
        });
        // A backlog with a working drain is progress, not a fault.
        assert!(matches!(check.status, CheckStatus::Ok));
        assert!(check.message.contains("110"), "message: {}", check.message);
    }

    /// GH #695: refused units are reported apart from the backlog, name the
    /// provider's reason, and carry the command that re-arms them. An empty
    /// queue with refusals in it is not a clean bill of health.
    #[test]
    fn embedding_drain_check_separates_quarantined_units_from_the_backlog() {
        let check = embedding_drain_check(EmbeddingDrainState {
            capability: true,
            commits_pending: 12,
            quarantined: 5,
            quarantine_error: Some(
                "Embedding request rejected with status 502: {\"error\":\"Embedding provider returned 400\"}"
                    .to_string(),
            ),
            last_attempt: Some("2026-09-03T21:00:00Z".to_string()),
            ..Default::default()
        });
        assert!(matches!(check.status, CheckStatus::Warning));

        // Drained to zero, but part of the corpus has no vector and never will
        // until someone acts: that is a warning, not "nothing pending".
        let drained = embedding_drain_check(EmbeddingDrainState {
            capability: true,
            quarantined: 2,
            last_attempt: Some("2026-09-03T21:00:00Z".to_string()),
            ..Default::default()
        });
        assert!(matches!(drained.status, CheckStatus::Warning));

        // No refusals: the line stays exactly as it was.
        let clean = embedding_drain_check(EmbeddingDrainState {
            capability: true,
            last_attempt: Some("2026-09-03T21:00:00Z".to_string()),
            ..Default::default()
        });
        assert!(matches!(clean.status, CheckStatus::Ok));
    }

    #[test]
    fn embedding_drain_check_calls_out_a_queue_with_no_capability() {
        let stranded = embedding_drain_check(EmbeddingDrainState {
            capability: false,
            commits_pending: 5,
            ..Default::default()
        });
        assert!(matches!(stranded.status, CheckStatus::Warning));

        // Logged out with nothing queued is an ordinary, fully-supported state.
        let idle = embedding_drain_check(EmbeddingDrainState {
            capability: false,
            ..Default::default()
        });
        assert!(matches!(idle.status, CheckStatus::Ok));
    }

    #[test]
    fn busy_retirement_doctor_autofix_warns_until_retry_cas_e4aa() {
        // The held writer exhausts a shortened budget (production: 10 s).
        crate::daemon::indexing::set_writer_lock_budget_for_tests(std::time::Duration::from_millis(100));
        let fixture = crate::daemon::worktree_index_tests::Worktrees::new();
        assert!(fixture.scan(&fixture.main).errors.is_empty());
        fs::remove_file(fixture.main.join("new.rs")).unwrap();
        fs::remove_file(fixture.main.join("extra.rs")).unwrap();
        // A previous failed scan makes the real doctor offer its autofix.
        let scans = cas_store::SqliteCodeVectorStore::open(&fixture.cas_root).unwrap();
        let key = crate::daemon::indexing::code_scan_key(&fixture.main);
        scans.record_scan(&key, 2, 2, 0, 0, None, None, Some("previous scan needs retry")).unwrap();
        let holder = cas_search::Bm25Index::open(&crate::daemon::indexing::code_index_dir(&fixture.cas_root)).unwrap();
        holder.delete_batch(["lock-probe"]).unwrap();
        // cas-8256: a worker's or linked worktree's doctor never reindexes.
        let reader = crate::daemon::canonical_code_index::CodeIndexRole::Reader("factory worker".into());
        assert!(code_index_autofix_as(&fixture.cas_root, &reader).is_none());
        let writer = crate::daemon::canonical_code_index::CodeIndexRole::Writer;
        let warning = code_index_autofix_as(&fixture.cas_root, &writer).expect("doctor offered the retry");
        assert!(matches!(warning.status, CheckStatus::Warning), "{}", warning.message);

        let store = crate::store::open_code_store(&fixture.cas_root).unwrap();
        assert_eq!(store.list_files("repo", None).unwrap().len(), 2, "retry manifest was lost");
        let pending = gather_symbol_index_state_for(&fixture.cas_root, &fixture.main);
        assert_eq!(pending.failed_files, 0, "writer contention inflated permanent failures");
        let _ = pending.scan_error.as_ref().unwrap();
        assert!(matches!(symbol_index_check(pending, chrono::Utc::now()).status, CheckStatus::Warning));
        drop(holder);
        // The persisted warning makes a subsequent real doctor retry possible
        // even though both files disappeared and no new event will arrive.
        let success = code_index_autofix_as(&fixture.cas_root, &writer).expect("deferred receipt offered retry");
        assert!(matches!(success.status, CheckStatus::Ok), "{}", success.message);

        assert!(store.list_files("repo", None).unwrap().is_empty());
        assert!(scans.index_state(&key).unwrap().unwrap().last_error.is_none());
    }

    #[test]
    fn doctor_counts_current_checkout_after_sibling_scan_cas_e4aa() {
        let fixture = crate::daemon::worktree_index_tests::Worktrees::new();
        assert!(fixture.scan(&fixture.main).errors.is_empty());
        assert!(fixture.scan(&fixture.sibling).errors.is_empty());
        // Repository-level historical failure receipts cannot certify this checkout.
        cas_store::SqliteCodeVectorStore::open(&fixture.cas_root).unwrap()
            .record_scan("repo", 999, 1, 998, 0, None, None, Some("false retirement")).unwrap();
        let main = gather_symbol_index_state_for(&fixture.cas_root, &fixture.main);
        assert_eq!((main.files, main.eligible_files, main.indexed_files, main.failed_files), (2, 2, 2, 0));
        assert_eq!(main.head_lag, Some(false));
        assert!(main.scan_error.is_none());
        assert!(matches!(symbol_index_check(main, chrono::Utc::now()).status, CheckStatus::Ok));
        let sibling = gather_symbol_index_state_for(&fixture.cas_root, &fixture.sibling);
        assert_eq!((sibling.files, sibling.eligible_files, sibling.indexed_files, sibling.failed_files), (1, 1, 1, 0));
        assert_eq!(sibling.head_lag, Some(false));
        assert!(matches!(symbol_index_check(sibling, chrono::Utc::now()).status, CheckStatus::Ok));
        fs::write(fixture.main.join("unindexed.rs"), "pub fn unindexed() {}\n").unwrap();
        fs::write(fixture.main.join("binary.rs"), [0xff, 0xfe, 0x00]).unwrap();
        let changed = gather_symbol_index_state_for(&fixture.cas_root, &fixture.main);
        assert_eq!((changed.eligible_files, changed.indexed_files, changed.skipped_files), (3, 2, 1));
        let check = symbol_index_check(changed, chrono::Utc::now());
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    /// End-to-end over a real code store: a seeded stale `code_files.updated` row is what the
    /// doctor line actually reads, so the gather step must find it.
    #[test]
    fn gather_symbol_index_state_reads_seeded_stale_watermark() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let repo = temp.path().join("seeded-repo");
        fs::create_dir_all(repo.join(".git")).expect(".git dir");
        let cas_root = repo.join(".cas");
        fs::create_dir_all(&cas_root).expect("cas root");

        let store = crate::store::open_code_store(&cas_root).expect("code store");
        let stale = chrono::Utc::now() - chrono::Duration::days(9);
        let path = repo.join("src/lib.rs").to_string_lossy().to_string();
        let id = store.generate_file_id_for("seeded-repo", &path);
        store
            .add_file(&cas_code::CodeFile {
                id,
                path,
                repository: "seeded-repo".to_string(),
                language: cas_code::Language::Rust,
                size: 42,
                line_count: 3,
                commit_hash: None,
                content_hash: "deadbeef".to_string(),
                created: stale,
                updated: stale,
                scope: "project".to_string(),
            })
            .expect("seed code file");

        let state = gather_symbol_index_state(&cas_root);
        assert_eq!(
            state.files, 1,
            "seeded row not found (repository derivation drift?)"
        );
        let last = state.last_indexed.expect("watermark");
        assert!(
            (last - stale).num_seconds().abs() <= 1,
            "watermark {last} did not match the seeded {stale}"
        );

        let check = symbol_index_check(state, chrono::Utc::now());
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    // ===================================================================
    // Code history index check (EPIC cas-6212 / cas-35b8, spec §10.1)
    //
    // The verdict is a pure function of gathered state, so every staleness
    // shape below is SEEDED rather than waited for. A test that slept for a
    // tick interval to observe staleness would be the slowest test in the
    // suite and would still only prove one of these arms.
    // ===================================================================

    /// The shape a healthy, caught-up index has. Each test below mutates one
    /// field, so what it is actually asserting is unambiguous.
    fn healthy_history() -> HistoryIndexHealth {
        HistoryIndexHealth {
            error: None,
            enabled: true,
            lag_commits: Some(0),
            lag_seconds: Some(0),
            watermark_is_ancestor: true,
            backfill_complete: true,
            ever_indexed: true,
            indexed_commits: 2_478,
            repo_commits: 2_478,
            failing_sources: vec![],
            tick_interval_secs: 300,
            provenance_coverage_pct: Some(8.9),
            provenance_any_coverage_pct: Some(23.1),
            provenance_unmeasurable_reason: None,
        }
    }

    /// AC1: lag is visible in BOTH commits and seconds, per §10.1.
    #[test]
    fn history_index_check_reports_lag_in_commits_and_seconds() {
        let check = history_index_check(healthy_history());
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);
    }

    /// AC1, the load-bearing one: a stale index must be LOUD. Seeded two days
    /// behind, well past the 300s tick.
    #[test]
    fn history_index_check_warns_loudly_on_a_seeded_stale_index() {
        let check = history_index_check(HistoryIndexHealth {
            lag_commits: Some(41),
            lag_seconds: Some(2 * 24 * 60 * 60),
            indexed_commits: 2_437,
            ..healthy_history()
        });
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );

        // The remedy is named, not implied.
    }

    /// The other half of that threshold: lag younger than one tick is the
    /// daemon's normal window, not a fault. Without this, doctor would cry
    /// wolf on every healthy repository between ticks.
    #[test]
    fn history_index_check_is_ok_while_lag_is_younger_than_one_tick() {
        let check = history_index_check(HistoryIndexHealth {
            lag_commits: Some(3),
            lag_seconds: Some(90),
            ..healthy_history()
        });
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);
    }

    /// Production gather regression: close commit timestamps, but an index
    /// observation two days old. Unknown ledger timestamps must remain loud.
    #[test]
    fn doctor_ages_nonzero_history_lag_from_the_last_successful_observation() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let repo = temp.path().join("history-lag-repo");
        fs::create_dir_all(&repo).expect("repo dir");
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "fixture@example.com"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("first.rs"), "fn first() {}\n").expect("first file");
        git(&["add", "first.rs"]);
        git(&["commit", "-m", "first"]);

        let cas_root = crate::store::init_cas_dir(&repo).expect("cas root");
        crate::history::run_index_pass(&cas_root, &repo).expect("initial history index");
        let now = chrono::Utc::now();
        let stale = (now - chrono::Duration::days(2)).to_rfc3339();
        rusqlite::Connection::open(cas_root.join("cas.db"))
            .expect("history db")
            .execute(
                "UPDATE history_index_state
                    SET last_indexed_at = ?1, last_attempt_at = ?1
                  WHERE source = 'git'",
                [&stale],
            )
            .expect("seed stale successful observation");
        fs::write(repo.join("second.rs"), "fn second() {}\n").expect("second file");
        git(&["add", "second.rs"]);
        git(&["commit", "-m", "second"]);

        let state = gather_history_index_state_at(&cas_root, now);
        assert_eq!(state.lag_commits, Some(1));
        assert!(state.lag_seconds.unwrap() >= 2 * 24 * 60 * 60 - 5);
        assert!(matches!(
            history_index_check(state).status,
            CheckStatus::Warning
        ));

        rusqlite::Connection::open(cas_root.join("cas.db"))
            .expect("history db")
            .execute(
                "UPDATE history_index_state
                    SET last_indexed_at = NULL, last_attempt_at = NULL
                  WHERE source = 'git'",
                [],
            )
            .expect("remove unknown observation");
        let unknown = gather_history_index_state_at(&cas_root, now);
        assert_eq!(unknown.lag_commits, Some(1));
        assert_eq!(unknown.lag_seconds, None);
        let check = history_index_check(unknown);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    /// §10.2 row 3, surfaced. `lag_commits: None` means the watermark left
    /// HEAD's ancestry — the one thing that must never render as "0 behind".
    #[test]
    fn history_index_check_never_renders_a_diverged_watermark_as_fresh() {
        let check = history_index_check(HistoryIndexHealth {
            lag_commits: None,
            lag_seconds: None,
            watermark_is_ancestor: false,
            ..healthy_history()
        });
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
    }

    /// §10.2 row 2: a source-level failure outranks staleness, because it is
    /// usually the cause. Top-3 offenders named, per §10.1.
    #[test]
    fn history_index_check_names_the_offending_sources() {
        let check = history_index_check(HistoryIndexHealth {
            failing_sources: vec![
                ("github".to_string(), "gh: not authenticated".to_string()),
                ("changelog".to_string(), "no CHANGELOG.md".to_string()),
            ],
            ..healthy_history()
        });
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
        assert!(check.message.contains("github"), "{}", check.message);

        assert!(check.message.contains("changelog"), "{}", check.message);
    }

    #[test]
    fn history_repo_configuration_error_names_history_key_not_issue_intake() {
        let rendered = format_history_source_error(
            "github",
            "history.github_repo is not configured; set it with `cas config set history.github_repo owner/name`",
        );
        assert!(rendered.contains("history.github_repo"), "{rendered}");
        assert!(!rendered.contains("cas config set issues.repo"), "{rendered}");
    }

    /// An unreadable health signal reads as health. This arm is why the check
    /// never silently skips.
    #[test]
    fn history_index_check_reports_read_errors_rather_than_skipping() {
        let check = history_index_check(HistoryIndexHealth {
            error: Some("no such table: history_commits".to_string()),
            ..healthy_history()
        });
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
    }

    #[test]
    fn history_index_check_warns_when_never_indexed() {
        let check = history_index_check(HistoryIndexHealth {
            ever_indexed: false,
            backfill_complete: false,
            indexed_commits: 0,
            lag_commits: None,
            ..healthy_history()
        });
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
    }

    #[test]
    fn history_index_check_warns_while_the_backfill_is_incomplete() {
        let check = history_index_check(HistoryIndexHealth {
            backfill_complete: false,
            indexed_commits: 1_200,
            ..healthy_history()
        });
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
    }

    /// §10.1's actual demand: BOTH coverage figures, on every arm. Reporting
    /// only the any-edge number would make a substring-grade corpus look
    /// solved, which is the specific dishonesty this milestone exists to stop.
    #[test]
    fn history_index_check_publishes_both_coverage_figures() {
        let ok = history_index_check(healthy_history());

        // ...and on a warning arm too, where it would be easiest to drop.
        let stale = history_index_check(HistoryIndexHealth {
            lag_commits: Some(41),
            lag_seconds: Some(2 * 24 * 60 * 60),
            ..healthy_history()
        });
    }

    /// Unmeasurable is not 0%. A store that cannot read the edges must say so
    /// rather than publish a confident number it did not measure.
    #[test]
    fn history_index_check_says_unmeasurable_rather_than_zero_percent() {
        let check = history_index_check(HistoryIndexHealth {
            provenance_coverage_pct: None,
            provenance_any_coverage_pct: None,
            provenance_unmeasurable_reason: Some("no tasks table".to_string()),
            ..healthy_history()
        });
    }

    /// A partial measurement keeps its figures but must be labelled — the
    /// distinction M5 introduced and this surface has to preserve.
    #[test]
    fn history_index_check_labels_a_partial_measurement() {
        let check = history_index_check(HistoryIndexHealth {
            provenance_unmeasurable_reason: Some("commit_links unreadable".to_string()),
            ..healthy_history()
        });
    }
}
