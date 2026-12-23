//! Contract adapter for PSC operator inbox v1 (cloud cas-8a96@5fd3f9a50).
//!
//! No HTTP implementation, scheduler, key custody, enrollment or plaintext
//! conversion is supplied here. Production admission must first persist a
//! verified audience and a stable encrypted envelope. Phase 2a unenrolled
//! snapshots cannot be passed to this API as account events.
//!
//! A separately owned transport performs PSC-PoP with dedicated relay keys,
//! freshly checks its grant/role, and binds the exact method, path and body
//! digest below. It must never forward a hub credential or hub DPoP proof.
//! The hub only appends; the browser reads the feed itself.

use std::{future::Future, pin::Pin, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::de::DeserializeOwned;
use serde_json::json;
use sha2::{Digest, Sha256};

pub mod assertion;
pub mod commands;
pub mod drain;
pub mod jws;
pub mod machine;
pub mod presence;
mod wire;
pub use wire::{AppendOutcome, AppendReceipt, AppendRow, Position, SealedEvent};

pub type Result<T> = std::result::Result<T, Failure>;
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Failure {
    #[error("operator inbox transport unavailable")]
    Unavailable,
    #[error("operator inbox request deadline exceeded")]
    Deadline,
    #[error("operator inbox contract refusal: {0}")]
    Protocol(&'static str),
    #[error("operator inbox HTTP refusal {status}: {code}")]
    Http { status: u16, code: String },
}

impl Failure {
    /// Unknown 4xx codes are terminal.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Unavailable | Self::Deadline)
            || matches!(
                self,
                Self::Http {
                    status: 429 | 500..=599,
                    ..
                }
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Machine,
    Device,
}

/// Deliberately no Debug: body bytes are ciphertext or private routing metadata.
/// No compression is allowed. The signer uses `body_digest` as PSC-PoP `bdg`.
pub struct Request {
    pub role: Role,
    pub path: String,
    pub body: Vec<u8>,
    pub body_digest: String,
    pub max_response_bytes: usize,
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait AuthenticatedTransport: Send + Sync {
    /// POST the request under a current grant of `request.role`; sign a fresh
    /// nonce with typ=psc-op-pop+jwt, htm, exact htp and bdg, gid/gen and
    /// cloud-only aud.
    /// This adapter bounds the whole future, including signing, fetch and body
    /// consumption.
    /// Cap body consumption at `max_response_bytes` before allocating a full
    /// response; dropping the future must cancel its request. Do not detach
    /// a background mutation that survives this request's cancellation.
    fn exchange(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Response>> + Send + '_>>;
}

async fn exchange<T: AuthenticatedTransport, R: DeserializeOwned>(
    transport: &T,
    path: String,
    body: Vec<u8>,
) -> Result<R> {
    if body.len() > 1_572_864 {
        return Err(Failure::Protocol("request size"));
    }
    let request = Request {
        role: Role::Machine,
        path,
        body_digest: URL_SAFE_NO_PAD.encode(Sha256::digest(&body)),
        max_response_bytes: MAX_RESPONSE,
        body,
    };
    let response = tokio::time::timeout(REQUEST_DEADLINE, transport.exchange(request))
        .await
        .map_err(|_| Failure::Deadline)??;
    if response.body.len() > MAX_RESPONSE {
        return Err(Failure::Protocol("response size"));
    }
    if response.status != 200 {
        return Err(http_failure(response));
    }
    serde_json::from_slice(&response.body).map_err(|_| Failure::Protocol("response shape"))
}

fn http_failure(response: Response) -> Failure {
    let value: serde_json::Value = serde_json::from_slice(&response.body).unwrap_or_default();
    // Never expose raw error_description/body, which may carry sensitive data.
    let code = value
        .get("error")
        .and_then(|v| v.as_str())
        .filter(|s| wire::error_code(s))
        .unwrap_or("unknown_error")
        .to_owned();
    Failure::Http {
        status: response.status,
        code,
    }
}

fn encode(value: impl serde::Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(&value).map_err(|_| Failure::Protocol("request serialization"))
}
fn generation(value: Position) -> Result<()> {
    if value.value() == 0 {
        return Err(Failure::Protocol("feed generation"));
    }
    Ok(())
}

/// Machine scope exposes append only.
pub struct MachineRelay<T> {
    transport: T,
}
impl<T: AuthenticatedTransport> MachineRelay<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    pub async fn append(
        &self,
        expected_generation: Position,
        events: &[SealedEvent],
    ) -> Result<AppendReceipt> {
        generation(expected_generation)?;
        if !(1..=100).contains(&events.len()) {
            return Err(Failure::Protocol("append count"));
        }
        let mut total = 0;
        let mut ids = std::collections::HashSet::new();
        for event in events {
            total += event.validate()?;
            if !ids.insert(&event.event_id) {
                return Err(Failure::Protocol("duplicate batch identity"));
            }
        }
        if total > 1_048_576 {
            return Err(Failure::Protocol("append bytes"));
        }
        let body = encode(json!({"wire_version":1,"events":events}))?;
        let receipt: AppendReceipt = exchange(
            &self.transport,
            "/api/operator/feed/events".into(),
            body,
        )
        .await?;
        if receipt.wire_version != 1
            || receipt.feed_generation != expected_generation
            || receipt.rows.len() != events.len()
        {
            return Err(Failure::Protocol("append receipt scope"));
        }
        for (row, event) in receipt.rows.iter().zip(events) {
            if row.event_id != event.event_id {
                return Err(Failure::Protocol("append receipt identity"));
            }
            match &row.outcome {
                AppendOutcome::Stored {
                    sequence,
                    digest,
                    key_epoch,
                    stored_at,
                    expires_at,
                }
                | AppendOutcome::Duplicate {
                    sequence,
                    digest,
                    key_epoch,
                    stored_at,
                    expires_at,
                } => {
                    if sequence.value() == 0
                        || digest != &event.digest
                        || key_epoch != &event.key_epoch
                        || stored_at.is_empty()
                        || expires_at.is_empty()
                    {
                        return Err(Failure::Protocol("append receipt binding"));
                    }
                }
                AppendOutcome::Expired {
                    sequence,
                    digest,
                    expired_at,
                } => {
                    if sequence.value() == 0 || digest != &event.digest || expired_at.is_empty() {
                        return Err(Failure::Protocol("expired receipt binding"));
                    }
                }
                AppendOutcome::Rejected { error, .. } if !wire::error_code(error) => {
                    return Err(Failure::Protocol("append rejection"));
                }
                AppendOutcome::Rejected { .. } => {}
            }
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests;
