//! `supervisor_close_handler` tests that need nothing from the `cas` application.

#[cfg(unix)]
use crate::test_fixtures::supervisor_close_handler::*;

#[tokio::test]
async fn supervisor_unmerged_receipt_cannot_skip_detached_assignee_cas_258f() {
    detached_assignee_close_cas_258f(true, false, false).await;
}

#[tokio::test]
async fn worker_self_close_still_validates_detached_checkout_cas_258f() {
    detached_assignee_close_cas_258f(false, true, true).await;
}

#[tokio::test]
async fn non_supervisor_close_cannot_skip_detached_assignee_cas_258f() {
    detached_assignee_close_cas_258f(false, false, true).await;
}
