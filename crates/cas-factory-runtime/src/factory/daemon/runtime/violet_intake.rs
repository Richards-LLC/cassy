//! Lifecycle-owned legacy drain. GUI control only queues a durable pause;
//! unfinished tick/sweep handles are never awaited on the GUI input path.
use super::violet_activity::{PollReport, SupervisorPresence, SweepRequest};
use crate::coordination::binding_intake::{IntakeJournal, PauseRecord};
pub use cas_delivery::factory_wire::violet_intake::{
    DrainAcknowledgement, IntakeReply, PauseRequest, RuntimeIdentity,
};
use std::path::Path;
use tokio::task::JoinHandle;
use uuid::Uuid;

pub type TickResult = (PollReport, Vec<SweepRequest>, Option<SupervisorPresence>);

pub trait CurrentRuntimeIdentity: Sized {
    fn current(cas_dir: &Path, factory_session: &str) -> Result<Self, String>;
}

impl CurrentRuntimeIdentity for RuntimeIdentity {
    fn current(cas_dir: &Path, factory_session: &str) -> Result<Self, String> {
        let pid = std::process::id();
        let identity = Self {
            canonical_cas_dir: cas_dir.canonicalize().map_err(|e| e.to_string())?,
            factory_session: factory_session.into(),
            pid,
            pid_starttime: cas_runtime::process_liveness::read_pid_starttime(pid)
                .ok_or("runtime process start identity unavailable")?,
            build: crate::factory::session::build_hash().into(),
        };
        identity.validate()?;
        Ok(identity)
    }
}

struct PendingPause {
    client_id: usize,
    nonce: Uuid,
    pause: PauseRecord,
    runtime: RuntimeIdentity,
}

#[derive(Default)]
pub struct IntakeController {
    pub tick: Option<JoinHandle<TickResult>>,
    /// Includes the nested blocking apply. Never replace/drop an unreaped task.
    pub sweep: Option<JoinHandle<Result<(), String>>>,
    pending: Vec<PendingPause>,
    failure: Option<String>,
}
impl IntakeController {
    pub fn pause(
        &mut self,
        client_id: usize,
        request: PauseRequest,
        runtime: RuntimeIdentity,
    ) -> Result<(), String> {
        if self.pending.len() >= 64 {
            return Err("too many pending intake controls; reread status".into());
        }
        runtime.validate()?;
        if request.nonce.is_nil()
            || request.factory_session != runtime.factory_session
            || request.canonical_cas_dir != runtime.canonical_cas_dir
        {
            return Err("pause request targets another runtime/root/session".into());
        }
        // Publication precedes draining/control completion. Disconnect/drop does
        // not roll it back. No method here resumes or clears a pause.
        let pause = IntakeJournal::new(&runtime.canonical_cas_dir).pause(
            request.scope,
            request.operation_id,
            request.expected_generation,
        )?;
        self.pending.push(PendingPause {
            client_id,
            nonce: request.nonce,
            pause,
            runtime,
        });
        Ok(())
    }
    /// A failed tick/sweep refuses only the pauses waiting on it. With none
    /// pending it proves nothing about a later pause, so it is not latched.
    pub fn failed(&mut self, error: impl Into<String>) {
        if !self.pending.is_empty() {
            self.failure = Some(error.into());
        }
    }
    pub async fn reap_sweep(&mut self) {
        if self.sweep.as_ref().is_some_and(JoinHandle::is_finished) {
            match self.sweep.take().expect("finished sweep").await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => self.failed(error),
                Err(error) => self.failed(format!("legacy sweep/apply did not finish: {error}")),
            }
        }
    }
    /// Called only by the lifecycle after it has consumed completed tick output.
    /// Returning no reply while busy keeps GUI traffic and the main loop live.
    pub fn replies(&mut self) -> Vec<(usize, IntakeReply)> {
        // Both owned handles must have been consumed, including nested apply.
        if self.tick.is_some() || self.sweep.is_some() {
            return Vec::new();
        }
        // Reported once, to the pauses it affected; the next pause starts clean.
        let failure = self.failure.take();
        self.pending
            .drain(..)
            .map(|pending| {
                let result = (|| {
                    if let Some(error) = &failure {
                        return Err(error.clone());
                    }
                    pending.runtime.validate()?;
                    let state = IntakeJournal::new(&pending.runtime.canonical_cas_dir).read()?;
                    if !state.pauses.contains(&pending.pause) {
                        return Err("durable pause changed before drain".into());
                    }
                    Ok(state)
                })();
                let reply = match result {
                    Ok(state) => IntakeReply {
                        nonce: pending.nonce,
                        state: Some(state),
                        acknowledgement: Some(DrainAcknowledgement {
                            nonce: pending.nonce,
                            pause: pending.pause,
                            runtime: pending.runtime,
                        }),
                        error: None,
                    },
                    Err(error) => IntakeReply::refused(pending.nonce, error),
                };
                (pending.client_id, reply)
            })
            .collect()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::super::lifecycle::lifecycle_test_hooks;
    use super::*;
    use crate::coordination::binding_intake::IntakeScope;
    use crate::factory::{ClientMessage, DaemonMessage};
    use futures_util::{SinkExt, StreamExt};
}
