use super::{DiffEntry, added_diff_entries, freshest_target_ref, git_merge_base};
use crate::bounded_process::Command;
use regex::Regex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

const SLASH_STYLE: &[&str] = &["rs", "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];
const HASH_STYLE: &[&str] = &["py", "sh", "bash", "zsh"];

const KEEP: &[&str] = &[
    r"^safety:",
    r"^# safety\b",
    r"^(?:copyright|licen[sc]e[ds]?|spdx-license-identifier)\b",
    r"^prettier-ignore\b",
    r"^gate(?:-audit)?\[",
    r"https?://",
    r"\brfc ?\d+\b",
];
const PRODUCT_TEXT_DERIVE: &str =
    r"derive\([^)]*\b(?:Parser|Args|Subcommand|ValueEnum|JsonSchema)\b";

static KEEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i)(?:{})", KEEP.join("|"))).unwrap());
static PRODUCT_TEXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(PRODUCT_TEXT_DERIVE).unwrap());

#[derive(Clone, Copy)]
enum Style {
    Slash,
    Hash,
}

fn style(path: &str) -> Option<Style> {
    let extension = path.rsplit_once('.')?.1;
    if SLASH_STYLE.contains(&extension) {
        Some(Style::Slash)
    } else if HASH_STYLE.contains(&extension) {
        Some(Style::Hash)
    } else {
        None
    }
}

fn block_body(line: &str) -> String {
    line.trim_start_matches('/')
        .trim_start_matches('*')
        .trim_end_matches('/')
        .trim_end_matches('*')
        .trim()
        .to_string()
}

fn comment_body(line: &str, style: Style, in_block: &mut bool) -> Option<String> {
    match style {
        Style::Hash => (line.starts_with('#') && !line.starts_with("#!"))
            .then(|| line.trim_start_matches('#').trim().to_string()),
        Style::Slash if *in_block => {
            *in_block = !line.contains("*/");
            Some(block_body(line))
        }
        Style::Slash if line.starts_with("//") => Some(
            line.trim_start_matches('/')
                .trim_start_matches('!')
                .trim()
                .to_string(),
        ),
        Style::Slash if line.starts_with("/*") => {
            *in_block = !line.contains("*/");
            Some(block_body(line))
        }
        Style::Slash => None,
    }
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

fn runs(diff_text: &str) -> Vec<Run> {
    let mut found: Vec<Run> = Vec::new();
    let mut in_block = false;
    for entry in added_diff_entries(diff_text) {
        let DiffEntry::Added(added) = entry else {
            in_block = false;
            continue;
        };
        let line = added.content.trim();
        let Some(body) =
            style(&added.path).and_then(|style| comment_body(line, style, &mut in_block))
        else {
            continue;
        };
        let doc = added.is_rust_file
            && ((line.starts_with("///") && !line.starts_with("////")) || line.starts_with("//!"));
        let extends = found
            .last()
            .is_some_and(|run| run.path == added.path && run.last + 1 == added.file_line);
        if extends {
            let run = found.last_mut().expect("extends names a run");
            run.last = added.file_line;
            run.bodies.push(body);
            run.doc |= doc;
        } else {
            found.push(Run {
                path: added.path,
                first: added.file_line,
                last: added.file_line,
                bodies: vec![body],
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
    };
    let flagged: Vec<Run> = runs(diff_text)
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
            "Advisory: the delivery adds {count} comment line(s) outside the cas-no-comments keep list.\n{list}\n\nNext: delete each one, or reshape the code so it needs none. Keep one only when a keep entry names it: SAFETY, license header, public API doc, framework product text, issue or RFC link, style-only lint suppression."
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
        "--no-renames",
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
