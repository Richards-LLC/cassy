use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Args;

use cas_core::sync::{AgentsMdSyncMode, sync_agents_md};

use crate::bounded_process::Command;
use crate::cli::Cli;

/// Arguments for `cas sync agents-md`.
#[derive(Debug, Clone, Args)]
pub struct AgentsMdArgs {
    /// Exit unsuccessfully instead of writing when AGENTS.md is stale
    #[arg(long, conflicts_with = "write")]
    pub check: bool,

    /// Write generated AGENTS.md files (the default unless --check is used)
    #[arg(long)]
    pub write: bool,
}

pub fn execute(args: &AgentsMdArgs, _cli: &Cli) -> anyhow::Result<()> {
    let project_root = std::env::current_dir()?;
    let mode = if args.check {
        AgentsMdSyncMode::Check
    } else {
        AgentsMdSyncMode::Write
    };
    #[cfg(feature = "mcp-proxy")]
    if !args.check {
        crate::cli::integrate::violet_retirement::retire_installed_hub(Some(
            &project_root.join(".cas/proxy.toml"),
        ))?;
    }
    let report = sync_agents_md(&project_root, repository_claude_md(&project_root)?, mode)?;

    if args.check && report.stale_count() > 0 {
        for file in report.stale_files() {
            eprintln!("stale: {}", file.output.display());
        }
        anyhow::bail!(
            "{} AGENTS.md file(s) are stale; run `cas sync agents-md --write`",
            report.stale_count()
        );
    }

    if args.check {
        println!(
            "AGENTS.md files are current ({} checked).",
            report.files.len()
        );
    } else {
        println!("Synchronized {} AGENTS.md file(s).", report.files.len());
    }
    Ok(())
}

/// The CLAUDE.md files the enclosing repository tracks below `root`, plus one
/// at `root` that is not added yet. `None` outside a repository.
fn repository_claude_md(root: &Path) -> anyhow::Result<Option<Vec<PathBuf>>> {
    if !root.ancestors().any(|dir| dir.join(".git").exists()) {
        return Ok(None);
    }
    let output = Command::new("git")
        .current_dir(root)
        .args(["ls-files", "-z", "-t", "--", ":(glob)**/CLAUDE.md"])
        .output()
        .context("could not run git ls-files")?;
    anyhow::ensure!(
        output.status.success(),
        "git ls-files failed in {}: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let listing = String::from_utf8(output.stdout).context("git ls-files listed a non-UTF-8 path")?;
    let mut files: Vec<PathBuf> = listing
        .split_terminator('\0')
        // `S` marks a file that sparse checkout leaves out on purpose.
        .filter_map(|entry| entry.split_once(' ').filter(|(tag, _)| *tag != "S"))
        .map(|(_, path)| path.into())
        .collect();
    if root.join("CLAUDE.md").is_file() {
        files.push("CLAUDE.md".into());
    }
    Ok(Some(files))
}
