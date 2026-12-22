//! Runs the `agy` binary found on PATH, bounded by a deadline.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

pub(super) const PROGRAM: &str = "agy";

pub(super) const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    Missing,
    TimedOut,
    /// Signed out, or signed in with an API key: `agy usage` reports no subscription.
    NoSubscription,
    Empty,
}

impl Failure {
    pub(super) fn detail(&self) -> &'static str {
        match self {
            Self::Missing => "Antigravity CLI (agy) is not installed or cannot be run on this machine.",
            Self::TimedOut => "agy usage did not answer in time; usage unknown until the next read.",
            Self::NoSubscription => "agy usage returned no subscription usage. Sign in to Antigravity with a subscription; signed-out and API-key logins have none.",
            Self::Empty => "agy usage reported no usage groups for this account.",
        }
    }
}

/// The PATH an agy probe needs, or `None` to inherit this process's own.
///
/// agy starts every MCP server in `~/.gemini/config/mcp_config.json` for any
/// command, `agy usage` included, and Cassy's runs as plain `cas`. The hub is a
/// user service whose PATH lacks `~/.local/bin`, so each probe it made logged
/// `exec: "cas": executable file not found in $PATH` (cas-6c6a). When no PATH
/// folder holds `cas`, the running binary's folder goes last, if it holds one.
fn probe_path(path: Option<OsString>, running: Option<PathBuf>) -> Option<OsString> {
    let dirs: Vec<PathBuf> = path.iter().flat_map(std::env::split_paths).collect();
    if dirs.iter().any(|dir| holds_cas(dir)) {
        return None;
    }
    let own = running?.parent().filter(|dir| holds_cas(dir))?.to_path_buf();
    std::env::join_paths(dirs.into_iter().chain([own])).ok()
}

/// Whether this user may run `dir/cas`, asked as agy's own PATH search asks
/// (access(2) `X_OK`): an execute bit that grants this user nothing is no `cas`.
fn holds_cas(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let cas = dir.join("cas");
    cas.is_file() && std::ffi::CString::new(cas.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
}

pub(super) fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String, Failure> {
    use std::io::Read;
    let mut command = Command::new(program);
    if let Some(path) = probe_path(std::env::var_os("PATH"), std::env::current_exe().ok()) {
        command.env("PATH", path);
    }
    let mut child = command.args(args)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|_| Failure::Missing)?;
    let mut stdout = child.stdout.take().ok_or(Failure::Missing)?;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = sender.send(text);
    });
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return receiver.recv_timeout(remaining).map_err(|_| Failure::TimedOut),
            Ok(Some(_)) => return Err(Failure::NoSubscription),
            Ok(None) if !remaining.is_zero() => std::thread::sleep(remaining.min(Duration::from_millis(20))),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::TimedOut);
            }
        }
    }
}

pub(crate) fn models_text() -> Option<String> {
    run(PROGRAM, &["models"], TIMEOUT).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-6c6a: the hub's service PATH has no `cas` it can run, so the agy it
    /// probed with could not start Cassy's MCP server.
    #[test]
    fn probe_finds_cas_when_the_service_path_lacks_it() {
        use std::os::unix::fs::PermissionsExt;
        let (service, install) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let place = |dir: &Path, mode| {
            let cas = dir.join("cas");
            std::fs::write(&cas, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(mode)).unwrap();
            cas
        };
        let cas = place(install.path(), 0o755);
        let service_path = OsString::from(service.path());
        // No cas on the service PATH, then one whose execute bits grant this
        // user nothing (root may run any execute bit, so it skips that case).
        for unusable in [None, Some(0o011)] {
            match unusable {
                Some(_) if nix::unistd::Uid::effective().is_root() => continue,
                Some(mode) => { place(service.path(), mode); }
                None => {}
            }
            let path = probe_path(Some(service_path.clone()), Some(cas.clone())).expect("cas joins the probe's PATH");
            let found = std::process::Command::new("/bin/sh").args(["-c", "command -v cas"]).env("PATH", &path).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&found.stdout).trim(), cas.to_str().unwrap(), "{unusable:?}");
            assert_eq!(std::env::split_paths(&path).next().as_deref(), Some(service.path()), "the service's own folders still come first");
        }

        let with_cas = std::env::join_paths([install.path(), service.path()]).unwrap();
        assert_eq!(probe_path(Some(with_cas), Some(cas.clone())), None, "a PATH that finds cas is left alone");
        assert_eq!(probe_path(Some(service_path), Some(service.path().join("cas-test"))), None, "a binary with no cas beside it adds nothing");
    }
}
