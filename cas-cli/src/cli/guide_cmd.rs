//! `cas guide`: the Hitchhiker's Guide project directory from the terminal.

use std::ffi::OsString;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cas_project::guide::{Caller, EnvOp, Guide, GuideError, SecretAction, SecretTarget, TokenError, TokenStore, hitchhiker, registered_root, secret_item, service_account};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::JsonReportedFailure;
use crate::config::operator_policy::InvocationContext;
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
    /// Keep each project's 1Password service-account token in a private file on this machine
    #[command(subcommand)]
    Token(TokenCommands),
    /// Show or change one 1Password field of the current project, only for a person at their own terminal
    #[command(subcommand)]
    Secret(SecretCommands),
    /// Check this project's .env.op, add pointers to it, and use its secrets without showing them
    #[command(subcommand)]
    Env(EnvCommands),
    /// Run `hitchhiker` with one project's 1Password token, which only that process receives
    Exec {
        /// Cassy project key or Guide slug (default: the current project)
        #[arg(long)]
        project: Option<String>,
        /// Arguments for hitchhiker, after --
        #[arg(last = true, required = true)]
        args: Vec<OsString>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SecretCommands {
    /// Show one value on a private screen until you press a key
    Reveal(SecretField),
    /// Create an item holding one hidden value that you type and confirm
    Create(SecretField),
    /// Replace one value of an existing item with one that you type and confirm
    Rotate(SecretField),
}

#[derive(Args, Debug)]
pub struct SecretField {
    /// Item name
    item: String,
    /// Field name, such as API_KEY
    field: String,
    /// Which of this project's two vaults
    #[arg(long, value_parser = ["dev", "prod"])]
    vault: String,
}

#[derive(Subcommand, Debug)]
pub enum EnvCommands {
    /// Report problems in .env.op, whether Git ignores .env, and whether `op` is ready without a prompt
    Check(EnvFile),
    /// Point a key at a 1Password field in this project's vaults, and make Git ignore .env
    AddPointer {
        key: String,
        /// op://<vault>/<item>/<field>, never a secret value
        pointer: String,
        #[command(flatten)]
        env: EnvFile,
    },
    /// Write the secrets to a new env file that Git ignores
    Inject {
        /// .env or .env.<name>, relative to the checkout
        #[arg(long, default_value = ".env")]
        to: PathBuf,
        #[command(flatten)]
        env: EnvFile,
    },
    /// Run a command with the secrets in its environment; `op` hides them in its output
    Run {
        #[command(flatten)]
        env: EnvFile,
        /// The command, after --
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
}

#[derive(Args, Debug)]
pub struct EnvFile {
    /// The .env.op file, relative to the checkout
    #[arg(long, default_value = ".env.op")]
    file: PathBuf,
}

#[derive(Subcommand, Debug)]
pub enum TokenCommands {
    /// Save the token read from standard input
    Set(TokenAccount),
    /// Say whether a usable token is saved: present, missing or unsafe
    Status(TokenAccount),
    /// Delete the saved token
    Clear(TokenAccount),
}

#[derive(Args, Debug)]
pub struct TokenAccount {
    /// Cassy project key or Guide slug (default: the current project)
    #[arg(long, conflicts_with = "account")]
    project: Option<String>,
    /// 1Password service account, such as sa-ps-cassy-dev
    #[arg(long)]
    account: Option<String>,
}

pub fn execute(cmd: &GuideCommands, json: bool) -> Result<()> {
    let shown = |error: anyhow::Error| match error.downcast::<GuideError>() {
        Ok(refusal) => refused(&refusal, json),
        Err(error) => error,
    };
    if let GuideCommands::Exec { project, args } = cmd {
        return exec(project.as_deref(), args).map_err(shown);
    }
    if let GuideCommands::Env(EnvCommands::Run { env, command }) = cmd {
        return env_run(env, command).map_err(shown);
    }
    let value = run(cmd).map_err(shown)?;
    match cmd {
        GuideCommands::Setup { .. } if !json => println!("Guide: {}", value["guide"].as_str().unwrap_or("")),
        GuideCommands::List { .. } if !json => print_list(&value),
        GuideCommands::Token(_) if !json => {
            let text = |field: &str| value[field].as_str().unwrap_or("");
            println!("{}: {} ({})", text("account"), text("status"), text("path"));
            if value["fix"].is_string() {
                println!("{}", text("fix"));
            }
        }
        GuideCommands::Secret(_) if !json => {
            let text = |field: &str| value[field].as_str().unwrap_or("");
            println!("{}: {} of {} in {}", text("status"), text("field"), text("item"), text("vault"));
        }
        _ => println!("{value:#}"),
    }
    if guide_ops::sync_failed(&value) {
        return Err(JsonReportedFailure(anyhow::anyhow!("Guide sync failed. Check recovery before retrying.")).into());
    }
    if matches!(cmd, GuideCommands::Env(EnvCommands::Check(_))) && !(value["valid"] == true && value["env_ignored"] == true) {
        return Err(JsonReportedFailure(anyhow::anyhow!(".env.op or its .gitignore needs a fix")).into());
    }
    Ok(())
}

fn env_op(env: &EnvFile) -> Result<(Guide, TokenStore, Caller, EnvOp)> {
    let (guide, caller) = (Guide::configured()?, caller());
    let file = EnvOp::open(&guide, &caller, &std::env::current_dir()?, &env.file)?;
    Ok((guide, TokenStore::configured()?, caller, file))
}

/// Exits with the command's own status when it fails.
fn env_run(env: &EnvFile, command: &[OsString]) -> Result<()> {
    let (guide, store, caller, file) = env_op(env)?;
    let (mut command, pointers) = file.run(&guide, &store, &caller, command)?;
    let status = command.status().context("op could not start")?;
    // Exiting skips destructors.
    drop(pointers);
    exit_unless_success(status)
}

fn env(cmd: &EnvCommands) -> Result<Value> {
    let (EnvCommands::Check(env) | EnvCommands::AddPointer { env, .. } | EnvCommands::Inject { env, .. } | EnvCommands::Run { env, .. }) = cmd;
    let (guide, store, caller, file) = env_op(env)?;
    Ok(match cmd {
        EnvCommands::Check(_) => json!(file.check(&guide, &store, &caller)),
        EnvCommands::AddPointer { key, pointer, .. } => {
            file.add_pointer(&guide, &store, &caller, key, pointer)?;
            json!({"file": env.file, "key": key, "status": "saved"})
        }
        EnvCommands::Inject { to, .. } => {
            let keys = file.inject(&guide, &store, &caller, to)?;
            json!({"file": to, "keys": keys, "status": "written"})
        }
        EnvCommands::Run { .. } => unreachable!("execute runs op itself"),
    })
}

/// Exits with hitchhiker's own status when it fails.
fn exec(project: Option<&str>, args: &[OsString]) -> Result<()> {
    let mut command = hitchhiker(&Guide::configured()?, &TokenStore::configured()?, &caller(), project, args)?;
    let status = command.status().context("hitchhiker could not start")?;
    exit_unless_success(status)
}

fn exit_unless_success(status: std::process::ExitStatus) -> Result<()> {
    if !status.success() {
        use std::os::unix::process::ExitStatusExt;
        std::process::exit(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)));
    }
    Ok(())
}

fn caller() -> Caller {
    Caller::from_env(crate::store::find_cas_root().ok().and_then(|root| Some(root.parent()?.to_path_buf())))
}

/// Reports what was done, never the value.
fn secret(cmd: &SecretCommands) -> Result<Value> {
    let (action, status, of) = match cmd {
        SecretCommands::Reveal(of) => (SecretAction::Reveal, "shown", of),
        SecretCommands::Create(of) => (SecretAction::Create, "created", of),
        SecretCommands::Rotate(of) => (SecretAction::Rotate, "rotated", of),
    };
    let target = SecretTarget { prod: of.vault == "prod", item: &of.item, field: &of.field };
    let context = InvocationContext::from_process();
    let vault = secret_item(action, target, &Guide::configured()?, &caller(), &context, Path::new("/dev/tty"))?;
    Ok(json!({"status": status, "vault": vault, "item": of.item, "field": of.field}))
}

fn token(cmd: &TokenCommands) -> Result<Value> {
    let store = TokenStore::configured()?;
    let (TokenCommands::Set(of) | TokenCommands::Status(of) | TokenCommands::Clear(of)) = cmd;
    let account = match &of.account {
        Some(account) => account.clone(),
        None => service_account(&Guide::configured()?, &caller(), of.project.as_deref())?,
    };
    let path = store.path(&account)?;
    let (status, fix) = match cmd {
        TokenCommands::Set(_) => {
            let input = std::io::stdin();
            anyhow::ensure!(!input.is_terminal(), "the token would show on screen; pipe it to `cas guide token set` instead");
            store.set(&account, input)?;
            ("saved", None)
        }
        TokenCommands::Status(_) => match store.load(&account) {
            Ok(_) => ("present", None),
            Err(error @ TokenError::Missing { .. }) => ("missing", Some(error.to_string())),
            Err(error @ TokenError::Unsafe { .. }) => ("unsafe", Some(error.to_string())),
            Err(error) => return Err(error.into()),
        },
        TokenCommands::Clear(_) => (if store.clear(&account)? { "cleared" } else { "missing" }, None),
    };
    Ok(json!({"account": account, "status": status, "path": path, "fix": fix}))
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
            guide_ops::onboard(&caller(), crate::harness_policy::is_supervisor_from_env(), &current_project()?, plan.as_ref(), *apply, *local_only)?
        }
        GuideCommands::Preview { project } => {
            let root = match project {
                Some(key) => registered_root(key)?,
                None => current_project()?,
            };
            guide_ops::preview(&root)?
        }
        GuideCommands::Save { file, project } => guide_ops::save(project.as_deref(), &read_document(file)?)?,
        GuideCommands::Token(cmd) => token(cmd)?,
        GuideCommands::Secret(cmd) => secret(cmd)?,
        GuideCommands::Env(cmd) => env(cmd)?,
        GuideCommands::Exec { .. } => unreachable!("execute runs hitchhiker itself"),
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
