//! What each worker is doing: its transcript, turns, usage limits and process, and
//! what its death leaves behind.

pub mod context_usage;
pub mod harness_observation;
pub mod opencode_liveness;
pub mod orphan_recovery;
pub mod transcript_evidence;
pub mod transcripts;
pub mod usage_limits;
pub mod worker_git;
pub mod worker_liveness;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
