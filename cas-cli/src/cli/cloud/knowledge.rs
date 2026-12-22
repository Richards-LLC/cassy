//! Cloud sync and local status for distilled project knowledge.

use std::path::Path;

use crate::cli::Cli;
use crate::cloud::{CloudConfig, SyncQueue};

pub(super) const LAST_KNOWLEDGE_PUSH_PROJECT_KEY: &str = "last_knowledge_push_project_id";

/// Local distilled-knowledge counts for `cas cloud status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KnowledgeCounts {
    pub pages: usize,
    pub pending_embedding: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct KnowledgeSyncSummary {
    pub(super) pushed: usize,
    pub(super) pulled: usize,
    pub(super) embedded: usize,
    /// cas-2c75: another round held the knowledge lock; nothing ran.
    pub(super) knowledge_deferred: bool,
    /// Another round held the quality lock (or the knowledge lock it rides in).
    pub(super) quality_deferred: bool,
    /// Problems the pull had with single pages or deletions, by name.
    pub(super) errors: Vec<String>,
}

/// Count local knowledge pages, or `None` when this project has no knowledge
/// store yet. Never an error path: a status command must not fail because a
/// repo has not been distilled.
pub(crate) fn local_knowledge_counts(cas_root: &Path) -> Option<KnowledgeCounts> {
    use cas_store::{KnowledgeStore, SqliteKnowledgeStore};

    let store = SqliteKnowledgeStore::open(cas_root).ok()?;
    let pages = store.list_pages().ok()?;
    if pages.is_empty() {
        return None;
    }
    let pending_embedding = pages.iter().filter(|p| p.pending_embedding).count();
    Some(KnowledgeCounts {
        pages: pages.len(),
        pending_embedding,
    })
}

/// Push, pull and embed distilled knowledge as part of `cas cloud sync`.
///
/// Entirely optional: without cloud auth this returns immediately, having made
/// no network call and created no vector storage. Failures are reported and
/// swallowed — knowledge distribution is an enhancement, and it must never
/// take down a sync that already moved entries and tasks.
// gate-audit[input]: Non-factory knowledge distribution warning/status, not a refusal of factory work.
// gate-audit[emit_output]: selector Prints optional knowledge-sync progress; no factory admission changes.
pub(super) fn sync_project_knowledge_with_output(
    cli: &Cli,
    cas_root: &Path,
    emit_output: bool,
) -> anyhow::Result<KnowledgeSyncSummary> {
    use crate::cloud::embeddings::{
        DEFAULT_EMBED_BATCH, KnowledgeEmbedder, KnowledgeVectorCache, embed_pending_pages,
    };
    use crate::cloud::{CloudSyncer, CloudSyncerConfig, resolve_canonical_id_for_sync};
    use cas_store::{KnowledgeStore, SqliteKnowledgeStore};
    use std::sync::Arc;

    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    if !config.is_logged_in() {
        return Ok(KnowledgeSyncSummary::default());
    }

    let Some(_lease) = crate::cloud::sync_lease::SyncLease::try_acquire_knowledge(cas_root)? else {
        // cas-2c75: the caller's summary says so; silence would read as
        // "nothing new". Quality events ride in this round, so they wait too.
        return Ok(KnowledgeSyncSummary { knowledge_deferred: true, quality_deferred: true, ..Default::default() });
    };

    let store = match SqliteKnowledgeStore::open(cas_root) {
        Ok(store) => store,
        Err(e) => {
            tracing::debug!(error = %e, "knowledge sync skipped: no knowledge store");
            return Ok(KnowledgeSyncSummary::default());
        }
    };

    let queue = Arc::new(SyncQueue::open(cas_root)?);
    queue.init()?;
    let project_id = resolve_canonical_id_for_sync(cas_root)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let syncer = CloudSyncer::new_for_project(
        queue,
        config.clone(),
        CloudSyncerConfig::default(),
        project_id,
        cas_root,
    );

    let pushed = match syncer.push_knowledge_pages(&store) {
        Ok(count) => count,
        Err(e) => {
            tracing::warn!(error = %e, "knowledge page push failed (non-fatal)");
            0
        }
    };
    let quality_deferred = match syncer.sync_quality_events(true) {
        Ok(summary) => {
            tracing::debug!(?summary, "quality events synced");
            summary.deferred
        }
        Err(e) => {
            tracing::warn!(error = %e, "quality events sync failed (non-fatal)");
            false
        }
    };
    let pulled = match syncer.pull_knowledge_pages(&store) {
        Ok(report) => {
            for (rel_path, message) in &report.errors {
                tracing::warn!(page = %rel_path, error = %message, "knowledge page pull error");
            }
            report
        }
        Err(e) => {
            tracing::warn!(error = %e, "knowledge page pull failed (non-fatal)");
            Default::default()
        }
    };

    // Embeddings: only when the capability is present. `from_config` returning
    // None is the first gate — no auth, no embedder, no vector cache on disk,
    // no cloud call. Whether the endpoint actually implements the capability is
    // discovered on first use and reported as `capability_absent`.
    let mut embedded = 0usize;
    // Everything the run could not cover, so the summary can say so out loud
    // instead of printing a cheerful "0 embedded" (cas-a924).
    let mut awaiting = store.count_pending_embedding().unwrap_or(0);
    let mut embed_requests = 0usize;
    let mut embed_problems: Vec<String> = Vec::new();
    let mut embed_capability_absent = false;

    if let Some(embedder) = KnowledgeEmbedder::from_config(&config) {
        match KnowledgeVectorCache::open(cas_root, embedder.meta()) {
            Ok(cache) => {
                match embed_pending_pages(&store, &embedder, &cache, DEFAULT_EMBED_BATCH) {
                    Ok(report) => {
                        embedded = report.embedded;
                        awaiting = report.pending_after;
                        embed_requests = report.requests;
                        embed_capability_absent = report.capability_absent;
                        if report.reindexed {
                            tracing::info!("embedding model changed: knowledge vectors re-indexed");
                        }
                        embed_problems.extend(report.request_errors.iter().cloned());
                        if report.rejected_zero > 0 {
                            embed_problems.push(format!(
                                "{} page(s) got an unusable zero vector",
                                report.rejected_zero
                            ));
                        }
                        if report.rejected_dims > 0 {
                            embed_problems.push(format!(
                                "{} page(s) got the wrong vector dimension",
                                report.rejected_dims
                            ));
                        }
                        for (id, message) in &report.errors {
                            embed_problems.push(format!("{id}: {message}"));
                        }
                    }
                    Err(e) => embed_problems.push(e.to_string()),
                }
            }
            Err(e) => embed_problems.push(format!("could not open knowledge vector cache: {e}")),
        }
    } else if awaiting > 0 {
        embed_problems.push("no cloud embedding capability configured (not logged in)".to_string());
    }

    if emit_output && cli.json {
        println!(
            "{}",
            serde_json::json!({
                "knowledge": {
                    "pushed": pushed,
                    "pulled": pulled.applied,
                    "locked_preserved": pulled.locked_preserved,
                    "tombstones_applied": pulled.tombstones_applied,
                    "tombstones_locked_preserved": pulled.tombstones_locked_preserved,
                    "tombstoned_pages_refused": pulled.tombstoned_pages_refused,
                    "refused_foreign": pulled.refused_foreign,
                    "refused_foreign_ids": pulled.refused_foreign_ids,
                    "starvation_warning": pulled.starvation_warning,
                    "embedded": embedded,
                    "embed_requests": embed_requests,
                    "awaiting_embedding": awaiting,
                    "embedding_capability_absent": embed_capability_absent,
                    "embed_problems": embed_problems,
                }
            })
        );
    } else if emit_output {
        if pushed > 0 || pulled.applied > 0 || embedded > 0 {
            println!(
                "  Knowledge: {pushed} pushed, {} pulled, {embedded} embedded",
                pulled.applied
            );
        }
        // The failure mode with no error attached — say it out loud or it is
        // indistinguishable from a quiet, healthy project.
        if let Some(warning) = &pulled.starvation_warning {
            eprintln!("  Knowledge: POSSIBLE SYNC STARVATION — {warning}");
        }
        // A refusal is never a silent drop: it is a contamination attempt the
        // operator needs to see, named, with the ids involved.
        if pulled.refused_foreign > 0 {
            eprintln!(
                "  Knowledge: REFUSED {} foreign page(s) at ingest: {}",
                pulled.refused_foreign,
                pulled.refused_foreign_ids.join(", ")
            );
        }
        if pulled.tombstones_locked_preserved > 0 {
            eprintln!(
                "  Knowledge: preserved {} locked page(s) against incoming tombstone(s)",
                pulled.tombstones_locked_preserved
            );
        }
        if pulled.tombstoned_pages_refused > 0 {
            eprintln!(
                "  Knowledge: refused {} stale page record(s) after a tombstone",
                pulled.tombstoned_pages_refused
            );
        }
        // The loud half: never let a failed or partial embed pass as silence.
        if awaiting > 0 {
            println!("  Knowledge: {awaiting} page(s) still awaiting an embedding");
        }
        if embed_capability_absent {
            println!(
                "  Knowledge: this cloud endpoint does not provide embeddings — semantic search stays local-only"
            );
        }
        for problem in &embed_problems {
            eprintln!("  Knowledge: embedding problem: {problem}");
        }
    }

    Ok(KnowledgeSyncSummary {
        pushed,
        pulled: pulled.applied,
        embedded,
        knowledge_deferred: false,
        quality_deferred,
        errors: pulled.errors.iter().map(|(page, error)| format!("Knowledge page {page}: {error}")).collect(),
    })
}
