//! Which executable a session provisions workers with, and its build.

use super::session::{build_hash, provisioner_pin_path};
use crate::bounded_process::Command;
use anyhow::Context;
use std::path::{Path, PathBuf};

pub fn strip_deleted_suffix(path: PathBuf) -> PathBuf {
    path.to_str()
        .and_then(|s| s.strip_suffix(" (deleted)"))
        .map(PathBuf::from)
        .unwrap_or(path)
}

/// cas-cef2: this daemon's pinned copy of its own executable, set once at start.
pub static PINNED_PROVISIONER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn provisioner_executable() -> anyhow::Result<PathBuf> {
    // Unit tests provision the workspace's cas binary. A cas binary built with
    // the test-support feature (the unified test build) still provisions itself.
    if cas_runtime::in_unit_test_process() {
        if let Some(binary) = std::env::var_os("CAS_PROVISIONER_TEST_BINARY") {
            return Ok(PathBuf::from(binary));
        }
        return Ok(crate::test_paths::cas_binary());
    }
    // Linux keeps the old executable inode here after an atomic update.
    #[cfg(target_os = "linux")]
    if Path::new("/proc/self/exe").exists() {
        return Ok(PathBuf::from("/proc/self/exe"));
    }
    // cas-cef2: elsewhere (macOS) the path now names the replacement, so
    // the daemon's pin is the only file still holding its own build.
    if let Some(pin) = PINNED_PROVISIONER.get().filter(|pin| pin.is_file()) {
        return Ok(pin.clone());
    }
    Ok(strip_deleted_suffix(std::env::current_exe()?))
}

/// cas-cef2: the build of `session_name`'s pinned provisioner, or `None` when
/// the session has no pin (a daemon started before pinning).
pub fn pinned_provisioner_build_hash(session_name: &str) -> Option<anyhow::Result<String>> {
    let pin = provisioner_pin_path(session_name);
    pin.is_file()
        .then(|| probe_build_hash_from_executable(&pin))
}

/// Read the build identity from the executable that a worker provision would
/// launch. A factory daemon can outlive an atomic binary update, so its own
/// compile-time hash is not sufficient on platforms where the executable path
/// now resolves to the replacement binary.
fn probe_build_hash_from_executable(executable: &Path) -> anyhow::Result<String> {
    let output = Command::new(executable)
        .arg("--internal-factory-build-id")
        .output()
        .with_context(|| {
            format!(
                "failed to inspect the factory provisioner executable at {}",
                executable.display()
            )
        })?;
    anyhow::ensure!(
        output.status.success(),
        "installed CAS executable did not return its factory build ID (status {})",
        output.status
    );
    let hash = String::from_utf8(output.stdout)
        .context("installed CAS executable returned a non-UTF-8 factory build ID")?
        .trim()
        .to_string();
    anyhow::ensure!(
        !hash.is_empty(),
        "installed CAS executable returned an empty factory build ID"
    );
    Ok(hash)
}

pub fn installed_provisioner_build_hash() -> anyhow::Result<String> {
    if cas_runtime::in_unit_test_process() {
        return Ok(build_hash().to_string());
    }
    probe_build_hash_from_executable(&provisioner_executable()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn build_id_probe_reads_the_internal_factory_build_flag() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("cas-probe");
        std::fs::write(
            &executable,
            "#!/bin/sh\n[ \"$1\" = \"--internal-factory-build-id\" ] || exit 64\nprintf '%s\\n' newer-provisioner-build\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            probe_build_hash_from_executable(&executable).unwrap(),
            "newer-provisioner-build"
        );
    }
}
