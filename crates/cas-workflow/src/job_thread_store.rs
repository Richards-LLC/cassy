//! Store handles the daemon's job threads keep open between jobs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

thread_local! {
    /// Stores a job thread has opened, by kind and `.cas` directory.
    static JOB_THREAD_STORES: std::cell::RefCell<HashMap<(&'static str, PathBuf), Box<dyn std::any::Any>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// A store opened, and its schema `init()` run, once per job thread and then
/// reused by every later job on that thread (review round 1, M4). Write-lane
/// jobs all run on the StoreWorker thread, so the daemon keeps one handle per
/// store there.
pub fn job_thread_store<T: ?Sized + 'static>(
    kind: &'static str,
    cas_dir: &Path,
    open: impl FnOnce(&Path) -> anyhow::Result<Arc<T>>,
) -> anyhow::Result<Arc<T>> {
    let key = (kind, cas_dir.to_path_buf());
    if let Some(store) = JOB_THREAD_STORES.with(|stores| {
        stores
            .borrow()
            .get(&key)
            .and_then(|store| store.downcast_ref::<Arc<T>>())
            .cloned()
    }) {
        return Ok(store);
    }
    let store = open(cas_dir)?;
    JOB_THREAD_STORES.with(|stores| {
        stores
            .borrow_mut()
            .insert(key, Box::new(Arc::clone(&store)) as Box<dyn std::any::Any>)
    });
    Ok(store)
}

/// Drop this thread's handles for `cas_dir`, so the next job reopens them.
pub fn forget_job_thread_stores(cas_dir: &Path) {
    JOB_THREAD_STORES.with(|stores| stores.borrow_mut().retain(|(_, dir), _| dir != cas_dir));
}

pub fn job_thread_prompt_queue(
    cas_dir: &Path,
) -> anyhow::Result<Arc<dyn cas_store::PromptQueueStore>> {
    job_thread_store("prompt_queue", cas_dir, |dir| {
        Ok(crate::store::open_prompt_queue_store(dir)?)
    })
}
