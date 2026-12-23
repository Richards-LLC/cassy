//! Register machine prompt provenance before the harness submits a PTY turn.
//!
//! `cas_hooks::delivery_provenance::consume` takes the envelope in the
//! recipient's prompt hook. The writer is private to this module, so nothing
//! else can mint a machine envelope for an undelivered payload.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use cas_core::hooks::types::{MachinePromptOrigin, MachinePromptProvenance};
use cas_mux::SupervisorCli;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::frame_pty_payload;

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

/// The directory and record `cas_hooks::delivery_provenance::consume` reads.
const ENVELOPE_DIR: &str = "hook-delivery-provenance";
const ENVELOPE_TTL_SECONDS: i64 = 30;

#[derive(Serialize, Deserialize)]
struct PendingEnvelope {
    nonce: Uuid,
    recipient: String,
    payload: String,
    provenance: MachinePromptProvenance,
    expires_at: DateTime<Utc>,
}

/// Register one exact machine payload for its recipient at the sole PTY
/// delivery boundary.
///
/// A random nonce makes identical payloads independently consumable. A crashed
/// turn leaves at most a short-lived envelope, then expiry prevents a later
/// operator prompt with the same text from being classified as a relay.
fn write_envelope(
    cas_root: &Path,
    recipient: &str,
    payload: &str,
    source: &str,
    notification_id: Option<i64>,
) -> io::Result<()> {
    let now = Utc::now();
    let nonce = Uuid::new_v4();
    let generated_id = now.timestamp_nanos_opt().unwrap_or_default();
    let envelope = PendingEnvelope {
        nonce,
        recipient: recipient.to_string(),
        payload: payload.to_string(),
        provenance: MachinePromptProvenance {
            notification_id: notification_id.unwrap_or(generated_id),
            origin: origin_for_source(source),
            queued_at: now.to_rfc3339(),
            delivery: "first-delivery".to_string(),
        },
        expires_at: now + Duration::seconds(ENVELOPE_TTL_SECONDS),
    };

    let directory = cas_root.join(ENVELOPE_DIR);
    fs::create_dir_all(&directory)?;
    prune_expired(&directory, now);
    let temporary = directory.join(format!("{nonce}.tmp"));
    let path = directory.join(format!("{nonce}.json"));
    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        serde_json::to_writer(&mut file, &envelope).map_err(io::Error::other)?;
        file.write_all(b"\n")?;
        file.sync_data()?;
        fs::rename(&temporary, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    write_result
}

fn prune_expired(directory: &Path, now: DateTime<Utc>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).open(&path) else {
            continue;
        };
        let remove = serde_json::from_reader::<_, PendingEnvelope>(file)
            .map(|envelope| envelope.expires_at <= now)
            .unwrap_or(true);
        if remove {
            let _ = fs::remove_file(path);
        }
    }
}

/// Prepare the exact machine turn for PTY injection.
///
/// This is the single delivery authority for the raw harness path. Every
/// regular, urgent, interrupt, director, and lifecycle PTY injection passes
/// here, so hook capture may trust an absent envelope to mean an operator
/// supplied the turn. The sidecar is keyed to the final bytes the harness will
/// submit, never to the rendered provenance line inside those bytes.
pub fn prepare_pty_machine_delivery(
    cas_dir: &std::path::Path,
    recipient: &str,
    harness: SupervisorCli,
    source: &str,
    text: &str,
    notification_id: Option<i64>,
) -> String {
    let payload = frame_pty_payload(harness, source, text);
    register_pty_machine_payload(cas_dir, recipient, &payload, source, notification_id);
    payload
}

/// Register raw machine input that must not receive sender framing, such as a
/// harness-native reset command. Kept beside [`prepare_pty_machine_delivery`]
/// so this cannot become a second provenance authority.
pub fn register_pty_machine_payload(
    cas_dir: &std::path::Path,
    recipient: &str,
    payload: &str,
    source: &str,
    notification_id: Option<i64>,
) {
    let register = {
        let (cas_dir, recipient, payload, source) = (
            cas_dir.to_path_buf(),
            recipient.to_string(),
            payload.to_string(),
            source.to_string(),
        );
        move || {
            if let Err(error) = write_envelope(
                &cas_dir,
                &recipient,
                &payload,
                &source,
                notification_id,
            ) {
                // Do not make the durable queue unavailable because its
                // supplemental hook metadata failed; retries will submit a
                // freshly registered turn.
                tracing::error!(%error, source = %source, "failed to register machine prompt provenance");
            }
        }
    };
    // cas-786a6 review M5: the envelope write (create_dir_all, prune,
    // sync_data, rename) never runs on a daemon lane. It goes to a writer
    // thread of its own, which takes milliseconds; the hook reads the
    // envelope only after the payload is typed and submitted (an urgent
    // inject's settle, or a normal inject's 150-500 ms submit delay). Off a
    // lane (the CLI, tests) it runs at once, as before.
    if cas_store::lane_guard::current_lane().is_some() {
        // Review round 2, L1: the recipient's next submit CR waits (in its
        // detached task, at most 2 s) until the envelope is written.
        let gate = cas_mux::submit_gate::SubmitGate::new();
        cas_mux::submit_gate::hold_next_submit(recipient, gate.clone());
        provenance_writer().submit(Box::new(move || {
            register();
            gate.open();
        }));
    } else {
        register();
    }
}

/// The daemon's provenance-envelope writer: one thread, in order.
struct ProvenanceWriter(std::sync::Mutex<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>>);

impl ProvenanceWriter {
    fn submit(&self, job: Box<dyn FnOnce() + Send>) {
        let sender = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Err(std::sync::mpsc::SendError(job)) = sender.send(job) {
            // The writer thread is gone; never lose the envelope.
            job();
        }
    }
}

fn provenance_writer() -> &'static ProvenanceWriter {
    static WRITER: std::sync::OnceLock<ProvenanceWriter> = std::sync::OnceLock::new();
    WRITER.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let _ = std::thread::Builder::new()
            .name("factory-provenance-writer".into())
            .spawn(move || {
                for job in receiver {
                    job();
                }
            });
        ProvenanceWriter(std::sync::Mutex::new(sender))
    })
}
