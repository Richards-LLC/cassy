//! PSC operator-inbox wire v1. Unknown response keys are additive; outcomes
//! remain closed. Decimal strings never pass through floating-point JSON.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::{Failure, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position(u64);

impl Position {
    pub fn new(value: u64) -> Result<Self> {
        if value > 9_999_999_999_999_999_999 {
            return Err(Failure::Protocol("decimal range"));
        }
        Ok(Self(value))
    }

    pub fn value(self) -> u64 {
        self.0
    }
}

impl Serialize for Position {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for Position {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if raw.is_empty()
            || raw.len() > 19
            || !raw.bytes().all(|b| b.is_ascii_digit())
            || (raw.len() > 1 && raw.starts_with('0'))
        {
            return Err(serde::de::Error::custom("invalid decimal string"));
        }
        let value = raw.parse::<u64>().map_err(serde::de::Error::custom)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

pub(super) fn identity(value: &str) -> Result<()> {
    if !(22..=64).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(Failure::Protocol("opaque identity"));
    }
    Ok(())
}

/// The §4.2 decimal-string pattern `^(0|[1-9][0-9]{0,18})$`.
pub(super) fn decimal(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 19
        && value.bytes().all(|b| b.is_ascii_digit())
        && (value.len() == 1 || !value.starts_with('0'))
}

pub(super) fn route(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 200
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:@/-".contains(&b))
    {
        return Err(Failure::Protocol("routing identity"));
    }
    Ok(())
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

pub(super) fn error_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Input must come from a verified binding and an interoperable sealer, with
/// these exact ciphertext bytes durably frozen before upload. This type alone
/// is neither enrollment proof nor evidence that supplied bytes are encrypted.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SealedEvent {
    pub event_id: String,
    pub hub_id: String,
    pub project_id: String,
    pub session_id: String,
    pub key_epoch: Position,
    pub ciphertext: String,
    pub digest: String,
    pub attachment_ids: Vec<String>,
}

impl SealedEvent {
    pub(super) fn validate(&self) -> Result<usize> {
        identity(&self.event_id)?;
        for field in [&self.hub_id, &self.project_id, &self.session_id] {
            route(field)?;
        }
        if self.key_epoch.value() == 0 || self.attachment_ids.len() > 16 {
            return Err(Failure::Protocol("event metadata"));
        }
        let mut ids = std::collections::HashSet::new();
        for id in &self.attachment_ids {
            identity(id)?;
            if !ids.insert(id) {
                return Err(Failure::Protocol("duplicate attachment"));
            }
        }
        if self.ciphertext.len() > 87_382 {
            return Err(Failure::Protocol("ciphertext size"));
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(&self.ciphertext)
            .map_err(|_| Failure::Protocol("ciphertext encoding"))?;
        if bytes.is_empty()
            || bytes.len() > 65_536
            || URL_SAFE_NO_PAD.encode(&bytes) != self.ciphertext
        {
            return Err(Failure::Protocol("ciphertext size or encoding"));
        }
        if digest(&bytes) != self.digest {
            return Err(Failure::Protocol("ciphertext digest"));
        }
        Ok(bytes.len())
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AppendOutcome {
    Stored {
        sequence: Position,
        digest: String,
        key_epoch: Position,
        stored_at: String,
        expires_at: String,
    },
    Duplicate {
        sequence: Position,
        digest: String,
        key_epoch: Position,
        stored_at: String,
        expires_at: String,
    },
    Expired {
        sequence: Position,
        digest: String,
        expired_at: String,
    },
    Rejected {
        error: String,
        #[serde(default)]
        active_epoch: Option<Position>,
        #[serde(default)]
        policy_version: Option<Position>,
    },
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AppendRow {
    pub event_id: String,
    #[serde(flatten)]
    pub outcome: AppendOutcome,
}

#[derive(Debug, Deserialize)]
pub struct AppendReceipt {
    pub wire_version: u8,
    pub feed_generation: Position,
    pub rows: Vec<AppendRow>,
}
