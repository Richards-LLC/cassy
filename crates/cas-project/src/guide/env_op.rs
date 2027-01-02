//! One project's `.env.op`: checks it, adds pointers, and hands it to `op`. Secret values go straight from `op`
//! to the ignored file or the command, so none reaches Cassy's arguments, messages or logs.

use std::ffi::OsString;
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::hitchhiker::{TOKEN, entry, hitchhiker, installed};
use super::registry::env_op_entries;
use super::{Caller, Guide, GuideError, Issue, Project, RunRefusal, TokenStore};
use crate::bounded_process::{Command, Deadline, run_command};
use crate::store::known_repos::local_git_probe;

const MAX_BYTES: u64 = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
/// The one shared vault the registry's vault convention allows.
const SHARED_VAULT: &str = "ps-shared-dev";

/// Fixed text only: a rejected path or value may itself be a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EnvRefusal {
    #[error("this folder is not in a Git checkout of the Cassy project")]
    OtherCheckout,
    #[error("the path must stay inside the checkout, without `..` or symlinks")]
    UnsafePath,
    #[error("the pointer file must be named .env.op")]
    NotEnvOp,
    #[error("the secrets file must be named .env or .env.<name>, and not .env.op")]
    NotEnvFile,
    #[error("Git tracks the secrets file or does not ignore it; add it to .gitignore, and remove it from Git if it is tracked")]
    NotIgnored,
    #[error("the secrets file already exists; move it away first")]
    Exists,
    #[error("op could not resolve .env.op, so nothing was written. Run `cas guide env check`. Values with quotes, line breaks or `$` do not fit in an env file; use `cas guide env run` for those")]
    OpFailed,
    #[error("the secrets file could not be written, and no part of it was kept")]
    Unwritable,
    #[error("hitchhiker could not save the pointer")]
    PointerNotSaved,
}

#[derive(Debug, Serialize)]
pub struct EnvCheck {
    pub file: PathBuf,
    pub valid: bool,
    pub issues: Vec<Issue>,
    /// Git ignores the `.env` beside the file.
    pub env_ignored: bool,
    pub op_installed: bool,
    /// The file is valid and the saved token reads every vault it uses, so `op` needs no prompt.
    pub ready: bool,
    /// This project's vaults that the saved token reads.
    pub vaults: Vec<String>,
    pub fix: Option<String>,
}

pub struct EnvOp {
    project: Project,
    /// Canonical, and maybe a worktree of the registered checkout.
    checkout: PathBuf,
    path: PathBuf,
}

impl EnvOp {
    /// `path` is relative to the checkout that holds `cwd`, which must be the caller's own project.
    pub fn open(guide: &Guide, caller: &Caller, cwd: &Path, path: &Path) -> anyhow::Result<Self> {
        let project = entry(guide, caller, None)?;
        let (checkout, repository) = git_dirs(cwd).ok_or(EnvRefusal::OtherCheckout)?;
        let registered = caller.project_root.as_deref().and_then(git_dirs);
        anyhow::ensure!(registered.is_some_and(|(_, registered)| registered == repository), EnvRefusal::OtherCheckout);
        anyhow::ensure!(path.file_name().is_some_and(|name| name == ".env.op"), EnvRefusal::NotEnvOp);
        inside(&checkout, path)?;
        Ok(Self { project, checkout, path: path.into() })
    }

    fn vaults(&self) -> [&str; 3] {
        [&self.project.vaults.dev, &self.project.vaults.prod, SHARED_VAULT]
    }

    fn read(&self) -> Result<String, Vec<Issue>> {
        let invalid = |problem| vec![Issue { field: ".env.op".into(), problem }];
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.checkout.join(&self.path))
            .map_err(|error| invalid(if error.kind() == ErrorKind::NotFound { "does not exist" } else { "could not be opened" }))?;
        let mut text = String::new();
        let regular = file.metadata().is_ok_and(|meta| meta.is_file());
        if !regular || file.take(MAX_BYTES + 1).read_to_string(&mut text).is_err() || text.len() as u64 > MAX_BYTES {
            return Err(invalid("is not a regular text file of at most 256 KiB"));
        }
        Ok(text)
    }

    /// The checked pairs, in a temporary file for `op`, and their keys. Comments are left out because `op`
    /// would resolve a pointer in one. Pointers are quoted so that a `#` in a secret does not start a comment.
    fn pointers(&self) -> anyhow::Result<(tempfile::NamedTempFile, Vec<String>)> {
        let invalid = |issues| GuideError::Invalid { issues };
        let text = self.read().map_err(invalid)?;
        let entries = env_op_entries(&text, Some(&self.vaults())).map_err(invalid)?;
        let mut file = tempfile::NamedTempFile::new()?;
        for (key, value) in &entries {
            let quote = if value.starts_with("op://") { "\"" } else { "" };
            writeln!(file, "{key}={quote}{value}{quote}")?;
        }
        Ok((file, entries.into_iter().map(|(key, _)| key.to_owned()).collect()))
    }

    /// `op` with only this project's token. Every other 1Password setting is dropped, including those that
    /// pick another account or turn off masking. So is every variable with a pointer, because `op run` would
    /// resolve it unchecked.
    fn op(&self, guide: &Guide, store: &TokenStore, caller: &Caller) -> anyhow::Result<Command> {
        anyhow::ensure!(!caller.worker, RunRefusal::Worker);
        let mut command = Command::new(installed(guide, caller, "op").ok_or(RunRefusal::NoOp)?);
        let token = store.load(&self.project.service_account)?;
        for (name, value) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("OP_") || value.to_string_lossy().to_ascii_lowercase().contains("op://") {
                command.env_remove(name);
            }
        }
        command.env(TOKEN, token);
        Ok(command)
    }

    pub fn check(&self, guide: &Guide, store: &TokenStore, caller: &Caller) -> EnvCheck {
        let text = self.read();
        let entries = text.as_ref().map_err(Clone::clone).and_then(|text| env_op_entries(text, Some(&self.vaults())));
        let (vaults, mut fix) = match self.readable_vaults(guide, store, caller) {
            Ok(vaults) => (vaults, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        if fix.is_none() {
            fix = match &entries {
                Err(_) => Some("correct the listed issues".into()),
                Ok(entries) => entries
                    .iter()
                    .filter_map(|(_, value)| value.strip_prefix("op://")?.split('/').next())
                    .find(|vault| !vaults.iter().any(|name| name == vault))
                    .map(|vault| format!("the saved token cannot read {vault}; give {} access to it", self.project.service_account)),
            };
        }
        EnvCheck {
            file: self.path.clone(),
            valid: entries.is_ok(),
            issues: entries.err().unwrap_or_default(),
            env_ignored: ignored(&self.checkout.join(self.path.with_file_name(".env"))),
            op_installed: installed(guide, caller, "op").is_some(),
            ready: fix.is_none(),
            vaults,
            fix,
        }
    }

    fn readable_vaults(&self, guide: &Guide, store: &TokenStore, caller: &Caller) -> anyhow::Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Vault {
            name: String,
        }
        let mut command = self.op(guide, store, caller)?;
        let listed = run_command(command.args(["vault", "list", "--format", "json"]), Deadline::after(TIMEOUT), TIMEOUT).ok();
        let listed = listed.filter(|output| output.status.success()).and_then(|output| serde_json::from_slice::<Vec<Vault>>(&output.stdout).ok());
        let listed = listed.ok_or_else(|| anyhow::anyhow!("1Password did not accept the saved token or could not be reached"))?;
        Ok(listed.into_iter().map(|vault| vault.name).filter(|name| self.vaults().contains(&name.as_str())).collect())
    }

    /// Hitchhiker edits the file and the `.gitignore` beside it, once the pointer is known to be this project's.
    pub fn add_pointer(&self, guide: &Guide, store: &TokenStore, caller: &Caller, key: &str, pointer: &str) -> anyhow::Result<()> {
        let line = format!("{key}={pointer}");
        let entries = env_op_entries(&line, Some(&self.vaults())).map_err(|issues| GuideError::Invalid { issues })?;
        anyhow::ensure!(entries == [(key, pointer)], GuideError::invalid("pointer", "is not one KEY and one op:// pointer"));
        let file = self.checkout.join(&self.path);
        for path in [&file, &file.with_file_name(".gitignore")] {
            anyhow::ensure!(!path.is_symlink(), EnvRefusal::UnsafePath);
        }
        let args: [OsString; 6] = ["env".into(), "add-pointer".into(), file.into(), key.into(), pointer.into(), "--fix-gitignore".into()];
        let status = hitchhiker(guide, store, caller, None, &args)?.stdin(Stdio::null()).stdout(Stdio::null()).status()?;
        anyhow::ensure!(status.success(), EnvRefusal::PointerNotSaved);
        Ok(())
    }

    /// Writes the resolved secrets to `target`, a new private file that Git ignores, and returns their keys.
    pub fn inject(&self, guide: &Guide, store: &TokenStore, caller: &Caller, target: &Path) -> anyhow::Result<Vec<String>> {
        let name = target.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        anyhow::ensure!((name == ".env" || name.starts_with(".env.")) && name != ".env.op", EnvRefusal::NotEnvFile);
        let target = inside(&self.checkout, target)?;
        anyhow::ensure!(target.symlink_metadata().is_err_and(|error| error.kind() == ErrorKind::NotFound), EnvRefusal::Exists);
        anyhow::ensure!(ignored(&target), EnvRefusal::NotIgnored);
        let (pointers, keys) = self.pointers()?;

        // This file has no name, so an interrupted or failed `op` leaves nothing behind.
        let mut resolved = tempfile::tempfile()?;
        let status = self
            .op(guide, store, caller)?
            .args(["inject", "--strict"])
            .stdin(pointers.reopen()?)
            .stdout(resolved.try_clone()?)
            .stderr(Stdio::null())
            .status();
        anyhow::ensure!(status.is_ok_and(|status| status.success()), EnvRefusal::OpFailed);

        resolved.rewind()?;
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&target).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists { EnvRefusal::Exists } else { EnvRefusal::Unwritable }
        })?;
        if std::io::copy(&mut resolved, &mut file).and_then(|_| file.sync_all()).is_err() {
            let _ = std::fs::remove_file(&target);
            return Err(EnvRefusal::Unwritable.into());
        }
        Ok(keys)
    }

    /// `op run` for `args`, ready to start. Keep the returned pointer file until it ends.
    pub fn run(&self, guide: &Guide, store: &TokenStore, caller: &Caller, args: &[OsString]) -> anyhow::Result<(Command, tempfile::NamedTempFile)> {
        let (pointers, _) = self.pointers()?;
        let mut command = self.op(guide, store, caller)?;
        // The command gets the secrets in the file, not the token that reads the whole vault.
        command.arg("run").arg("--env-file").arg(pointers.path()).args(["--", "/usr/bin/env", "-u", TOKEN, "--"]).args(args);
        Ok((command, pointers))
    }
}

/// `path` under `checkout`, whose folder exists and is reached without symlinks.
fn inside(checkout: &Path, path: &Path) -> Result<PathBuf, EnvRefusal> {
    let plain = path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    let full = checkout.join(path);
    let real = full.parent().is_some_and(|dir| dir.canonicalize().is_ok_and(|real| real == dir));
    if plain && real { Ok(full) } else { Err(EnvRefusal::UnsafePath) }
}

/// The checkout's top folder and the repository it shares with its worktrees.
fn git_dirs(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let output = git(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"])?;
    let text = output.status.success().then(|| String::from_utf8(output.stdout).ok()).flatten()?;
    let (top, common) = text.trim_end_matches('\n').split_once('\n')?;
    Some((Path::new(top).canonicalize().ok()?, Path::new(common).canonicalize().ok()?))
}

/// Git says no for a tracked file too. Personal global ignores do not count, because they protect no other clone.
fn ignored(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|name| name.to_str())) else { return false };
    git(dir, &["-c", "core.excludesFile=/dev/null", "check-ignore", "--quiet", "--", name]).is_some_and(|output| output.status.success())
}

fn git(dir: &Path, args: &[&str]) -> Option<std::process::Output> {
    run_command(local_git_probe(dir).args(args), Deadline::after(TIMEOUT), TIMEOUT).ok()
}
