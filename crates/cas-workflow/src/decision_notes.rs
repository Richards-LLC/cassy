//! What a task's notes say about its delivery: blocked, held, or waiting on a decision.

/// Marker the close gate writes each time a delivery parks for merge.
pub const PARKED_FOR_MERGE_MARKER: &str = "Task parked as awaiting_merge";

/// Prefix the notes tool writes for a blocker note.
pub const BLOCKER_NOTE_MARKER: &str = "🚫 BLOCKER";

/// Whether the task's notes carry a blocker raised after its latest park.
///
/// A blocker from an earlier cycle does not hold a delivery that has since
/// been re-parked: a newer park line means the delivery came back for merge.
/// Notes with a blocker and no park line at all count as held (the blocker is
/// the latest word on the delivery).
pub fn blocker_note_after_park(notes: &str) -> bool {
    let mut held = false;
    for line in notes.lines() {
        if line.contains(PARKED_FOR_MERGE_MARKER) {
            held = false;
        } else if line.contains(BLOCKER_NOTE_MARKER) {
            held = true;
        }
    }
    held
}

/// Prefix the notes tool writes for a decision note.
pub const DECISION_NOTE_MARKER: &str = "✅ DECISION";

/// Whether a note line opens a new entry: the notes tool and the close gate
/// both start each entry with a `[YYYY-MM-DD HH:MM]` timestamp. A note body
/// may span lines; continuation lines belong to the entry above them.
pub fn opens_note_entry(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.len() >= 18
        && bytes[0] == b'['
        && bytes[17] == b']'
        && bytes[1..5].iter().all(u8::is_ascii_digit)
        && bytes[5] == b'-'
}

pub fn words_lowercase(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether a decision entry holds the delivery's merge: it says the merge is
/// held, on hold, or holding. "Changes requested" decisions reopen the task
/// and never reach this check, since only parked deliveries are classified.
pub fn decision_holds_merge(entry: &str) -> bool {
    words_lowercase(entry)
        .iter()
        .any(|word| matches!(word.as_str(), "hold" | "holds" | "held" | "holding"))
}

/// Whether a decision entry lifts an earlier hold ("hold lifted", "unhold",
/// "no longer held"). Checked before [`decision_holds_merge`], so a lift
/// that mentions the hold it lifts still counts as a lift.
pub fn decision_lifts_hold(entry: &str) -> bool {
    let words = words_lowercase(entry);
    words.iter().any(|word| {
        matches!(word.as_str(), "lift" | "lifts" | "lifted" | "lifting" | "unhold" | "unheld")
    }) || words
        .windows(3)
        .any(|w| w[0] == "no" && w[1] == "longer" && matches!(w[2].as_str(), "held" | "hold"))
}

/// cas-58d3: whether the task's notes carry a decision, recorded after the
/// latest park, that holds the merge. A newer park line means the delivery
/// came back for merge, and a later decision that lifts the hold clears it.
/// As with [`blocker_note_after_park`], a hold with no park line at all is
/// the latest word on the delivery.
pub fn hold_decision_after_park(notes: &str) -> bool {
    let mut held = false;
    let mut entry = String::new();
    let settle = |entry: &str, held: &mut bool| {
        if entry.contains(PARKED_FOR_MERGE_MARKER) {
            *held = false;
        } else if entry.contains(DECISION_NOTE_MARKER) {
            if decision_lifts_hold(entry) {
                *held = false;
            } else if decision_holds_merge(entry) {
                *held = true;
            }
        }
    };
    for line in notes.lines() {
        if opens_note_entry(line) && !entry.is_empty() {
            settle(&entry, &mut held);
            entry.clear();
        }
        entry.push_str(line);
        entry.push('\n');
    }
    if !entry.is_empty() {
        settle(&entry, &mut held);
    }
    held
}

/// Whether a decision entry holds the work itself. "Child cas-x held at worker
/// cap" says one child waits for a free slot, so that phrase holds nothing. The
/// rest of such an entry still holds on any [`decision_holds_merge`] word, or
/// on a plain pause, which must not be lost along with the phrase's "held".
fn decision_holds_work(entry: &str) -> bool {
    let words = words_lowercase(entry);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut rest = Vec::new();
    let mut at = 0;
    while at < words.len() {
        at += match &words[at..] {
            ["child", "cas", _, "held", "at", "worker", "cap" | "capacity", ..] => 7,
            ["child", "cas", _, "is", "held", "at", "worker", "cap" | "capacity", ..] => 8,
            _ => {
                rest.push(words[at]);
                1
            }
        };
    }
    decision_holds_merge(&rest.join(" "))
        || rest.len() < words.len()
            && rest.iter().any(|word| {
                matches!(*word, "pause" | "pauses" | "paused" | "pausing" | "suspend" | "suspended" | "freeze" | "frozen")
            })
}

/// cas-979c: whether a task's notes leave it waiting on someone's decision.
/// A blocker note starts the wait, and so does a decision that holds the work
/// ([`decision_holds_work`]). Only a
/// decision that lifts the hold ends it ([`decision_lifts_hold`]). Every other
/// entry (progress, discovery, question and proof notes, gate snapshots, a
/// ruling-style decision) neither starts nor ends it: bookkeeping around an
/// unanswered question does not answer it.
pub fn notes_await_decision(notes: &str) -> bool {
    let mut awaiting = false;
    let mut settle = |entry: &str| {
        if !entry.lines().next().is_some_and(opens_note_entry) {
            return;
        }
        let Some(body) = entry.get(18..).map(str::trim_start) else { return };
        if body.starts_with(BLOCKER_NOTE_MARKER) {
            awaiting = true;
        } else if body.starts_with(DECISION_NOTE_MARKER) {
            if decision_lifts_hold(entry) {
                awaiting = false;
            } else if decision_holds_work(entry) {
                awaiting = true;
            }
        }
    };
    let mut entry = String::new();
    for line in notes.lines() {
        if opens_note_entry(line) && !entry.is_empty() {
            settle(&entry);
            entry.clear();
        }
        entry.push_str(line);
        entry.push('\n');
    }
    if !entry.is_empty() {
        settle(&entry);
    }
    awaiting
}
