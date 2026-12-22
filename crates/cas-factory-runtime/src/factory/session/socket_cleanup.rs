//! Binding a factory socket under the lock that socket reclamation takes.

use std::{fs, io, path::Path};

#[cfg(target_os = "macos")]
pub use crate::factory::sessions::session::socket_cleanup::macos;

use crate::factory::sessions::session::socket_cleanup::transition_lock;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::factory::sessions::session::socket_cleanup::remove_locked;

/// Serialize stale checks/unlink/bind with GC. After bind, the kernel holder
/// inventory protects the listener, so the transition lock need not outlive it.
#[cfg(unix)]
pub(super) fn bind(path: &Path, sessions: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    let base = sessions
        .parent()
        .ok_or_else(|| io::Error::other("missing session base"))?;
    fs::create_dir_all(sessions)?;
    let _lock = transition_lock(base)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        remove_locked(path, sessions, true)?;
        // The fork-after-init path writes a temporary parent-PID receipt before
        // binding GUI in the child. Clear an unheld old GUI path before that
        // receipt replaces the dead daemon's ownership evidence.
        if !path.to_string_lossy().ends_with(".gui.sock") {
            remove_locked(&path.with_extension("gui.sock"), sessions, true)?;
        }
    }
    std::os::unix::net::UnixListener::bind(path)
}
