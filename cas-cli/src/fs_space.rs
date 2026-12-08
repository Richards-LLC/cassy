//! Portable filesystem-space queries.
//!
//! statvfs(3) field widths vary by platform: Linux exposes the block counts
//! as `u64`, while macOS exposes them as `u32` and keeps `f_frsize` as `u64`.
//! This module is the sole raw syscall boundary and widens every field before
//! arithmetic. Callers receive byte-denominated `u64` values while retaining
//! the important distinction between unprivileged-available and total-free
//! blocks.

use std::io;
use std::path::Path;

/// Byte-denominated space figures for the filesystem backing a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsSpace {
    /// Total filesystem size (`f_blocks`).
    pub total_bytes: u64,
    /// Space usable by an unprivileged process (`f_bavail`), excluding blocks
    /// reserved for privileged users.
    pub available_bytes: u64,
    /// All free space (`f_bfree`), including privileged reserved blocks.
    pub free_bytes: u64,
}

impl FsSpace {
    /// Bytes in use, derived from total blocks minus all free blocks.
    pub fn used_bytes(self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }
}

/// Query the filesystem backing `path` and widen raw fields before arithmetic.
#[cfg(unix)]
pub fn fs_space(path: &Path) -> io::Result<FsSpace> {
    use libc::statvfs;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut stat = std::mem::MaybeUninit::<statvfs>::uninit();
    // SAFETY: `c_path` is NUL-terminated and `stat` points to writable storage.
    if unsafe { statvfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned success and initialized the structure.
    let stat = unsafe { stat.assume_init() };

    // These casts are load-bearing on macOS and no-ops on Linux. Always widen
    // before multiplying so platform-specific field widths cannot control the
    // arithmetic type or truncate the result.
    let fragment_size = stat.f_frsize as u64;
    Ok(FsSpace {
        total_bytes: (stat.f_blocks as u64).saturating_mul(fragment_size),
        available_bytes: (stat.f_bavail as u64).saturating_mul(fragment_size),
        free_bytes: (stat.f_bfree as u64).saturating_mul(fragment_size),
    })
}

/// Non-Unix platforms do not expose statvfs(3).
#[cfg(not(unix))]
pub fn fs_space(_path: &Path) -> io::Result<FsSpace> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "filesystem space reporting requires statvfs",
    ))
}

/// Whether the filesystem backing `path` is local to this host. Network, FUSE
/// and other virtual mounts (macOS `~/OrbStack` is an NFS view of the VM disks)
/// report `false`. Platforms without a locality signal report `true`, so an
/// unknown mount is walked rather than hidden.
#[cfg(unix)]
pub fn is_local_filesystem(path: &Path) -> io::Result<bool> {
    use libc::statfs;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut stat = std::mem::MaybeUninit::<statfs>::uninit();
    // SAFETY: `c_path` is NUL-terminated and `stat` points to writable storage.
    if unsafe { statfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs returned success and initialized the structure.
    let stat = unsafe { stat.assume_init() };

    #[cfg(target_os = "macos")]
    {
        Ok(stat.f_flags as libc::c_int & libc::MNT_LOCAL != 0)
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // `f_type` is signed on some targets; keep the low 32 magic bits.
        Ok(!is_remote_fs_magic(stat.f_type as u64 & 0xFFFF_FFFF))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = stat;
        Ok(true)
    }
}

/// Non-Unix platforms have no mount-boundary signal either (see
/// `known_repos::project_inode_key`), so nothing is classified remote.
#[cfg(not(unix))]
pub fn is_local_filesystem(_path: &Path) -> io::Result<bool> {
    Ok(true)
}

/// statfs(2) `f_type` magic numbers of the network and FUSE filesystems: NFS,
/// SMB, SMB2, CIFS, 9p, FUSE, Ceph and AFS.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn is_remote_fs_magic(magic: u64) -> bool {
    matches!(
        magic,
        0x6969
            | 0x517B
            | 0xFE53_4D42
            | 0xFF53_4D42
            | 0x0102_1997
            | 0x6573_5546
            | 0x00C3_6400
            | 0x5346_414F
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn used_bytes_uses_free_not_unprivileged_available() {
        let space = FsSpace {
            total_bytes: 1_000,
            available_bytes: 200,
            free_bytes: 300,
        };

        assert_eq!(space.used_bytes(), 700);
        assert_ne!(
            space.used_bytes(),
            space.total_bytes - space.available_bytes,
            "reserved blocks make f_bavail the wrong source for used bytes"
        );
    }

    #[test]
    fn used_bytes_saturates_when_free_exceeds_total() {
        let space = FsSpace {
            total_bytes: 100,
            available_bytes: 0,
            free_bytes: 500,
        };
        assert_eq!(space.used_bytes(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn fs_space_reports_plausible_figures_for_a_real_path() {
        let temp = tempfile::tempdir().unwrap();
        let space = fs_space(temp.path()).expect("statvfs should inspect a temp directory");

        assert!(space.total_bytes > 0);
        assert!(space.free_bytes <= space.total_bytes);
        assert!(space.available_bytes <= space.free_bytes);
        assert_eq!(space.used_bytes(), space.total_bytes - space.free_bytes);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn network_and_fuse_magics_are_remote_and_disk_filesystems_are_not() {
        for remote in [0x6969, 0xFF53_4D42, 0x6573_5546] {
            assert!(is_remote_fs_magic(remote), "{remote:#x}");
        }
        for local in [
            0xEF53,      /* ext4 */
            0x0102_1994, /* tmpfs */
            0x9123_683E, /* btrfs */
        ] {
            assert!(!is_remote_fs_magic(local), "{local:#x}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn fs_space_rejects_nul_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"/tmp/bad\0path"));
        let error = fs_space(path).expect_err("NUL path must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
