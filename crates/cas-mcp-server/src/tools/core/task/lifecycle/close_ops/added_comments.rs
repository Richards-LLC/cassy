use super::{DiffEntry, added_diff_entries, freshest_target_ref, git_merge_base};
use crate::bounded_process::Command;
use cas_code::comments;
use regex::Regex;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::LazyLock;

const KEEP: &[&str] = &[
    r"^safety:",
    r"^# safety\b",
    r"^(?:copyright|licen[sc]e[ds]?|spdx-license-identifier)\b",
    r"^prettier-ignore\b",
    r"^gate(?:-audit)?\[",
    r"^@(?:vitest|jest)-environment\b",
    r"^@ts-check\b",
    r"^<reference\b",
    r"^/// script\b",
    r"^-\*-.*coding",
    r"^shellcheck (?:shell|source)=",
    r"https?://",
    r"\brfc ?\d+\b",
];
const PRODUCT_TEXT_DERIVE: &str =
    r"derive\([^)]*\b(?:Parser|Args|Subcommand|ValueEnum|JsonSchema)\b";

static KEEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i)(?:{})", KEEP.join("|"))).unwrap());
static PRODUCT_TEXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(PRODUCT_TEXT_DERIVE).unwrap());

fn body(line: &str) -> String {
    line.trim_start_matches(['/', '*', '!', '#'])
        .trim_end_matches(['/', '*'])
        .trim()
        .to_string()
}

struct Run {
    path: String,
    first: usize,
    last: usize,
    bodies: Vec<String>,
    doc: bool,
}

impl Run {
    fn lines(&self) -> usize {
        self.last - self.first + 1
    }

    fn label(&self) -> String {
        if self.first == self.last {
            format!("{}:{}", self.path, self.first)
        } else {
            format!("{}:{}-{}", self.path, self.first, self.last)
        }
    }
}

fn runs(diff_text: &str, blobs: &mut Blobs<'_>) -> Vec<Run> {
    let mut found: Vec<Run> = Vec::new();
    for entry in added_diff_entries(diff_text) {
        let DiffEntry::Added(added) = entry else {
            continue;
        };
        if !blobs.comment_lines(&added.path).contains(&added.file_line) {
            continue;
        }
        let line = added.content.trim();
        let doc = added.is_rust_file
            && ((line.starts_with("///") && !line.starts_with("////")) || line.starts_with("//!"));
        let extends = found
            .last()
            .is_some_and(|run| run.path == added.path && run.last + 1 == added.file_line);
        if extends {
            let run = found.last_mut().expect("extends names a run");
            run.last = added.file_line;
            run.bodies.push(body(line));
            run.doc |= doc;
        } else {
            found.push(Run {
                path: added.path,
                first: added.file_line,
                last: added.file_line,
                bodies: vec![body(line)],
                doc,
            });
        }
    }
    found
}

struct Blobs<'a> {
    repo: &'a Path,
    head: &'a str,
    files: HashMap<String, String>,
    comments: HashMap<String, BTreeSet<usize>>,
}

impl Blobs<'_> {
    fn text(&mut self, path: &str) -> &str {
        let (repo, head) = (self.repo, self.head);
        self.files.entry(path.to_string()).or_insert_with(|| {
            git(repo, &["show", &format!("{head}:{path}")])
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        })
    }

    fn comment_lines(&mut self, path: &str) -> &BTreeSet<usize> {
        if !self.comments.contains_key(path) {
            let lines = if comments::supports(path) {
                comments::comment_lines(path, self.text(path))
            } else {
                BTreeSet::new()
            };
            self.comments.insert(path.to_string(), lines);
        }
        &self.comments[path]
    }
}

fn item_after(text: &str, last_doc_line: usize) -> &str {
    text.lines()
        .skip(last_doc_line)
        .map(str::trim_start)
        .find(|line| !line.is_empty() && !line.starts_with("#[") && !line.starts_with("///"))
        .unwrap_or("")
}

fn kept(run: &Run, blobs: &mut Blobs<'_>) -> bool {
    if run.bodies.iter().any(|body| KEEP_RE.is_match(body)) {
        return true;
    }
    if !run.doc {
        return false;
    }
    let text = blobs.text(&run.path);
    PRODUCT_TEXT_RE.is_match(text) || item_after(text, run.last).starts_with("pub ")
}

fn advisory(repo: &Path, head: &str, diff_text: &str) -> Option<String> {
    let mut blobs = Blobs {
        repo,
        head,
        files: HashMap::new(),
        comments: HashMap::new(),
    };
    let flagged: Vec<Run> = runs(diff_text, &mut blobs)
        .into_iter()
        .filter(|run| !kept(run, &mut blobs))
        .collect();
    if flagged.is_empty() {
        return None;
    }
    let count: usize = flagged.iter().map(Run::lines).sum();
    let list = flagged
        .iter()
        .map(|run| format!("- {}", run.label()))
        .collect::<Vec<_>>()
        .join("\n");
    Some(crate::gates::tag(
        "G-176",
        format!(
            "Advisory: the delivery adds {count} comment line(s) outside the cas-no-comments keep list.\n{list}\n\nNext: review each listed line. Delete narration, or reshape the code so it needs none. Keep a line that a keep entry covers: SAFETY, license header, public API doc, framework product text, machine-read directive, external constraint, issue or RFC link, style-only lint suppression. When unsure, leave it and name it in the close note."
        ),
    ))
}

const PATHSPEC: &[&str] = &[
    ".", ":(exclude,glob)**/dist/**", ":(exclude,glob)**/node_modules/**",
    ":(exclude,glob)vendor/**", ":(exclude,glob)**/*.min.*",
];

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|error| format!("git {}: {error}", args[0]))?;
    if !output.status.success() {
        return Err(format!("git {}: {}", args[0], String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(output.stdout)
}

fn delivery_diff(repo: &Path, target: &str, head: &str) -> Option<String> {
    let target = freshest_target_ref(repo, target);
    let base = git_merge_base(repo, head, &target)?;
    let mut args = vec![
        "diff",
        "--unified=0",
        "--no-color",
        "--no-ext-diff",
        "--find-renames",
        base.as_str(),
        head,
        "--",
    ];
    args.extend(PATHSPEC);
    Some(String::from_utf8_lossy(&git(repo, &args).ok()?).into_owned())
}

// gate[G-176 notice]: Park lists comment lines the delivery adds outside the cas-no-comments keep list
pub(super) fn at_park(repo: &Path, target: &str, head: Option<&str>) -> Option<String> {
    let head = head?;
    advisory(repo, head, &delivery_diff(repo, target, head)?)
}

#[cfg(test)]
#[path = "added_comments_tests.rs"]
pub(super) mod tests;
