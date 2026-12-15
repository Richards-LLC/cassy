//! Terminal controls for Commander themes, shared with the `theme` MCP tool.

use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use clap::Subcommand;
use serde_json::Value;

use crate::hub::{self, HubRuntimePaths, MachineIdentityStore};
use crate::theme::ops::{Host, ThemeFixyHost, Themes};
use crate::theme::store::Author;

impl ThemeFixyHost for Host {
    fn find_saved_secret(cas_dir: &Path, project: &Path, name: &str) -> Result<Option<PathBuf>> {
        hub::find_saved_secret(cas_dir, project, name)
    }

    fn save_secret(cas_dir: &Path, project: &Path, name: &str, value: &str) -> Result<PathBuf> {
        hub::save_secret(cas_dir, project, name, value)
    }

    fn default_hub_root() -> Result<PathBuf> {
        Ok(HubRuntimePaths::default_for_user()?.root().to_owned())
    }

    fn hub_running(root: &Path) -> bool {
        !HubRuntimePaths::new(root).lock_holders().is_empty()
    }

    fn paired_browsers(root: &Path, now: DateTime<Utc>) -> Option<usize> {
        hub::paired_browsers(root, now)
    }

    fn machine_id(root: &Path) -> Result<String> {
        Ok(MachineIdentityStore::new(root).load_or_create()?.id)
    }

    fn commander_capture_asset(name: &str) -> Option<(&'static [u8], &'static str)> {
        hub::commander_capture_asset(name)
    }

    fn scene_wrapper() -> String {
        hub::scene_wrapper()
    }

    fn scene_wrapper_csp(frame_ancestor: &str) -> String {
        hub::scene_wrapper_csp(frame_ancestor)
    }

    fn scene_csp(frame_ancestor: &str) -> String {
        hub::scene_csp(frame_ancestor)
    }
}

#[cfg(test)]
impl crate::theme::ops::ThemeFixyTestHost for Host {
    type CasCore = crate::mcp::CasCore;
    type CasService = crate::mcp::CasService;
    type IdRequest = crate::mcp::tools::IdRequest;
    type TaskCloseRequest = crate::mcp::tools::TaskCloseRequest;
    type FixyCommands = super::fixy_cmd::FixyCommands;
    type HubRuntimePaths = HubRuntimePaths;

    fn run_fixy(
        command: &Self::FixyCommands,
        cas_root: &Path,
        json: bool,
        confirm: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<()> {
        super::fixy_cmd::run(command, cas_root, json, confirm)
    }
}

#[derive(Subcommand, Debug)]
pub enum ThemeCommands {
    /// Show the current theme, who set it, and the history
    Read,
    /// Go back one step, or to the default colourway
    Revert {
        /// `previous` (default) or `default`
        #[arg(long, value_parser = ["previous", "default"])]
        to: Option<String>,
    },
    /// Queue a custom theme from history for the selected team library
    SaveHistory {
        #[arg(long, required = true)]
        history_id: Vec<String>,
        /// Approved destination, which must match the selected Cloud team ID
        #[arg(long)]
        team: String,
    },
}

pub fn execute(cmd: &ThemeCommands, json: bool) -> Result<()> {
    let themes = Themes::for_user()?;
    let value = match cmd {
        ThemeCommands::Read => themes.read(Utc::now())?,
        ThemeCommands::Revert { to } => themes.revert(Author::operator(), to.as_deref(), Utc::now())?,
        ThemeCommands::SaveHistory { history_id, team } => serde_json::json!({"queued": themes.save_history(history_id, team)?}),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        match cmd {
            ThemeCommands::Read => print_read(&value),
            ThemeCommands::Revert { .. } => println!("Now: {}", describe(&value)),
            ThemeCommands::SaveHistory { .. } => {
                let queued = value["queued"].as_array().map_or(0, Vec::len);
                println!("Queued {queued} themes for the team library.");
            }
        }
    }
    Ok(())
}

fn describe(entry: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
    let name = text(&entry["name"]);
    let by = match (entry["author"]["name"].as_str(), entry["intent"].as_str()) {
        (Some(author), Some(intent)) => format!(" · {author} · {intent}"),
        _ => String::new(),
    };
    let at = entry["set_at"]
        .as_str()
        .and_then(|at| at.parse::<DateTime<Utc>>().ok())
        .map(|at| format!(" · {}", at.with_timezone(&Local).format("%b %-d, %-I:%M %p")))
        .unwrap_or_default();
    format!("{name}{by}{at}")
}

fn print_read(value: &Value) {
    let current = &value["current"];
    let name = match (&current["choice"]["colourway"], &current["choice"]["custom"]["name"]) {
        (Value::String(key), _) => key.clone(),
        (_, Value::String(name)) => name.clone(),
        _ => String::from("default"),
    };
    let mut line = current.clone();
    line["name"] = Value::String(name);
    println!("Theme: {}", describe(&line));
    println!(
        "Revision {} · owner {} · mood themes {}",
        value["revision"],
        value["owner"].as_str().unwrap_or("open"),
        if value["mood_themes"].as_bool().unwrap_or(false) { "on" } else { "off" },
    );
    for entry in value["history"].as_array().into_iter().flatten() {
        println!("  {} {}", entry["id"].as_str().unwrap_or(""), describe(entry));
    }
    println!("Revert with `cas theme revert`, or `cas theme revert --to default`.");
}
