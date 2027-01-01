//! Attribute missing delivery lines to explicit later edits, including side
//! branches merged into the target. A file touch alone cannot prove evolution.
use std::path::Path;
use crate::bounded_process::Command;
use super::epic_measurement::CommandExt as _;

#[cfg(any(test, feature = "test-support"))]
pub static USE_SHARED_WALK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg(any(test, feature = "test-support"))]
pub static USE_PARALLEL_PROOF_CACHE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg(test)]
#[path = "delivery_evolution_tests.rs"]
mod tests;

#[derive(Default, Clone)]
struct Hunk {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    removed: Vec<String>,
    added: Vec<String>,
}

fn text(repo: &Path, args: &[&str]) -> Result<String, String> {
    super::epic_measurement::check()?;
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .measurement_output()
        .map_err(|error| format!("failed to inspect delivery line history: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Git could not inspect delivery line history (exit {})",
            output.status
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| "delivery line history is not UTF-8".into())
}

/// [`text`], asked once per delivery check. Every revision in `args` must be a
/// full commit id.
fn text_once(repo: &Path, args: &[&str]) -> Result<String, String> {
    super::epic_measurement::check()?;
    crate::git_evidence::asked_once(repo, args, || text(repo, args))
}

/// A worktree merge deliberately keeps the target bundle, then the merged
/// tree's regeneration script commits its replacement. Dist-only handoff tips
/// have no source in their immediate diff, so measure the source range from
/// the integrating merge base instead. Commit text alone is insufficient:
/// bind it to the direct merge parent, the generated-only diff, the final
/// target path setters, and surviving source effects. A landing merge that
/// restores the lane's own tested bundle needs no separate rebuild commit.
pub(super) fn worktree_regeneration_supersession(
    repo: &Path,
    anchor: &str,
    parent_branch: &str,
    paths: &[String],
) -> Option<(Vec<String>, String)> {
    if paths.is_empty() || paths.iter().any(|path| !path.starts_with("hub-web/dist/")) {
        return None;
    }
    let anchor = super::resolve_branch_sha(repo, &format!("{anchor}^{{commit}}"))?;
    let origin = format!("origin/{parent_branch}");
    let target = if super::git_ref_exists(repo, &origin)
        && super::git_commit_is_ancestor(repo, &anchor, &origin)
    {
        origin
    } else {
        parent_branch.to_string()
    };
    let target = super::resolve_branch_sha(repo, &format!("{target}^{{commit}}"))?;
    if !super::git_commit_is_ancestor(repo, &anchor, &target) {
        return None;
    }
    let history = text(
        repo,
        &[
            "log",
            "--ancestry-path",
            "--fixed-strings",
            "--grep=build(hub-web): regenerate dist from merged sources",
            "--format=%H%x1f%B%x1e",
            &format!("{anchor}..{target}"),
            "--",
        ],
    )
    .ok()?;
    let mut rebuilds = Vec::new();
    for record in history.split('\u{1e}') {
        let Some((sha, message)) = record.trim().split_once('\u{1f}') else {
            continue;
        };
        if message.lines().next() != Some("build(hub-web): regenerate dist from merged sources") {
            continue;
        }
        let parents = text(repo, &["rev-list", "--parents", "-n", "1", sha]).ok()?;
        let parents: Vec<_> = parents.split_whitespace().collect();
        if parents.len() != 2 {
            continue;
        }
        let merged = parents[1];
        let provenance = format!(
            "Rebuilt by scripts/regenerate-generated-artifacts.sh after merging {} (cas-0c988).",
            &merged[..9],
        );
        if !message.lines().any(|line| line == provenance) {
            continue;
        }
        let merge_parents = text(repo, &["rev-list", "--parents", "-n", "1", merged]).ok()?;
        let merge_parents: Vec<_> = merge_parents.split_whitespace().collect();
        if merge_parents.len() != 3 {
            continue;
        }
        if !dist_only_change(repo, merged, sha)? {
            continue;
        }
        rebuilds.push((
            sha.to_string(),
            merge_parents[1].to_string(),
            merge_parents[2].to_string(),
        ));
    }
    // Later manual edits/deletions cannot borrow an older regeneration's
    // authority. Different output paths may be set by different rebuilds.
    let mut setters = Vec::new();
    for path in paths {
        let setter = text(
            repo,
            &[
                "log",
                "-1",
                "--first-parent",
                "--format=%H",
                &target,
                "--",
                path,
            ],
        )
        .ok()?;
        let setter = setter.trim();
        if !rebuilds.iter().any(|(sha, _, _)| sha == setter) {
            rebuilds.push(landing_restoring_bundle(repo, &anchor, setter)?);
        }
        if !setters.iter().any(|sha| sha == setter) {
            setters.push(setter.to_string());
        }
    }
    for (_, first, second) in &rebuilds {
        // Find where this delivery entered the target, not a later sibling's
        // integration whose merge base already includes the delivery.
        if super::git_commit_is_ancestor(repo, &anchor, first)
            || !super::git_commit_is_ancestor(repo, &anchor, second)
        {
            continue;
        }
        let base = text(repo, &["merge-base", first, &anchor]).ok()?;
        let changed = text(
            repo,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                base.trim(),
                &anchor,
                "--",
            ],
        )
        .ok()?;
        let sources: Vec<_> = changed
            .split('\0')
            .filter(|path| !path.is_empty() && !super::regenerable_build_artifact(repo, path))
            .collect();
        if sources.is_empty() {
            continue;
        }
        let source_present = sources.iter().all(|path| {
            text(
                repo,
                &[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    &anchor,
                    &target,
                    "--",
                    path,
                ],
            )
            .is_ok_and(|changed| changed.is_empty())
                || matches!(
                    line_content_presence(repo, base.trim(), &anchor, &target, path),
                    Ok(Some(
                        super::DeliveryContentPresence::Present { .. }
                            | super::DeliveryContentPresence::Superseded { .. }
                    ))
                )
        });
        if source_present {
            return Some((
                setters.clone(),
                format!(
                    "worktree_merge regeneration supersedes {} at commit(s) {}; source path(s) {} from delivery `{anchor}` are present on target `{target}` (cas-c765)",
                    paths.join(", "),
                    setters.join(", "),
                    sources.join(", "),
                ),
            ));
        }
    }
    None
}

fn dist_only_change(repo: &Path, from: &str, to: &str) -> Option<bool> {
    let changed = text(
        repo,
        &["diff", "--name-only", "--no-renames", "-z", from, to, "--"],
    )
    .ok()?;
    Some(
        !changed.is_empty()
            && changed
                .split_terminator('\0')
                .all(|path| path.starts_with("hub-web/dist/")),
    )
}

/// A handoff can reset dist to the target's bundle. Only its direct landing
/// merge may restore the exact source and bundle from before that reset.
fn landing_restoring_bundle(
    repo: &Path,
    anchor: &str,
    setter: &str,
) -> Option<(String, String, String)> {
    let parents = text(repo, &["rev-list", "--parents", "-n", "1", setter]).ok()?;
    let parents: Vec<_> = parents.split_whitespace().collect();
    let [merge, first, second] = parents[..] else {
        return None;
    };
    if second != anchor || super::git_commit_parent_count(repo, anchor) != 1 {
        return None;
    }
    let before = format!("{anchor}^");
    let tree = |commit: &str, path: &str| {
        super::resolve_branch_sha(repo, &format!("{commit}:{path}"))
    };
    if !dist_only_change(repo, &before, anchor)?
        || tree(anchor, "hub-web/dist")? != tree(first, "hub-web/dist")?
        || tree(merge, "hub-web")? != tree(&before, "hub-web")?
    {
        return None;
    }
    Some((merge.to_string(), first.to_string(), second.to_string()))
}

fn span(field: &str) -> Option<(usize, usize)> {
    let (start, count) = field[1..].split_once(',').unwrap_or((&field[1..], "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}

fn hunks(repo: &Path, left: &str, right: &str, path: &str) -> Result<Vec<Hunk>, String> {
    let patch = text(
        repo,
        &[
            "diff",
            "--unified=0",
            "--no-renames",
            left,
            right,
            "--",
            path,
        ],
    )?;
    parse_hunks(&patch)
}

fn parse_hunks(patch: &str) -> Result<Vec<Hunk>, String> {
    if patch.contains("Binary files ") || patch.contains("GIT binary patch") {
        return Err("binary delivery evolution cannot be attributed to line ranges".into());
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    for line in patch.lines() {
        if line.starts_with("@@ ") {
            let fields: Vec<_> = line.split_whitespace().collect();
            let (old_start, old_count) = span(fields[1]).ok_or("invalid old hunk range")?;
            let (new_start, new_count) = span(fields[2]).ok_or("invalid new hunk range")?;
            hunks.push(Hunk {
                old_start,
                old_count,
                new_start,
                new_count,
                ..Hunk::default()
            });
        } else if let Some(hunk) = hunks.last_mut() {
            if let Some(line) = line.strip_prefix('-') {
                hunk.removed.push(line.trim().to_string());
            } else if let Some(line) = line.strip_prefix('+') {
                hunk.added.push(line.trim().to_string());
            }
        }
    }
    Ok(hunks)
}

// Git may split a local loop rewrite into a replacement and a deletion
// separated only by its closing brace. At ordinary commits, keep that
// complete changed block together; never join across executable context or
// apply this normalization at a merge.
fn ordinary_hunks(repo: &Path, left: &str, right: &str, path: &str) -> Result<Vec<Hunk>, String> {
    normalize_ordinary(repo, left, path, hunks(repo, left, right, path)?)
}

fn normalize_ordinary(
    repo: &Path,
    left: &str,
    path: &str,
    raw: Vec<Hunk>,
) -> Result<Vec<Hunk>, String> {
    if !raw.windows(2).any(|pair| {
        pair[0].old_count > 0
            && pair[0].new_count > 0
            && pair[1].old_count > 0
            && pair[1].new_count == 0
            && pair[1].old_start == pair[0].old_start + pair[0].old_count + 1
    }) {
        return Ok(raw);
    }
    let contents = text(repo, &["show", &format!("{left}:{path}")])?;
    let lines: Vec<_> = contents.lines().map(str::trim).collect();
    let mut merged: Vec<Hunk> = Vec::new();
    for hunk in raw {
        if let Some(previous) = merged.last_mut() {
            let old_end = previous.old_start + previous.old_count;
            let new_end = previous.new_start + previous.new_count;
            if previous.old_count > 0
                && previous.new_count > 0
                && hunk.old_count > 0
                && hunk.new_count == 0
                && hunk.old_start == old_end + 1
                && hunk.new_start == new_end
                && lines.get(old_end - 1) == Some(&"}")
            {
                previous.removed.push("}".into());
                previous.added.push("}".into());
                previous.old_count += 1 + hunk.old_count;
                previous.new_count += 1;
                previous.removed.extend(hunk.removed);
                continue;
            }
        }
        merged.push(hunk);
    }
    Ok(merged)
}

fn meaningful(line: &str) -> bool {
    line.chars().any(|c| c.is_alphanumeric())
}

#[derive(Clone)]
struct OwnedLines {
    positions: Vec<usize>,
    commits: Vec<String>,
    baseline: std::sync::Arc<Baseline>,
}

/// The meaningful lines a delivery hunk replaced. Every line owner of that
/// hunk shares one copy and its lookup set (cas-0e29e: a per-owner copy was
/// O(owners x baseline) per walked edge).
#[derive(Default)]
struct Baseline {
    lines: Vec<String>,
    set: std::collections::HashSet<String>,
}

impl Baseline {
    fn new(lines: Vec<String>) -> Self {
        Self { set: lines.iter().cloned().collect(), lines }
    }
}

/// cas-0e29e: every owner of an edge asks which added lines of its changed
/// hunk retain its owned line. Re-tokenizing each (owned, added) pair made a
/// hunk cost O(owned x added) tokenizations per owner. Each hunk touched by
/// an owner is tokenized once per edge instead, and only added lines holding
/// every token of the owned line (its rarest token's postings) are checked.
struct EdgeIndex<'a> {
    changes: &'a [Hunk],
    resolution_parent_lines: Option<&'a std::collections::HashSet<String>>,
    hunks: Vec<std::sync::OnceLock<HunkIndex<'a>>>,
}

struct HunkIndex<'a> {
    removed: Vec<Vec<&'a str>>,
    added: Vec<Vec<&'a str>>,
    /// Ascending added-line indices containing each token.
    by_token: std::collections::HashMap<&'a str, Vec<usize>>,
    /// Ascending added-line indices of each exact line.
    by_line: std::collections::HashMap<&'a str, Vec<usize>>,
    /// Earlier removed lines equal to each removed line.
    occurrence: Vec<usize>,
    meaningful_added: Vec<&'a String>,
    /// Some added line is meaningful and absent from the resolution parents.
    novel_resolution_line: bool,
    /// Added lines retaining each removed line, without and with merge-union
    /// context. Every owner of a removed line, in every walked owner group,
    /// gets the same answer on one edge, so it is computed once (cas-0e29e).
    retained: [Vec<std::sync::OnceLock<Vec<usize>>>; 2],
}

impl<'a> EdgeIndex<'a> {
    fn new(changes: &'a [Hunk], resolution_parent_lines: Option<&'a std::collections::HashSet<String>>) -> Self {
        let hunks = changes.iter().map(|_| std::sync::OnceLock::new()).collect();
        Self { changes, resolution_parent_lines, hunks }
    }

    fn hunk(&self, index: usize) -> &HunkIndex<'a> {
        self.hunks[index].get_or_init(|| {
            let hunk = &self.changes[index];
            let added: Vec<_> = hunk.added.iter().map(|line| tokens(line)).collect();
            let mut by_token: std::collections::HashMap<&str, Vec<usize>> = Default::default();
            for (position, line) in added.iter().enumerate() {
                for token in line {
                    let postings = by_token.entry(*token).or_default();
                    if postings.last() != Some(&position) {
                        postings.push(position);
                    }
                }
            }
            let mut by_line: std::collections::HashMap<&str, Vec<usize>> = Default::default();
            for (position, line) in hunk.added.iter().enumerate() {
                by_line.entry(line.as_str()).or_default().push(position);
            }
            let mut seen: std::collections::HashMap<&str, usize> = Default::default();
            let occurrence = hunk.removed.iter().map(|line| {
                let count = seen.entry(line.as_str()).or_default();
                *count += 1;
                *count - 1
            }).collect();
            let meaningful_added: Vec<_> = hunk.added.iter().filter(|line| meaningful(line)).collect();
            let novel_resolution_line = self.resolution_parent_lines.is_some_and(|parents| {
                meaningful_added.iter().any(|line| !parents.contains(*line))
            });
            let retained = [0, 1].map(|_| hunk.removed.iter().map(|_| std::sync::OnceLock::new()).collect());
            HunkIndex {
                removed: hunk.removed.iter().map(|line| tokens(line)).collect(),
                added, by_token, by_line, occurrence, meaningful_added, novel_resolution_line, retained,
            }
        })
    }
}

impl HunkIndex<'_> {
    /// Ascending added lines that may retain removed line `old`: each holds
    /// every token of it, or equals it when it has none.
    fn token_candidates(&self, old: usize, line: &str) -> &[usize] {
        let wanted = &self.removed[old];
        if wanted.is_empty() {
            return self.by_line.get(line).map_or(&[], Vec::as_slice);
        }
        wanted
            .iter()
            .map(|token| self.by_token.get(token).map_or(&[][..], Vec::as_slice))
            .min_by_key(|postings| postings.len())
            .unwrap_or(&[])
    }
}

pub(super) fn is_revert_message(message: &str) -> bool {
    let lower = message.trim_start().to_ascii_lowercase();
    lower.starts_with("revert ")
        || lower.starts_with("revert:")
        || lower
            .lines()
            .any(|line| line.trim_start().starts_with("this reverts commit "))
}

#[cfg(test)]
thread_local! {
    static TOKENIZED_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn tokens(line: &str) -> Vec<&str> {
    #[cfg(test)]
    TOKENIZED_LINES.with(|count| count.set(count.get() + 1));
    line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
        .collect()
}

// A comma-separated identifier list is narrower than a token subsequence:
// calls, comments, operators, strings and duplicate members cannot qualify.
fn identifier_list(line: &str) -> Option<Vec<&str>> {
    if !line.contains(',') {
        return None;
    }
    let items: Vec<_> = line
        .strip_suffix(',')
        .unwrap_or(line)
        .split(',')
        .map(str::trim)
        .collect();
    let mut seen = std::collections::HashSet::new();
    for item in &items {
        let mut chars = item.chars();
        if !chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            || !seen.insert(*item)
        {
            return None;
        }
    }
    Some(items)
}

fn ordered_subset(left: &[&str], right: &[&str]) -> bool {
    let mut cursor = 0;
    left.iter().all(|item| {
        let Some(offset) = right[cursor..]
            .iter()
            .position(|candidate| candidate == item)
        else {
            return false;
        };
        cursor += offset + 1;
        true
    })
}

struct MergeUnionContext<'a> {
    base_to_prior: &'a [Hunk],
    base_to_other: &'a [Hunk],
}

#[derive(PartialEq, Eq)]
struct LexicalEdit {
    start: usize,
    end: usize,
    added: String,
}

fn lexemes(line: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut previous = None;
    for (index, c) in line.char_indices() {
        let class = if c.is_alphanumeric() || c == '_' {
            0
        } else if c.is_whitespace() {
            1
        } else {
            2
        };
        if index > start && (previous != Some(class) || class == 2) {
            result.push(&line[start..index]);
            start = index;
        }
        previous = Some(class);
    }
    if start < line.len() {
        result.push(&line[start..]);
    }
    result
}

fn lexical_edits(base: &[&str], changed: &[&str]) -> Option<Vec<LexicalEdit>> {
    if (base.len() + 1).checked_mul(changed.len() + 1)? > 1_000_000 {
        return None;
    }
    let mut lengths = vec![vec![0usize; changed.len() + 1]; base.len() + 1];
    for i in (0..base.len()).rev() {
        for j in (0..changed.len()).rev() {
            lengths[i][j] = if base[i] == changed[j] {
                lengths[i + 1][j + 1] + 1
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut edits = Vec::new();
    let mut pending: Option<LexicalEdit> = None;
    while i < base.len() || j < changed.len() {
        if i < base.len() && j < changed.len() && base[i] == changed[j] {
            if let Some(edit) = pending.take() {
                edits.push(edit);
            }
            i += 1;
            j += 1;
        } else {
            let edit = pending.get_or_insert_with(|| LexicalEdit {
                start: i,
                end: i,
                added: String::new(),
            });
            if i < base.len() && (j == changed.len() || lengths[i + 1][j] >= lengths[i][j + 1]) {
                i += 1;
                edit.end = i;
            } else {
                edit.added.push_str(changed[j]);
                j += 1;
            }
        }
    }
    if let Some(edit) = pending {
        edits.push(edit);
    }
    Some(edits)
}

fn composed_parallel_line(base: &str, prior: &str, other: &str) -> Option<String> {
    let base = lexemes(base);
    let mut edits = lexical_edits(&base, &lexemes(prior))?;
    let side = lexical_edits(&base, &lexemes(other))?;
    if side.is_empty() {
        return None;
    }
    for edit in side {
        if !edits.contains(&edit) {
            edits.push(edit);
        }
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    let mut result = String::new();
    let mut cursor = 0;
    for (index, edit) in edits.iter().enumerate() {
        if index > 0 && edit.start <= cursor {
            return None;
        }
        result.push_str(&base[cursor..edit.start].concat());
        result.push_str(&edit.added);
        cursor = edit.end;
    }
    result.push_str(&base[cursor..].concat());
    Some(result)
}

fn additive_import_union(base: &str, prior: &str, other: &str, merged: &str) -> bool {
    fn parse(line: &str) -> Option<(Vec<&str>, &str)> {
        let (names, module) = line.strip_prefix("import {")?.split_once("} from ")?;
        let names: Vec<_> = names
            .trim()
            .trim_end_matches(',')
            .split(',')
            .map(str::trim)
            .collect();
        let mut unique = std::collections::HashSet::new();
        if names.iter().any(|name| {
            name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || !unique.insert(*name)
        }) {
            return None;
        }
        Some((names, module))
    }
    let Some((base_names, module)) = parse(base) else {
        return false;
    };
    let Some((prior_names, prior_module)) = parse(prior) else {
        return false;
    };
    let Some((other_names, other_module)) = parse(other) else {
        return false;
    };
    let Some((merged_names, merged_module)) = parse(merged) else {
        return false;
    };
    if module != prior_module
        || module != other_module
        || module != merged_module
        || prior_names.len() <= base_names.len()
        || other_names.len() <= base_names.len()
        || !base_names
            .iter()
            .all(|name| prior_names.contains(name) && other_names.contains(name))
    {
        return false;
    }
    let union: std::collections::HashSet<_> = prior_names
        .iter()
        .chain(other_names.iter())
        .copied()
        .collect();
    merged_names.len() == union.len() && merged_names.iter().all(|name| union.contains(name))
}

type ParallelEdits = std::collections::HashMap<usize, std::collections::HashMap<String, String>>;

// Different deliveries walk overlapping suffixes of the same history. The
// owner identity is irrelevant here: only its live positions affect the proof.
// Full immutable edge ids bind both the hunks and their merge-base context.
type ParallelProofKey = (std::path::PathBuf, String, String, String, String, String, Vec<usize>);
#[derive(Default)]
struct ParallelProofCache {
    entries: std::collections::HashMap<ParallelProofKey, ParallelEdits>,
    bytes: usize,
}
static PARALLEL_PROOFS: std::sync::OnceLock<std::sync::Mutex<ParallelProofCache>> =
    std::sync::OnceLock::new();
const PARALLEL_PROOF_BYTES: usize = 16 * 1024 * 1024;

fn parallel_edit_proofs(
    repo: &Path,
    merge: &str,
    prior: &str,
    base: &str,
    other: &str,
    path: &str,
    context: &MergeUnionContext<'_>,
    changes: &[Hunk],
    mut positions: Vec<usize>,
) -> Result<ParallelEdits, String> {
    positions.sort_unstable();
    positions.dedup();
    #[cfg(any(test, feature = "test-support"))]
    if !USE_PARALLEL_PROOF_CACHE.load(std::sync::atomic::Ordering::Relaxed) {
        return parallel_edit_proofs_uncached(repo, base, other, path, context, changes, &positions);
    }
    let key = (repo.to_path_buf(), merge.to_string(), prior.to_string(), base.to_string(),
        other.to_string(), path.to_string(), positions);
    let cache = PARALLEL_PROOFS.get_or_init(Default::default);
    if let Some(proofs) = cache.lock().ok().and_then(|cache| cache.entries.get(&key).cloned()) {
        return Ok(proofs);
    }
    // Errors (including exhausted measurement budgets) must remain retryable.
    let proofs = parallel_edit_proofs_uncached(repo, base, other, path, context, changes, &key.6)?;
    // Account for retained strings, positions and map buckets conservatively;
    // an oversized proof is returned without retaining it. Also bound entries.
    let bytes = std::mem::size_of::<ParallelProofKey>() + key.0.as_os_str().len()
        + key.1.len() + key.2.len() + key.3.len() + key.4.len() + key.5.len()
        + key.6.len() * std::mem::size_of::<usize>()
        + proofs.capacity() * 2 * std::mem::size_of::<(usize, std::collections::HashMap<String, String>)>()
        + proofs.values().map(|lines| {
            lines.capacity() * 2 * std::mem::size_of::<(String, String)>()
                + lines.iter().map(|(line, author)| line.len() + author.len()).sum::<usize>()
        }).sum::<usize>();
    if bytes <= PARALLEL_PROOF_BYTES && let Ok(mut cache) = cache.lock() {
        if cache.bytes + bytes > PARALLEL_PROOF_BYTES || cache.entries.len() >= WALK_CACHE_LIMIT {
            cache.entries.clear();
            cache.bytes = 0;
        }
        if !cache.entries.contains_key(&key) {
            cache.entries.insert(key, proofs.clone());
            cache.bytes += bytes;
        }
    }
    Ok(proofs)
}

fn parallel_edit_proofs_uncached(
    repo: &Path,
    base: &str,
    other: &str,
    path: &str,
    context: &MergeUnionContext<'_>,
    changes: &[Hunk],
    positions: &[usize],
) -> Result<ParallelEdits, String> {
    let mut proofs = ParallelEdits::new();
    // Each position's proof is independent of the others, so one call over
    // several owner groups' positions answers each group's own positions.
    for &position in positions {
        let Some(change) = changes.iter().find(|hunk| {
            hunk.old_count > 0
                && (hunk.old_start..hunk.old_start + hunk.old_count).contains(&position)
        }) else {
            continue;
        };
        let old = &change.removed[position - change.old_start];
        let mut offset = 0isize;
        let mut correspondence = None;
        let mut unmappable = false;
        for hunk in context.base_to_prior {
            if hunk.new_count > 0
                && (hunk.new_start..hunk.new_start + hunk.new_count).contains(&position)
            {
                if hunk.old_count == 1 && hunk.new_count == 1 {
                    correspondence = Some((hunk.old_start, hunk.removed[0].as_str()));
                } else {
                    unmappable = true;
                }
                break;
            }
            let precedes = if hunk.new_count == 0 {
                hunk.new_start < position
            } else {
                hunk.new_start + hunk.new_count <= position
            };
            if precedes {
                offset += hunk.old_count as isize - hunk.new_count as isize;
            }
        }
        if unmappable {
            continue;
        }
        let Some(base_position) = position.checked_add_signed(offset) else {
            continue;
        };
        let (base_position, baseline) = correspondence.unwrap_or((base_position, old.as_str()));
        let Some(side_hunk) = context.base_to_other.iter().find(|hunk| {
            hunk.old_count == 1
                && hunk.new_count == 1
                && hunk.old_start == base_position
                && hunk.removed[0] == baseline
        }) else {
            continue;
        };
        for (side_index, side_line) in side_hunk.added.iter().enumerate() {
            let composed = composed_parallel_line(baseline, old, side_line);
            let candidates: Vec<_> = change
                .added
                .iter()
                .filter(|new| {
                    *new != old
                        && (composed.as_ref() == Some(*new)
                            || additive_import_union(baseline, old, side_line, new))
                })
                .collect();
            if candidates.is_empty() {
                continue;
            }
            // Name the actual ordinary side edit, not the importing merge.
            // Its blamed line must be an added line in a surviving patch
            // replacing this exact base line, on a descendant side commit.
            let side_position = side_hunk.new_start + side_index;
            let blamed = text(
                repo,
                &[
                    "blame",
                    "--line-porcelain",
                    "-L",
                    &format!("{side_position},{side_position}"),
                    other,
                    "--",
                    path,
                ],
            )?;
            let header: Vec<_> = blamed
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            if header.len() < 3 {
                return Err("side line blame lacks a commit/range".into());
            }
            let commit = header[0];
            let original_position: usize =
                header[1].parse().map_err(|_| "invalid side blame range")?;
            if commit == base
                || !super::git_commit_is_ancestor(repo, base, commit)
                || !super::git_commit_is_ancestor(repo, commit, other)
            {
                continue;
            }
            let parents = text(repo, &["rev-list", "--parents", "-n", "1", commit])?;
            let parents: Vec<_> = parents.split_whitespace().collect();
            if parents.len() != 2
                || is_revert_message(&text_once(repo, &["show", "-s", "--format=%B", commit])?)
            {
                continue;
            }
            let authored = hunks(repo, parents[1], commit, path)?;
            if authored.iter().any(|hunk| {
                hunk.old_count == 1
                    && hunk.new_count == 1
                    && hunk.removed[0] == baseline
                    && original_position >= hunk.new_start
                    && hunk.added.get(original_position - hunk.new_start) == Some(side_line)
            }) {
                for new in candidates {
                    proofs
                        .entry(position)
                        .or_default()
                        .insert(new.clone(), commit.to_string());
                }
            }
        }
    }
    Ok(proofs)
}

impl MergeUnionContext<'_> {
    fn retains_list(&self, position: usize, old: &str, new: &str) -> bool {
        let Some(prior) = identifier_list(old) else {
            return false;
        };
        let Some(merged) = identifier_list(new) else {
            return false;
        };
        // The owned parent line must come from a changed single base line.
        // This keeps correspondence positional even when an adjacent list
        // line was inserted; a matching duplicate elsewhere proves nothing.
        let Some(prior_hunk) = self.base_to_prior.iter().find(|hunk| {
            hunk.new_count > 0
                && (hunk.new_start..hunk.new_start + hunk.new_count).contains(&position)
        }) else {
            return false;
        };
        if prior_hunk.old_count != 1
            || prior_hunk
                .added
                .get(position - prior_hunk.new_start)
                .map(String::as_str)
                != Some(old)
        {
            return false;
        }
        let Some(base_line) = prior_hunk.removed.first() else {
            return false;
        };
        let Some(base) = identifier_list(base_line) else {
            return false;
        };
        if base.len() >= prior.len() || !ordered_subset(&base, &prior) {
            // In particular, removing a baseline member and later restoring
            // it at a stale merge is never an additive union.
            return false;
        }
        let Some(other_hunk) = self.base_to_other.iter().find(|hunk| {
            hunk.old_count > 0
                && (hunk.old_start..hunk.old_start + hunk.old_count).contains(&prior_hunk.old_start)
        }) else {
            return false;
        };
        if other_hunk.old_count != 1 || other_hunk.removed.first() != Some(base_line) {
            return false;
        }
        let candidates: Vec<_> = other_hunk
            .added
            .iter()
            .filter_map(|line| identifier_list(line))
            .filter(|other| base.len() < other.len() && ordered_subset(&base, other))
            .collect();
        let [other] = candidates.as_slice() else {
            return false;
        };
        let union: std::collections::HashSet<_> =
            prior.iter().chain(other.iter()).copied().collect();
        merged.len() == union.len()
            && merged.iter().all(|item| union.contains(item))
            && ordered_subset(&prior, &merged)
            && ordered_subset(other, &merged)
    }
}

// Only ordinary edits may retain a generic line's symbols in a changed hunk.
// Merge text requires exact equality; separately proven list unions use
// MergeUnionContext, never this token-subsequence heuristic.
fn retains_line(old: &str, new: &str, ordinary: bool, old_tokens: &[&str], new_tokens: &[&str]) -> bool {
    if old == new {
        return true;
    }
    if !ordinary {
        return false;
    }
    // Commenting out executable content is replacement, not retention.
    if ["//", "/*", "#", "--", "<!--"]
        .iter()
        .any(|prefix| new.starts_with(*prefix) && !old.starts_with(*prefix))
    {
        return false;
    }
    if old_tokens.is_empty() {
        return false;
    }
    let mut cursor = 0;
    old_tokens.iter().all(|token| {
        let Some(offset) = new_tokens[cursor..]
            .iter()
            .position(|candidate| *candidate == *token)
        else {
            return false;
        };
        cursor += offset + 1;
        true
    })
}

fn advance(
    owner: &OwnedLines,
    edge: &EdgeIndex<'_>,
    ordinary: bool,
    merge_union: Option<&MergeUnionContext<'_>>,
    parallel_edits: &ParallelEdits,
    retire_draft: bool,
    internal_resolution: bool,
    reverted: bool,
    commit: &str,
) -> Option<OwnedLines> {
    let changes = edge.changes;
    let resolution_parent_lines = edge.resolution_parent_lines;
    if reverted && owner.positions.is_empty() && !changes.is_empty() {
        return None;
    }
    // Retirement cannot erase the baseline-restoration fence. In particular,
    // a later QA merge restoring that line beside a novel neighbour rejects
    // even if the original draft had already been retired.
    if (internal_resolution || retire_draft && owner.positions.is_empty())
        && changes
            .iter()
            .flat_map(|hunk| &hunk.added)
            .any(|line| meaningful(line) && owner.baseline.set.contains(line))
    {
        return None;
    }
    let mut next = OwnedLines {
        positions: Vec::new(),
        commits: owner.commits.clone(),
        baseline: owner.baseline.clone(),
    };
    // An owned QA merge may evolve into its own novel line. Imported parent
    // text still requires exact equality; task ownership cannot make a stale
    // expanded parent line carry a restricted delivery's ownership.
    let retains_owned_line = |old: &str, new: &str, old_tokens: &[&str], new_tokens: &[&str]| {
        let novel_internal = internal_resolution
            && resolution_parent_lines.is_some_and(|parents| !parents.contains(new));
        retains_line(old, new, ordinary || novel_internal, old_tokens, new_tokens)
    };
    for line in &owner.positions {
        let mut offset = 0isize;
        let mut changed = false;
        for (hunk_index, hunk) in changes.iter().enumerate() {
            if hunk.old_count > 0
                && (hunk.old_start..hunk.old_start + hunk.old_count).contains(line)
            {
                if reverted {
                    return None;
                }
                let index = edge.hunk(hunk_index);
                if !owner.baseline.lines.is_empty()
                    && (index.meaningful_added.iter().copied().eq(owner.baseline.lines.iter())
                        || internal_resolution
                            && index.meaningful_added.iter().any(|line| owner.baseline.set.contains(*line)))
                {
                    // Unlabeled inverse patches also restore pre-delivery content.
                    return None;
                }
                let removed_index = *line - hunk.old_start;
                let old = hunk.removed.get(removed_index)?;
                let old_tokens = &index.removed[removed_index];
                let occurrence = index.occurrence[removed_index];
                // The answer depends only on this removed line, the edge and
                // whether the owner's group uses merge-union context.
                let retained = index.retained[usize::from(merge_union.is_some())][removed_index].get_or_init(|| {
                    // Only these added lines can satisfy any retention rule:
                    // token retention needs every owned token, a parallel edit
                    // names its exact line, and a list union needs a list.
                    let mut candidates = index.token_candidates(removed_index, old).to_vec();
                    if let Some(edits) = parallel_edits.get(line) {
                        candidates.extend(edits.keys().flat_map(|new| index.by_line.get(new.as_str())).flatten());
                    }
                    if merge_union.is_some() && identifier_list(old).is_some() {
                        candidates = (0..hunk.added.len()).collect();
                    }
                    candidates.sort_unstable();
                    candidates.dedup();
                    candidates
                        .into_iter()
                        .filter(|position| {
                            let new = &hunk.added[*position];
                            retains_owned_line(old, new, old_tokens, &index.added[*position])
                                || merge_union.is_some_and(|union| union.retains_list(*line, old, new))
                                || parallel_edits
                                    .get(line)
                                    .is_some_and(|edits| edits.contains_key(new.as_str()))
                        })
                        .collect()
                });
                if let Some((index, new)) = retained.get(occurrence).map(|position| (*position, &hunk.added[*position])) {
                    next.positions.push(hunk.new_start + index);
                    if (ordinary || internal_resolution)
                        && old != new
                        && !next.commits.iter().any(|known| known == commit)
                    {
                        next.commits.push(commit.to_string());
                    }
                    if let Some(author) = parallel_edits
                        .get(line)
                        .and_then(|edits| edits.get(new.as_str()))
                        && !next.commits.contains(author)
                    {
                        next.commits.push(author.clone());
                    }
                } else {
                    // A merge may only transport content from a proven
                    // parent. Its resolution cannot invent ownership.
                    // Duplicate removal is loss, not a novel replacement.
                    let novel_resolution = resolution_parent_lines.is_some_and(|parents| {
                        index.novel_resolution_line
                            && !index.token_candidates(removed_index, old).iter().any(|position| {
                                let new = &hunk.added[*position];
                                parents.contains(new)
                                    && retains_line(old, new, true, old_tokens, &index.added[*position])
                            })
                    });
                    if (!ordinary && !novel_resolution) || !retained.is_empty() {
                        return None;
                    }
                    let replacement: Vec<_> = hunk
                        .added
                        .iter()
                        .enumerate()
                        .filter(|(_, new)| {
                            meaningful(new)
                                && (ordinary
                                    || resolution_parent_lines
                                        .is_some_and(|parents| !parents.contains(*new)))
                        })
                        .map(|(index, _)| hunk.new_start + index)
                        .collect();
                    if replacement.is_empty() && !retire_draft {
                        return None;
                    }
                    next.positions.extend(replacement);
                    if !next.commits.iter().any(|known| known == commit) {
                        next.commits.push(commit.to_string());
                    }
                }
                changed = true;
                break;
            }
            let precedes = if hunk.old_count == 0 {
                hunk.old_start < *line
            } else {
                hunk.old_start + hunk.old_count <= *line
            };
            if precedes {
                offset += hunk.new_count as isize - hunk.old_count as isize;
            }
        }
        if !changed {
            next.positions.push(line.checked_add_signed(offset)?);
        }
    }
    next.positions.sort_unstable();
    next.positions.dedup();
    Some(next)
}

/// Prove each delivered line's ownership through every intervening edit on
/// an actual descendant route to the target. Deleted/reverted ownership ends;
/// a later file touch or matching duplicate cannot resurrect it. At a merge,
/// only surviving parent content counts, including an exact additive list
/// union proved against both parents' edits of the same merge-base line.
/// `None` leaves binary/deletion-only patches to the reverse-patch proof.
pub fn line_content_presence(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
) -> Result<Option<super::DeliveryContentPresence>, String> {
    line_content_presence_with_resolutions(repo, parent, delivery, target, path, &[])
}

/// Only a caller that independently measured a task-owned remerge resolution
/// may authorize those merges' novel replacement hunks on this path.
pub(super) fn line_content_presence_with_resolutions(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    resolutions: &[String],
) -> Result<Option<super::DeliveryContentPresence>, String> {
    line_content_proof(repo, parent, delivery, target, path, resolutions, false).map(|proof| proof.presence)
}

/// The ownership walk with the target path it resolved to, so a caller can
/// also hold the delivered mode (`mode_effect_stands`) at that path.
pub(super) fn line_content_proof(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    resolutions: &[String],
    resolution_only: bool,
) -> Result<WalkProof, String> {
    line_content_presence_impl(repo, parent, delivery, target, path, resolutions, resolution_only, &[], false, &[])
}

/// Caller proves the final handoff's own content on this path before allowing
/// draft retirement. The cycle is task-owned first-parent history only;
/// post-handoff edits and all other callers retain the ordinary drop rules.
pub(super) fn line_content_presence_with_task_cycle(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    resolutions: &[String],
    cycle: &[String],
) -> Result<Option<super::DeliveryContentPresence>, String> {
    line_content_presence_impl(
        repo,
        parent,
        delivery,
        target,
        path,
        resolutions,
        false,
        cycle,
        false,
        &[],
    ).map(|proof| proof.presence)
}

/// Epic accounting may retire a still-live owner at an independently
/// attributed later task's ordinary commit. This never revives ownership
/// already lost at a merge; child-close callers retain the strict replay.
pub(super) fn line_content_presence_with_retirements(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    retirements: &[String],
) -> Result<Option<super::DeliveryContentPresence>, String> {
    line_content_presence_impl(repo, parent, delivery, target, path, &[], false, &[], false, retirements).map(|proof| proof.presence)
}

/// Only the exact-final-snapshot companion may ask whether some attributed
/// effect survives. Use the ordinary ownership history with no draft
/// retirement: a deleted/reverted owner cannot be resurrected by a copy.
pub(super) fn surviving_line_proof(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
) -> Result<WalkProof, String> {
    line_content_presence_impl(repo, parent, delivery, target, path, &[], false, &[], true, &[])
}

/// cas-24d8: one close asked for the same ownership walk about 78 times
/// (deliveries × paths × callers), each a full `delivery..target` history
/// walk. The answer depends only on immutable Git objects once every ref is
/// resolved to a commit, so it is memoized by those commits. Errors are not
/// cached: a measurement-budget expiry is not a property of the history.
type WalkKey = (
    std::path::PathBuf,
    String,
    String,
    String,
    String,
    Vec<String>,
    bool,
    Vec<String>,
    bool,
    Vec<String>,
);

#[derive(Clone)]
pub(super) struct WalkProof {
    pub(super) presence: Option<super::DeliveryContentPresence>,
    pub(super) target_path: String,
}

static WALKS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<WalkKey, WalkProof>>,
> = std::sync::OnceLock::new();

/// Bound on memoized edge data; each cache is cleared when it fills.
const WALK_CACHE_LIMIT: usize = 4096;

/// Bound on memoized walk answers. An answer is a few path and commit ids,
/// and a release prewalk stores one per member commit and path (cas-0e29e).
const WALK_ANSWER_LIMIT: usize = 1 << 16;

fn commit_of(repo: &Path, reference: &str) -> Option<String> {
    super::delivery_git::commit(repo, reference)
}

/// Forget every memoized walk answer and parallel-edit proof, so a test
/// can walk again from scratch.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_walks() {
    if let Some(walks) = WALKS.get() {
        walks.lock().unwrap().clear();
    }
    if let Some(proofs) = PARALLEL_PROOFS.get() {
        let mut proofs = proofs.lock().unwrap();
        proofs.entries.clear();
        proofs.bytes = 0;
    }
}

fn remember_walk(key: WalkKey, answer: WalkProof) {
    if let Ok(mut cache) = WALKS.get_or_init(Default::default).lock() {
        if cache.len() >= WALK_ANSWER_LIMIT {
            cache.clear();
        }
        cache.insert(key, answer);
    }
}

fn line_content_presence_impl(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    resolutions: &[String],
    novel_only: bool,
    cycle: &[String],
    allow_partial: bool,
    retirements: &[String],
) -> Result<WalkProof, String> {
    let key = match (commit_of(repo, parent), commit_of(repo, delivery), commit_of(repo, target)) {
        (Some(parent), Some(delivery), Some(target)) => Some((
            repo.to_path_buf(),
            parent,
            delivery,
            target,
            path.to_string(),
            resolutions.to_vec(),
            novel_only,
            cycle.to_vec(),
            allow_partial,
            retirements.to_vec(),
        )),
        _ => None,
    };
    let walks = WALKS.get_or_init(Default::default);
    if let Some(key) = key.as_ref()
        && let Ok(cache) = walks.lock()
        && let Some(answer) = cache.get(key)
    {
        return Ok(answer.clone());
    }
    let answer = line_content_presence_uncached(
        repo,
        parent,
        delivery,
        target,
        path,
        resolutions,
        novel_only,
        cycle,
        allow_partial,
        retirements,
    )?;
    if let Some(key) = key {
        remember_walk(key, answer.clone());
    }
    Ok(answer)
}

/// The ancestry walk of one release member's delivered path, keyed exactly as
/// `line_content_presence` memoizes it.
pub struct LineRequest {
    pub parent: String,
    pub delivery: String,
    pub path: String,
}

/// cas-0e29e: a release judges its members one at a time, and each member's
/// task commits walked every delivered path through the same train history:
/// O(members x commits x paths x edges) edge reads and Git spawns (the v4.29
/// cut preview took 1339 s). Release callers know every member before judging
/// any, so they enumerate each member's `line_content_presence` requests here
/// first. Each path is then walked once to `target`, carrying every member's
/// owners (`walk_owner_groups`), and every answer is memoized under the key
/// its member's own call reads. Errors stay unmemoized, as for a single walk.
pub fn prewalk_line_content_presence(repo: &Path, target: &str, requests: &[LineRequest]) {
    #[cfg(any(test, feature = "test-support"))]
    if !USE_SHARED_WALK.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some(target) = commit_of(repo, target) else {
        return;
    };
    let mut by_path: std::collections::BTreeMap<&str, Vec<(String, String)>> = Default::default();
    let walks = WALKS.get_or_init(Default::default);
    for request in requests {
        let (Some(parent), Some(delivery)) =
            (commit_of(repo, &request.parent), commit_of(repo, &request.delivery))
        else {
            continue;
        };
        let key = default_walk_key(repo, &parent, &delivery, &target, &request.path);
        let starts = by_path.entry(request.path.as_str()).or_default();
        if walks.lock().is_ok_and(|cache| !cache.contains_key(&key))
            && !starts.iter().any(|known| known.0 == parent && known.1 == delivery)
        {
            starts.push((parent, delivery));
        }
    }
    let paths: Vec<_> = by_path.into_iter().filter(|(_, starts)| !starts.is_empty()).collect();
    let answers = super::measure_in_parallel(&paths, |(path, starts)| {
        shared_line_content_presence(repo, &target, path, starts)
    });
    for ((path, starts), answers) in paths.iter().zip(answers) {
        let answers = match answers {
            Ok(answers) => answers,
            Err(reason) => {
                // Not silent: each member's own call repeats this path's walk.
                tracing::warn!(path = *path, %reason, "cas-0e29e: shared release ownership walk failed");
                continue;
            }
        };
        for ((parent, delivery), answer) in starts.iter().zip(answers) {
            if let Some(answer) = answer {
                remember_walk(default_walk_key(repo, parent, delivery, &target, path), answer);
            }
        }
    }
}

fn default_walk_key(repo: &Path, parent: &str, delivery: &str, target: &str, path: &str) -> WalkKey {
    (
        repo.to_path_buf(),
        parent.to_string(),
        delivery.to_string(),
        target.to_string(),
        path.to_string(),
        Vec::new(),
        false,
        Vec::new(),
        false,
        Vec::new(),
    )
}

/// `line_content_presence` for every `(parent, delivery)` start on one path,
/// from a single walk. A start whose own setup fails stays unanswered (`None`)
/// so its member's call reports that error itself.
fn shared_line_content_presence(
    repo: &Path,
    target: &str,
    path: &str,
    starts: &[(String, String)],
) -> Result<Vec<Option<WalkProof>>, String> {
    let mut answers = vec![None; starts.len()];
    let mut groups = Vec::new();
    let mut walked = Vec::new();
    for (index, (parent, delivery)) in starts.iter().enumerate() {
        match walk_start(repo, parent, delivery, target, path, false, &[]) {
            Ok(WalkStart::Answer(presence)) => answers[index] = Some(WalkProof { presence, target_path: path.into() }),
            Ok(WalkStart::Owners { delivery, owners, .. }) => {
                walked.push((index, delivery.clone()));
                groups.push((delivery, owners));
            }
            Err(_) => {}
        }
    }
    if groups.is_empty() {
        return Ok(answers);
    }
    let states = walk_owner_groups(repo, groups, target, path, &[], &[], &[])?;
    for ((index, delivery), states) in walked.into_iter().zip(states) {
        if let Ok(answer) = walk_finish(repo, &delivery, target, path, states, &[], &[], false, &[]) {
            answers[index] = Some(answer);
        }
    }
    Ok(answers)
}

/// cas-bdd2: a merge's bases, and a base's edits on a path, are the same for
/// every walk that crosses that merge (one per delivery path and caller),
/// so they are memoized by commit ids. Only successful answers are kept: a
/// measurement-budget expiry is not a property of the history.
type BaseKey = (std::path::PathBuf, String, String);
type HunkKey = (std::path::PathBuf, String, String, String);
static MERGE_BASES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<BaseKey, String>>,
> = std::sync::OnceLock::new();
static BASE_HUNKS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<HunkKey, Vec<Hunk>>>,
> = std::sync::OnceLock::new();

fn cached_merge_bases(repo: &Path, first: &str, second: &str) -> Result<String, String> {
    let key = (repo.to_path_buf(), first.to_string(), second.to_string());
    let cache = MERGE_BASES.get_or_init(Default::default);
    if let Some(bases) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(bases);
    }
    let bases = text(repo, &["merge-base", "--all", first, second])?;
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= WALK_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, bases.clone());
    }
    Ok(bases)
}

fn cached_hunks(repo: &Path, left: &str, right: &str, path: &str) -> Result<Vec<Hunk>, String> {
    let key = (
        repo.to_path_buf(),
        left.to_string(),
        right.to_string(),
        path.to_string(),
    );
    let cache = BASE_HUNKS.get_or_init(Default::default);
    if let Some(found) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(found);
    }
    let found = hunks(repo, left, right, path)?;
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= WALK_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, found.clone());
    }
    Ok(found)
}

/// cas-24d8: the blob each commit holds at `path`, from one batched
/// `cat-file`; `None` for a commit where the path is absent. An edge whose two
/// ends hold the same blob has no hunks, and `advance` maps every owner
/// through an empty change set unchanged, so the walk can skip such an edge
/// (and the commit message read it would have needed) without spawning Git.
/// Any failure returns `None` and the walk measures every edge as before.
fn path_blobs(
    repo: &Path,
    commits: &[&str],
    path: &str,
) -> Option<std::collections::HashMap<String, Option<String>>> {
    use std::io::{Seek, Write};
    super::epic_measurement::check().ok()?;
    if path.contains('\n') {
        return None;
    }
    let mut input = tempfile::tempfile().ok()?;
    for commit in commits {
        writeln!(input, "{commit}:{path}").ok()?;
    }
    input.rewind().ok()?;
    let output = Command::new("git")
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .current_dir(repo)
        .measurement_output_with_stdin(std::process::Stdio::from(input))
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let listing = String::from_utf8(output.stdout).ok()?;
    let lines: Vec<_> = listing.lines().collect();
    if lines.len() != commits.len() {
        return None;
    }
    Some(
        commits
            .iter()
            .zip(lines)
            .map(|(commit, line)| {
                let blob = (!line.ends_with(" missing"))
                    .then(|| line.split_once(' '))
                    .flatten()
                    .filter(|(_, kind)| *kind == "blob")
                    .map(|(id, _)| id.to_string());
                (commit.to_string(), blob)
            })
            .collect(),
    )
}

/// cas-24d8: every changing edge's patch on `path` from one `diff-tree
/// --stdin`. A line `<commit> <prior>` diffs `prior` to `commit`. Only edges
/// whose blobs differ are fed, so each yields exactly one chunk, headed by
/// the commit id; chunks are matched to edges in order and the headers are
/// checked. Under host load the per-edge `git diff` spawns were the close's
/// remaining cost (about 2k per close on the v35 epic). Any mismatch returns
/// `None`, and the walk diffs edge by edge as before.
fn edge_patches(
    repo: &Path,
    edges: &[(&str, &str)],
    path: &str,
) -> Option<std::collections::HashMap<(String, String), String>> {
    use std::io::{Seek, Write};
    if edges.is_empty() {
        return Some(std::collections::HashMap::new());
    }
    super::epic_measurement::check().ok()?;
    let mut input = tempfile::tempfile().ok()?;
    for (prior, commit) in edges {
        writeln!(input, "{commit} {prior}").ok()?;
    }
    input.rewind().ok()?;
    let output = Command::new("git")
        .args([
            "diff-tree",
            "--stdin",
            "-p",
            "--unified=0",
            "--no-renames",
            "--",
            path,
        ])
        .current_dir(repo)
        .measurement_output_with_stdin(std::process::Stdio::from(input))
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let listing = String::from_utf8(output.stdout).ok()?;
    let is_header =
        |line: &str| line.len() == 40 && line.bytes().all(|byte| byte.is_ascii_hexdigit());
    let mut chunks: Vec<(String, String)> = Vec::new();
    for line in listing.lines() {
        if is_header(line) {
            chunks.push((line.to_string(), String::new()));
        } else if let Some((_, patch)) = chunks.last_mut() {
            patch.push_str(line);
            patch.push('\n');
        } else {
            return None;
        }
    }
    if chunks.len() != edges.len() {
        return None;
    }
    let mut patches = std::collections::HashMap::new();
    for ((prior, commit), (header, patch)) in edges.iter().zip(chunks) {
        if !header.eq_ignore_ascii_case(commit) {
            return None;
        }
        patches.insert((prior.to_string(), commit.to_string()), patch);
    }
    Some(patches)
}

/// cas-24d8: the full message of each commit in one `show -s`, keyed by id.
fn commit_messages(
    repo: &Path,
    commits: &[&str],
) -> Option<std::collections::HashMap<String, String>> {
    if commits.is_empty() {
        return Some(std::collections::HashMap::new());
    }
    let mut args = vec!["show", "-s", "--format=%x1e%H%x1f%B"];
    args.extend(commits.iter().copied());
    let listing = text_once(repo, &args).ok()?;
    let messages: std::collections::HashMap<_, _> = listing
        .split('\u{1e}')
        .filter_map(|record| {
            let (id, message) = record.split_once('\u{1f}')?;
            Some((id.trim().to_string(), message.to_string()))
        })
        .collect();
    commits
        .iter()
        .all(|commit| messages.contains_key(*commit))
        .then_some(messages)
}

/// The declared append-only builtin ledger owns added hashes under each file
/// key, not JSON lines. A merged union may reorder keys/arrays or change commas
/// without losing any delivery. Other generated outputs keep their existing
/// artifact rules. Delivery-side deletions and metadata edits keep the ordinary
/// line proof. Once additions qualify, a later ordinary commit removing an
/// added hash remains Dropped; only the cas-2ea6 regeneration rule can accept it.
fn reference_history_additions_presence(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
) -> Result<Option<super::DeliveryContentPresence>, String> {
    use std::collections::{BTreeMap, BTreeSet};
    if path != super::REFERENCE_HISTORY_LEDGER {
        return Ok(None);
    }
    let Some(blobs) = path_blobs(repo, &[parent, delivery, target], path) else {
        return Ok(None);
    };
    enum ReadHistory {
        Missing,
        Unavailable,
        Parsed(super::ReferenceHistory),
    }
    let read = |revision: &str| -> Result<ReadHistory, String> {
        let Some(blob) = blobs.get(revision).and_then(Option::as_ref) else {
            return Ok(ReadHistory::Missing);
        };
        let Ok(contents) = text(repo, &["cat-file", "blob", blob]) else {
            return Ok(ReadHistory::Unavailable);
        };
        let history = super::parse_reference_history(contents.as_bytes())
            .map_err(|error| format!("invalid reference history `{revision}:{path}`: {error}"))?;
        Ok(ReadHistory::Parsed(history))
    };
    let delivered = match read(delivery)? {
        ReadHistory::Parsed(history) => history,
        ReadHistory::Missing | ReadHistory::Unavailable => return Ok(None),
    };
    let before = match read(parent)? {
        ReadHistory::Parsed(history) => Some(history),
        ReadHistory::Missing => None,
        ReadHistory::Unavailable => return Ok(None),
    };
    if before.as_ref().is_some_and(|before| {
        before.metadata != delivered.metadata
            || before.files.iter().any(|(key, hashes)| {
                delivered
                    .files
                    .get(key)
                    .is_none_or(|kept| !hashes.is_subset(kept))
            })
    }) {
        return Ok(None);
    }
    let added: BTreeMap<_, BTreeSet<_>> = delivered
        .files
        .iter()
        .filter_map(|(key, hashes)| {
            let old = before.as_ref().and_then(|before| before.files.get(key));
            let added: BTreeSet<_> = hashes
                .iter()
                .filter(|hash| old.is_none_or(|old| !old.contains(*hash)))
                .collect();
            (!added.is_empty()).then_some((key, added))
        })
        .collect();
    if added.is_empty() {
        return Ok(None);
    }
    let landed = match read(target)? {
        ReadHistory::Parsed(history) => Some(history),
        ReadHistory::Missing => None,
        ReadHistory::Unavailable => return Ok(None),
    };
    // Metadata delivered with a newly introduced ledger still needs the
    // ordinary proof if the target changed it. Inherited metadata isn't ours.
    if before.is_none()
        && landed
            .as_ref()
            .is_some_and(|landed| landed.metadata != delivered.metadata)
    {
        return Ok(None);
    }
    let present = landed.as_ref().is_some_and(|landed| {
        added.iter().all(|(key, hashes)| {
            landed
                .files
                .get(*key)
                .is_some_and(|kept| hashes.iter().all(|hash| kept.contains(*hash)))
        })
    });
    let paths = vec![path.to_string()];
    Ok(Some(if present {
        super::DeliveryContentPresence::Present { paths }
    } else {
        super::DeliveryContentPresence::Dropped { paths }
    }))
}

// gate-audit[allow_partial]: selector Selects line-presence matching for a measured integration receipt; it does not waive receipt authority.
fn line_content_presence_uncached(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    resolutions: &[String],
    novel_only: bool,
    cycle: &[String],
    allow_partial: bool,
    retirements: &[String],
) -> Result<WalkProof, String> {
    match walk_start(repo, parent, delivery, target, path, novel_only, cycle)? {
        WalkStart::Answer(presence) => Ok(WalkProof { presence, target_path: path.into() }),
        WalkStart::Owners { delivery, target, owners } => {
            let states = walk_owners(repo, &delivery, &target, path, owners, resolutions, cycle, retirements)?;
            walk_finish(repo, &delivery, &target, path, states, resolutions, cycle, allow_partial, retirements)
        }
    }
}

enum WalkStart {
    /// Decided without walking the history.
    Answer(Option<super::DeliveryContentPresence>),
    /// The delivered line owners at the resolved delivery commit.
    Owners { delivery: String, target: String, owners: Vec<Option<OwnedLines>> },
}

/// Everything before the ownership walk: the delivered owners, or an answer
/// that needs no walk.
fn walk_start(
    repo: &Path,
    parent: &str,
    delivery: &str,
    target: &str,
    path: &str,
    novel_only: bool,
    cycle: &[String],
) -> Result<WalkStart, String> {
    let delivery_commit = commit_of(repo, delivery)
        .ok_or("delivery line anchor does not resolve to a commit")?;
    let target_commit = commit_of(repo, target)
        .ok_or("delivery line target does not resolve to a commit")?;
    let delivery = delivery_commit.as_str();
    let target = target_commit.as_str();
    // Novel merge-resolution ownership excludes imported parents; leave that
    // attribution to the existing proof instead of claiming their hashes here.
    if !novel_only
        && let Some(presence) = reference_history_additions_presence(repo, parent, delivery, target, path)?
    {
        return Ok(WalkStart::Answer(Some(presence)));
    }
    let initial = match hunks(repo, parent, delivery, path) {
        Ok(hunks) => hunks,
        Err(reason) if reason.starts_with("binary delivery") => return Ok(WalkStart::Answer(None)),
        Err(reason) => return Err(reason),
    };
    // Imported side content is not authored by this merge resolution. Its
    // task owners are checked independently; only novel resolution lines
    // may add ownership here.
    let mut inherited = std::collections::HashSet::new();
    if novel_only {
        let parents = text(repo, &["rev-list", "--parents", "-n", "1", delivery])?;
        let parents: Vec<_> = parents.split_whitespace().collect();
        if parents.len() != 3 {
            return Err("resolution needs exactly two parents".into());
        }
        for prior in parents.iter().skip(1) {
            let output = Command::new("git")
                .args(["show", &format!("{prior}:{path}")])
                .current_dir(repo)
                .measurement_output()
                .map_err(|error| error.to_string())?;
            if output.status.success() {
                let contents = String::from_utf8(output.stdout)
                    .map_err(|_| "resolution parent is not UTF-8")?;
                inherited.extend(contents.lines().map(|line| line.trim().to_string()));
            }
        }
    }
    let mut owners: Vec<_> = initial
        .iter()
        .flat_map(|hunk| {
            let baseline = std::sync::Arc::new(Baseline::new(
                hunk.removed.iter().filter(|line| meaningful(line)).cloned().collect(),
            ));
            hunk.added
                .iter()
                .enumerate()
                .filter(|(_, line)| meaningful(line) && !inherited.contains(*line))
                .map(move |(index, _)| {
                    Some(OwnedLines {
                        positions: vec![hunk.new_start + index],
                        commits: Vec::new(),
                        baseline: baseline.clone(),
                    })
                })
        })
        .collect();
    // A deletion-only draft revision has no added owners. Retire it only
    // when every meaningful removed line came from an earlier eligible
    // author in this task cycle. The caller independently proves final
    // handoff content; this empty state cannot prove that content or retire
    // a deletion of baseline/foreign work.
    if owners.is_empty() && cycle.iter().any(|owned| owned == delivery) {
        let mut task_draft = false;
        for hunk in &initial {
            if !hunk.removed.iter().any(|line| meaningful(line)) {
                continue;
            }
            let blame = text(
                repo,
                &[
                    "blame",
                    "--line-porcelain",
                    "-L",
                    &format!("{},+{}", hunk.old_start, hunk.old_count),
                    parent,
                    "--",
                    path,
                ],
            )?;
            let mut author = None;
            for record in blame.lines() {
                if let Some(line) = record.strip_prefix('\t') {
                    if meaningful(line) {
                        if !author.is_some_and(|sha| cycle.iter().any(|owned| owned == sha)) {
                            return Ok(WalkStart::Answer(None));
                        }
                        task_draft = true;
                    }
                } else {
                    let fields: Vec<_> = record.split_whitespace().collect();
                    if fields.len() >= 3
                        && fields[0].len() == 40
                        && fields[0].bytes().all(|byte| byte.is_ascii_hexdigit())
                        && fields[1].parse::<usize>().is_ok()
                        && fields[2].parse::<usize>().is_ok()
                    {
                        author = Some(fields[0]);
                    }
                }
            }
        }
        if task_draft {
            owners.push(Some(OwnedLines {
                positions: Vec::new(),
                commits: vec![delivery.to_string()],
                baseline: Default::default(),
            }));
        }
    }
    if owners.is_empty() {
        return Ok(WalkStart::Answer(None));
    }
    if !super::git_commit_is_ancestor(repo, delivery, target) {
        return Err("delivery line ancestry is not proven on the target".into());
    }
    Ok(WalkStart::Owners { delivery: delivery.to_string(), target: target.to_string(), owners })
}

/// The answer from a walked delivery's owner states (`walk_owners`),
/// following renames of the path.
// gate-audit[allow_partial]: selector Selects measured line-presence matching; receipt authority remains with the caller's existing gate.
fn walk_finish(
    repo: &Path,
    delivery: &str,
    target: &str,
    path: &str,
    mut states: OwnerStates,
    resolutions: &[String],
    cycle: &[String],
    allow_partial: bool,
    retirements: &[String],
) -> Result<WalkProof, String> {
    let lost = |owners: &[Option<OwnedLines>]| {
        if allow_partial {
            !owners.iter().flatten().any(|owner| !owner.positions.is_empty())
        } else {
            owners.iter().any(Option::is_none)
        }
    };
    let mut start = delivery.to_string();
    let mut current = path.to_string();
    for _ in 0..RENAME_FOLLOW_LIMIT {
        let final_owners = states
            .get(target)
            .ok_or("target delivery line state is unavailable")?;
        if !lost(final_owners) {
            break;
        }
        let Some((rename, renamed_to, carried)) =
            follow_rename(repo, &states, &start, target, &current, cycle)?
        else {
            break;
        };
        states = walk_owners(repo, &rename, target, &renamed_to, carried, resolutions, cycle, retirements)?;
        start = rename;
        current = renamed_to;
    }
    let final_owners = states
        .get(target)
        .ok_or("target delivery line state is unavailable")?;
    if lost(final_owners) {
        return Ok(WalkProof {
            presence: Some(super::DeliveryContentPresence::Dropped { paths: vec![path.to_string()] }),
            target_path: current,
        });
    }
    let mut commits = Vec::new();
    for owner in final_owners.iter().flatten() {
        for commit in &owner.commits {
            if !commits.contains(commit) {
                commits.push(commit.clone());
            }
        }
    }
    Ok(WalkProof {
        presence: Some(if commits.is_empty() {
            super::DeliveryContentPresence::Present {
                paths: vec![path.to_string()],
            }
        } else {
            super::DeliveryContentPresence::Superseded {
                paths: vec![path.to_string()],
                commits,
            }
        }),
        target_path: current,
    })
}

type OwnerStates = std::collections::HashMap<String, Vec<Option<OwnedLines>>>;

/// Bound on renames followed for one delivered path.
const RENAME_FOLLOW_LIMIT: usize = 8;

/// Carry `owners` (positions in `path` at `start`) through every commit on
/// the ancestry path `start..target`. Returns the state at `target` and at
/// each commit `follow_rename` may read.
fn walk_owners(
    repo: &Path,
    start: &str,
    target: &str,
    path: &str,
    owners: Vec<Option<OwnedLines>>,
    resolutions: &[String],
    cycle: &[String],
    retirements: &[String],
) -> Result<OwnerStates, String> {
    let groups = vec![(start.to_string(), owners)];
    Ok(walk_owner_groups(repo, groups, target, path, resolutions, cycle, retirements)?
        .pop()
        .unwrap_or_default())
}

#[cfg(any(test, feature = "test-support"))]
pub static EDGE_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One owner group's state on a commit, per walked group; `None` where the
/// commit is not on that group's `start..target` ancestry path.
type GroupStates = Vec<Option<Vec<Option<OwnedLines>>>>;

/// cas-0e29e: carry several owner groups, each from its own start, through
/// one pass over the union of their `start..target` ancestry paths. Each
/// changing edge's patch, revert label, merge context, parallel-edit proof
/// and hunk index is read once for all groups. A group's state on a commit
/// still comes only from its own states on that commit's parents, exactly as
/// in a walk of that group alone: a commit descends from a group's start iff
/// one of its parents holds that group's state. Merge-context use and the
/// parallel-edit owner positions stay per group. Each group's result keeps
/// its state at `target` and at the first parent of every ordinary commit
/// lacking the path (the deletion parents `follow_rename` reads); other
/// states are released once every child has read them.
fn walk_owner_groups(
    repo: &Path,
    groups: Vec<(String, Vec<Option<OwnedLines>>)>,
    target: &str,
    path: &str,
    resolutions: &[String],
    cycle: &[String],
    retirements: &[String],
) -> Result<Vec<OwnerStates>, String> {
    let count = groups.len();
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut listed = std::collections::HashSet::new();
    let mut starts = Vec::new();
    for (start, _) in &groups {
        if starts.contains(start) {
            continue;
        }
        starts.push(start.clone());
        let history = text_once(
            repo,
            &[
                "rev-list",
                "--ancestry-path",
                "--topo-order",
                "--reverse",
                "--parents",
                &format!("{start}..{target}"),
            ],
        )?;
        for record in history.lines() {
            let fields: Vec<String> = record.split_whitespace().map(str::to_string).collect();
            if !fields.is_empty() && listed.insert(fields[0].clone()) {
                records.push(fields);
            }
        }
    }
    let records = parents_first(records);
    let mut walked: Vec<&str> = starts.iter().map(String::as_str).collect();
    for record in &records {
        for commit in record {
            if !walked.contains(&commit.as_str()) {
                walked.push(commit);
            }
        }
    }
    let blobs = path_blobs(repo, &walked, path);
    let unchanged = |prior: &str, commit: &str| {
        blobs.as_ref().is_some_and(|blobs| {
            matches!((blobs.get(prior), blobs.get(commit)), (Some(left), Some(right)) if left == right)
        })
    };
    let mut changing_edges = Vec::new();
    let mut changing_commits = Vec::new();
    for fields in &records {
        for prior in fields.iter().skip(1) {
            if !unchanged(prior, &fields[0]) {
                changing_edges.push((prior.as_str(), fields[0].as_str()));
                if !changing_commits.contains(&fields[0].as_str()) {
                    changing_commits.push(fields[0].as_str());
                }
            }
        }
    }
    let patches = edge_patches(repo, &changing_edges, path);
    let messages = commit_messages(repo, &changing_commits);
    // Without blob ids no commit is known to lack the path: keep every state.
    let mut kept: Option<std::collections::HashSet<&str>> = blobs.as_ref().map(|blobs| {
        records
            .iter()
            .filter(|fields| fields.len() == 2 && blobs.get(&fields[0]).is_some_and(Option::is_none))
            .map(|fields| fields[1].as_str())
            .collect()
    });
    if let Some(kept) = kept.as_mut() {
        kept.insert(target);
    }
    let mut readers: std::collections::HashMap<&str, usize> = Default::default();
    for fields in &records {
        for prior in fields.iter().skip(1) {
            *readers.entry(prior.as_str()).or_default() += 1;
        }
    }
    let mut states: std::collections::HashMap<String, GroupStates> = Default::default();
    for (index, (start, owners)) in groups.into_iter().enumerate() {
        states.entry(start).or_insert_with(|| vec![None; count])[index] = Some(owners);
    }
    for fields in &records {
        let commit = fields[0].as_str();
        let ordinary = fields.len() == 2;
        // A revert label only matters for an edge that changes the path.
        let reverted = !fields.iter().skip(1).all(|prior| unchanged(prior, commit))
            && match messages.as_ref().and_then(|messages| messages.get(commit)) {
                Some(message) => is_revert_message(message),
                None => is_revert_message(&text_once(repo, &["show", "-s", "--format=%B", commit])?),
            };
        let mut union_changes = None;
        let mut union_base = None;
        let mut union_checked = false;
        let mut union_used = vec![false; count];
        let resolution_parent_lines = if resolutions.iter().any(|resolution| resolution == commit) {
            let mut lines = std::collections::HashSet::new();
            for prior in fields.iter().skip(1) {
                let output = Command::new("git")
                    .args(["show", &format!("{prior}:{path}")])
                    .current_dir(repo)
                    .measurement_output()
                    .map_err(|error| error.to_string())?;
                if output.status.success() {
                    let contents = String::from_utf8(output.stdout)
                        .map_err(|_| "resolution parent is not UTF-8")?;
                    lines.extend(contents.lines().map(|line| line.trim().to_string()));
                }
            }
            Some(lines)
        } else {
            None
        };
        // A start inside another group's range keeps its own delivered state;
        // none of its parents can hold that group's state.
        let mut merged = states.remove(commit).unwrap_or_else(|| vec![None; count]);
        let seeded: Vec<bool> = merged.iter().map(Option::is_some).collect();
        for prior in fields.iter().skip(1) {
            let Some(previous) = states.get(prior.as_str()) else {
                continue;
            };
            let live: Vec<usize> = (0..count)
                .filter(|group| !seeded[*group] && previous[*group].is_some())
                .collect();
            if live.is_empty() {
                continue;
            }
            if unchanged(prior, commit) {
                // No hunks on this edge: ownership passes through unchanged.
                for &group in &live {
                    let previous = previous[group].as_ref().expect("live group state");
                    let merged = merged[group].get_or_insert_with(|| vec![None; previous.len()]);
                    for (index, owner) in previous.iter().enumerate() {
                        if merged[index].is_none() {
                            merged[index] = owner.clone();
                        }
                    }
                }
                continue;
            }
            #[cfg(any(test, feature = "test-support"))]
            EDGE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let batched = patches
                .as_ref()
                .and_then(|patches| patches.get(&(prior.to_string(), commit.to_string())));
            let changes = match (batched, ordinary) {
                (Some(patch), true) => normalize_ordinary(repo, prior, path, parse_hunks(patch)?)?,
                (Some(patch), false) => parse_hunks(patch)?,
                (None, true) => ordinary_hunks(repo, prior, commit, path)?,
                (None, false) => hunks(repo, prior, commit, path)?,
            };
            // Most merge edges leave owned content unchanged. Only measure
            // both parents' base edits when a changed live hunk could need
            // list union or an independently authored parallel edit. A
            // group uses them from the first edge where its own owners do.
            let union_edge = fields.len() == 3
                && changes.iter().any(|hunk| {
                    !hunk.removed.is_empty() && hunk.added.iter().any(|line| meaningful(line))
                });
            for &group in &live {
                let previous = previous[group].as_ref().expect("live group state");
                if union_edge && previous.iter().any(Option::is_some) {
                    union_used[group] = true;
                }
            }
            if !union_checked && live.iter().any(|group| union_used[*group]) {
                union_checked = true;
                let bases = cached_merge_bases(repo, &fields[1], &fields[2])?;
                let bases: Vec<_> = bases.lines().collect();
                if let [base] = bases.as_slice() {
                    union_base = Some(base.to_string());
                    union_changes = Some((
                        cached_hunks(repo, base, &fields[1], path)?,
                        cached_hunks(repo, base, &fields[2], path)?,
                    ));
                }
            }
            let merge_union = union_changes.as_ref().map(|(first, second)| {
                if *prior == fields[1] {
                    MergeUnionContext {
                        base_to_prior: first,
                        base_to_other: second,
                    }
                } else {
                    MergeUnionContext {
                        base_to_prior: second,
                        base_to_other: first,
                    }
                }
            });
            let union_groups: Vec<usize> =
                live.iter().copied().filter(|group| union_used[*group]).collect();
            let parallel_edits = if let (Some(base), Some(context), false) =
                (union_base.as_deref(), merge_union.as_ref(), union_groups.is_empty())
            {
                let other = if *prior == fields[1] {
                    &fields[2]
                } else {
                    &fields[1]
                };
                let positions = union_groups
                    .iter()
                    .flat_map(|group| previous[*group].iter().flatten().flatten())
                    .flat_map(|owner| owner.positions.iter().copied())
                    .collect();
                parallel_edit_proofs(repo, commit, prior, base, other, path, context, &changes, positions)?
            } else {
                ParallelEdits::new()
            };
            let edge = EdgeIndex::new(&changes, resolution_parent_lines.as_ref());
            let no_edits = ParallelEdits::new();
            for &group in &live {
                let previous = previous[group].as_ref().expect("live group state");
                let merge_union = merge_union.as_ref().filter(|_| union_used[group]);
                // As in a walk of this group alone, only a group using the
                // merge context reads its parallel-edit proofs.
                let parallel_edits = if union_used[group] { &parallel_edits } else { &no_edits };
                let advanced: Vec<_> = previous
                    .iter()
                    .map(|owner| {
                        owner.as_ref().and_then(|owner| {
                            advance(
                                owner,
                                &edge,
                                ordinary,
                                merge_union,
                                parallel_edits,
                                ordinary && cycle.iter().any(|owned| owned == commit),
                                !ordinary
                                    && resolution_parent_lines.is_some()
                                    && cycle.iter().any(|owned| owned == commit),
                                reverted,
                                commit,
                            ).or_else(|| {
                                // Only the actual ordinary loss edge can retire a
                                // live owner. A missing parent owner never reaches
                                // this closure, so later task work cannot excuse
                                // an earlier merge-resolution drop.
                                (ordinary && retirements.iter().any(|sha| sha == commit)).then(|| {
                                    let mut retired = owner.clone();
                                    retired.positions.clear();
                                    if !retired.commits.iter().any(|sha| sha == commit) {
                                        retired.commits.push(commit.to_string());
                                    }
                                    retired
                                })
                            })
                        })
                    })
                    .collect();
                let merged = merged[group].get_or_insert_with(|| vec![None; previous.len()]);
                for (index, owner) in advanced.into_iter().enumerate() {
                    if merged[index].is_none() {
                        merged[index] = owner;
                    }
                }
            }
        }
        states.insert(commit.to_string(), merged);
        if let Some(kept) = kept.as_ref() {
            for prior in fields.iter().skip(1) {
                let remaining = readers.get_mut(prior.as_str()).expect("counted parent");
                *remaining -= 1;
                if *remaining == 0 && !kept.contains(prior.as_str()) {
                    states.remove(prior.as_str());
                }
            }
        }
    }
    let mut results = vec![OwnerStates::new(); count];
    for (commit, groups) in states {
        for (index, state) in groups.into_iter().enumerate() {
            if let Some(state) = state {
                results[index].insert(commit.clone(), state);
            }
        }
    }
    Ok(results)
}

/// Order ancestry records so each commit follows every listed parent. One
/// `rev-list --topo-order --reverse` listing already is, and keeps its order.
fn parents_first(records: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let position: std::collections::HashMap<&str, usize> = records
        .iter()
        .enumerate()
        .map(|(index, fields)| (fields[0].as_str(), index))
        .collect();
    let mut waiting = vec![0usize; records.len()];
    let mut children = vec![Vec::new(); records.len()];
    for (index, fields) in records.iter().enumerate() {
        for prior in fields.iter().skip(1) {
            if let Some(&parent) = position.get(prior.as_str()) {
                waiting[index] += 1;
                children[parent].push(index);
            }
        }
    }
    let mut ready: std::collections::BTreeSet<usize> =
        (0..records.len()).filter(|index| waiting[*index] == 0).collect();
    let mut order = Vec::with_capacity(records.len());
    while let Some(index) = ready.pop_first() {
        order.push(index);
        for &child in &children[index] {
            waiting[child] -= 1;
            if waiting[child] == 0 {
                ready.insert(child);
            }
        }
    }
    let mut records: Vec<_> = records.into_iter().map(Some).collect();
    order.into_iter().filter_map(|index| records[index].take()).collect()
}

/// cas-90d8: find the first ordinary commit on the walked route that renames
/// `path`, and carry the owners its parent held through that rename's own
/// hunks. Git must pair the two paths as one rename; a delete beside an
/// unrelated add, a rename resolved inside a merge, or a parent whose
/// ownership is already lost is not followed, so it stays dropped.
fn follow_rename(
    repo: &Path,
    states: &OwnerStates,
    start: &str,
    target: &str,
    path: &str,
    cycle: &[String],
) -> Result<Option<(String, String, Vec<Option<OwnedLines>>)>, String> {
    let deletions = text(
        repo,
        &[
            "log",
            "--ancestry-path",
            "--no-merges",
            "--no-renames",
            "--topo-order",
            "--reverse",
            "--diff-filter=D",
            "--format=%H",
            &format!("{start}..{target}"),
            "--",
            path,
        ],
    )?;
    for commit in deletions.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let parent = text(repo, &["rev-parse", &format!("{commit}^1")])?;
        let parent = parent.trim();
        let Some(previous) = states.get(parent) else {
            continue;
        };
        if previous.iter().all(Option::is_none) {
            continue;
        }
        let listing = text(repo, &["diff", "-M", "--name-status", "-z", parent, commit, "--"])?;
        let fields: Vec<_> = listing.split('\0').collect();
        let mut renamed_to = None;
        let mut index = 0;
        while index < fields.len() {
            let status = fields[index];
            if status.starts_with('R') || status.starts_with('C') {
                if status.starts_with('R') && fields.get(index + 1) == Some(&path) {
                    renamed_to = fields.get(index + 2).copied();
                }
                index += 3;
            } else {
                index += 2;
            }
        }
        let Some(renamed_to) = renamed_to.filter(|new| !new.is_empty()) else {
            continue;
        };
        let patch = text(
            repo,
            &["diff", "-M", "--unified=0", parent, commit, "--", path, renamed_to],
        )?;
        if patch.matches("diff --git ").count() != 1
            || !patch.lines().any(|line| line.starts_with("rename from "))
        {
            continue;
        }
        let changes = normalize_ordinary(repo, parent, path, parse_hunks(&patch)?)?;
        let reverted = is_revert_message(&text_once(repo, &["show", "-s", "--format=%B", commit])?);
        let retire_draft = cycle.iter().any(|owned| owned == commit);
        let no_parallel_edits = ParallelEdits::new();
        let edge = EdgeIndex::new(&changes, None);
        let carried = previous
            .iter()
            .map(|owner| {
                owner.as_ref().and_then(|owner| {
                    advance(
                        owner,
                        &edge,
                        true,
                        None,
                        &no_parallel_edits,
                        retire_draft,
                        false,
                        reverted,
                        commit,
                    )
                })
            })
            .collect();
        return Ok(Some((commit.to_string(), renamed_to.to_string(), carried)));
    }
    Ok(None)
}
