use super::protocol::ProtocolCapability;
use cas_factory_ops::coordination::binding_intake::{IntakeScope, IntakeState, PauseRecord};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseRequest {
    pub operation_id: Uuid,
    pub nonce: Uuid,
    pub canonical_cas_dir: PathBuf,
    pub factory_session: String,
    pub scope: IntakeScope,
    pub expected_generation: u64,
}

/// Positive identity evidence, unlike the intentionally tolerant liveness test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeIdentity {
    pub canonical_cas_dir: PathBuf,
    pub factory_session: String,
    pub pid: u32,
    pub pid_starttime: u64,
    pub build: String,
}

impl RuntimeIdentity {
    pub fn validate(&self) -> Result<(), String> {
        if self.factory_session.is_empty()
            || self.pid == 0
            || self.pid_starttime == 0
            || self.build.len() < 7
            || !self.build.bytes().all(|b| b.is_ascii_hexdigit())
            || self.canonical_cas_dir.canonicalize().ok().as_ref() != Some(&self.canonical_cas_dir)
            || cas_runtime::process_liveness::read_pid_starttime(self.pid) != Some(self.pid_starttime)
        {
            return Err("unknown or stale runtime identity; update/restart must be coordinated before reconciliation".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrainAcknowledgement {
    pub nonce: Uuid,
    pub pause: PauseRecord,
    pub runtime: RuntimeIdentity,
}
impl DrainAcknowledgement {
    /// The caller supplies identity from independently resolved local session
    /// metadata, never the responding peer's own assertion or PATH version.
    pub fn verify(
        &self,
        request: &PauseRequest,
        expected: &RuntimeIdentity,
        capabilities: &[ProtocolCapability],
    ) -> Result<(), String> {
        if !capabilities.contains(&ProtocolCapability::BindingIntakeControlV1) {
            return Err("runtime lacks binding_intake_control_v1; reconciliation refused".into());
        }
        expected.validate()?;
        if &self.runtime != expected
            || self.nonce != request.nonce
            || request.nonce.is_nil()
            || self.pause.operation_id != request.operation_id
            || self.pause.scope != request.scope
            || self.pause.generation
                != request
                    .expected_generation
                    .checked_add(1)
                    .ok_or("generation overflow")?
            || self.runtime.canonical_cas_dir != request.canonical_cas_dir
            || self.runtime.factory_session != request.factory_session
        {
            return Err("intake drain acknowledgement identity/scope/generation mismatch".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntakeReply {
    pub nonce: Uuid,
    pub state: Option<IntakeState>,
    pub acknowledgement: Option<DrainAcknowledgement>,
    pub error: Option<String>,
}
impl IntakeReply {
    pub fn refused(nonce: Uuid, error: impl Into<String>) -> Self {
        Self {
            nonce,
            state: None,
            acknowledgement: None,
            error: Some(error.into()),
        }
    }
}
