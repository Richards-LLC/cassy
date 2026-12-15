//! The commit observed by a single mutation request.

use std::any::Any;
use std::future::Future;
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
pub struct Commit {
    pub description: String,
    pub notification_id: Option<i64>,
}

pub struct Receipt<T> {
    tool: String,
    action: String,
    task_id: Option<String>,
    pub commit: OnceLock<Commit>,
    pub details: T,
}

impl<T> Receipt<T> {
    pub fn new(tool: &str, action: &str, task_id: Option<&str>) -> Arc<Self>
    where
        T: Default,
    {
        Arc::new(Self {
            tool: tool.into(),
            action: action.into(),
            task_id: task_id.map(str::to_string),
            commit: OnceLock::new(),
            details: T::default(),
        })
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn action(&self) -> &str {
        &self.action
    }

    pub fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }
}

// Callers reach their typed details through the receipt.
impl<T> std::ops::Deref for Receipt<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.details
    }
}

// The store observes commits from one task-local regardless of which caller
// owns the receipt details. The caller can recover its typed receipt.
trait ScopedReceipt: Any + Send + Sync {
    fn record_task_commit(&self, id: &str);
}

impl<T: Send + Sync + 'static> ScopedReceipt for Receipt<T> {
    fn record_task_commit(&self, id: &str) {
        if self.tool == "task" && self.task_id().is_none_or(|expected| expected == id) {
            let _ = self.commit.set(Commit {
                description: format!("task `{id}` {} write committed; post-commit work may be incomplete; re-query before retrying", self.action),
                notification_id: None,
            });
        }
    }
}

tokio::task_local! { static CURRENT: Arc<dyn ScopedReceipt>; }

pub fn current<T: Send + Sync + 'static>() -> Option<Arc<Receipt<T>>> {
    let receipt: Arc<dyn Any + Send + Sync> = CURRENT.try_with(Arc::clone).ok()?;
    receipt.downcast().ok()
}

pub async fn scope<T: Send + Sync + 'static, F: Future>(
    receipt: Arc<Receipt<T>>,
    future: F,
) -> F::Output {
    CURRENT.scope(receipt, future).await
}

pub fn sync_scope<T: Send + Sync + 'static, R>(
    receipt: Arc<Receipt<T>>,
    work: impl FnOnce() -> R,
) -> R {
    CURRENT.sync_scope(receipt, work)
}

pub fn task_committed(id: &str) {
    let _ = CURRENT.try_with(|receipt| receipt.record_task_commit(id));
}
