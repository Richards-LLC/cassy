//! Writer lifecycle for the on-disk code and unified indexes.
//!
//! Tantivy deletes a retired segment file only while its name is in
//! `.managed.json`, and each `Index` handle rewrites that list from the copy
//! it read when it was opened. Two habits therefore stranded files for good:
//!
//! * a handle opened long ago wrote after another process had listed its own
//!   files, and dropped those names from the list;
//! * a writer dropped straight after commit released the writer lock while
//!   its merge threads were still creating files. Their listing raced the
//!   next writer's, and the merge itself was discarded, so segments were
//!   never merged either.
//!
//! [`open`] takes every writer from a handle whose list matches the one on
//! disk under the writer lock, and [`SettledWriter`] keeps that lock until its
//! merges end.
//! Writer startup also removes abandoned segment files left by older binaries.

use std::collections::HashSet;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tantivy::directory::error::LockError;
use tantivy::directory::{Directory, Lock, META_LOCK};
use tantivy::{Index, IndexWriter, TantivyError};

const MANAGED_FILE: &str = ".managed.json";

/// Bounds the reopen loop in [`open`]. A retry needs another writer to finish
/// between this handle's open and its lock, so repeats mean real contention.
const MAX_OPEN_ATTEMPTS: usize = 3;

/// Suffixes Tantivy 0.25 gives a segment's files (`SegmentMeta::relative_path`),
/// besides the `<opstamp>.del` tombstone.
const SEGMENT_COMPONENTS: [&str; 7] = [
    "idx",
    "pos",
    "term",
    "store",
    "store.temp",
    "fast",
    "fieldnorm",
];

/// An unlisted segment file younger than this may still be a merge in flight
/// from a binary that predates [`SettledWriter`], so it is left alone.
const ABANDONED_AFTER: Duration = Duration::from_secs(60 * 60);

/// An `IndexWriter` that waits for its merge threads before it releases the
/// writer lock.
pub struct SettledWriter(Option<IndexWriter>);

impl From<IndexWriter> for SettledWriter {
    fn from(writer: IndexWriter) -> Self {
        Self(Some(writer))
    }
}

impl Deref for SettledWriter {
    type Target = IndexWriter;

    fn deref(&self) -> &IndexWriter {
        self.0.as_ref().expect("writer is present until drop")
    }
}

impl DerefMut for SettledWriter {
    fn deref_mut(&mut self) -> &mut IndexWriter {
        self.0.as_mut().expect("writer is present until drop")
    }
}

impl Drop for SettledWriter {
    fn drop(&mut self) {
        if let Some(writer) = self.0.take()
            && let Err(error) = writer.wait_merging_threads()
        {
            tracing::warn!(%error, "Tantivy merge threads did not finish cleanly");
        }
    }
}

/// Open a writer on `index_dir` whose handle lists every file on disk.
///
/// Reports the writer lock as busy when other writers kept changing the list
/// first, so the caller retries the write instead of writing from a stale copy.
pub fn open(index_dir: &Path, memory: usize) -> tantivy::Result<SettledWriter> {
    for _ in 0..MAX_OPEN_ATTEMPTS {
        let index = Index::open_in_dir(index_dir)?;
        let writer = SettledWriter::from(index.writer(memory)?);
        if lists_every_managed_file(&index, index_dir) {
            reclaim_abandoned_segment_files(&index, index_dir, ABANDONED_AFTER);
            return Ok(writer);
        }
    }
    Err(TantivyError::LockFailure(
        LockError::LockBusy,
        Some("the index file list changed on every attempt to open a writer".to_string()),
    ))
}

/// Whether `index` holds the list that is on disk. Call it with the writer
/// lock held: the handle read its copy before the lock, and a writer that
/// finished inside that gap left it stale.
fn lists_every_managed_file(index: &Index, index_dir: &Path) -> bool {
    let on_disk: Option<HashSet<PathBuf>> = match std::fs::read(index_dir.join(MANAGED_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        // Tantivy opens an index without the file as one that lists nothing.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(HashSet::new()),
        Err(_) => None,
    };
    on_disk.is_some_and(|on_disk| on_disk == index.directory().list_managed_files())
}

/// The segment id of a file Tantivy itself names: `<32 hex digits>.<component>`.
/// Anything else in the directory is not ours to judge.
fn segment_of_component_file(name: &str) -> Option<&str> {
    let (segment, component) = name.split_once('.')?;
    let is_tombstone = component.strip_suffix(".del").is_some_and(|opstamp| {
        !opstamp.is_empty() && opstamp.bytes().all(|byte| byte.is_ascii_digit())
    });
    (segment.len() == 32
        && segment
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && (is_tombstone || SEGMENT_COMPONENTS.contains(&component)))
    .then_some(segment)
}

/// Delete segment files that no handle will ever collect: named by neither
/// `meta.json` nor `.managed.json` and unmodified for `abandoned_after`.
///
/// The caller holds the writer lock on `index`, whose list matches the disk,
/// and has not written through it, so no cooperating writer has a segment in
/// flight. Listed files stay with Tantivy's own collector. Returns the number
/// of files removed.
fn reclaim_abandoned_segment_files(
    index: &Index,
    index_dir: &Path,
    abandoned_after: Duration,
) -> usize {
    let abandoned = {
        // Tantivy's collector takes this lock for the same reason: a reader in
        // another process holds it between listing segments and opening them.
        // Never wait for it; the next writer retries a skipped pass.
        let Ok(_meta_lock) = index.directory().acquire_lock(&Lock {
            filepath: META_LOCK.filepath.clone(),
            is_blocking: false,
        }) else {
            return 0;
        };
        abandoned_segment_files(index, index_dir, abandoned_after).unwrap_or_default()
    };
    let reclaimed = abandoned
        .iter()
        .filter(|path| std::fs::remove_file(path).is_ok())
        .count();
    if reclaimed > 0 {
        tracing::info!(
            reclaimed,
            index_dir = %index_dir.display(),
            "reclaimed abandoned Tantivy segment files"
        );
    }
    reclaimed
}

/// `None` when the index state cannot be read in full, so nothing is removed.
fn abandoned_segment_files(
    index: &Index,
    index_dir: &Path,
    abandoned_after: Duration,
) -> Option<Vec<PathBuf>> {
    let live: HashSet<String> = index
        .load_metas()
        .ok()?
        .segments
        .iter()
        .map(|segment| segment.id().uuid_string())
        .collect();
    let managed = index.directory().list_managed_files();
    let now = SystemTime::now();

    let mut abandoned = Vec::new();
    for entry in std::fs::read_dir(index_dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        // A live segment keeps every file that carries its id, whatever the
        // component.
        let Some(segment) = segment_of_component_file(name) else {
            continue;
        };
        if live.contains(segment) || managed.contains(Path::new(name)) {
            continue;
        }
        let metadata = entry.metadata().ok()?;
        if metadata.is_file()
            && now
                .duration_since(metadata.modified().ok()?)
                .is_ok_and(|age| age >= abandoned_after)
        {
            abandoned.push(entry.path());
        }
    }
    Some(abandoned)
}

#[cfg(test)]
mod tests {
    use tantivy::schema::{STORED, Schema, TEXT};
    use tantivy::{IndexReader, ReloadPolicy};

    use super::*;

    const STRANDED_SEGMENT: &str = "0123456789abcdef0123456789abcdef";

    fn plant(index_dir: &Path, name: &str) -> PathBuf {
        let path = index_dir.join(name);
        std::fs::write(&path, b"stranded segment bytes").expect("plant file");
        path
    }

    /// Every file on disk that carries a segment id, listed or not.
    fn segment_files(index_dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(index_dir)
            .expect("read index dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| {
                name.split_once('.')
                    .is_some_and(|(segment, _)| segment.len() == 32)
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_handle_opened_before_another_writers_commit_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let index_dir = temp.path();
        let mut schema = Schema::builder();
        let body = schema.add_text_field("body", TEXT);
        Index::create_in_dir(index_dir, schema.build()).expect("create index");
        let stale = Index::open_in_dir(index_dir).expect("handle opened early");
        {
            let mut writer = open(index_dir, 15_000_000).expect("other writer");
            writer.add_document(tantivy::doc!(body => "other")).unwrap();
            writer.commit().unwrap();
        }

        {
            let _writer_lock: IndexWriter = stale.writer(15_000_000).expect("writer lock");
            assert!(!lists_every_managed_file(&stale, index_dir));
        }
        let fresh = Index::open_in_dir(index_dir).expect("handle opened after");
        let _writer_lock: IndexWriter = fresh.writer(15_000_000).expect("writer lock");
        assert!(lists_every_managed_file(&fresh, index_dir));
    }

    #[test]
    fn reclaim_removes_only_unlisted_segment_files_past_the_grace_period() {
        let temp = tempfile::tempdir().expect("tempdir");
        let index_dir = temp.path();
        let mut schema = Schema::builder();
        let body = schema.add_text_field("body", TEXT | STORED);
        let index = Index::create_in_dir(index_dir, schema.build()).expect("create index");
        let mut writer: IndexWriter = index.writer(15_000_000).expect("writer");
        writer
            .add_document(tantivy::doc!(body => "live needle"))
            .expect("add live document");
        writer.commit().expect("commit live segment");
        // A prepared commit that is never published: on disk and listed in
        // `.managed.json`, but absent from `meta.json`.
        writer
            .add_document(tantivy::doc!(body => "pending needle"))
            .expect("add pending document");
        drop(writer.prepare_commit().expect("prepare pending segment"));
        drop(writer);
        let live_and_pending = segment_files(index_dir);
        // A watching reader reloads from its own thread under the lock reclaim
        // needs, so it could skip any pass below. This one reloads when told.
        let reader: IndexReader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .expect("reader opened before reclaim");

        let stranded = [
            plant(index_dir, &format!("{STRANDED_SEGMENT}.store")),
            plant(index_dir, &format!("{STRANDED_SEGMENT}.7.del")),
        ];
        // Not Tantivy's, even with a segment-shaped stem.
        let unrelated = [
            plant(index_dir, "notes.txt"),
            plant(index_dir, &format!("{STRANDED_SEGMENT}.backup")),
            plant(index_dir, &format!("{STRANDED_SEGMENT}.x.del")),
        ];
        let fresh = Index::open_in_dir(index_dir).expect("fresh handle");
        let _writer_lock: IndexWriter = fresh.writer(15_000_000).expect("writer lock");

        // Inside the grace period nothing unlisted is touched: it may be a
        // merge still being written by a binary without settled writers.
        let reclaimed = reclaim_abandoned_segment_files(&fresh, index_dir, ABANDONED_AFTER);
        assert_eq!(reclaimed, 0);
        assert!(stranded.iter().all(|path| path.exists()));

        // A reader opening its segments holds this lock. The pass is skipped
        // whole and left to the next writer.
        let opening_reader = index
            .directory()
            .acquire_lock(&META_LOCK)
            .expect("reader's lock");
        let reclaimed = reclaim_abandoned_segment_files(&fresh, index_dir, Duration::ZERO);
        assert_eq!(reclaimed, 0);
        assert!(stranded.iter().all(|path| path.exists()));
        drop(opening_reader);

        // With no grace at all, live and pending segments still survive.
        let reclaimed = reclaim_abandoned_segment_files(&fresh, index_dir, Duration::ZERO);
        assert_eq!(reclaimed, stranded.len());
        assert!(unrelated.iter().all(|path| path.exists()));
        assert!(
            live_and_pending
                .iter()
                .all(|name| index_dir.join(name).exists())
        );

        let query = tantivy::query::TermQuery::new(
            tantivy::Term::from_field_text(body, "needle"),
            tantivy::schema::IndexRecordOption::Basic,
        );
        reader.reload().expect("reload reader");
        let reopened = Index::open_in_dir(index_dir)
            .expect("reopen index")
            .reader()
            .expect("reopened reader");
        for searcher in [reader.searcher(), reopened.searcher()] {
            let found = searcher
                .search(&query, &tantivy::collector::Count)
                .expect("search live segment");
            assert_eq!(found, 1, "only the published document is searchable");
        }
    }
}
