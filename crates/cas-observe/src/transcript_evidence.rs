//! How recently a worker's transcript was written.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// Window in which a Claude transcript mtime counts as "recent" — used to
/// distinguish a worker that is still writing tool results (alive or
/// wedged) from one whose transcript has gone cold (starved or dead).
///
/// cas-7e85: widened from the original 60s to 3 minutes. The original
/// 60s value (30s heartbeat threshold + ~45s upper end of a single `cargo
/// test` run on a saturated host, cas-0bf4) undercounted this repo's real
/// full-gate duration badly — `cargo test --workspace --no-fail-fast` here
/// routinely runs multiple minutes, and workers correctly backgrounding it
/// with a `sleep N; check` loop (the low-token pattern supervisors ask for)
/// go quiet on the transcript for the whole wait. That produced four
/// confirmed false WorkerStalled alerts in one session (BUG report
/// 2026-07-27), each recommending `cas factory kill` against a live,
/// correctly-behaving worker. `has_in_flight_tool_call` (below) is the
/// primary fix for the long-single-call case (it works regardless of
/// window size), but this widened value is a real, evidence-based
/// complementary margin for the general "checkpoint cadence exceeds a
/// tight window" case — not just a nicety. Still deliberately shorter than
/// [`CODEX_TRANSCRIPT_FRESH_WINDOW`]; see
/// `classify_codex_window_keeps_3min_transcript_fresh` for the pinned
/// ordering.
///
/// Grok is intentionally NOT touched by this widening — see
/// [`GROK_TRANSCRIPT_FRESH_WINDOW`].
pub const TRANSCRIPT_FRESH_WINDOW: Duration = Duration::from_secs(3 * 60);

/// Measure transcript mtime-age. `None` means the file doesn't exist or the
/// mtime could not be read — treated as "not fresh" by the classifier.
pub fn transcript_mtime_age(path: &Path) -> Option<Duration> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    SystemTime::now().duration_since(mtime).ok()
}

#[cfg(test)]
mod tests;
