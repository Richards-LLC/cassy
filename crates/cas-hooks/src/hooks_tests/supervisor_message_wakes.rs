//! `supervisor_message_wakes` tests that need nothing from the `cas` application.

use cas_workflow::supervisor_message_wakes::*;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use crate::handlers::handlers_middle::factory_inbox::wake_named_ids;

fn transcript_usage(path: &Path, ids: &HashSet<i64>) -> anyhow::Result<HashMap<i64, Usage>> {
    cas_workflow::supervisor_message_wakes::transcript_usage(path, ids, wake_named_ids)
}

#[test]
fn cas_1e7e2_token_cost_uses_only_the_matched_completed_harness_turn() {
    let dir = tempfile::tempdir().unwrap();
    for (name, records, expected) in [
        (
            "claude-bare",
            serde_json::json!([
                {"type":"user","timestamp":"2026-10-20T17:00:00Z","message":{"content":"[cas #42 peer] field report"}},
                {"type":"assistant","message":{"id":"a","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":5}}},
                {"type":"user","message":{"content":[{"type":"tool_result","content":"tool response"}]}},
                {"type":"assistant","message":{"id":"a","stop_reason":"end_turn","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":9}}}
            ]),
            (100, 9),
        ),
        (
            "claude",
            serde_json::json!([
                // Claude inserts a newline inside its pasted-content wrapper (cas-7176).
                {"type":"user","timestamp":"2026-10-20T17:00:00Z","message":{"content":"\n\n<pasted_content id=\"x\">\n[cas #42 peer] field report\n</pasted_content>"}},
                {"type":"assistant","message":{"id":"a","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":5}}},
                {"type":"user","message":{"content":[{"type":"tool_result","content":"tool response"}]}},
                {"type":"assistant","message":{"id":"a","stop_reason":"end_turn","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":9}}},
                {"type":"user","message":{"content":"Operator quoting [cas #99 peer] unrelated next turn"}},
                {"type":"assistant","message":{"id":"b","stop_reason":"end_turn","usage":{"input_tokens":999,"output_tokens":999}}}
            ]),
            (100, 9),
        ),
        (
            "codex",
            serde_json::json!([
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"output_tokens":100}}}},
                {"type":"response_item","timestamp":"2026-10-20T17:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Message from peer: \n[cas #42 peer] field report"}]}},
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":700,"output_tokens":140}}}},
                {"type":"event_msg","payload":{"type":"task_complete"}},
                {"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"unrelated"}]}},
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":999,"output_tokens":999}}}}
            ]),
            (200, 40),
        ),
        (
            // cas-7aca: a typed wake line plus the snapshot.
            "codex-wake",
            serde_json::json!([
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"output_tokens":100}}}},
                {"type":"response_item","timestamp":"2026-10-20T17:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"wake: status from peer (msg 42) · state below\n<cas-state>\nworkers: 1\n</cas-state>"}]}},
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":700,"output_tokens":140}}}},
                {"type":"event_msg","payload":{"type":"task_complete"}}
            ]),
            (200, 40),
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            records
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.to_string() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        let usage = transcript_usage(&path, &HashSet::from([42, 99])).unwrap();
        assert!(
            !usage.contains_key(&99),
            "quoted ids never attribute wake cost"
        );
        assert!(usage[&42].complete, "{name}");
        assert_eq!((usage[&42].input, usage[&42].output), expected, "{name}");
        assert_eq!(
            usage[&42].started,
            Some(
                DateTime::parse_from_rfc3339("2026-10-20T17:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
    }
}
