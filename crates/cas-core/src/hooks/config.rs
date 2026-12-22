//! Configuration traits for hooks
//!
//! Defines traits that abstract over configuration access, allowing
//! the hooks module to work with different configuration backends.

use serde::{Deserialize, Serialize};

/// Configuration for plan mode context building
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanModeConfig {
    /// Whether to use plan-aware context in plan mode
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Token budget for plan mode (typically higher than execution)
    #[serde(default = "default_plan_token_budget")]
    pub token_budget: usize,

    /// Maximum tasks to show in plan context
    #[serde(default = "default_plan_task_limit")]
    pub task_limit: usize,

    /// Include dependency trees in plan context
    #[serde(default = "default_true")]
    pub show_dependencies: bool,

    /// Include closed tasks in dependency context
    #[serde(default)]
    pub include_closed: bool,
}

impl Default for PlanModeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            token_budget: default_plan_token_budget(),
            task_limit: default_plan_task_limit(),
            show_dependencies: true,
            include_closed: false,
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_plan_token_budget() -> usize {
    12000
}
fn default_plan_task_limit() -> usize {
    20
}
fn default_token_budget() -> usize {
    4000
}
fn default_ai_model() -> String {
    "claude-sonnet-4-20250514".to_string()
}

/// Configuration trait for hooks
///
/// Abstracts over configuration access so the hooks module can work
/// with different configuration backends (CLI config, MCP config, etc.)
pub trait HooksConfig {
    /// Token budget for context injection
    fn token_budget(&self) -> usize;

    /// Whether to start with minimal context (context engineering pattern)
    fn minimal_start(&self) -> bool;

    /// Whether SessionStart lists ranked memories (Helpful Memories and
    /// Related to Current Work). Off by default: the listing was measured
    /// unopened (cas-71b2), so SessionStart carries a one-line pull pointer
    /// and the ranked list is fetched on demand through `search action=context`.
    fn session_start_memories(&self) -> bool;

    /// Whether MCP mode is enabled
    fn mcp_enabled(&self) -> bool;

    /// Whether to use AI-powered context selection
    fn ai_context(&self) -> bool;

    /// Model to use for AI context selection
    fn ai_model(&self) -> String;

    /// Whether to fall back to non-AI context if AI fails
    fn ai_fallback(&self) -> bool;

    /// Whether context injection is enabled
    fn inject_context(&self) -> bool;

    /// Get plan mode configuration
    fn plan_mode(&self) -> PlanModeConfig;

    /// Get supervisor role guidance content
    fn supervisor_guidance(&self) -> String;

    /// Get worker role guidance content
    fn worker_guidance(&self) -> String;
}

/// Default hooks configuration
///
/// Used when no configuration is available. Provides sensible defaults.
#[derive(Debug, Clone, Default)]
pub struct DefaultHooksConfig {
    pub token_budget: usize,
    pub minimal_start: bool,
    pub session_start_memories: bool,
    pub mcp_enabled: bool,
    pub ai_context: bool,
    pub ai_model: String,
    pub ai_fallback: bool,
    pub inject_context: bool,
    pub plan_mode: PlanModeConfig,
}

impl DefaultHooksConfig {
    pub fn new() -> Self {
        Self {
            token_budget: default_token_budget(),
            minimal_start: false,
            session_start_memories: false,
            mcp_enabled: false,
            ai_context: false,
            ai_model: default_ai_model(),
            ai_fallback: true, // Always fall back by default
            inject_context: true,
            plan_mode: PlanModeConfig::default(),
        }
    }

    /// Create config with MCP mode enabled
    pub fn with_mcp(mut self) -> Self {
        self.mcp_enabled = true;
        self
    }

    /// Create config with specified token budget
    pub fn with_token_budget(mut self, budget: usize) -> Self {
        self.token_budget = budget;
        self
    }

    /// Create config that lists ranked memories at SessionStart.
    pub fn with_session_start_memories(mut self) -> Self {
        self.session_start_memories = true;
        self
    }
}

impl HooksConfig for DefaultHooksConfig {
    fn token_budget(&self) -> usize {
        self.token_budget
    }

    fn minimal_start(&self) -> bool {
        self.minimal_start
    }

    fn session_start_memories(&self) -> bool {
        self.session_start_memories
    }

    fn mcp_enabled(&self) -> bool {
        self.mcp_enabled
    }

    fn ai_context(&self) -> bool {
        self.ai_context
    }

    fn ai_model(&self) -> String {
        self.ai_model.clone()
    }

    fn ai_fallback(&self) -> bool {
        self.ai_fallback
    }

    fn inject_context(&self) -> bool {
        self.inject_context
    }

    fn plan_mode(&self) -> PlanModeConfig {
        self.plan_mode.clone()
    }

    // No role guidance: the shipped text is `cas-cli/src/builtins.rs`, read by `Config` and `HookConfig`.
    fn supervisor_guidance(&self) -> String {
        String::new()
    }

    fn worker_guidance(&self) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::hooks::config::*;

    #[test]
    fn test_plan_mode_default() {
        let plan = PlanModeConfig::default();
        assert!(plan.enabled);
        assert_eq!(plan.token_budget, 12000);
        assert_eq!(plan.task_limit, 20);
        assert!(plan.show_dependencies);
        assert!(!plan.include_closed);
    }
}
