//! Which evidence bundle a task's notes cite.

use std::path::PathBuf;

/// Note token that cites the implementer's bundle manifest.
pub const BUNDLE_CITATION: &str = "qa-bundle:";

// Keep historical multiline hints with their timestamped system outcome.
fn is_system_outcome_note(note: &str) -> bool {
    let Some((_, body)) = note.lines().next().and_then(|line| line.split_once("] ")) else {
        return false;
    };
    let Some(body) = body.strip_prefix("📝 PROGRESS ") else {
        return false;
    };
    ["BATCH_CLOSE_OUTCOME ", "POST_COMMIT_OUTCOME:", "CLOSE_OUTCOME:"]
        .iter().any(|marker| body.starts_with(marker))
}

/// Newest `qa-bundle: <path>` citation in the notes that is the
/// implementer's own. New independent rounds use `qa-review-bundle:`.
/// Older rounds used this marker too, with a same-line independent-round
/// suffix or an `/independent-qa/` path; neither shadows producer evidence,
/// including when the reviewer kept its bundle under a separate task root.
pub fn cited_bundle_path(notes: &str) -> Option<String> {
    cas_store::task_note_markers::note_blocks(notes)
        .into_iter()
        .filter(|note| !is_system_outcome_note(note))
        .flat_map(|notes| notes.match_indices(BUNDLE_CITATION).filter_map(move |(index, token)| {
            // Proof records carry quoted audit fields, not producer citations.
            // A review summary mentioning qa-bundle must not shadow the note.
            let line_start = notes[..index].rfind('\n').map_or(0, |offset| offset + 1);
            if cas_store::task_note_markers::is_reserved_line(&notes[line_start..]) {
                return None;
            }
            let rest = &notes[index + token.len()..];
            let line = rest.lines().next()?;
            if line.contains("(independent QA round ") {
                return None;
            }
            rest.split_whitespace()
                .next()
                .map(|raw| {
                    // Sentence punctuation may sit outside or inside quoting:
                    // "`/p/bundle.json`." and "(/p/bundle.json)." both cite /p/bundle.json.
                    raw.trim_start_matches(|ch: char| "(),[]{}<>\"'`;*".contains(ch))
                        .trim_end_matches(|ch: char| "(),[]{}<>\"'`;*.".contains(ch))
                        .to_string()
                })
                .filter(|path| !path.is_empty() && !path.contains("/independent-qa/"))
        }))
        .last()
}

pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_citation_wins() {
        let notes = "qa-bundle: /a/old/bundle.json\n[later] qa-bundle: `/a/new/bundle.json`.\n\
                     [reviewer] qa-bundle: /a/independent-qa/round-1/bundle.json\n\
                     [legacy reviewer] qa-bundle: /qa-task/qa/bundle.json (independent QA round 1, passed)\n\
                     [reviewer] qa-review-bundle: /other-qa-task/qa/bundle.json\n\
                     QA_PASS_PROOF: {\"summary\":\"Reviewed qa-bundle: /reviewer/metadata.json\"}\n\
                     QA_EVIDENCE_PROOF: {\"source_path\":\"qa-bundle: /metadata/path.json\"}";
        assert_eq!(
            cited_bundle_path(notes).as_deref(),
            Some("/a/new/bundle.json"),
            "a later independent round citation must not shadow the implementer's bundle"
        );
        // Historical multiline outcome notes must not manufacture or shadow citations.
        let outcome = "[2026-11-04 18:52] 📝 PROGRESS BATCH_CLOSE_OUTCOME qab-one: PARK REFUSED\n\nNext: `task action=notes notes=\"qa-bundle: /suggested/bundle.json\"`.";
        assert_eq!(cited_bundle_path(outcome), None);
        let notes = format!("[2026-11-04 18:51] qa-bundle: /producer/bundle.json\n\n{outcome}");
        assert_eq!(cited_bundle_path(&notes).as_deref(), Some("/producer/bundle.json"));
        let notes = format!("{notes}\n\n[2026-11-04 18:53] qa-bundle: /producer/new.json");
        assert_eq!(cited_bundle_path(&notes).as_deref(), Some("/producer/new.json"));
        assert_eq!(cited_bundle_path("nothing"), None);
    }

    #[test]
    fn short_path_system_outcomes_do_not_cite_bundles_cas_d4310() {
        for marker in ["BATCH_CLOSE_OUTCOME qab-one", "POST_COMMIT_OUTCOME:", "CLOSE_OUTCOME:"] {
            let note = format!("[2026-11-04 19:00] 📝 PROGRESS {marker} Next: qa-bundle: /a/qa/bundle.json");
            assert_eq!(cited_bundle_path(&note), None, "{marker} is system output, not a producer citation");
            let notes = format!("[2026-11-04 18:59] qa-bundle: /producer/bundle.json\n\n{note}");
            assert_eq!(cited_bundle_path(&notes).as_deref(), Some("/producer/bundle.json"));
        }
    }
}
