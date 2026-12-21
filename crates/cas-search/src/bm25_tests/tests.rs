use crate::bm25::*;
use std::collections::HashMap;

/// Test document implementing SearchDocument
struct TestDoc {
    id: String,
    content: String,
    doc_type: String,
    tags: Vec<String>,
    title: Option<String>,
}

impl TestDoc {
    fn new(id: &str, content: &str) -> Self {
        Self {
            id: id.to_string(),
            content: content.to_string(),
            doc_type: "test".to_string(),
            tags: Vec::new(),
            title: None,
        }
    }

    fn with_type(mut self, doc_type: &str) -> Self {
        self.doc_type = doc_type.to_string();
        self
    }

    fn with_title(mut self, title: &str) -> Self {
        self.title = Some(title.to_string());
        self
    }
}

impl SearchDocument for TestDoc {
    fn doc_id(&self) -> &str {
        &self.id
    }

    fn doc_content(&self) -> &str {
        &self.content
    }

    fn doc_type(&self) -> &str {
        &self.doc_type
    }

    fn doc_tags(&self) -> Vec<&str> {
        self.tags.iter().map(|s| s.as_str()).collect()
    }

    fn doc_metadata(&self) -> HashMap<String, String> {
        HashMap::new()
    }

    fn doc_title(&self) -> Option<&str> {
        self.title.as_deref()
    }
}

#[test]
fn unknown_field_like_tokens_are_literal_search_terms() {
    let index = Bm25Index::in_memory().unwrap();
    let doc = TestDoc::new(
        "001",
        "test colon handling 12:49 https://example.invalid/path foo::bar",
    );
    index.index(&doc).unwrap();

    for query in [
        "test colon handling 12:49",
        "https://example.invalid/path",
        "foo::bar",
    ] {
        let results = index
            .search(query, 10)
            .unwrap_or_else(|error| panic!("{query:?} must be searchable literal text: {error}"));
        assert!(
            results.iter().any(|(id, _)| id == "001"),
            "expected literal query {query:?} to match the indexed document"
        );
    }
}

#[test]
fn registered_field_queries_remain_strict() {
    let index = Bm25Index::in_memory().unwrap();
    let doc = TestDoc::new("001", "a searchable document").with_type("entry");
    index.index(&doc).unwrap();

    let results = index.search("doc_type:entry", 10).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "001");

    assert!(
        index.search("doc_type:", 10).is_err(),
        "registered fields must retain Tantivy's strict syntax validation"
    );
}

#[test]
fn interleaved_code_batches_leave_no_unlisted_files_and_keep_readers_searchable() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("index/code");
    let long_lived = Bm25Index::open(&dir).unwrap();
    let reader = Bm25Index::open(&dir).unwrap();
    reader.index(&TestDoc::new("anchor", "permanent")).unwrap();
    assert!(reader.exists("anchor").unwrap());

    // A daemon and short-lived commands share the directory. Rendezvous with
    // a real reader on every round, including the per-file retirement sweep.
    std::thread::scope(|scope| {
        let (start, reads) = std::sync::mpsc::sync_channel(0);
        scope.spawn(move || {
            for () in reads {
                assert_eq!(reader.search("permanent", 1).unwrap()[0].0, "anchor");
            }
        });
        for i in 0..16 {
            start.send(()).unwrap();
            let command = Bm25Index::open(&dir).unwrap();
            command
                .index(&TestDoc::new(&format!("old-{i}"), "obsolete"))
                .unwrap();
            long_lived
                .index(&TestDoc::new(&format!("keep-{i}"), "survivor"))
                .unwrap();
        }
        for i in 0..16 {
            start.send(()).unwrap();
            Bm25Index::open(&dir)
                .unwrap()
                .delete_batch([format!("old-{i}").as_str()])
                .unwrap();
        }
    });

    let replacement = TestDoc::new("replacement", "survivor");
    assert_eq!(
        long_lived
            .update_batch([&replacement as &dyn SearchDocument], ["keep-0"])
            .unwrap(),
        (1, 1)
    );
    let disk = Index::open_in_dir(&dir).unwrap();
    let live = disk.searchable_segment_ids().unwrap();
    assert!(live.len() < 17, "one segment per surviving document");
    let managed = disk.directory().list_managed_files();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if let Some((id, _)) = name.split_once('.')
            && id.len() == 32
        {
            assert!(
                managed.contains(Path::new(&name)) || live.iter().any(|s| s.uuid_string() == id),
                "{name} is absent from both .managed.json and meta.json"
            );
        }
    }
    let reopened = Bm25Index::open(&dir).unwrap();
    assert!(reopened.exists("replacement").unwrap());
    assert!(!reopened.exists("keep-0").unwrap());
    assert_eq!(reopened.num_docs().unwrap(), 17);
    assert_eq!(reopened.search("survivor", 20).unwrap().len(), 16);
    assert!(reopened.search("obsolete", 20).unwrap().is_empty());
    assert!(reopened.exists("anchor").unwrap());
}

#[test]
fn code_cleanup_respects_locks_and_protects_live_and_pending_files() {
    use std::fs;
    use std::time::{Duration, SystemTime};
    use tantivy::Directory;
    use tantivy::directory::META_LOCK;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let index = Bm25Index::open(dir).unwrap();
    index.index(&TestDoc::new("live", "needle")).unwrap();
    let raw = Index::open_in_dir(dir).unwrap();
    let live = raw.directory().list_managed_files();
    let mut writer: tantivy::IndexWriter = raw.writer(15_000_000).unwrap();
    writer
        .add_document(tantivy::doc!(index.id_field => "pending"))
        .unwrap();
    let prepared = writer.prepare_commit().unwrap();
    let mut managed = raw.directory().list_managed_files();
    let is_store = |name: &&PathBuf| name.extension().is_some_and(|ext| ext == "store");
    let active = live.iter().find(is_store).unwrap();
    let pending = dir.join(managed.difference(&live).find(is_store).unwrap());

    // Even an old file must survive a failed attempt to acquire either lock.
    let abandoned = dir.join("0123456789abcdef0123456789abcdef.store");
    let recent = dir.join("fedcba9876543210fedcba9876543210.store");
    fs::write(&abandoned, b"abandoned").unwrap();
    fs::write(&recent, b"merge in progress").unwrap();
    let old = SystemTime::now() - Duration::from_secs(7200);
    let age = |path: &Path| {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap()
    };
    age(&abandoned);
    assert!(index.remove("live").is_err());
    assert!(index.rebuild_atomic([]).is_err());
    assert!(abandoned.exists());
    drop(prepared);
    writer.wait_merging_threads().unwrap();

    // Simulate an older writer losing a live file from its managed list.
    // Each store is now protected by just one of the two manifests.
    age(&dir.join(active));
    age(&pending);
    assert!(managed.remove(active));
    fs::write(
        dir.join(".managed.json"),
        serde_json::to_vec(&managed).unwrap(),
    )
    .unwrap();
    let lock = raw.directory().acquire_lock(&META_LOCK).unwrap();
    drop(index.writer().unwrap());
    assert!(abandoned.exists());
    drop(lock);

    // Observe writer startup before Tantivy's own commit-time collection.
    drop(index.writer().unwrap());
    assert!(!abandoned.exists());
    assert!(recent.exists());
    assert!(pending.exists());
    let reopened = Bm25Index::open(dir).unwrap();
    assert_eq!(reopened.search("needle", 1).unwrap()[0].0, "live");
    assert!(!reopened.exists("pending").unwrap());
}

#[cfg(unix)]
#[test]
fn rebuild_through_symlink_preserves_unrelated_files() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("storage/search");
    let link = temp.path().join("project/.cas/index/code");
    fs::create_dir_all(&target).unwrap();
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let index = Bm25Index::open(&link).unwrap();
    index.index(&TestDoc::new("old", "obsolete")).unwrap();

    let sentinels = [
        target.with_extension("tmp"),
        target.with_extension("bak"),
        target,
    ]
    .map(|dir| {
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sentinel");
        fs::write(&path, b"keep").unwrap();
        path
    });
    assert_eq!(index.rebuild_atomic([]).unwrap(), 0);
    for path in sentinels {
        assert_eq!(fs::read(path).unwrap(), b"keep");
    }
    assert!(link.is_symlink());
    assert_eq!(Bm25Index::open(&link).unwrap().num_docs().unwrap(), 0);
}

#[test]
fn test_rebuild_atomic_disk() {
    use std::fs;

    let temp_dir = tempfile::tempdir().unwrap();
    let index_path = temp_dir.path().join("bm25_index");

    let index = Bm25Index::open(&index_path).unwrap();

    // Index initial docs
    let docs1: Vec<TestDoc> = (0..5)
        .map(|i| TestDoc::new(&format!("doc-{i}"), &format!("Old content {i}")))
        .collect();
    let refs1: Vec<&dyn SearchDocument> = docs1.iter().map(|d| d as &dyn SearchDocument).collect();
    index.index_batch(refs1).unwrap();

    // Rebuild with new docs
    let docs2: Vec<TestDoc> = (0..10)
        .map(|i| TestDoc::new(&format!("new-{i}"), &format!("New content {i}")))
        .collect();

    // Force the final manifest replacement to fail after the writer opens.
    // Undo only the injected obstruction, leaving all segment files untouched.
    let meta = index_path.join("meta.json");
    let saved = temp_dir.path().join("previous-manifest");
    let blocked = std::iter::once_with(|| {
        assert_eq!(Bm25Index::open(&index_path).unwrap().num_docs().unwrap(), 5);
        fs::rename(&meta, &saved).unwrap();
        fs::create_dir(&meta).unwrap();
        &docs2[0] as &dyn SearchDocument
    });
    assert!(index.rebuild_atomic(blocked).is_err());
    fs::remove_dir(&meta).unwrap();
    fs::rename(&saved, &meta).unwrap();
    let previous = Bm25Index::open(&index_path).unwrap();
    assert_eq!(previous.num_docs().unwrap(), 5);
    assert!(previous.exists("doc-0").unwrap());
    assert!(!previous.exists("new-0").unwrap());

    // A retry on the original handle must publish the complete replacement.
    let refs2: Vec<&dyn SearchDocument> = docs2.iter().map(|d| d as &dyn SearchDocument).collect();
    let count = index.rebuild_atomic(refs2).unwrap();

    assert_eq!(count, 10);

    // Reopen index to verify persistence
    drop(index);
    let index = Bm25Index::open(&index_path).unwrap();

    assert_eq!(index.num_docs().unwrap(), 10);
    assert!(!index.exists("doc-0").unwrap());
    assert!(index.exists("new-0").unwrap());
}

#[test]
fn test_title_search() {
    let index = Bm25Index::in_memory().unwrap();

    let doc1 = TestDoc::new("001", "Body content only").with_title("Important Title");
    let doc2 = TestDoc::new("002", "Another body").with_title("Different");

    index.index(&doc1).unwrap();
    index.index(&doc2).unwrap();

    // Search by title
    let results = index.search("Important", 10).unwrap();
    assert!(!results.is_empty());
    assert_eq!(results[0].0, "001");
}

// =========================================================================
// Async tests (require `parallel` feature)
// =========================================================================

#[cfg(feature = "parallel")]
mod async_tests {
    use crate::bm25::tests::TestDoc;
    use crate::bm25::{AsyncBm25Index, Bm25Index};
    use crate::traits::{AsyncTextIndex, SearchDocument, TextIndex};

    #[tokio::test]
    async fn test_async_index_and_search() {
        let index = Bm25Index::in_memory().unwrap();
        let async_index = AsyncBm25Index::new(index);

        let doc1 = TestDoc::new("001", "Rust is a systems programming language");
        let doc2 = TestDoc::new("002", "Python is great for data science");
        let doc3 = TestDoc::new("003", "JavaScript runs in browsers");

        async_index.index_async(&doc1).await.unwrap();
        async_index.index_async(&doc2).await.unwrap();
        async_index.index_async(&doc3).await.unwrap();

        let results = async_index.search_async("programming", 10).await.unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].0, "001");
    }

    #[tokio::test]
    async fn test_async_concurrent_searches() {
        let index = Bm25Index::in_memory().unwrap();

        // Index documents synchronously first
        let docs: Vec<TestDoc> = (0..100)
            .map(|i| TestDoc::new(&format!("doc-{}", i), &format!("Document about rust {}", i)))
            .collect();
        let doc_refs: Vec<&dyn SearchDocument> =
            docs.iter().map(|d| d as &dyn SearchDocument).collect();
        index.index_batch(doc_refs).unwrap();

        let async_index = AsyncBm25Index::new(index);

        // Run concurrent searches
        let idx1 = async_index.clone();
        let idx2 = async_index.clone();
        let idx3 = async_index.clone();

        let (r1, r2, r3) = tokio::join!(
            idx1.search_async("rust", 10),
            idx2.search_async("document", 10),
            idx3.search_async("about", 10)
        );

        assert!(!r1.unwrap().is_empty());
        assert!(!r2.unwrap().is_empty());
        assert!(!r3.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_async_search_with_type_filter() {
        let index = Bm25Index::in_memory().unwrap();

        let doc1 = TestDoc::new("001", "Rust programming").with_type("entry");
        let doc2 = TestDoc::new("002", "Python programming").with_type("task");

        index.index(&doc1).unwrap();
        index.index(&doc2).unwrap();

        let async_index = AsyncBm25Index::new(index);

        let results = async_index
            .search_with_type_async("programming", "entry", 10)
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "001");
    }

    #[tokio::test]
    async fn test_async_remove() {
        let index = Bm25Index::in_memory().unwrap();
        let doc = TestDoc::new("001", "Content to remove");
        index.index(&doc).unwrap();

        let async_index = AsyncBm25Index::new(index);

        // Verify it exists
        let results = async_index.search_async("remove", 10).await.unwrap();
        assert_eq!(results.len(), 1);

        // Remove it
        async_index.remove_async("001").await.unwrap();

        // Verify it's gone
        let results = async_index.search_async("remove", 10).await.unwrap();
        assert!(results.is_empty());
    }
}
