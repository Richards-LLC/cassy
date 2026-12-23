//! `qa_walk_progress` tests that need nothing from the `cas` application.

use crate::tools::service::worker_liveness;
use crate::qa_walk_progress::*;
use chrono::{DateTime, Utc};
use std::path::Path;

/// A native transcript's liveness summary while its tool is still executing.
fn busy_summary(transcript: &Path, now: DateTime<Utc>) -> String {
    worker_liveness::observe(
        cas_mux::SupervisorCli::Codex,
        Some(transcript),
        worker_liveness::ProcessEvidence {
            alive: Some(true),
            cpu_busy: Some(true),
            detail: "native tool execution".into(),
        },
        now,
        300,
    )
    .summary("walk")
}

#[test]
fn qa_output_flat_while_native_execution_continues_then_record_clears_it() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("LEDGER.md");
    let now: DateTime<Utc> = "2026-11-06T12:08:00Z".parse().unwrap();
    std::fs::write(
        &ledger,
        "progress_at: 2026-11-06T12:00:00.000Z\ncells=1; PASS=0; FAIL=1\n",
    )
    .unwrap();
    let transcript = tmp.path().join("busy.jsonl");
    std::fs::write(
        &transcript,
        serde_json::json!({"timestamp": now, "type": "event_msg",
        "payload": {"type": "turn_started"}})
        .to_string(),
    )
    .unwrap();
    let busy = busy_summary(&transcript, now);
    assert_eq!(progress(&ledger, now).unwrap().1, 480);
    // Reformatting/replacing the file (fresh mtime) is not a result.
    std::fs::write(
        &ledger,
        "# reformatted\nprogress_at: 2026-11-06T12:00:00.000Z\ncells=1; PASS=0; FAIL=1\n",
    )
    .unwrap();
    assert_eq!(progress(&ledger, now).unwrap().1, 480);
    std::fs::write(
        &ledger,
        "progress_at: 2026-11-06T12:08:00.000Z\ncells=1; PASS=0; FAIL=1\n",
    )
    .unwrap();
    assert_eq!(progress(&ledger, now).unwrap().1, 0);
    assert!(busy.contains("liveness: executing"));
    for invalid in [
        "cells=1",
        "progress_at: unknown",
        "progress_at: 2026-11-06T12:09:00Z",
    ] {
        std::fs::write(&ledger, invalid).unwrap();
        assert!(progress(&ledger, now).is_none());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("escape")).unwrap();
        assert_eq!(
            ledgers(&tmp.path().canonicalize().unwrap()),
            vec![ledger.canonicalize().unwrap()]
        );
    }
}
