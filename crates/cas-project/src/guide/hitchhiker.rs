//! Runs `hitchhiker` with one project's 1Password token in that process only.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{Guide, GuideError, Project, TokenError, TokenStore, registered_root};
use crate::bounded_process::Command;

pub(super) const TOKEN: &str = "OP_SERVICE_ACCOUNT_TOKEN";
/// What lets `op` act as a machine instead of the person signed in.
pub(super) const MACHINE_CREDENTIALS: [&str; 3] = [TOKEN, "OP_CONNECT_HOST", "OP_CONNECT_TOKEN"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RunRefusal {
    #[error("only a supervisor or a person can run hitchhiker through Cassy; ask the supervisor to run this")]
    Worker,
    #[error("a supervisor can only run hitchhiker for its own project")]
    OtherProject,
    #[error("HITCHHIKER_BIN must be the absolute path of a program that only its owner can change, outside the project and the Guide checkout")]
    UnsafeProgram,
    #[error("no safe hitchhiker program is installed in ~/.local/bin, ~/.cargo/bin or the system folders; install it or set HITCHHIKER_BIN")]
    NoProgram,
    #[error("no safe 1Password CLI (`op`) is installed in ~/.local/bin, ~/.cargo/bin or the system folders; install it")]
    NoOp,
}

/// Who is asking, and from which project.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    pub project_root: Option<PathBuf>,
    pub agent: bool,
    pub worker: bool,
}

impl Caller {
    pub fn from_env(project_root: Option<PathBuf>) -> Self {
        Self {
            project_root,
            agent: std::env::var_os("CAS_AGENT_ID").is_some_and(|id| !id.is_empty()),
            worker: cas_runtime::harness_policy::is_worker_from_env(),
        }
    }
}

/// The Guide entry of `project`, a slug or key, or of the caller's own project. A project with no entry yet gets its draft.
pub(super) fn entry(guide: &Guide, caller: &Caller, project: Option<&str>) -> Result<Project, GuideError> {
    let root = match project.map(|id| (id, guide.show(id))) {
        Some((id, Err(GuideError::UnknownProject))) => registered_root(id)?,
        Some((_, saved)) => return Ok(saved?.project),
        None => caller
            .project_root
            .clone()
            .ok_or(GuideError::UntrustedRoot { reason: "this folder is not in a Cassy project; name one with --project" })?,
    };
    let entry = guide.preview(&root)?;
    if entry.revision.is_none() && guide.list(None)?.iter().any(|other| other.project.slug == entry.project.slug) {
        return Err(GuideError::Conflict { reason: "this project has no entry, and another project's entry already uses its slug" });
    }
    Ok(entry.project)
}

/// The 1Password service account of `project`, or of the caller's own project.
pub fn service_account(guide: &Guide, caller: &Caller, project: Option<&str>) -> Result<String, GuideError> {
    Ok(entry(guide, caller, project)?.service_account)
}

/// `hitchhiker <args>` for one project, ready to start. Every refusal comes before anything runs.
pub fn hitchhiker(guide: &Guide, store: &TokenStore, caller: &Caller, project: Option<&str>, args: &[OsString]) -> anyhow::Result<Command> {
    anyhow::ensure!(!caller.worker, RunRefusal::Worker);
    let wanted = entry(guide, caller, project)?;
    anyhow::ensure!(
        !caller.agent || project.is_none() || entry(guide, caller, None)?.slug == wanted.slug,
        RunRefusal::OtherProject
    );
    let token = match store.load(&wanted.service_account) {
        Err(TokenError::Missing { .. }) if !uses_1password(args) => None,
        token => Some(token?),
    };

    let mut command = Command::new(match std::env::var_os("HITCHHIKER_BIN").filter(|path| !path.is_empty()) {
        Some(path) => trusted(guide, caller, Path::new(&path)).ok_or(RunRefusal::UnsafeProgram)?,
        None => installed(guide, caller, "hitchhiker").ok_or(RunRefusal::NoProgram)?,
    });
    command.env("HITCHHIKER_HUB", guide.dir()).env("GIT_TERMINAL_PROMPT", "0");
    for name in MACHINE_CREDENTIALS {
        command.env_remove(name);
    }
    if let Some(token) = token {
        command.env(TOKEN, token);
    }
    if !args.iter().take_while(|arg| *arg != "--").any(|arg| arg == "--non-interactive") {
        command.arg("--non-interactive");
    }
    command.args(args);
    Ok(command)
}

/// Whether the command needs a token. One missing here still cannot prompt: `--non-interactive` makes hitchhiker refuse it.
fn uses_1password(args: &[OsString]) -> bool {
    let mut words = Vec::new();
    let mut args = args.iter().filter_map(|arg| arg.to_str());
    while let Some(arg) = args.next() {
        if arg == "--hub" || arg == "--registry" {
            args.next();
        } else if !arg.starts_with('-') {
            words.push(arg);
        }
    }
    matches!(words.as_slice(), ["secrets" | "project" | "setup", ..] | ["env", "plan" | "generate", ..])
}

/// The real path of a program that only its owner can change, outside the project and the Guide checkout.
fn trusted(guide: &Guide, caller: &Caller, path: &Path) -> Option<PathBuf> {
    let project = caller.project_root.as_ref().and_then(|root| root.canonicalize().ok());
    let path = path.is_absolute().then(|| path.canonicalize().ok()).flatten()?;
    let meta = path.metadata().ok()?;
    let mode = meta.permissions().mode();
    let outside = !path.starts_with(guide.dir()) && !project.as_ref().is_some_and(|root| path.starts_with(root));
    (meta.is_file() && mode & 0o111 != 0 && mode & 0o022 == 0 && outside).then_some(path)
}

/// The first safe install in the usual folders. `PATH` is never searched, because a checkout can add itself there.
pub(super) fn installed(guide: &Guide, caller: &Caller, name: &str) -> Option<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let folders = [home.join(".local/bin"), home.join(".cargo/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into(), "/usr/bin".into()];
    folders.iter().find_map(|folder| trusted(guide, caller, &folder.join(name)))
}
