//! Lightweight structural lint used by the declared pre-close hook.

use super::*;

const LIGHTWEIGHT_LINT_REJECTION_GUIDANCE: &str = concat!(
    "Fix these before retrying close. The supervisor will run the canonical ",
    "merge-time diff review once these basics are clean."
);

const BLOCKED_MACROS: &[(&str, &str)] = &[
    ("unimplemented!(", "`unimplemented!()` — replace with a real implementation"),
    ("todo!(", "`todo!()` — replace with a real implementation"),
    ("dbg!(", "`dbg!()` call — remove debug instrumentation before review"),
];

/// Outcome of the lightweight structural lint run used by the pre-close hook.
#[derive(Debug)]
pub(crate) enum LightweightLintOutcome {
    /// Lint passed — the pre-close hook may continue.
    Pass,
    /// Lint found violations — worker must fix before close.
    Fail(String),
    /// Lint passed, scoped to a fallback branch because the requested parent
    /// no longer resolves (GH #1171). Carries the warning to report.
    PassWithFallback(String),
}

/// Run the lightweight structural lint used in supervisor-owned review mode
/// against the working tree at `project_root` (`git diff HEAD` / `--cached`).
///
/// Prefer [`run_lightweight_structural_lint_with_scope`] for isolated factory
/// workers (cas-dc5d) so lint evaluates the committed task range inside the
/// worker worktree rather than shared main-checkout WIP.
#[cfg(test)]
pub(crate) fn run_lightweight_structural_lint(
    project_root: &std::path::Path,
) -> LightweightLintOutcome {
    run_lightweight_structural_lint_with_scope(project_root, None)
}

/// Lightweight structural lint with optional committed-range scoping.
///
/// Scans the git diff for patterns that must never reach a review queue:
///
/// - `unimplemented!()` / `todo!()` macros (incomplete stubs)
/// - `dbg!` macro calls (leftover debug instrumentation)
/// - Commented-out code blocks larger than 5 consecutive lines
///
/// Macro findings ignore Rust comments and literals. A file is read and parsed
/// only when one of its added lines contains a macro name.
///
/// ## Scope (cas-dc5d)
///
/// - `committed_range_parent = Some(parent)` — diff
///   `merge-base(HEAD, parent)..HEAD` inside `project_root`. Used for
///   isolated worker worktrees so only task commits are linted; unrelated
///   dirty files in the main checkout are never visible. **Fail-closed**
///   (cas-dc5d P2): unsafe/missing parent, failed merge-base, or failed
///   `git diff` returns [`LightweightLintOutcome::Fail`] with an actionable
///   message — never silent Pass.
/// - `committed_range_parent = None` — legacy working-tree `git diff HEAD`
///   (then `--cached`) in `project_root`, for non-isolated closes. Empty
///   diff still Passes (graceful degradation).
#[cfg(test)]
pub(crate) fn run_lightweight_structural_lint_with_scope(
    project_root: &std::path::Path,
    committed_range_parent: Option<&str>,
) -> LightweightLintOutcome {
    run_lightweight_structural_lint_at_tip(project_root, committed_range_parent, "HEAD")
}

#[derive(Debug)]
pub(super) struct AddedLine<'a> {
    pub(super) content: &'a str,
    pub(super) path: String,
    pub(super) file_line: usize,
    pub(super) is_rust_file: bool,
}

#[derive(Debug)]
pub(super) enum DiffEntry<'a> {
    Added(AddedLine<'a>),
    HunkBoundary,
}

pub(super) fn added_diff_entries(diff_text: &str) -> Vec<DiffEntry<'_>> {
    let mut result = Vec::new();
    let mut current_path = String::new();
    let mut current_is_rust = false;
    let mut current_file_line = 0usize;
    let mut hunk_lines = task_attribution::hunk_lines(diff_text).peekable();
    for (line_index, line) in diff_text.lines().enumerate() {
        if let Some((_, content)) = hunk_lines.next_if(|(index, _)| *index == line_index) {
            if let Some(content) = content.strip_prefix('+') {
                current_file_line += 1;
                result.push(DiffEntry::Added(AddedLine {
                    content,
                    path: current_path.clone(),
                    file_line: current_file_line,
                    is_rust_file: current_is_rust,
                }));
            }
        } else if line.starts_with("+++ ") {
            let path = line[4..].trim_start_matches("b/");
            current_path = path.to_string();
            current_is_rust = path.ends_with(".rs");
            current_file_line = 0;
        } else if line.starts_with("@@ ") {
            if let Some(new_start) = parse_hunk_new_start(line) {
                current_file_line = new_start.saturating_sub(1);
            }
            result.push(DiffEntry::HunkBoundary);
        }
    }
    result
}

/// Parse the new-file start line out of a unified-diff hunk header.
///
/// `@@ -12,3 +40,7 @@ optional section heading` → `Some(40)`. The count is
/// optional (`+40` means a single line), and the trailing section heading git
/// appends is ignored. Returns `None` for anything that does not match, so the
/// caller can decide how to degrade.
pub(super) fn parse_hunk_new_start(header: &str) -> Option<usize> {
    // Take the token beginning with '+' from the "@@ ... @@" span. Bounding
    // the search at the closing "@@" keeps a section heading that happens to
    // contain a '+' (e.g. `fn add(a: u32) -> u32 { a + 1 }`) from being read
    // as the hunk range.
    let body = header.strip_prefix("@@ ")?;
    let end = body.find("@@")?;
    let plus_token = body[..end]
        .split_whitespace()
        .find(|t| t.starts_with('+'))?;
    let digits = &plus_token[1..];
    let number = digits.split(',').next()?;
    number.parse::<usize>().ok()
}

/// Resolve the ref the lint should measure the task branch against.
///
/// The close path had two disagreeing notions of "parent" (cas-d0c0): the
/// merge gate measures against the remote-tracking ref, while this lint
/// measured against the bare local branch name. A local `main` that nobody
/// fast-forwarded is arbitrarily stale, and because worktrees share a git
/// directory the staleness is repo-wide — every worker inherits it at once.
/// The result is that commits authored by other lanes get billed to whichever
/// task happens to close next (observed on cas-7d8e: 22 foreign commits, and
/// a finding in a file the task never opened).
///
/// Rather than pick one ref and hope, consider both the local branch and its
/// remote-tracking counterpart and keep whichever produces the *narrowest*
/// range — the merge-base furthest along the history. That is correct in both
/// directions: it defeats a stale local ref (the usual case) and equally
/// defeats a stale remote ref when a supervisor has merged locally without
/// pushing. Ties and unrelated histories fall back to the first candidate.
///
/// Returns the merge-base SHA to diff from, or `None` when no candidate ref
/// resolves — the caller fails closed on that.
fn narrowest_parent_merge_base(
    project_root: &std::path::Path,
    task_tip: &str,
    parent: &str,
) -> Option<String> {
    use crate::bounded_process::Command;

    let merge_base = |candidate: &str| -> Option<String> {
        if !git_ref_exists(project_root, candidate) {
            return None;
        }
        let out = Command::new("git")
            .args(["merge-base", task_tip, candidate])
            .current_dir(project_root)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!sha.is_empty()).then_some(sha)
    };

    // Only synthesise a remote candidate for a bare branch name. A parent that
    // already names a remote ("origin/main") or a path ("release/2.x") is used
    // as given — "origin/origin/main" resolves to nothing and "origin/release/2.x"
    // would be a different branch, not a more current view of this one.
    let mut candidates = vec![parent.to_string()];
    if !parent.contains('/') {
        candidates.push(format!("origin/{parent}"));
    }

    let mut best: Option<String> = None;
    for candidate in &candidates {
        let Some(base) = merge_base(candidate) else {
            continue;
        };
        best = match best {
            None => Some(base),
            // Keep the newer merge-base: if the incumbent is an ancestor of
            // the challenger, the challenger sits further along history and
            // therefore excludes strictly more foreign commits.
            Some(current) => {
                if git_commit_is_ancestor(project_root, &current, &base) {
                    Some(base)
                } else {
                    Some(current)
                }
            }
        };
    }
    best
}

/// Blank out Rust comments and literals, keeping line numbers unchanged.
fn rust_code_without_comments_and_literals(source: &[u8]) -> Option<String> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into()).ok()?;
    let tree = parser.parse(source, None)?;
    let mut code = source.to_vec();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if matches!(
            node.kind(),
            "line_comment" | "block_comment" | "string_literal" | "raw_string_literal"
        ) {
            for byte in &mut code[node.byte_range()] {
                if !matches!(*byte, b'\n' | b'\r') {
                    *byte = b' ';
                }
            }
        } else {
            pending.extend(node.children(&mut node.walk()));
        }
    }
    Some(String::from_utf8_lossy(&code).into_owned())
}

/// Decide whether a run of `//` comment lines is commented-out code or prose.
///
/// Check 3 exists to catch a worker who commented out a block of code instead
/// of deleting it. It is not meant to police documentation, but its only test
/// was "starts with `//` and is not `///`" — so any long-enough explanatory
/// comment tripped it, including section banners of the
/// `// =====` + title + prose + `// =====` shape. Those are legitimate and
/// permanent, so the check would flag them on every close forever (cas-d0c0).
///
/// Heuristic: strip the marker, ignore lines that carry no signal (blank
/// comments and rule lines like `// -----`), drop backtick-quoted names and
/// HTML comment markers, then ask whether a *majority* of
/// the remaining lines look like source code. Real commented-out code is
/// overwhelmingly code-shaped; prose almost never is. A run with no
/// signal-bearing lines at all (a pure box-drawing banner) is prose by
/// definition.
///
/// This is a heuristic on raw diff text with no parser, consistent with the
/// rest of this lint: it will let through a commented-out block written
/// mostly in prose-like DSL, and it errs that way deliberately — a false
/// negative costs a reviewer a comment, a false positive blocks a close.
pub(super) fn comment_run_is_commented_out_code(comment_lines: &[String]) -> bool {
    fn is_rule_line(body: &str) -> bool {
        body.len() >= 4 && body.chars().all(|c| "=-*#~_/+ ".contains(c))
    }

    fn looks_like_code(body: &str) -> bool {
        // Structural punctuation that prose does not end sentences with.
        if body.ends_with(';')
            || body.ends_with('{')
            || body.ends_with('}')
            || body.ends_with("=> {")
            || body.ends_with(',')
        {
            return true;
        }
        for token in ["=>", "->", "()", "&&", "||", "==", "!=", "+=", "let "] {
            if body.contains(token) {
                return true;
            }
        }
        // Assignment, but not prose containing "=" inside words.
        if body.contains(" = ") {
            return true;
        }
        // Statement keywords in leading position.
        let first = body.split_whitespace().next().unwrap_or("");
        #[rustfmt::skip]
        const KEYWORDS: &[&str] = &[
            "fn", "let", "if", "else", "for", "while", "loop", "match", "return", "use", "impl",
            "struct", "enum", "trait", "mod", "pub", "const", "static", "async", "await", "import",
            "export", "function", "var", "class", "def", "print", "println!", "console.log",
            "assert!", "assert_eq!", "self.", "this.",
        ];
        KEYWORDS.contains(&first.trim_end_matches(['(', '!', ';', ':']))
    }

    let mut code = 0usize;
    let mut prose = 0usize;
    for line in comment_lines {
        let body = line
            .trim_start()
            .trim_start_matches('/')
            .trim_start_matches('!')
            .trim();
        if body.is_empty() || is_rule_line(body) {
            continue;
        }
        let body = body
            .split('`')
            .step_by(2)
            .collect::<String>()
            .replace("<!--", "")
            .replace("-->", "");
        if looks_like_code(body.trim()) {
            code += 1;
        } else {
            prose += 1;
        }
    }
    if code == 0 {
        return false;
    }
    code > prose
}

/// Whether a lint parent resolves locally or as its remote-tracking ref
/// (cas-d0c0), using the same rule the scoped lint enforces.
fn lint_parent_resolves(project_root: &std::path::Path, parent: &str) -> bool {
    git_ref_exists(project_root, parent)
        || (!parent.contains('/') && git_ref_exists(project_root, &format!("origin/{parent}")))
}

/// The branch a scoped lint falls back to when its parent is gone (GH #1171):
/// the remote's default branch, then a local or remote `main` or `master`.
pub(super) fn default_branch_lint_fallback(project_root: &std::path::Path) -> Option<String> {
    let remote_head = crate::bounded_process::Command::new("git")
        .args(["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .current_dir(project_root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|name| !name.is_empty() && is_safe_git_refname(name));
    remote_head
        .into_iter()
        .chain(["main", "master", "origin/main", "origin/master"].map(str::to_string))
        .find(|candidate| git_ref_exists(project_root, candidate))
}

pub(super) fn run_lightweight_structural_lint_at_tip(
    project_root: &std::path::Path,
    committed_range_parent: Option<&str>,
    task_tip: &str,
) -> LightweightLintOutcome {
    use crate::bounded_process::Command;

    if let Some(parent) = committed_range_parent
        && is_safe_git_refname(parent)
        && !lint_parent_resolves(project_root, parent)
        && let Some(fallback) = default_branch_lint_fallback(project_root)
        && fallback != parent
    {
        let warning = format!(
            "Structural lint: parent branch `{parent}` no longer resolves (deleted or never \
             fetched), so the lint was scoped to the default branch `{fallback}` instead."
        );
        return match run_lightweight_structural_lint_at_tip(project_root, Some(&fallback), task_tip)
        {
            LightweightLintOutcome::Pass | LightweightLintOutcome::PassWithFallback(_) => {
                LightweightLintOutcome::PassWithFallback(warning)
            }
            LightweightLintOutcome::Fail(message) => {
                LightweightLintOutcome::Fail(format!("{message}\n\n{warning}"))
            }
        };
    }

    // `--unified=0` keeps context lines out of the consecutive-comment check.
    let diff_text = if let Some(parent) = committed_range_parent {
        if !is_safe_git_refname(parent) {
            return LightweightLintOutcome::Fail(format!(
                "Cannot scope structural lint: parent branch name {parent:?} is not a safe git \
                 ref (empty or starts with '-'). Fix the task's parent epic branch and retry."
            ));
        }
        let remote_parent = (!parent.contains('/')).then(|| format!("origin/{parent}"));
        let parent_resolves = git_ref_exists(project_root, parent)
            || remote_parent
                .as_deref()
                .is_some_and(|r| git_ref_exists(project_root, r));
        if !parent_resolves {
            return LightweightLintOutcome::Fail(format!(
                "Cannot scope structural lint: parent branch `{parent}` does not resolve in the \
                 worker worktree, and neither does its remote-tracking ref. Ensure the \
                 epic/integration branch is available locally (fetch or merge base) and retry \
                 close."
            ));
        }
        if !git_ref_exists(project_root, task_tip) {
            return LightweightLintOutcome::Fail(format!(
                "Cannot scope structural lint: task tip `{task_tip}` does not resolve in the \
                 selected task repository."
            ));
        }
        let Some(merge_base) = narrowest_parent_merge_base(project_root, task_tip, parent) else {
            return LightweightLintOutcome::Fail(format!(
                "Cannot scope structural lint: no merge-base between task tip `{task_tip}` and \
                 `{parent}` (or its remote-tracking ref). Check that the worker branch shares \
                 history with the integration branch."
            ));
        };
        match Command::new("git")
            .args(["diff", "--unified=0", &format!("{merge_base}..{task_tip}")])
            .current_dir(project_root)
            .output()
        {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            Ok(o) => {
                let stderr = String::from_utf8_lossy(&o.stderr);
                return LightweightLintOutcome::Fail(format!(
                    "Cannot scope structural lint: `git diff {merge_base}..{task_tip}` failed \
                     against target branch `{parent}`.{maybe_stderr}",
                    maybe_stderr = if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" stderr: {}", stderr.trim())
                    }
                ));
            }
            Err(e) => {
                return LightweightLintOutcome::Fail(format!(
                    "Cannot scope structural lint: failed to spawn git diff ({e})."
                ));
            }
        }
    } else {
        let mut text = String::new();
        for args in [
            &["diff", "--unified=0", "HEAD"][..],
            &["diff", "--unified=0", "--cached"][..],
        ] {
            if let Ok(output) = Command::new("git")
                .args(args)
                .current_dir(project_root)
                .output()
            {
                if output.status.success() && !output.stdout.is_empty() {
                    text = String::from_utf8_lossy(&output.stdout).into_owned();
                    break; // use the first non-empty diff; don't append both
                }
            }
        }
        text
    };

    if diff_text.is_empty() {
        return LightweightLintOutcome::Pass;
    }

    let mut violations: Vec<String> = Vec::new();

    let diff_entries = added_diff_entries(&diff_text);

    let mut code_by_path = std::collections::HashMap::new();
    for entry in &diff_entries {
        let DiffEntry::Added(added) = entry else {
            continue;
        };
        if !added.is_rust_file
            || !BLOCKED_MACROS.iter().any(|(call, _)| added.content.contains(call))
        {
            continue;
        }
        let code = code_by_path.entry(added.path.as_str()).or_insert_with(|| {
            let source = if committed_range_parent.is_some() {
                Command::new("git")
                    .args(["show", &format!("{task_tip}:{}", added.path)])
                    .current_dir(project_root)
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| output.stdout)
            } else {
                std::fs::read(project_root.join(&added.path)).ok()
            }?;
            let code = rust_code_without_comments_and_literals(&source)?;
            Some((String::from_utf8_lossy(&source).into_owned(), code))
        });
        let line = code
            .as_ref()
            .and_then(|(source, code)| {
                let index = added.file_line.checked_sub(1)?;
                (source.lines().nth(index)? == added.content).then(|| code.lines().nth(index))?
            })
            .unwrap_or(added.content);
        for (call, problem) in BLOCKED_MACROS {
            if line.contains(call) {
                violations.push(format!("{} line +{}: {problem}", added.path, added.file_line));
            }
        }
    }

    {
        fn flush_comment_run(
            violations: &mut Vec<String>,
            run_path: &str,
            run_start: usize,
            run_end: usize,
            run_lines: &mut Vec<String>,
        ) {
            let run = run_lines.len();
            if run > 5 && comment_run_is_commented_out_code(run_lines) {
                violations.push(format!(
                    "{} lines +{}–+{}: {} consecutive commented-out lines — \
                     remove or restore the code before review (>5-line threshold)",
                    run_path, run_start, run_end, run
                ));
            }
            run_lines.clear();
        }

        let mut run_lines: Vec<String> = Vec::new();
        let mut run_start = 0usize;
        let mut run_end = 0usize;
        let mut run_path = String::new();
        for entry in &diff_entries {
            let DiffEntry::Added(added) = entry else {
                flush_comment_run(
                    &mut violations,
                    &run_path,
                    run_start,
                    run_end,
                    &mut run_lines,
                );
                run_path.clear();
                continue;
            };
            let trimmed = added.content.trim();
            let is_code_comment = trimmed.starts_with("//")
                && !trimmed.starts_with("///")
                && !trimmed.starts_with("//!");
            if is_code_comment {
                if run_lines.is_empty() || run_path != added.path {
                    flush_comment_run(
                        &mut violations,
                        &run_path,
                        run_start,
                        run_end,
                        &mut run_lines,
                    );
                    run_start = added.file_line;
                    run_path = added.path.clone();
                }
                run_lines.push(trimmed.to_string());
                run_end = added.file_line;
            } else {
                flush_comment_run(
                    &mut violations,
                    &run_path,
                    run_start,
                    run_end,
                    &mut run_lines,
                );
                run_path.clear();
            }
        }
        flush_comment_run(
            &mut violations,
            &run_path,
            run_start,
            run_end,
            &mut run_lines,
        );
    }

    if violations.is_empty() {
        LightweightLintOutcome::Pass
    } else {
        let vlist = violations
            .iter()
            .enumerate()
            .map(|(i, v)| format!("  {}. {}", i + 1, v))
            .collect::<Vec<_>>()
            .join("\n");
        LightweightLintOutcome::Fail(format!(
            "Lightweight structural lint found {} violation(s):\n\n{}\n\n{}",
            violations.len(),
            vlist,
            LIGHTWEIGHT_LINT_REJECTION_GUIDANCE,
        ))
    }
}
