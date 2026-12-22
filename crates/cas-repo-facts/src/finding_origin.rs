//! How a follow-up from a review finding is marked.

pub const FINDING_LABEL: &str = "from-finding";

/// The durable record of why this follow-up cleared the threshold.
pub fn origin_note(origin: &str, repro: &str, affected: &str) -> String {
    format!("Finding origin: {origin}\nRepro: {}\nAffected: {}", repro.trim(), affected.trim())
}
