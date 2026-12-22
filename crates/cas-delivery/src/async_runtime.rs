//! Async runtime utilities for Cassy.

use std::future::Future;

/// Build a future on the heap so awaiting it costs the caller a pointer.
///
/// An unoptimized `async fn` reserves poll-frame space for every child future it
/// constructs, on every branch, whether or not that branch runs. That includes
/// `Box::pin(child()).await`, whose temporary lives in the caller. Constructing
/// the child inside this function's frame instead returns that space before the
/// child is ever polled. Use it where nested awaits threaten a worker's 2 MiB
/// stack; `supervisor_merge_through_close_stays_under_stack_budget_cas_6a57`
/// measures the deepest such path.
pub fn heap_future<F: Future>(build: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(build())
}

/// Test-only stack depth probes (cas-5dc9e). `mark(label)` records the
/// deepest stack address reached at `label`; a test subtracts two labels
/// marked on the same thread to measure the frames between them.
#[cfg(any(test, feature = "test-support"))]
pub mod stack_probe {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    static DEEPEST: Mutex<BTreeMap<&'static str, usize>> = Mutex::new(BTreeMap::new());

    /// The address of a local in a frame below the caller's whole frame.
    #[inline(never)]
    pub fn address() -> usize {
        let marker = 0u8;
        std::hint::black_box(&marker) as *const u8 as usize
    }

    pub fn mark(label: &'static str) {
        let address = address();
        let mut deepest = DEEPEST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = deepest.entry(label).or_insert(address);
        *entry = (*entry).min(address);
    }

    pub fn take(label: &'static str) -> Option<usize> {
        DEEPEST.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(label)
    }
}
