//! Migration: a hook showed a recipient only a wake line for a row (cas-bfef).
//!
//! A `hook_surfaced` receipt is written for a compact wake line as well as for
//! a rendered body, so the receipt cannot say whether the body was shown. This
//! mark says it was not, until the `inbox_poll` that renders it clears the mark.
//!
//! `SqlitePromptQueueStore::init` also installs the column with
//! `ensure_column`, as for `poll_settled` (m273) and `delivered_at` (m274);
//! m208's shape test chains this migration.

use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 306,
    name: "prompt_queue_recipient_seen_wake_line_only",
    subsystem: Subsystem::Agents,
    description: "Mark receipts whose hook surfacing showed only a wake line (cas-bfef)",
    up: &["ALTER TABLE prompt_queue_recipient_seen ADD COLUMN wake_line_only_at TEXT"],
    detect: Some(
        "SELECT CASE WHEN EXISTS (
            SELECT 1 FROM pragma_table_info('prompt_queue_recipient_seen')
             WHERE name = 'wake_line_only_at'
         ) THEN 1 ELSE 0 END",
    ),
};
