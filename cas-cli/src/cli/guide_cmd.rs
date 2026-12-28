//! `cas guide`: the Hitchhiker's Guide project directory from the terminal.

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result};
use cas_project::guide::Guide;
use clap::Subcommand;
use serde_json::{Value, json};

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
    /// Print the entry an existing Cassy project would get, without saving it
    Preview {
        /// Registered Cassy project key (default: the current project)
        project: Option<String>,
    },
    /// Add or update an entry from edited `show` or `preview` JSON
    Save {
        /// JSON file, or - for standard input
        file: PathBuf,
        /// Registered Cassy project key, needed when the entry has no cassy_project_id
        #[arg(long)]
        project: Option<String>,
    },
}

pub fn execute(cmd: &GuideCommands, json: bool) -> Result<()> {
    let value = match cmd {
        GuideCommands::Setup { checkout } => json!({"guide": Guide::remember(&std::path::absolute(checkout)?)?.dir()}),
        GuideCommands::List { scope } => guide_ops::list(scope.as_deref())?,
        GuideCommands::Show { project } => guide_ops::show(project)?,
        GuideCommands::Preview { project } => {
            let cas_root = crate::store::find_cas_root()?;
            guide_ops::preview(project.as_deref(), cas_root.parent().unwrap_or(&cas_root))?
        }
        GuideCommands::Save { file, project } => {
            let mut text = String::new();
            if file.as_os_str() == "-" {
                std::io::stdin().read_to_string(&mut text)?;
            } else {
                text = std::fs::read_to_string(file).context("could not read the entry file")?;
            }
            let entry = serde_json::from_str(&text).ok().context("the entry is not valid JSON")?;
            guide_ops::save(project.as_deref(), &entry)?
        }
    };
    match cmd {
        GuideCommands::Setup { .. } if !json => println!("Guide: {}", value["guide"].as_str().unwrap_or("")),
        GuideCommands::List { .. } if !json => print_list(&value),
        _ => println!("{value:#}"),
    }
    Ok(())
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
