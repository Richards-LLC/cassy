#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Integration tests for cas-factory crate.
//!
//! Tests cover:
//! - DirectorData loading from CAS stores
//! - Config types and state management
//! - Git change tracking types

use cas_factory::{
    AutoPromptConfig, EpicState, FactoryConfig, FileChangeInfo, GitFileStatus, NotifyBackend,
    NotifyConfig, SourceChangesInfo,
};

// =============================================================================
// FactoryConfig Tests
// =============================================================================

#[test]
fn test_factory_config_default() {
    let config = FactoryConfig::default();

    assert_eq!(config.workers, 0); // Supervisor-only by default
    assert!(config.worker_names.is_empty());
    assert!(config.supervisor_name.is_none());
    assert!(config.enable_worktrees);
    assert!(config.worktree_root.is_none());
    assert!(!config.tabbed_workers);
    assert!(!config.record);
    assert!(config.session_id.is_none());
}

// =============================================================================
// EpicState Tests
// =============================================================================

#[test]
fn test_epic_state_idle() {
    let state = EpicState::Idle;

    assert!(!state.is_active());
    assert!(state.epic_id().is_none());
    assert!(state.epic_title().is_none());
}

#[test]
fn test_epic_state_active() {
    let state = EpicState::Active {
        epic_id: "cas-1234".to_string(),
        epic_title: "Add feature X".to_string(),
    };

    assert!(state.is_active());
    assert_eq!(state.epic_id(), Some("cas-1234"));
    assert_eq!(state.epic_title(), Some("Add feature X"));
}

#[test]
fn test_epic_state_completing() {
    let state = EpicState::Completing {
        epic_id: "cas-5678".to_string(),
        epic_title: "Refactor Y".to_string(),
    };

    assert!(state.is_active());
    assert_eq!(state.epic_id(), Some("cas-5678"));
    assert_eq!(state.epic_title(), Some("Refactor Y"));
}

#[test]
fn test_epic_state_default() {
    let state = EpicState::default();

    assert!(matches!(state, EpicState::Idle));
    assert!(!state.is_active());
}

// =============================================================================
// NotifyConfig Tests
// =============================================================================

#[test]
fn test_notify_config_default() {
    let config = NotifyConfig::default();

    assert!(!config.enabled);
    assert!(!config.also_bell);
    // Backend is detected based on environment
}

// =============================================================================
// AutoPromptConfig Tests
// =============================================================================

#[test]
fn test_auto_prompt_config_default() {
    let config = AutoPromptConfig::default();

    assert!(config.enabled);
    assert!(config.on_task_assigned);
    assert!(config.on_task_completed);
    assert!(config.on_task_blocked);
    assert!(config.on_worker_idle);
    assert!(config.on_epic_completed);
    assert!(config.on_worker_ready);
}

// =============================================================================
// Git Change Tracking Types Tests
// =============================================================================

#[test]
fn test_git_file_status_symbol() {
    assert_eq!(GitFileStatus::Modified.symbol(), "M");
    assert_eq!(GitFileStatus::Added.symbol(), "A");
    assert_eq!(GitFileStatus::Deleted.symbol(), "D");
    assert_eq!(GitFileStatus::Renamed.symbol(), "R");
    assert_eq!(GitFileStatus::Untracked.symbol(), "?");
}
