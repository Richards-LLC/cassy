use super::{DiffEntry, added_comments, added_diff_entries, dead_code, freshest_target_ref, lightweight_lint, task_attribution};
use crate::test_smells::{ALLOW_WAIT, Hit, Kind, scan};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

fn replacement(kind: Kind) -> &'static str {
    match kind {
        Kind::WaitForTimeout => "wait on what the step needs: `await expect(locator)...`, `expect.poll` or `waitForResponse`",
        Kind::NetworkIdle => "wait on the element or response the step needs: `await expect(locator).toBeVisible()` or `waitForResponse`",
        Kind::ScriptSleep => "await the promise or event itself, poll its condition, or use the runner's fake timers",
        Kind::RustSleep => "wait on a channel, join or notify, poll the condition to a deadline, or set the timestamp the test needs",
        Kind::LongLiteral => "assert the state, a stable code or the few words that matter",
    }
}

/// Park's latest note, for a repair review that does not carry the task's notes.
pub(crate) fn park_note(notes: &str) -> Option<&str> {
    cas_store::task_note_markers::note_blocks(notes)
        .into_iter()
        .rfind(|note| crate::gates::codes_in(note).contains(&"G-180"))
}

fn text(repo: &Path, args: &[&str]) -> Option<String> {
    dead_code::git(repo, args).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Hits on lines this delivery wrote. A line it removed elsewhere has only
/// moved, and a line whose commit is on the target or default branch came in
/// with a merge.
fn added(repo: &Path, target: &str, head: &str) -> Option<Vec<(String, Hit)>> {
    let diff = added_comments::delivery_diff(repo, target, head)?;
    let mut lines: BTreeMap<String, HashMap<usize, &str>> = BTreeMap::new();
    for entry in added_diff_entries(&diff) {
        if let DiffEntry::Added(line) = entry {
            lines.entry(line.path).or_default().insert(line.file_line, line.content.trim());
        }
    }
    let mut removed: HashMap<&str, usize> = HashMap::new();
    for (_, line) in task_attribution::hunk_lines(&diff) {
        if let Some(line) = line.strip_prefix('-') {
            *removed.entry(line.trim()).or_default() += 1;
        }
    }
    let mut found = Vec::new();
    for (path, lines) in lines {
        let Some(source) = text(repo, &["show", &format!("{head}:{path}")]) else { continue };
        for hit in scan(&path, &source) {
            let Some(line) = lines.get(&hit.line) else { continue };
            match removed.get_mut(line) {
                Some(count) if *count > 0 => *count -= 1,
                _ => found.push((path.clone(), hit)),
            }
        }
    }
    if found.is_empty() {
        return Some(found);
    }
    let mut own = vec!["rev-list".to_string(), head.to_string(), "--not".to_string(), freshest_target_ref(repo, target)];
    own.extend(lightweight_lint::default_branch_lint_fallback(repo));
    let own = text(repo, &own.iter().map(String::as_str).collect::<Vec<_>>())?;
    let own: HashSet<&str> = own.lines().collect();
    found.retain(|(path, hit)| {
        let range = format!("{0},{0}", hit.line);
        text(repo, &["blame", "--porcelain", "-L", &range, head, "--", path])
            .is_some_and(|blame| blame.split_whitespace().next().is_some_and(|commit| own.contains(commit)))
    });
    Some(found)
}

/// The note the worker and reviewer read, and the refusal when a wait states no reason.
// gate[G-180 park as-of]: Delivery adds a fixed wait to a test without a stated reason
pub(super) fn at_park(repo: &Path, target: &str, head: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(found) = head.and_then(|head| added(repo, target, head)) else { return (None, None) };
    let (mut refused, mut allowed, mut pinned) = (Vec::new(), Vec::new(), Vec::new());
    for (path, hit) in &found {
        let place = format!("- {path}:{} {}", hit.line, hit.kind.name());
        match hit.allowed.as_deref() {
            _ if !hit.kind.is_wait() => pinned.push(place),
            Some("") => refused.push(format!("{place} (`{ALLOW_WAIT}` gives no reason): {}", replacement(hit.kind))),
            Some(reason) => allowed.push(format!("{place}: {reason}")),
            None => refused.push(format!("{place}: {}", replacement(hit.kind))),
        }
    }
    let mut note = Vec::new();
    if !allowed.is_empty() {
        note.push(format!("Fixed waits kept in tests, each with its author's reason. Reviewer: judge the reason.\n{}", allowed.join("\n")));
    }
    if !pinned.is_empty() {
        note.push(format!(
            "Advisory: the delivery adds {} assertion(s) on long text, which break when the copy changes. Better: {}.\n{}",
            pinned.len(), replacement(Kind::LongLiteral), pinned.join("\n"),
        ));
    }
    let note = (!note.is_empty()).then(|| crate::gates::tag("G-180", note.join("\n")));
    let refusal = (!refused.is_empty()).then(|| crate::gates::tag("G-180", format!(
        "FIXED WAIT ADDED TO A TEST: {} line(s) wait for time to pass instead of for the event.\n{}\n\nNext: replace each wait as its line says, then retry close. If only elapsed time can prove the behavior, put `// {ALLOW_WAIT} <reason>` on that line or the line above it; the reviewer reads the reason.",
        refused.len(), refused.join("\n"),
    )));
    (refusal, note)
}
