//! One-shot provenance envelopes for PTY-delivered factory turns.
//!
//! Harness hook JSON carries only the submitted prompt. The factory delivery
//! authority persists a short-lived envelope *before* it injects the exact
//! payload. Hook dispatch atomically consumes that envelope, keeping sender
//! authority out of rendered prompt text. Only the `cas` application's PTY
//! delivery writes envelopes (`cas-cli/src/ops/delivery_provenance.rs`);
//! this crate reads them.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use cas_core::hooks::types::{MachinePromptOrigin, MachinePromptProvenance};

/// The directory and record `cas-cli/src/ops/delivery_provenance.rs` writes.
const ENVELOPE_DIR: &str = "hook-delivery-provenance";

#[derive(Deserialize)]
struct PendingEnvelope {
    nonce: Uuid,
    recipient: String,
    payload: String,
    provenance: MachinePromptProvenance,
    expires_at: DateTime<Utc>,
}

fn envelope_dir(cas_root: &Path) -> PathBuf {
    cas_root.join(ENVELOPE_DIR)
}

/// Classify a delivery source without looking at the delivered display text.
pub fn origin_for_source(source: &str) -> MachinePromptOrigin {
    if source.eq_ignore_ascii_case("director") {
        MachinePromptOrigin::DirectorGenerated
    } else if source.starts_with("lifecycle-wake:") {
        MachinePromptOrigin::LifecycleRelay
    } else {
        MachinePromptOrigin::AgentAuthored
    }
}

/// Consume exactly one envelope for `payload`, if the delivery authority made
/// it. `remove_file` is the compare-and-consume step: concurrent or repeated
/// hook calls cannot both receive the same provenance.
pub fn consume(
    cas_root: &Path,
    recipient: &str,
    payload: &str,
) -> Option<MachinePromptProvenance> {
    let directory = envelope_dir(cas_root);
    let entries = fs::read_dir(&directory).ok()?;
    let now = Utc::now();
    let mut candidates = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).open(&path) else {
            continue;
        };
        let Ok(envelope) = serde_json::from_reader::<_, PendingEnvelope>(file) else {
            let _ = fs::remove_file(path);
            continue;
        };
        let written_name = directory.join(format!("{}.json", envelope.nonce));
        if envelope.expires_at <= now || path != written_name {
            let _ = fs::remove_file(path);
            continue;
        }
        if envelope.recipient == recipient && envelope.payload == payload {
            candidates.push((path, envelope));
        }
    }

    // Filename UUID order is immaterial. Every duplicate payload has an
    // independent one-shot envelope; consume one and leave the next delivery
    // for its own hook turn.
    for (path, envelope) in candidates {
        if fs::remove_file(path).is_ok() {
            return Some(envelope.provenance);
        }
    }
    None
}
