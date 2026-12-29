//! `cas guide`: the Hitchhiker's Guide project directory from the terminal.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cas_project::guide::{Guide, GuideError, registered_root};
use clap::Subcommand;
use serde_json::{Value, json};

use super::JsonReportedFailure;
use crate::mcp::tools::service::guide_ops;

#[derive(Subcommand, Debug)]
pub enum GuideCommands {
    /// Remember this machine's Hitchhiker's Guide checkout for the CLI, MCP and Commander
    Setup {
        /// Checkout that holds projects.yaml
        checkout: PathBuf,
    },
    /// List directory entries
    List {
        /// Only internal products or only client projects
        #[arg(long, value_parser = ["internal", "client"])]
        scope: Option<String>,
    },
    /// Print one entry as JSON, ready to edit and save
    Show {
        /// Cassy project key or Guide slug
        project: String,
    },
    /// Preview this project's Guide entry. Only a synced result confirms sharing.
    Onboard {
        /// Whole JSON plan from onboard, or - for stdin. Edit only entry.project and keep evidence and revisions.
        plan: Option<PathBuf>,
        /// Save and share the approved project and its infrastructure snapshot through Guide sync
        #[arg(long)]
        apply: bool,
        /// With --apply, save locally without sharing
        #[arg(long)]
        local_only: bool,
    },
    /// Print the entry an existing Cassy project would get, without saving it
    Preview {
        /// Registered Cassy project key (default: the current project)
        project: Option<String>,
    },
    /// Save edited show or preview JSON locally without syncing
    Save {
        /// JSON file, or - for standard input
        file: PathBuf,
        /// Registered Cassy project key, needed when the entry has no cassy_project_id
        #[arg(long)]
        project: Option<String>,
    },
}

pub fn execute(cmd: &GuideCommands, json: bool) -> Result<()> {
    let value = run(cmd).map_err(|error| match error.downcast::<GuideError>() {
        Ok(refusal) => refused(&refusal, json),
        Err(error) => error,
    })?;
    match cmd {
        GuideCommands::Setup { .. } if !json => println!("Guide: {}", value["guide"].as_str().unwrap_or("")),
        GuideCommands::List { .. } if !json => print_list(&value),
        _ => println!("{value:#}"),
    }
    if guide_ops::sync_failed(&value) {
        return Err(JsonReportedFailure(anyhow::anyhow!("Guide sync failed. Check recovery before retrying.")).into());
    }
    Ok(())
}

/// With `--json` the refusal is the document MCP returns; otherwise it lists each problem.
fn refused(refusal: &GuideError, json: bool) -> anyhow::Error {
    let mut message = refusal.to_string();
    if let GuideError::Invalid { issues } | GuideError::Malformed { issues } = refusal {
        for issue in issues {
            message.push_str(&format!("\n  {}: {}", issue.field, issue.problem));
        }
    }
    let error = anyhow::Error::msg(message);
    if !json {
        return error;
    }
    println!("{:#}", guide_ops::refusal_body(refusal));
    JsonReportedFailure(error).into()
}

fn current_project() -> Result<PathBuf> {
    Ok(crate::store::find_cas_root()?.parent().context("the Cassy store has no project folder")?.to_path_buf())
}

fn read_document(file: &Path) -> Result<Value> {
    let mut text = String::new();
    if file.as_os_str() == "-" {
        std::io::stdin().read_to_string(&mut text)?;
    } else {
        text = std::fs::read_to_string(file).context("could not read the Guide file")?;
    }
    serde_json::from_str(&text).ok().context("the Guide document is not valid JSON")
}

fn run(cmd: &GuideCommands) -> Result<Value> {
    Ok(match cmd {
        GuideCommands::Setup { checkout } => json!({"guide": Guide::remember(&std::path::absolute(checkout)?)?.dir()}),
        GuideCommands::List { scope } => guide_ops::list(scope.as_deref())?,
        GuideCommands::Show { project } => guide_ops::show(project)?,
        GuideCommands::Onboard { plan, apply, local_only } => {
            let plan = plan.as_deref().map(read_document).transpose()?;
            guide_ops::onboard(&current_project()?, plan.as_ref(), *apply, *local_only)?
        }
        GuideCommands::Preview { project } => {
            let root = match project {
                Some(key) => registered_root(key)?,
                None => current_project()?,
            };
            guide_ops::preview(&root)?
        }
        GuideCommands::Save { file, project } => guide_ops::save(project.as_deref(), &read_document(file)?)?,
    })
}

fn print_list(value: &Value) {
    for entry in value["entries"].as_array().into_iter().flatten() {
        let project = &entry["project"];
        let text = |field: &str| project[field].as_str().unwrap_or("-");
        println!(
            "{}  {}  {}  {}  {}",
            text("slug"),
            text("name"),
            text("scope"),
            text("primary_owner"),
            text("cassy_project_id")
        );
    }
}
