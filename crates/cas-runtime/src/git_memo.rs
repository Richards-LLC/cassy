//! Per-process memo for repeated read-only git probes.
//!
//! One `cas hook` process asks git the same two questions about one directory
//! dozens of times (`rev-parse --show-toplevel`, `remote get-url origin`,
//! `config --get remote.origin.url`), and a spawn costs 30-45 ms on macOS.
//! Hooks retain answers until exit. The MCP server and hub retain answers for
//! at most 60 seconds, the factory daemon for ten minutes, then ask git again
//! so global and included configuration changes become visible.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Probe {
    /// `git rev-parse --show-toplevel` run in the directory.
    Toplevel,
    /// The configured `origin` URL of the repository rooted at the directory.
    OriginUrl,
    /// `git config --get remote.origin.url` run in the directory.
    ConfiguredOrigin,
}

const TTL: Duration = Duration::from_secs(60);
const DAEMON_TTL: Duration = Duration::from_secs(600);

struct Memo {
    ttl: Option<Duration>,
    answers: HashMap<(Probe, PathBuf), (Instant, Option<String>)>,
}

static MEMO: Mutex<Option<Memo>> = Mutex::new(None);

fn memo() -> std::sync::MutexGuard<'static, Option<Memo>> {
    MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Start remembering probe answers for the rest of this process.
pub(crate) fn enable_for_process() {
    let mut guard = memo();
    guard.get_or_insert_with(|| Memo { ttl: None, answers: HashMap::new() }).ttl = None;
}

/// Reuse git's answers for one minute in a long-lived process.
pub(crate) fn enable_bounded_for_process() {
    bound(TTL);
}

/// Reuse git's answers for ten minutes in the factory daemon.
pub(crate) fn enable_bounded_for_daemon() {
    bound(DAEMON_TTL);
}

fn bound(ttl: Duration) {
    memo().get_or_insert_with(|| Memo { ttl: Some(ttl), answers: HashMap::new() });
}

/// The remembered answer (`Some(None)` is a remembered "no answer"), or `None`
/// when the memo is off or the probe has not run. Relative paths are never
/// remembered: the working directory can move under them.
pub(crate) fn get(probe: Probe, dir: &Path) -> Option<Option<String>> {
    if !dir.is_absolute() {
        return None;
    }
    let guard = memo();
    let cache = guard.as_ref()?;
    let (at, answer) = cache.answers.get(&(probe, dir.to_path_buf()))?;
    cache.ttl.is_none_or(|ttl| at.elapsed() < ttl).then(|| answer.clone())
}

/// Remember `answer` for `probe` in `dir` when the memo is on.
pub(crate) fn put(probe: Probe, dir: &Path, answer: Option<String>) {
    if !dir.is_absolute() {
        return;
    }
    if let Some(cache) = memo().as_mut() {
        if let Some(ttl) = cache.ttl {
            cache.answers.retain(|_, (at, _)| at.elapsed() < ttl);
        }
        cache.answers.insert((probe, dir.to_path_buf()), (Instant::now(), answer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_evidence::{detect_repo_root, git_origin_url};

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn expire() {
        for (at, _) in memo().as_mut().unwrap().answers.values_mut() {
            *at = Instant::now() - TTL;
        }
    }

    #[test]
    fn bounded_origin_refreshes_includes_while_hooks_keep_answers() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        struct Restore(Option<Memo>);
        impl Drop for Restore {
            fn drop(&mut self) { *memo() = self.0.take(); }
        }
        let _restore = Restore(memo().take());
        enable_bounded_for_process();
        let project = env.home().join("checkout");
        let cas_dir = project.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        let included = env.home().join("included.gitconfig");
        git(&project, &["init", "-q"]);
        git(&project, &["config", "--file", included.to_str().unwrap(), "remote.origin.url", "https://github.com/acme/first.git"]);
        git(&project, &["config", "--local", "include.path", included.to_str().unwrap()]);
        assert_eq!(git(&project, &["remote", "get-url", "origin"]), "https://github.com/acme/first.git");
        assert_eq!(detect_repo_root(&project).unwrap(), project);
        assert_eq!(
            get(Probe::Toplevel, &project),
            Some(Some(project.to_string_lossy().into_owned()))
        );
        let missing = project.join("missing");
        assert!(detect_repo_root(&missing).is_err());
        assert_eq!(get(Probe::Toplevel, &missing), None);
        assert_eq!(git_origin_url(&cas_dir).as_deref(), Some("https://github.com/acme/first.git"));

        git(&project, &["config", "--file", included.to_str().unwrap(), "remote.origin.url", "https://github.com/acme/included-change.git"]);
        assert_eq!(git_origin_url(&cas_dir).as_deref(), Some("https://github.com/acme/first.git"));
        expire();
        assert_eq!(get(Probe::Toplevel, &project), None);
        assert_eq!(git_origin_url(&cas_dir).as_deref(), Some("https://github.com/acme/included-change.git"));

        enable_for_process();
        git(&project, &["config", "--file", included.to_str().unwrap(), "remote.origin.url", "https://github.com/acme/later.git"]);
        expire();
        assert_eq!(git_origin_url(&cas_dir).as_deref(), Some("https://github.com/acme/included-change.git"));
        assert_eq!(get(Probe::OriginUrl, Path::new("relative")), None);
    }
}
