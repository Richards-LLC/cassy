pub(crate) fn default_entry_type() -> String {
    "learning".to_string()
}

pub(crate) fn default_importance() -> f32 {
    0.5
}

pub(crate) fn default_scope_project() -> String {
    "project".to_string()
}

pub(crate) fn default_scope_global() -> String {
    "global".to_string()
}

pub(crate) fn default_scope_all() -> String {
    "all".to_string()
}

pub(crate) fn default_recent() -> usize {
    10
}

pub(crate) fn default_priority() -> u8 {
    2
}

pub(crate) fn default_task_type() -> String {
    "task".to_string()
}

pub(crate) fn default_search_limit() -> usize {
    10
}

pub(crate) fn default_observation_type() -> String {
    "general".to_string()
}

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) fn default_skill_type() -> String {
    "command".to_string()
}

pub(crate) fn default_dep_type() -> String {
    "blocks".to_string()
}

pub(crate) fn default_note_type() -> String {
    "progress".to_string()
}

pub(crate) fn default_subagent_tokens() -> usize {
    2000
}

pub(crate) fn default_agent_type() -> String {
    "primary".to_string()
}

pub(crate) fn default_lease_duration() -> i64 {
    cas_types::DEFAULT_LEASE_DURATION_SECS
}
