//! Close-reason and proof-note text parsing: cited tmpfs receipts, gate
//! decisions, and the platform and loaded proof evidence a note carries.

use super::*;

/// Words that mark a nearby path as *cited evidence* rather than as subject
/// matter being discussed. Deliberately nouns and reporting verbs — not
/// prepositions like "at"/"in"/"under", which appear in ordinary prose about
/// directories and would re-create the false positive this list exists to fix.
const PROOF_CUE_WORDS: &[&str] = &[
    "artifact",
    "artifacts",
    "evidence",
    "log",
    "logs",
    "output",
    "proof",
    "receipt",
    "receipts",
    "recorded",
    "results",
    "saved",
    "screenshot",
    "screenshots",
    "stored",
    "transcript",
    "written",
];

/// How many tokens before a path are searched for a [`PROOF_CUE_WORDS`] hit.
/// Wide enough for "full transcript saved to <path>", narrow enough that a cue
/// word elsewhere in the same sentence does not reach across a clause.
const PROOF_CUE_WINDOW: usize = 5;

/// Return a durable-proof path under tmpfs **cited as evidence** in a
/// task-close reason.
///
/// This deliberately inspects only the close reason, which workers use to
/// claim their proof. It must not scan task notes: tasks can legitimately
/// discuss `/tmp` (including the incident that introduced this guard), and
/// treating that prose as a close failure would make the gate unusable.
///
/// ROOT CAUSE of cas-8a9e: matching *any* `/tmp/` token did exactly that to the
/// close reason too. Closing cas-647c was rejected because its reason explained
/// why a new temp-skip rule had to be narrow — "every TestEnvGuard fixture HOME
/// is a `/tmp/.tmpXXXX` directory" — while citing its real proof under the
/// durable artifacts root. Nothing ephemeral was ever offered as evidence; the
/// worker had to reword a design rationale to get past a receipt gate. That is
/// the same unclearable-warning shape the surrounding epic is about.
///
/// So a tmpfs path is only a receipt when it is *presented* as one:
/// - a [`PROOF_CUE_WORDS`] hit within [`PROOF_CUE_WINDOW`] tokens before it, or
/// - it opens a line or list item, where a bare path reads as a citation.
///
/// Failing both, the path is still rejected when the reason cites no durable
/// artifact at all — then it is the only evidence on offer, whatever the prose
/// around it says. The guard therefore never gets weaker for a close that has
/// nothing durable behind it, and a genuinely cited tmpfs receipt is caught
/// even when the same reason also names an artifacts-root path.
pub(super) fn tmpfs_receipt_path_in_close_reason(
    reason: &str,
    artifacts_root: Option<&std::path::Path>,
) -> Option<String> {
    let mut first_tmpfs_path = None;

    for line in reason.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let opening = line_opening_token_index(&tokens);
        for (index, token) in tokens.iter().enumerate() {
            let Some(path) = tmpfs_path_token(token) else {
                continue;
            };
            if first_tmpfs_path.is_none() {
                first_tmpfs_path = Some(path.clone());
            }
            let cited_as_proof = opening == Some(index)
                || tokens[index.saturating_sub(PROOF_CUE_WINDOW)..index]
                    .iter()
                    .any(|prior| is_proof_cue(prior));
            if cited_as_proof {
                return Some(path);
            }
        }
    }

    if cites_durable_artifact(reason, artifacts_root) {
        return None;
    }
    first_tmpfs_path
}

/// Strip the punctuation a path picks up from surrounding prose or markup.
///
/// `.` is only trimmed as a single trailing character — sentence punctuation
/// after a cited path — because it is otherwise part of most filenames, and a
/// name that genuinely ends in `.` does not occur in practice. Without this the
/// rejection message quotes `/tmp/run.log.` and the operator cannot tell
/// whether the trailing dot is part of the path it is complaining about.
pub(super) fn strip_path_punctuation(token: &str) -> &str {
    let trimmed = token.trim_matches(|ch: char| "(),[]{}<>\"'`;:*".contains(ch));
    trimmed.strip_suffix('.').unwrap_or(trimmed)
}

fn tmpfs_path_token(token: &str) -> Option<String> {
    let path = strip_path_punctuation(token);
    (path.starts_with("/tmp/") || path.starts_with("/private/tmp/")).then(|| path.to_string())
}

fn is_proof_cue(token: &str) -> bool {
    let word = token
        .trim_matches(|ch: char| !ch.is_ascii_alphanumeric())
        .to_ascii_lowercase();
    PROOF_CUE_WORDS.contains(&word.as_str())
}

/// Index of the token that opens a line's content once list markers are
/// skipped, so `- /tmp/demo.md` is recognised as a citation.
fn line_opening_token_index(tokens: &[&str]) -> Option<usize> {
    let mut index = 0;
    while index < tokens.len() && is_list_marker(tokens[index]) {
        index += 1;
    }
    (index < tokens.len()).then_some(index)
}

fn is_list_marker(token: &str) -> bool {
    matches!(token, "-" | "*" | "+" | ">" | "•")
        || token
            .strip_suffix('.')
            .or_else(|| token.strip_suffix(')'))
            .is_some_and(|prefix| {
                !prefix.is_empty() && prefix.chars().all(|ch| ch.is_ascii_digit())
            })
}

/// Does the reason name a path under the durable artifacts root?
///
/// Accepts the configured root and the conventional `~/.cas/artifacts/`
/// spelling, because the check only ever *withholds* a fallback rejection —
/// a path genuinely cited as a tmpfs receipt is caught before this runs.
fn cites_durable_artifact(reason: &str, artifacts_root: Option<&std::path::Path>) -> bool {
    let configured = artifacts_root
        .map(|root| root.to_string_lossy().trim_end_matches('/').to_string())
        .filter(|root| !root.is_empty());
    reason.split_whitespace().any(|token| {
        let path = strip_path_punctuation(token);
        if path.starts_with("~/.cas/artifacts/") || path.contains("/.cas/artifacts/") {
            return true;
        }
        configured.as_deref().is_some_and(|root| {
            path.len() > root.len() && path.starts_with(root) && path.as_bytes()[root.len()] == b'/'
        })
    })
}

/// Resolve the durable artifacts root for close-reason inspection. Best
/// effort: an unreadable config simply means the conventional spelling is the
/// only durable citation recognised.
pub(super) fn close_reason_artifacts_root(cas_root: &std::path::Path) -> Option<std::path::PathBuf> {
    let config = crate::config::Config::load(cas_root).ok()?;
    Some(crate::config::resolved_factory_artifacts_root(
        config.factory().artifacts_root.as_deref(),
    ))
}

pub(super) fn has_recorded_gate_decision(notes: &str) -> bool {
    notes.lines().any(|line| {
        line.strip_prefix('[')
            .and_then(|line| line.split_once("] ✅ DECISION "))
            .is_some_and(|(_, decision)| !decision.trim().is_empty())
    })
}

fn contains_word(text: &str, word: &str) -> bool {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .any(|token| token == word)
}

fn proof_field_tokens(field: &str) -> Vec<&str> {
    field
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect()
}

// Keep assignments visible: dropping '=' turns `jobs=16 loops=2` into
// adjacent `16 loops` and lets the loops field borrow the jobs value.
fn proof_numeric_tokens(field: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, character) in field.char_indices() {
        if character.is_ascii_alphanumeric() || character == '_' {
            start.get_or_insert(index);
        } else {
            if let Some(start) = start.take() {
                tokens.push(&field[start..index]);
            }
            if matches!(character, '=' | ':') {
                tokens.push(&field[index..index + 1]);
            }
        }
    }
    if let Some(start) = start {
        tokens.push(&field[start..]);
    }
    tokens
}

fn is_proof_numeric_label(token: &str) -> bool {
    matches!(
        token,
        "j" | "jobs"
            | "parallelism"
            | "concurrency"
            | "loop"
            | "loops"
            | "run"
            | "runs"
            | "iteration"
            | "iterations"
            | "time"
            | "times"
    )
}

fn has_adjacent_number<F>(text: &str, label: &str, predicate: F) -> bool
where
    F: Fn(u32) -> bool,
{
    text.split([';', ',', '|']).any(|field| {
        let tokens = proof_numeric_tokens(field);
        let mut owned = vec![false; tokens.len()];
        for (index, token) in tokens.iter().enumerate() {
            if !is_proof_numeric_label(token) {
                continue;
            }
            let number_at = |index: usize| {
                tokens
                    .get(index)
                    .and_then(|token| token.parse::<u32>().ok())
                    .map(|number| (index, number))
            };
            let value = if tokens
                .get(index + 1)
                .is_some_and(|token| matches!(*token, "=" | ":"))
            {
                // Explicit fields take only their own right-hand value.
                number_at(index + 2)
            } else {
                // Prefer an unclaimed preceding prose value ("16 jobs 3
                // loops"). Otherwise consume the following value ("jobs 16
                // loops 3"). A value cannot belong to both labels.
                index
                    .checked_sub(1)
                    .filter(|previous| {
                        !owned[*previous]
                            && !previous
                                .checked_sub(1)
                                .is_some_and(|before| matches!(tokens[before], "=" | ":"))
                    })
                    .and_then(number_at)
                    .or_else(|| number_at(index + 1))
            };
            if let Some((index, number)) = value {
                owned[index] = true;
                if *token == label && predicate(number) {
                    return true;
                }
            }
        }
        false
    })
}

fn has_adjacent_words(text: &str, words: &[&str]) -> bool {
    text.split([';', ',', '|']).any(|field| {
        let tokens = proof_field_tokens(field);
        tokens.windows(words.len()).any(|window| window == words)
    })
}

fn proof_labeled_values(text: &str, label: &str) -> Vec<String> {
    // Keep underscores inside command/test names instead of treating them as
    // field separators. A test named `...failure_cause` is not a result field.
    let mut values = Vec::new();
    for field in text.split([';', ',', '|']) {
        let words = field.split_whitespace().collect::<Vec<_>>();
        for (index, word) in words.iter().enumerate() {
            let word = word.trim_start_matches(['(', '[']);
            let value = if word == label {
                words.get(index + 1).copied()
            } else if let Some(rest) = word
                .strip_prefix(label)
                .and_then(|rest| rest.strip_prefix([':', '=']))
            {
                (!rest.is_empty())
                    .then_some(rest)
                    .or_else(|| words.get(index + 1).copied())
            } else {
                None
            };
            if let Some(value) = value {
                let value = if value == "code" {
                    words.get(index + 2).copied().unwrap_or(value)
                } else if value == "non" && words.get(index + 2).copied() == Some("zero") {
                    "nonzero"
                } else {
                    value
                };
                values.push(value.trim_matches(['(', ')', '[', ']', '.']).to_string());
            }
        }
    }
    values
}

pub(super) fn has_passing_result(lower: &str) -> bool {
    const SUCCESS: &[&str] = &[
        "pass", "passed", "passing", "success", "successful", "green",
    ];
    const FAILURE: &[&str] = &["fail", "failed", "failure", "error"];
    let results = proof_labeled_values(lower, "result");
    let statuses = proof_labeled_values(lower, "exit")
        .into_iter()
        .chain(proof_labeled_values(lower, "status"))
        .collect::<Vec<_>>();
    let bare = lower.split([';', ',', '|']).map(str::trim).collect::<Vec<_>>();
    if results.iter().any(|result| FAILURE.contains(&result.as_str()))
        || statuses.iter().any(|status| {
            matches!(status.as_str(), "nonzero" | "non-zero")
                || status.parse::<u32>().is_ok_and(|code| code != 0)
        })
        || bare.iter().any(|field| {
            FAILURE.contains(field)
                || SUCCESS.iter().any(|word| {
                    *field == format!("not {word}") || *field == format!("no {word}")
                })
        })
    {
        return false;
    }
    results.iter().any(|result| SUCCESS.contains(&result.as_str()))
        || statuses.iter().any(|status| status == "0")
        || bare.iter().any(|field| SUCCESS.contains(field))
}

fn has_platform_command(lower: &str) -> bool {
    // The command may be from any repository ecosystem. Keep the fallback
    // structured (`command:`/`command=`) so arbitrary prose cannot satisfy the
    // command requirement merely by mentioning the word "command".
    const COMMANDS: &[&str] = &[
        "bazel", "bun", "cargo", "cmake", "deno", "dotnet", "go", "gradle", "java",
        "just", "make", "meson", "mix", "mvn", "node", "npm", "ninja", "pnpm", "pytest",
        "python", "python3", "ruby", "swift", "swiftc", "xcodebuild", "xcrun", "yarn",
    ];
    if COMMANDS
        .iter()
        .any(|command| proof_field_tokens(lower).contains(command))
    {
        return true;
    }

    lower.split([';', ',', '|']).any(|field| {
        ["command:", "command="]
            .iter()
            .find_map(|marker| field.split_once(marker).map(|(_, remainder)| remainder))
            .map(str::trim)
            .and_then(|command| proof_field_tokens(command).first().copied())
            .is_some_and(|command| {
                !matches!(
                    command,
                    "pass" | "passed" | "success" | "successful" | "exit" | "status" | "result"
                )
            })
    })
}

fn has_platform_marker(lower: &str, required_platform: &str) -> bool {
    if required_platform == "Linux" {
        let mut platforms = lower
            .split([';', ',', '|'])
            .filter_map(|field| field.trim().strip_prefix("platform="));
        return platforms.next() == Some("linux") && platforms.next().is_none();
    }
    contains_word(lower, "macos")
}

pub(super) fn has_target_scope(lower: &str) -> bool {
    // Structured Rust scope must still declare the whole target. Non-Rust
    // scope is explicit or uses a named runner; keep all legacy prose forms.
    loaded_proof::has_structured_target_scope(lower) || [
        &["whole", "target"][..],
        &["entire", "target"],
        &["full", "target"],
        &["all", "target"],
        &["non", "rust", "target"],
        &["whole", "suite"],
        &["entire", "suite"],
        &["full", "suite"],
    ]
    .iter()
    .any(|words| has_adjacent_words(lower, words))
}

pub(super) fn has_parallelism_16(lower: &str) -> bool {
    lower.split([';', ',', '|']).any(|field| {
        let tokens = proof_field_tokens(field);
        tokens.iter().any(|token| *token == "j16")
            || tokens
                .windows(2)
                .any(|window| window[0] == "j" && window[1] == "16")
    }) || has_adjacent_number(lower, "jobs", |number| number == 16)
        || has_adjacent_number(lower, "parallelism", |number| number == 16)
        || has_adjacent_number(lower, "concurrency", |number| number == 16)
}

pub(super) fn has_at_least_three_runs(lower: &str) -> bool {
    const LABELS: &[&str] = &[
        "loop",
        "loops",
        "run",
        "runs",
        "iteration",
        "iterations",
        "time",
        "times",
    ];
    // A stated low count is decisive even if another token resembles a
    // repetition shorthand, or a later field claims a larger count.
    if lower.split([';', ',', '|']).any(|field| {
        proof_numeric_tokens(field).windows(3).any(|window| {
            LABELS.contains(&window[0])
                && matches!(window[1], "=" | ":")
                && window[2].parse::<u32>().is_ok_and(|number| number < 3)
        })
    }) {
        return false;
    }
    if has_adjacent_words(lower, &["1", "2", "3"]) {
        return true;
    }
    if lower.split([';', ',', '|']).any(|field| {
        let tokens = proof_numeric_tokens(field);
        tokens.iter().enumerate().any(|(index, token)| {
            if token
                .strip_suffix('x')
                .and_then(|number| number.parse::<u32>().ok())
                .is_some_and(|number| number >= 3)
            {
                return true;
            }
            // xN is the receipt's parallelism repetition suffix, not an
            // arbitrary host/architecture token. Keep underscores intact.
            let bound_to_parallelism = index.checked_sub(1).is_some_and(|previous| {
                tokens[previous] == "j16"
                    || (tokens[previous] == "16"
                        && previous.checked_sub(1).is_some_and(|label| {
                            matches!(tokens[label], "j" | "jobs" | "parallelism" | "concurrency")
                                || (matches!(tokens[label], "=" | ":")
                                    && label.checked_sub(1).is_some_and(|label| {
                                        matches!(
                                            tokens[label],
                                            "jobs" | "parallelism" | "concurrency"
                                        )
                                    }))
                        }))
            });
            bound_to_parallelism
                && token
                    .strip_prefix('x')
                    .and_then(|number| number.parse::<u32>().ok())
                    .is_some_and(|number| number >= 3)
        })
    }) {
        return true;
    }

    LABELS.iter().any(|label| {
        has_adjacent_number(lower, label, |number| number >= 3)
            || has_adjacent_words(lower, &["three", label])
    })
}

pub(super) fn platform_proof_missing_evidence(proofs: &[String], required_platform: &str) -> Option<Vec<&'static str>> {
    let (mut has_note, mut has_platform, mut has_command, mut has_result) =
        (false, false, false, false);
    for receipt in proofs.iter().map(|receipt| receipt.to_ascii_lowercase().replace('\n', ";")) {
        has_note = true;
        let platform = has_platform_marker(&receipt, required_platform);
        let command = has_platform_command(&receipt);
        let result = has_passing_result(&receipt);
        if platform && command && result {
            return None;
        }
        has_platform |= platform;
        has_command |= command;
        has_result |= result;
    }
    if !has_note {
        return Some(vec!["typed note_type=platform_proof"]);
    }

    let mut missing = Vec::new();
    if !has_platform {
        missing.push(if required_platform == "Linux" {
            "platform=linux marker"
        } else {
            "macOS marker"
        });
    }
    if !has_command {
        missing.push("recognized platform command (for example cargo or xcodebuild)");
    }
    if !has_result {
        missing.push("passing result (PASS, SUCCESS, exit 0, or status 0)");
    }
    if missing.is_empty() {
        missing.push("all required evidence on the same typed note");
    }
    Some(missing)
}

/// A loaded proof must cover the complete target, use 16-way parallelism, and
/// repeat the run at least three times. Rust and non-Rust receipts use the same
/// typed contract while retaining common wording variants.
pub(super) fn has_loaded_proof_note(notes: &str) -> bool {
    loaded_proof::assess_notes(notes).any(|fields| fields.complete())
}

pub(super) fn loaded_proof_missing_evidence(notes: &str) -> String {
    loaded_proof::missing_evidence(notes)
}
