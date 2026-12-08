//! Per-process memo for read-only git probes that a hook repeats.
//!
//! One `cas hook` process asks git the same two questions about one directory
//! dozens of times (`rev-parse --show-toplevel`, `remote get-url origin`), and a
//! spawn costs 30-45 ms on macOS. The memo is off until [`enable_for_process`]
//! runs, which only the short-lived hook commands do, so the MCP server, the
//! daemon and the hub keep reading live git state.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Probe {
    /// `git rev-parse --show-toplevel` run in the directory.
    Toplevel,
    /// The configured `origin` URL of the repository rooted at the directory.
    OriginUrl,
}

static MEMO: Mutex<Option<HashMap<(Probe, PathBuf), Option<String>>>> = Mutex::new(None);

fn memo() -> std::sync::MutexGuard<'static, Option<HashMap<(Probe, PathBuf), Option<String>>>> {
    MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Start remembering probe answers for the rest of this process.
pub(crate) fn enable_for_process() {
    let mut guard = memo();
    if guard.is_none() {
        *guard = Some(HashMap::new());
    }
}

/// The remembered answer (`Some(None)` is a remembered "no answer"), or `None`
/// when the memo is off or the probe has not run. Relative paths are never
/// remembered: the working directory can move under them.
pub(crate) fn get(probe: Probe, dir: &Path) -> Option<Option<String>> {
    if !dir.is_absolute() {
        return None;
    }
    let guard = memo();
    let map = guard.as_ref()?;
    map.get(&(probe, dir.to_path_buf())).cloned()
}

/// Remember `answer` for `probe` in `dir` when the memo is on.
pub(crate) fn put(probe: Probe, dir: &Path, answer: Option<String>) {
    if !dir.is_absolute() {
        return;
    }
    if let Some(map) = memo().as_mut() {
        map.insert((probe, dir.to_path_buf()), answer);
    }
}
