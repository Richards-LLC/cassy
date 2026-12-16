//! Register PTY-delivered factory turns for the recipient's prompt hook.
//!
//! The factory's PTY delivery calls [`register`] just before it injects the
//! exact payload, and `cas_hooks::delivery_provenance::consume` takes the
//! envelope in the recipient's prompt hook. The writer stays private to this
//! application, so no other package can mint a machine envelope for an
//! undelivered payload.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use cas_core::hooks::types::{MachinePromptOrigin, MachinePromptProvenance};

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
pub(crate) fn register(
    cas_root: &Path,
    recipient: &str,
    payload: &str,
    origin: MachinePromptOrigin,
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
            origin,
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

#[cfg(test)]
mod tests {
    use super::*;
    use cas_hooks::delivery_provenance::consume;

    #[test]
    fn duplicate_payloads_are_consumed_one_at_a_time() {
        let root = tempfile::tempdir().unwrap();
        register(
            root.path(),
            "worker-a",
            "same payload",
            MachinePromptOrigin::AgentAuthored,
            Some(41),
        )
        .unwrap();
        register(
            root.path(),
            "worker-a",
            "same payload",
            MachinePromptOrigin::LifecycleRelay,
            Some(42),
        )
        .unwrap();

        assert!(
            consume(root.path(), "worker-b", "same payload").is_none(),
            "a pending relay for another worker cannot suppress this worker's operator text"
        );
        let first = consume(root.path(), "worker-a", "same payload").unwrap();
        let second = consume(root.path(), "worker-a", "same payload").unwrap();
        assert_ne!(first.notification_id, second.notification_id);
        assert!(consume(root.path(), "worker-a", "same payload").is_none());
    }

    #[test]
    fn a_record_not_named_for_its_nonce_is_not_consumed() {
        let root = tempfile::tempdir().unwrap();
        for origin in [
            MachinePromptOrigin::DirectorGenerated,
            MachinePromptOrigin::LifecycleRelay,
        ] {
            register(root.path(), "worker-a", "payload", origin, None).unwrap();
        }
        let directory = root.path().join(ENVELOPE_DIR);
        let mut written = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path());
        let (renamed, stripped) = (written.next().unwrap(), written.next().unwrap());
        fs::rename(&renamed, directory.join(format!("{}.json", Uuid::new_v4()))).unwrap();
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&stripped).unwrap()).unwrap();
        record.as_object_mut().unwrap().remove("nonce");
        fs::write(&stripped, record.to_string()).unwrap();

        assert!(consume(root.path(), "worker-a", "payload").is_none());
    }
}
