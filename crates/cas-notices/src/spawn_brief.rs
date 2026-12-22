//! The spawn brief a supervisor leaves in a task's notes.

/// Marker of a supervisor spawn brief in task notes (cas-ee68).
const SPAWN_BRIEF_MARKER: &str = "📌 SPAWN BRIEF ";

/// The task-note form of a supervisor spawn brief (cas-ee68; communication
/// contract v2, P3.7). It is written before the worker exists, so `task show`,
/// `task start` and the spawn message all carry it before any work begins.
pub fn spawn_brief_note(brief: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    format!("[{}] {SPAWN_BRIEF_MARKER}{}", at.format("%Y-%m-%d %H:%M"), brief.trim())
}

/// The newest spawn brief in `notes`. A brief runs to the next note header,
/// which is a blank line followed by `[YYYY-`.
pub fn latest_spawn_brief(notes: &str) -> Option<&str> {
    let start = notes.rfind(SPAWN_BRIEF_MARKER)? + SPAWN_BRIEF_MARKER.len();
    let rest = &notes[start..];
    let end = rest
        .match_indices("\n\n[")
        .map(|(index, _)| index)
        .find(|&index| {
            rest[index + 3..]
                .chars()
                .take(5)
                .enumerate()
                .all(|(i, c)| if i < 4 { c.is_ascii_digit() } else { c == '-' })
        })
        .unwrap_or(rest.len());
    let brief = rest[..end].trim();
    (!brief.is_empty()).then_some(brief)
}
