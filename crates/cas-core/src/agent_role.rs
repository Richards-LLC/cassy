//! The one reader of `CAS_AGENT_ROLE` (cas-c193). Crates above `cas-core` call
//! it through `cas_runtime::harness_policy`;
//! `scripts/check-agent-role-reads.py` refuses a read anywhere else.
//!
//! Case and surrounding space never matter. A blank value is no role. An
//! unrecognised value is a factory agent that is neither worker nor supervisor.

use cas_types::AgentRole;

/// The role this process runs as; `None` when unset, blank or unrecognised.
pub fn role_from_env() -> Option<AgentRole> {
    AgentRole::named(&role_name_from_env()?)
}

/// The role's canonical name, or an unrecognised value as written; `None` when
/// unset or blank.
pub fn role_name_from_env() -> Option<String> {
    canonical_role_name(&crate::env_overlay::var("CAS_AGENT_ROLE").ok()?)
}

/// [`role_name_from_env`]'s rule for a role recorded elsewhere.
pub fn canonical_role_name(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty())
        .then(|| AgentRole::named(value).map_or_else(|| value.to_string(), |role| role.to_string()))
}
