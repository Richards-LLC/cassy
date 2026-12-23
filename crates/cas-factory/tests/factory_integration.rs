#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Integration tests for cas-factory crate.
//!
//! Tests cover:
//! - DirectorData loading from CAS stores
//! - Epic state
//! - Git change tracking types

use cas_factory::{EpicState, FileChangeInfo, GitFileStatus, SourceChangesInfo};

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
