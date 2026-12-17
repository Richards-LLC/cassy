//! Find or file (cas-7823): the key that matches a new Cassy report or
//! finding to an open issue or task before anything new is filed.

use std::io::Write;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};

const FINGERPRINT_MARKER: &str = "**Fingerprint**: `";
const REPORT_LEDGER: &str = "bug-reports.jsonl";

/// An agent's report reaches GitHub once its key has this many rows in the window.
pub const AGENT_FILING_THRESHOLD: usize = 5;
pub const AGENT_FILING_WINDOW_DAYS: i64 = 7;

/// Lowercased words with paths, ids, numbers and hashes collapsed to `#` and gate
/// tags removed, so one refusal reads the same in every report.
fn normalize_refusal(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for raw in text.split(|c: char| c.is_whitespace() || c == '`') {
        let word = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
        if word.is_empty() || crate::gates::find(word).is_some() {
            continue;
        }
        let word = if word.chars().any(|c| c.is_ascii_digit())
            || raw.contains('…')
            || raw.contains('/')
            || std::path::Path::new(word).extension().is_some()
        {
            "#".to_string()
        } else {
            word.to_lowercase()
        };
        if !(word == "#" && words.last().is_some_and(|last| last == "#")) {
            words.push(word);
        }
    }
    words.join(" ")
}

/// The find-or-file key: the refusal's registry gate codes plus its
/// normalized headline. Too little text is no key, so nothing matches it.
#[derive(Debug, PartialEq, Eq)]
pub struct RefusalFingerprint {
    codes: Vec<&'static str>,
    headline: String,
}

fn is_distinctive(headline: &str) -> bool {
    headline.split(' ').filter(|word| *word != "#").count() >= 4
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    format!(" {haystack} ").contains(&format!(" {needle} "))
}

/// An agent may run its own notes on after the refusal on the same line. The
/// refusal head ends at the first sentence end or gate tag that leaves a
/// distinctive headline; with neither, it is the whole line.
fn refusal_head(line: &str) -> &str {
    line.char_indices()
        .filter_map(|(at, c)| {
            let rest = &line[at + c.len_utf8()..];
            match c {
                '.' | '!' | '?' if rest.chars().next().is_none_or(char::is_whitespace) => Some(at + 1),
                '[' if rest.split_once(']').is_some_and(|(tag, _)| crate::gates::find(tag).is_some()) => Some(at),
                _ => None,
            }
        })
        .map(|end| &line[..end])
        .find(|head| is_distinctive(&normalize_refusal(head)))
        .unwrap_or(line)
}

impl RefusalFingerprint {
    /// A report leads `actual` with the verbatim refusal: key on its first line's
    /// refusal head.
    pub fn of(refusal: &str) -> Option<Self> {
        Self::keyed(refusal, refusal.lines().map(refusal_head))
    }

    /// A finding's repro ends with the wrong output: key on its last line.
    pub fn of_last(repro: &str) -> Option<Self> {
        Self::keyed(repro, repro.lines().rev())
    }

    fn keyed<'a>(text: &str, mut lines: impl Iterator<Item = &'a str>) -> Option<Self> {
        let headline = lines.find_map(|line| Some(normalize_refusal(line)).filter(|line| !line.is_empty()))?;
        is_distinctive(&headline).then(|| Self {
            codes: crate::gates::codes_in(text),
            headline,
        })
    }

    /// Same codes, and one headline contains the other: the earlier report's
    /// text, or the fingerprint it recorded, names this refusal.
    pub fn matches(&self, candidate: &str) -> bool {
        if !self.codes.iter().all(|code| candidate.contains(code)) {
            return false;
        }
        contains_phrase(&normalize_refusal(candidate), &self.headline)
            || candidate.match_indices(FINGERPRINT_MARKER).any(|(start, _)| {
                let rest = &candidate[start + FINGERPRINT_MARKER.len()..];
                rest.split('`').next().is_some_and(|stored| {
                    is_distinctive(stored) && contains_phrase(&self.headline, stored)
                })
            })
    }

    pub fn marker(&self) -> String {
        format!("- {FINGERPRINT_MARKER}{}`", self.headline)
    }

    /// The dedup key a report ledger row carries.
    fn key(&self) -> String {
        format!("{}|{}", self.codes.join(","), self.headline)
    }

    /// A ledger row records this refusal when its key has the same codes and its
    /// headline starts with this one at a word boundary: rows keyed on a whole
    /// line carry the agent's notes after the refusal.
    fn recorded_in(&self, key: &str) -> bool {
        key.split_once('|').is_some_and(|(codes, headline)| {
            codes == self.codes.join(",")
                && headline
                    .strip_prefix(self.headline.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        })
    }
}

#[derive(serde::Deserialize)]
struct LedgerRow {
    at: DateTime<Utc>,
    key: String,
}

/// Append one row to the local report ledger and return how many rows inside
/// the window record the same refusal, this one included.
pub fn record_report(
    cas_root: &Path,
    fingerprint: &RefusalFingerprint,
    actor: &str,
    task: &str,
    title: &str,
    now: DateTime<Utc>,
) -> std::io::Result<usize> {
    let path = cas_root.join(REPORT_LEDGER);
    let key = fingerprint.key();
    let row = serde_json::json!({
        "at": now, "key": key, "codes": fingerprint.codes, "actor": actor, "task": task, "title": title,
    });
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?
        .write_all(format!("{row}\n").as_bytes())?;
    let since = now - Duration::days(AGENT_FILING_WINDOW_DAYS);
    Ok(std::fs::read_to_string(&path)?
        .lines()
        .filter_map(|line| serde_json::from_str::<LedgerRow>(line).ok())
        .filter(|row| row.at >= since && fingerprint.recorded_in(&row.key))
        .count())
}

/// The first eligible open task whose title, description or notes name this refusal.
pub fn open_task_match(
    store: &dyn cas_store::TaskStore,
    fingerprint: &RefusalFingerprint,
    eligible: impl Fn(&crate::types::Task) -> bool,
) -> anyhow::Result<Option<crate::types::Task>> {
    Ok(store.list(None)?.into_iter().find(|task| {
        !task.is_terminal()
            && eligible(task)
            && fingerprint.matches(&format!("{}\n{}\n{}", task.title, task.description, task.notes))
    }))
}

#[cfg(test)]
mod tests {
    use super::RefusalFingerprint;

    #[test]
    fn same_refusal_on_different_files_has_the_same_fingerprint() {
        let earlier = "CHANGED_TEST_DISCOVERY_FAILED: cannot resolve changed tests in apps/backend/src/items/comment-analytics.service.ts: JavaScript parse error [G-61].";
        let later = "CHANGED_TEST_DISCOVERY_FAILED: cannot resolve changed tests in apps/backend/src/admin/inbox-tools/inbox-tool-analysis.service.ts: JavaScript parse error [G-61].";
        let earlier_key = RefusalFingerprint::of(earlier).unwrap();
        let later_key = RefusalFingerprint::of(later).unwrap();

        assert_eq!(earlier_key, later_key);
        assert!(later_key.matches(earlier));
        assert!(earlier_key.matches(later));
    }

    #[test]
    fn different_refusal_words_keep_different_fingerprints() {
        let parse = RefusalFingerprint::of(
            "CHANGED_TEST_DISCOVERY_FAILED: cannot resolve changed tests in src/first.ts: JavaScript parse error [G-61].",
        )
        .unwrap();
        let missing = "CHANGED_TEST_DISCOVERY_FAILED: cannot resolve changed tests in src/second.ts: test runner missing [G-61].";

        assert_ne!(parse, RefusalFingerprint::of(missing).unwrap());
        assert!(!parse.matches(missing));
    }

    /// An agent ran its own notes on after the G-55 refusal on one line, so six
    /// reports of one refusal each counted as the first.
    #[test]
    fn one_refusal_with_different_trailing_narratives_counts_as_recurrences() {
        let ledger = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        let close = "CLOSE GATE TIMED OUT: Delivery merged into its target before close for task cas-1 on main exhausted the remaining delivery proof budget. No close or park was authorized. Retry close.";
        let attribution = "base attribution returned a different revision [G-61]";
        let widened = "widened run did not prove a nonempty clean delivery [G-61]";
        // Rows recorded before this fix keyed on the whole line, notes included;
        // the second only mentions the attribution refusal after its own.
        let legacy = [
            "G-61|base attribution returned a different revision seen on the first close",
            "G-61|widened run did not prove a nonempty clean delivery after base attribution returned a different revision",
        ];
        let rows: String = legacy.iter().map(|key| format!("{}\n", serde_json::json!({ "at": now, "key": key }))).collect();
        std::fs::write(ledger.path().join(super::REPORT_LEDGER), rows).unwrap();
        let reports = [
            format!("{close} Timing inclusive: occurred 3 consecutive times, once during batch_receipt. [G-55]"),
            format!("{close} It recurred on an idle host with nothing else running. [G-55]"),
            format!("{attribution} while proving the web delivery on a busy host"),
            format!("{attribution} again after rebasing onto main"),
            // A different refusal under the same gate keeps its own count.
            format!("{widened} after the rebase"),
        ];
        let counts: Vec<usize> = reports
            .iter()
            .map(|actual| {
                let key = RefusalFingerprint::of(actual).unwrap();
                super::record_report(ledger.path(), &key, "agile-dragon-9", "unassigned", "t", now).unwrap()
            })
            .collect();

        assert_eq!(counts, [1, 2, 2, 3, 2]);
    }

    #[test]
    fn path_heavy_headlines_are_not_distinctive() {
        for path in ["apps/backend/src/items/service", "comment-analytics.service.ts", "`/tmp/service`:"] {
            assert!(RefusalFingerprint::of(&format!("cannot parse file {path}")).is_none());
        }
    }
}
