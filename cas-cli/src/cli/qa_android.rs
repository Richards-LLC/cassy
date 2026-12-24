//! `cas qa android`: leased headless emulators, compact UI walks and release hygiene (GH #2914).
//!
//! A lease is one `android-emulator-<port>` record in the server registry, which already
//! supplies the pid/start-time fingerprint, containment and process-group teardown.

mod lease;
mod release;
mod ui;
mod walk;

use super::Cli;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct AndroidArgs {
    #[command(subcommand)]
    command: AndroidCommand,
}

#[derive(Subcommand)]
enum AndroidCommand {
    /// Boot a headless emulator on a free port and hold it exclusively
    Lease {
        #[arg(long)]
        avd: String,
        /// Restore this warm snapshot instead of cold booting
        #[arg(long)]
        snapshot: Option<String>,
        /// Hold the AVD alone and writable, which `snapshot-save` needs
        #[arg(long)]
        writable: bool,
        /// Release the lease when this task parks, closes or is cancelled
        #[arg(long, value_parser = crate::qa_ledger::covered_task_id)]
        task: Option<String>,
        #[arg(long, default_value_t = 180)]
        timeout_secs: u64,
    },
    /// Stop a leased emulator and every process it started
    Release { serial: String },
    /// Show live leases and the AVDs that can be leased
    List,
    /// Save the running state of a `--writable` lease as a warm snapshot
    SnapshotSave { serial: String, name: String },
    /// Return a lease to a saved snapshot
    SnapshotLoad { serial: String, name: String },
    /// Print the numbered elements on screen
    Index { serial: String },
    /// Perform one action, wait for the screen to settle and print what changed
    Act {
        serial: String,
        #[command(subcommand)]
        action: ui::Action,
    },
    /// Save a settled PNG screenshot
    Capture { serial: String, out: PathBuf },
    /// Run a YAML recipe and write an evidence bundle with a LEDGER.md
    Walk {
        serial: String,
        recipe: PathBuf,
        /// New or empty directory for the bundle
        #[arg(long)]
        out: PathBuf,
        /// Task the ledger is evidence for (defaults to the lease's task)
        #[arg(long, value_parser = crate::qa_ledger::covered_task_id)]
        task: Option<String>,
    },
    /// Refuse test-only flags in what a project or APK would release
    CheckRelease {
        /// Gradle project directory or built .apk
        path: PathBuf,
    },
}

/// Print `json` under `--json`, otherwise the text.
fn report(cli: &Cli, json: serde_json::Value, text: &str) -> Result<()> {
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&json)?);
    } else {
        println!("{}", text.trim_end());
    }
    Ok(())
}

pub fn execute(args: &AndroidArgs, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    if let AndroidCommand::CheckRelease { path } = &args.command {
        let findings = release::check(path)?;
        let text = if findings.is_empty() {
            format!("PASS: no test-only flags reach release in {}", path.display())
        } else {
            format!("FAIL: {} test-only flag(s) reach release\n{}", findings.len(), findings.join("\n"))
        };
        report(cli, serde_json::json!({"ok": findings.is_empty(), "findings": findings}), &text)?;
        return fail_if(!findings.is_empty(), cli, "test-only flags reach the release build");
    }
    let root = cas_root.context("No Cassy project; run cas init first")?;
    let sdk = lease::Sdk::find()?;
    let device = |serial: &str| -> Result<ui::Device> {
        lease::held(root, serial)?;
        Ok(ui::Device::new(&sdk, root, serial))
    };
    match &args.command {
        AndroidCommand::CheckRelease { .. } => unreachable!("handled above"),
        AndroidCommand::Lease { avd, snapshot, writable, task, timeout_secs } => {
            let lease = lease::acquire(root, &sdk, &lease::Request {
                avd: avd.clone(),
                snapshot: snapshot.clone(),
                writable: *writable,
                owner: lease::Owner::caller(task.clone()),
                timeout: std::time::Duration::from_secs(*timeout_secs),
            })?;
            report(cli, serde_json::to_value(&lease)?, &format!(
                "{} leased: {}\nRelease: cas qa android release {}", lease.serial, lease.line(), lease.serial
            ))
        }
        AndroidCommand::Release { serial } => {
            let record = lease::held(root, serial)?;
            lease::release(root, &sdk, &record)?;
            report(cli, serde_json::json!({"serial": serial, "released": true}), &format!("{serial} released"))
        }
        AndroidCommand::List => {
            let leases = lease::list(root)?;
            let avds = sdk.avds()?;
            let mut text = leases.iter().map(|lease| format!("{}  {}\n", lease.serial, lease.line())).collect::<String>();
            if leases.is_empty() {
                text.push_str("No live leases\n");
            }
            text.push_str(&format!("AVDs: {}", avds.join(", ")));
            report(cli, serde_json::json!({"leases": leases, "avds": avds}), &text)
        }
        AndroidCommand::SnapshotSave { serial, name } => {
            lease::snapshot_save(root, &sdk, serial, name)?;
            report(cli, serde_json::json!({"serial": serial, "saved": name}), &format!(
                "Saved {name}. Release this lease, then: cas qa android lease --avd <avd> --snapshot {name}"
            ))
        }
        AndroidCommand::SnapshotLoad { serial, name } => {
            lease::snapshot_load(root, &sdk, serial, name)?;
            report(cli, serde_json::json!({"serial": serial, "loaded": name}), &format!("{serial} is at {name}"))
        }
        AndroidCommand::Index { serial } => {
            let screen = device(serial)?.index()?;
            report(cli, serde_json::to_value(&screen)?, &screen.render())
        }
        AndroidCommand::Act { serial, action } => {
            let (screen, diff) = device(serial)?.act(action)?;
            report(cli, serde_json::json!({"screen": screen, "diff": diff}), &format!(
                "{}\n{}", screen.heading(), diff.join("\n")
            ))
        }
        AndroidCommand::Capture { serial, out } => {
            let (frame, settled) = device(serial)?.settle()?;
            frame.save(out)?;
            let note = frame.note(settled);
            report(cli, serde_json::json!({"path": out, "settled": settled, "black": frame.is_black()}), &format!("{} ({note})", out.display()))
        }
        AndroidCommand::Walk { serial, recipe, out, task } => {
            let task = task.clone().or(lease::held(root, serial)?.owner_task);
            let outcome = walk::run(&device(serial)?, recipe, out, task.as_deref())?;
            let text = match &outcome.failure {
                None => format!("PASS: {} steps\n{}", outcome.steps, outcome.ledger.display()),
                Some(failure) => format!("FAIL: {failure}\n{}", outcome.ledger.display()),
            };
            report(cli, serde_json::to_value(&outcome)?, &text)?;
            fail_if(outcome.failure.is_some(), cli, "the walk failed; its evidence bundle is complete")
        }
    }
}

/// Exit non-zero after the report, without a second document under `--json`.
fn fail_if(failed: bool, cli: &Cli, message: &str) -> Result<()> {
    if !failed {
        return Ok(());
    }
    if cli.json {
        return Err(super::JsonReportedFailure(anyhow::anyhow!("{message}")).into());
    }
    bail!("{message}")
}
