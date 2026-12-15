//! Register machine prompt provenance before the harness submits a PTY turn.

use cas_mux::SupervisorCli;

use super::frame_pty_payload;

/// Prepare the exact machine turn for PTY injection.
///
/// This is the single delivery authority for the raw harness path. Every
/// regular, urgent, interrupt, director, and lifecycle PTY injection passes
/// here, so hook capture may trust an absent envelope to mean an operator
/// supplied the turn. The sidecar is keyed to the final bytes the harness will
/// submit, never to the rendered provenance line inside those bytes.
pub(crate) fn prepare_pty_machine_delivery(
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
pub(crate) fn register_pty_machine_payload(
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
            if let Err(error) = crate::hooks::delivery_provenance::register(
                &cas_dir,
                &recipient,
                &payload,
                crate::hooks::delivery_provenance::origin_for_source(&source),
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
