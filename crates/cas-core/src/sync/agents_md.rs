//! Generate Codex's `AGENTS.md` from a project's `CLAUDE.md` files.
//!
//! `CLAUDE.md` remains the source of truth. This module contains no CLI
//! dependencies so its transformation and filesystem behavior can be tested
//! independently from command parsing.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use crate::error::CoreError;

/// Prefix placed at the start of every generated file.
pub const GENERATED_HEADER: &str =
    "<!-- Auto-generated from CLAUDE.md by `cas sync agents-md`. Do not edit directly. -->\n";

/// Whether synchronization should update files or only report stale output.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum AgentsMdSyncMode {
    Check,
    Write,
}

/// One generated file considered by an agents-md synchronization run.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AgentsMdFileReport {
    pub source: PathBuf,
    pub output: PathBuf,
    pub changed: bool,
}

/// Aggregate result of an agents-md synchronization run.
#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub struct AgentsMdSyncReport {
    pub files: Vec<AgentsMdFileReport>,
}

impl AgentsMdSyncReport {
    /// Files whose current AGENTS.md did not match the generated output.
    pub fn stale_files(&self) -> impl Iterator<Item = &AgentsMdFileReport> {
        self.files.iter().filter(|file| file.changed)
    }

    pub fn stale_count(&self) -> usize {
        self.stale_files().count()
    }
}

/// Transform CLAUDE.md source into its generated AGENTS.md representation.
pub fn transform_agents_md(source: &str) -> String {
    let source = source.replace("mcp__cas__", "mcp__cs__");
    let body = transform_markers(&source);
    format!("{GENERATED_HEADER}{body}")
}

/// Synchronize every CLAUDE.md below `project_root` with its adjacent AGENTS.md.
///
/// `repository_files` are the CLAUDE.md paths a repository owns, relative to
/// `project_root`; each must exist. Without a repository, pass `None` to walk
/// the directories. A repository is never walked: other processes create and
/// delete untracked directories in it, and one that vanishes fails the walk.
///
/// Build products and VCS metadata are ignored so a project checkout is the
/// source boundary, rather than every nested dependency checkout it contains.
pub fn sync_agents_md(
    project_root: &Path,
    repository_files: Option<Vec<PathBuf>>,
    mode: AgentsMdSyncMode,
) -> Result<AgentsMdSyncReport, CoreError> {
    let mut sources = Vec::new();
    if let Some(paths) = repository_files {
        for path in paths {
            if path.iter().any(ignored_directory) {
                continue;
            }
            let source = project_root.join(path);
            // Like the walk, skip a symlink: it may point at AGENTS.md itself.
            if fs::symlink_metadata(&source).map_err(at(&source))?.is_file() {
                sources.push(source);
            }
        }
    } else {
        discover_claude_md(project_root, &mut sources)?;
    }
    sources.sort();
    sources.dedup();

    let mut files = Vec::with_capacity(sources.len());
    for source in sources {
        let source_text = fs::read_to_string(&source).map_err(at(&source))?;
        let output = source.with_file_name("AGENTS.md");
        // A CLAUDE.md that imports `@AGENTS.md` makes AGENTS.md the canonical
        // file (skills audit D3): there is nothing to generate, and writing
        // would overwrite the source of truth.
        if imports_agents_md(&source_text) {
            fs::metadata(&output).map_err(at(&output))?;
            files.push(AgentsMdFileReport {
                source,
                output,
                changed: false,
            });
            continue;
        }
        let generated = transform_agents_md(&source_text);
        let current = match fs::read_to_string(&output) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(at(&output)(error)),
        };
        let changed = current.as_deref() != Some(generated.as_str());

        if changed && mode == AgentsMdSyncMode::Write {
            fs::write(&output, generated).map_err(at(&output))?;
        }

        files.push(AgentsMdFileReport {
            source,
            output,
            changed,
        });
    }

    Ok(AgentsMdSyncReport { files })
}

/// True when `claude_md` imports AGENTS.md with a bare `@AGENTS.md` line.
pub fn imports_agents_md(claude_md: &str) -> bool {
    claude_md.lines().any(|line| line.trim() == "@AGENTS.md")
}

/// Name the file or directory an IO error came from.
fn at(path: &Path) -> impl Fn(io::Error) -> CoreError + '_ {
    move |error| CoreError::Other(format!("{}: {error}", path.display()))
}

fn discover_claude_md(dir: &Path, sources: &mut Vec<PathBuf>) -> Result<(), CoreError> {
    for entry in fs::read_dir(dir).map_err(at(dir))? {
        let entry = entry.map_err(at(dir))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(at(&path))?;
        if file_type.is_dir() {
            if !ignored_directory(entry.file_name().as_ref()) {
                discover_claude_md(&path, sources)?;
            }
        } else if file_type.is_file() && entry.file_name() == "CLAUDE.md" {
            sources.push(path);
        }
    }
    Ok(())
}

fn ignored_directory(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(".git" | ".cas" | "target" | "node_modules")
    )
}

fn transform_markers(source: &str) -> String {
    #[derive(Clone, Copy, Eq, PartialEq)]
    enum Mode {
        Normal,
        ClaudeOnly,
        CodexOnly,
        CodexComment,
    }

    let mut output = String::with_capacity(source.len());
    let mut mode = Mode::Normal;

    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        match mode {
            Mode::Normal if trimmed == "<!-- claude-only:start -->" => mode = Mode::ClaudeOnly,
            Mode::Normal if trimmed == "<!-- codex-only:start -->" => mode = Mode::CodexOnly,
            Mode::Normal if trimmed == "<!-- codex-only:start" => mode = Mode::CodexComment,
            Mode::Normal => output.push_str(line),
            Mode::ClaudeOnly if trimmed == "<!-- claude-only:end -->" => mode = Mode::Normal,
            Mode::ClaudeOnly => {}
            Mode::CodexOnly if trimmed == "<!-- codex-only:end -->" => mode = Mode::Normal,
            Mode::CodexOnly if trimmed == "<!--" || trimmed == "-->" => {}
            Mode::CodexOnly => output.push_str(line),
            Mode::CodexComment if trimmed == "codex-only:end -->" => mode = Mode::Normal,
            Mode::CodexComment => output.push_str(line),
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn uncomments_fully_commented_codex_only_blocks() {
        let generated =
            transform_agents_md("<!-- codex-only:start\ncodex guidance\ncodex-only:end -->\n");
        assert_eq!(
            generated,
            format!("{GENERATED_HEADER}codex guidance\n"),
            "the codex-only wrapper must be removed while the generated-file header remains"
        );
    }

    /// Audit D3: a CLAUDE.md that imports `@AGENTS.md` leaves the canonical
    /// AGENTS.md alone in both modes.
    #[test]
    fn a_claude_md_importing_agents_md_marks_it_canonical() {
        let project = tempdir().unwrap();
        fs::write(project.path().join("CLAUDE.md"), "@AGENTS.md\n\nClaude-only line\n").unwrap();
        let agents = project.path().join("AGENTS.md");
        fs::write(&agents, "# Canonical, hand-written\n").unwrap();

        for mode in [AgentsMdSyncMode::Check, AgentsMdSyncMode::Write] {
            let report = sync_agents_md(project.path(), None, mode).unwrap();
            assert_eq!(report.stale_count(), 0);
            assert_eq!(report.files.len(), 1);
        }
        assert_eq!(fs::read_to_string(&agents).unwrap(), "# Canonical, hand-written\n");
        assert!(imports_agents_md("  @AGENTS.md  \n"));
        assert!(!imports_agents_md("see @AGENTS.md for details\n"));
    }
}
