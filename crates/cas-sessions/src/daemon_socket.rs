//! Where a Cassy root's MCP daemon socket lives.

use std::path::{Path, PathBuf};

/// Get the socket path for a Cassy root
pub fn socket_path(cas_root: &Path) -> PathBuf {
    use sha2::Digest as _;

    let root = cas_root.canonicalize().unwrap_or_else(|_| cas_root.to_path_buf());
    let path = root.join("daemon.sock");
    // Leave room for the terminating NUL on both Darwin and Linux.
    if path.as_os_str().len() <= 100 {
        return path;
    }
    let hash = format!("{:x}", sha2::Sha256::digest(root.as_os_str().as_encoded_bytes()));
    // A fixed short root is intentional: HOME, TMPDIR and store roots can all
    // exceed the Unix socket ABI. The directory is validated before binding.
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/cas-mcp-{uid}"))
        .join(format!("daemon-{}.sock", &hash[..32]))
}
