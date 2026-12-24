//! Task lease type definitions for multi-agent coordination
//!
//! Leases provide exclusive access to tasks with automatic expiration.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

use crate::error::TypeError;

/// Status of a task lease
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LeaseStatus {
    /// Lease is active and valid
    #[default]
    Active,
    /// Lease has expired (not renewed in time)
    Expired,
    /// Lease was explicitly released by the agent
    Released,
    /// Lease was revoked (e.g., agent died)
    Revoked,
}

impl fmt::Display for LeaseStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeaseStatus::Active => write!(f, "active"),
            LeaseStatus::Expired => write!(f, "expired"),
            LeaseStatus::Released => write!(f, "released"),
            LeaseStatus::Revoked => write!(f, "revoked"),
        }
    }
}

impl FromStr for LeaseStatus {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "active" => Ok(LeaseStatus::Active),
            "expired" => Ok(LeaseStatus::Expired),
            "released" => Ok(LeaseStatus::Released),
            "revoked" => Ok(LeaseStatus::Revoked),
            _ => Err(TypeError::Parse(format!("invalid lease status: {s}"))),
        }
    }
}

/// A lease on a task that grants exclusive access to an agent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskLease {
    /// Task ID this lease is for
    pub task_id: String,

    /// Agent ID that holds the lease
    pub agent_id: String,

    /// Current status of the lease
    pub status: LeaseStatus,

    /// When the lease was acquired
    pub acquired_at: DateTime<Utc>,

    /// When the lease expires (must be renewed before this time)
    pub expires_at: DateTime<Utc>,

    /// When the lease was last renewed
    pub renewed_at: DateTime<Utc>,

    /// Number of times this lease has been renewed
    #[serde(default)]
    pub renewal_count: u32,

    /// Epoch number for stale detection - incremented each time lease changes hands
    /// Used to detect and reject operations based on stale state
    #[serde(default)]
    pub epoch: u64,

    /// Optional reason for claiming the task
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_reason: Option<String>,
}

impl TaskLease {
    /// Create a new lease for a task
    pub fn new(task_id: String, agent_id: String, duration_secs: i64) -> Self {
        let now = Utc::now();
        Self {
            task_id,
            agent_id,
            status: LeaseStatus::Active,
            acquired_at: now,
            expires_at: now + Duration::seconds(duration_secs),
            renewed_at: now,
            renewal_count: 0,
            epoch: 1, // Start at epoch 1 for new leases
            claim_reason: None,
        }
    }

    /// Create a new lease with incremented epoch (for reclaiming after expiry)
    pub fn new_with_epoch(
        task_id: String,
        agent_id: String,
        duration_secs: i64,
        previous_epoch: u64,
    ) -> Self {
        let mut lease = Self::new(task_id, agent_id, duration_secs);
        lease.epoch = previous_epoch + 1;
        lease
    }

    /// Create a new lease with a claim reason
    pub fn with_reason(
        task_id: String,
        agent_id: String,
        duration_secs: i64,
        reason: String,
    ) -> Self {
        let mut lease = Self::new(task_id, agent_id, duration_secs);
        lease.claim_reason = Some(reason);
        lease
    }

    /// Check if the lease is active and unexpired at `now`.
    pub fn is_valid_at(&self, now: DateTime<Utc>) -> bool {
        self.status == LeaseStatus::Active && now < self.expires_at
    }

    /// Check if the lease is currently valid
    pub fn is_valid(&self) -> bool {
        self.is_valid_at(Utc::now())
    }

    /// Check if the lease has expired
    pub fn is_expired(&self) -> bool {
        self.status == LeaseStatus::Expired || Utc::now() >= self.expires_at
    }

    /// Renew the lease with a new duration without shortening an already-longer
    /// active lease when `duration_secs > 0`.
    pub fn renew(&mut self, duration_secs: i64) {
        let now = Utc::now();
        let target_until = now + Duration::seconds(duration_secs);
        self.expires_at = if duration_secs > 0 && self.status == LeaseStatus::Active {
            self.expires_at.max(target_until)
        } else {
            target_until
        };
        self.renewed_at = now;
        self.renewal_count += 1;
        self.status = LeaseStatus::Active;
    }

    /// Release the lease (graceful release)
    pub fn release(&mut self) {
        self.status = LeaseStatus::Released;
    }

    /// Revoke the lease (forced revocation)
    pub fn revoke(&mut self) {
        self.status = LeaseStatus::Revoked;
    }

    /// Mark the lease as expired
    pub fn mark_expired(&mut self) {
        self.status = LeaseStatus::Expired;
    }

    /// Get remaining time until expiration in seconds
    pub fn remaining_secs(&self) -> i64 {
        (self.expires_at - Utc::now()).num_seconds().max(0)
    }
}

impl Default for TaskLease {
    fn default() -> Self {
        Self::new(
            String::new(),
            String::new(),
            super::agent::DEFAULT_LEASE_DURATION_SECS,
        )
    }
}

/// Authoritative task-claimability predicate (S8).
///
/// A task is claimable when no other agent holds a live (active, unexpired)
/// lease on it and it is either unassigned or assigned to the claiming agent.
/// Pass `(None, None)` for agent identity when asking whether *any* unassigned
/// worker can claim the task (e.g. `available`, autostaff, idle-factory wake).
pub fn task_is_claimable_by(
    task: &crate::Task,
    active_lease: Option<&TaskLease>,
    agent_id: Option<&str>,
    agent_name: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    if active_lease.is_some_and(|lease| {
        lease.is_valid_at(now) && agent_id.is_none_or(|id| lease.agent_id != id)
    }) {
        return false;
    }
    if task.assignee.is_some() {
        return match (agent_id, agent_name) {
            (None, None) => false,
            (id, name) => crate::task_assignee_matches(
                task.assignee.as_deref(),
                id.unwrap_or(""),
                name.unwrap_or(""),
            ),
        };
    }
    true
}

/// Result of attempting to claim a task
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClaimResult {
    /// Successfully claimed the task
    Success(TaskLease),
    /// Task is already claimed by another agent
    AlreadyClaimed {
        task_id: String,
        held_by: String,
        /// Cloud #155 account owning a team-project claim; local leases have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_id: Option<String>,
        expires_at: DateTime<Utc>,
    },
    /// Task doesn't exist
    TaskNotFound(String),
    /// Task is not in a claimable state (e.g., closed)
    NotClaimable { task_id: String, reason: String },
    /// Agent is not authorized to claim tasks
    Unauthorized(String),
}

impl ClaimResult {
    /// Check if the claim was successful
    pub fn is_success(&self) -> bool {
        matches!(self, ClaimResult::Success(_))
    }

    /// Get the lease if successful
    pub fn lease(&self) -> Option<&TaskLease> {
        match self {
            ClaimResult::Success(lease) => Some(lease),
            _ => None,
        }
    }
}

/// A lease on a worktree that grants exclusive access to an agent
///
/// Similar to TaskLease but for worktrees. When an agent claims a worktree,
/// no other agent can work on that worktree until the lease expires or is released.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeLease {
    /// Worktree ID this lease is for
    pub worktree_id: String,

    /// Agent ID that holds the lease
    pub agent_id: String,

    /// Current status of the lease
    pub status: LeaseStatus,

    /// When the lease was acquired
    pub acquired_at: DateTime<Utc>,

    /// When the lease expires (must be renewed before this time)
    pub expires_at: DateTime<Utc>,

    /// When the lease was last renewed
    pub renewed_at: DateTime<Utc>,

    /// Number of times this lease has been renewed
    #[serde(default)]
    pub renewal_count: u32,
}

impl WorktreeLease {
    /// Create a new lease for a worktree
    pub fn new(worktree_id: String, agent_id: String, duration_secs: i64) -> Self {
        let now = Utc::now();
        Self {
            worktree_id,
            agent_id,
            status: LeaseStatus::Active,
            acquired_at: now,
            expires_at: now + Duration::seconds(duration_secs),
            renewed_at: now,
            renewal_count: 0,
        }
    }

    /// Check if the lease is active and unexpired at `now`.
    pub fn is_valid_at(&self, now: DateTime<Utc>) -> bool {
        self.status == LeaseStatus::Active && now < self.expires_at
    }

    /// Check if the lease is currently valid
    pub fn is_valid(&self) -> bool {
        self.is_valid_at(Utc::now())
    }

    /// Check if the lease has expired
    pub fn is_expired(&self) -> bool {
        self.status == LeaseStatus::Expired || Utc::now() >= self.expires_at
    }

    /// Renew the lease with a new duration without shortening an already-longer
    /// active lease when `duration_secs > 0`.
    pub fn renew(&mut self, duration_secs: i64) {
        let now = Utc::now();
        let target_until = now + Duration::seconds(duration_secs);
        self.expires_at = if duration_secs > 0 && self.status == LeaseStatus::Active {
            self.expires_at.max(target_until)
        } else {
            target_until
        };
        self.renewed_at = now;
        self.renewal_count += 1;
        self.status = LeaseStatus::Active;
    }

    /// Release the lease (graceful release)
    pub fn release(&mut self) {
        self.status = LeaseStatus::Released;
    }

    /// Revoke the lease (forced revocation)
    pub fn revoke(&mut self) {
        self.status = LeaseStatus::Revoked;
    }

    /// Mark the lease as expired
    pub fn mark_expired(&mut self) {
        self.status = LeaseStatus::Expired;
    }

    /// Get remaining time until expiration in seconds
    pub fn remaining_secs(&self) -> i64 {
        (self.expires_at - Utc::now()).num_seconds().max(0)
    }
}

impl Default for WorktreeLease {
    fn default() -> Self {
        Self::new(
            String::new(),
            String::new(),
            super::agent::DEFAULT_LEASE_DURATION_SECS,
        )
    }
}

/// Result of attempting to claim a worktree
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WorktreeClaimResult {
    /// Successfully claimed the worktree
    Success(WorktreeLease),
    /// Worktree is already claimed by another agent
    AlreadyClaimed {
        worktree_id: String,
        held_by: String,
        expires_at: DateTime<Utc>,
    },
    /// Worktree doesn't exist
    WorktreeNotFound(String),
    /// Agent is not authorized to claim worktrees
    Unauthorized(String),
}

impl WorktreeClaimResult {
    /// Check if the claim was successful
    pub fn is_success(&self) -> bool {
        matches!(self, WorktreeClaimResult::Success(_))
    }

    /// Get the lease if successful
    pub fn lease(&self) -> Option<&WorktreeLease> {
        match self {
            WorktreeClaimResult::Success(lease) => Some(lease),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::lease::*;

    #[test]
    fn test_lease_status_from_str() {
        assert_eq!(
            LeaseStatus::from_str("active").unwrap(),
            LeaseStatus::Active
        );
        assert_eq!(
            LeaseStatus::from_str("expired").unwrap(),
            LeaseStatus::Expired
        );
        assert_eq!(
            LeaseStatus::from_str("released").unwrap(),
            LeaseStatus::Released
        );
        assert_eq!(
            LeaseStatus::from_str("revoked").unwrap(),
            LeaseStatus::Revoked
        );
        assert!(LeaseStatus::from_str("invalid").is_err());
    }

    #[test]
    fn test_lease_new() {
        let lease = TaskLease::new("task-1".to_string(), "agent-1".to_string(), 600);
        assert_eq!(lease.task_id, "task-1");
        assert_eq!(lease.agent_id, "agent-1");
        assert_eq!(lease.status, LeaseStatus::Active);
        assert!(lease.is_valid());
        assert!(!lease.is_expired());
        assert_eq!(lease.renewal_count, 0);
    }

    #[test]
    fn test_lease_with_reason() {
        let lease = TaskLease::with_reason(
            "task-1".to_string(),
            "agent-1".to_string(),
            600,
            "Working on feature X".to_string(),
        );
        assert_eq!(lease.claim_reason, Some("Working on feature X".to_string()));
    }

    #[test]
    fn test_lease_expiry() {
        let mut lease = TaskLease::new("task-1".to_string(), "agent-1".to_string(), 600);
        assert!(lease.is_valid());

        // Simulate time passing
        lease.expires_at = Utc::now() - Duration::seconds(1);
        assert!(lease.is_expired());
        assert!(!lease.is_valid());
    }

    #[test]
    fn test_lease_renewal() {
        let mut lease = TaskLease::new("task-1".to_string(), "agent-1".to_string(), 60);
        let old_expires = lease.expires_at;

        lease.renew(120);

        assert!(lease.expires_at > old_expires);
        assert_eq!(lease.renewal_count, 1);
        assert!(lease.is_valid());
    }

    #[test]
    fn test_lease_release() {
        let mut lease = TaskLease::new("task-1".to_string(), "agent-1".to_string(), 600);
        assert!(lease.is_valid());

        lease.release();
        assert_eq!(lease.status, LeaseStatus::Released);
        assert!(!lease.is_valid());
    }

    #[test]
    fn test_remaining_secs() {
        let lease = TaskLease::new("task-1".to_string(), "agent-1".to_string(), 600);
        let remaining = lease.remaining_secs();
        assert!(remaining > 590 && remaining <= 600);
    }

    #[test]
    fn test_claim_result() {
        let lease = TaskLease::new("task-1".to_string(), "agent-1".to_string(), 600);
        let result = ClaimResult::Success(lease);
        assert!(result.is_success());
        assert!(result.lease().is_some());

        let result = ClaimResult::TaskNotFound("task-2".to_string());
        assert!(!result.is_success());
        assert!(result.lease().is_none());
    }
}
