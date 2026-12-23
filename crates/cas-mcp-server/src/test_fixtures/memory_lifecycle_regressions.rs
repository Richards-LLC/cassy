//! Fixtures shared by `mcp_tests::memory_lifecycle_regressions` and `cas-cli/src/mcp_app_tests/memory_lifecycle_regressions.rs`.

use std::sync::Arc;
use tempfile::TempDir;
use crate::CasService;
use crate::cloud::SyncQueue;
use crate::config::Config;
use crate::CasCore;
use crate::store::{MarkdownStore, SqliteStore, Store, SyncingEntryStore};

pub fn service(markdown: bool) -> (TempDir, CasService, Arc<dyn Store>, Arc<SyncQueue>) {
    let dir = TempDir::new().unwrap();
    let inner: Arc<dyn Store> = if markdown {
        Arc::new(MarkdownStore::open(dir.path()).unwrap())
    } else {
        Arc::new(SqliteStore::open(dir.path()).unwrap())
    };
    inner.init().unwrap();
    let queue = Arc::new(SyncQueue::open(dir.path()).unwrap());
    queue.init().unwrap();
    let store: Arc<dyn Store> = Arc::new(SyncingEntryStore::new(inner, queue.clone()));
    let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    assert!(core.cached_store.set(store.clone()).is_ok());
    assert!(core.cached_config.set(Config::default()).is_ok());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (dir, service, store, queue)
}

pub fn policy_operator_message(root: &std::path::Path, words: &str) -> i64 {
    let queue = crate::store::open_prompt_queue_store(&root.join(".cas")).unwrap();
    let stamp = cas_store::OperatorStamp {
        operator: "Operator".into(),
        device_id: "device-fixture".into(),
        device_label: "Phone".into(),
        scopes: Vec::new(),
        verified: true,
    };
    let cas_store::EnqueueOutcome::Created(id) = queue
        .enqueue_operator_message(
            "commander:Operator@Phone",
            "supervisor",
            words,
            None,
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
    else {
        panic!("expected a new operator message")
    };
    id
}

pub fn policy_service() -> (TempDir, CasService) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    assert!(core.cached_config.set(Config::default()).is_ok());
    core.open_rule_store().unwrap().init().unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (dir, service)
}
