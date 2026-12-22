//! Which cgroup scopes are Cassy's, what listens in them, and removing an
//! empty one.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// The unified cgroup v2 mount point. Every cgroup v2 system mounts here.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Parse this process's cgroup v2 path from `/proc/self/cgroup`.
///
/// The v2 entry is the line with an empty hierarchy id and empty controller
/// list (`0::<path>`). Legacy v1 lines are ignored: they name controllers we
/// cannot use for whole-subtree kills.
fn parse_own_cgroup_path(proc_self_cgroup: &str) -> Option<String> {
    proc_self_cgroup.lines().find_map(|line| {
        let mut parts = line.splitn(3, ':');
        let hierarchy = parts.next()?;
        let controllers = parts.next()?;
        let path = parts.next()?;
        if hierarchy == "0" && controllers.is_empty() && path.starts_with('/') {
            Some(path.to_string())
        } else {
            None
        }
    })
}

/// Map socket inode -> listening port from `/proc/net/tcp{,6}` content.
///
/// Column layout: `sl local_address rem_address st ... inode`. `st == 0A` is
/// TCP_LISTEN; only listeners can be squatting on a port.
fn parse_listening_ports(net_tcp: &str) -> HashMap<u64, u16> {
    let mut ports = HashMap::new();
    for line in net_tcp.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 || fields[3] != "0A" {
            continue;
        }
        let Some((_, port_hex)) = fields[1].rsplit_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if let Ok(inode) = fields[9].parse::<u64>() {
            ports.insert(inode, port);
        }
    }
    ports
}

/// Extract the inode from an fd symlink target like `socket:[12345]`.
fn socket_inode(link_target: &str) -> Option<u64> {
    link_target
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// The cgroup directory this process belongs to.
#[cfg(target_os = "linux")]
pub fn own_cgroup_dir() -> Option<PathBuf> {
    let own = parse_own_cgroup_path(&std::fs::read_to_string("/proc/self/cgroup").ok()?)?;
    Some(PathBuf::from(CGROUP_ROOT).join(own.trim_start_matches('/')))
}

#[cfg(not(target_os = "linux"))]
pub fn own_cgroup_dir() -> Option<PathBuf> {
    None
}

/// The containment root in which worker and shared-server scopes are siblings.
///
/// An MCP server invoked by a worker already runs *inside* that worker's
/// `cas-worker-*` scope. Treating its current cgroup as the root nests a
/// supposedly shared server below the worker, so the next worker teardown
/// kills it. A hub in a Cassy shared-server scope has the same problem when
/// it starts a factory. Ascend one level for a recognized Cassy worker or
/// server scope; never ascend arbitrary host cgroups.
pub fn containment_root(own: &Path) -> PathBuf {
    let is_shared_scope = own
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("cas-worker-") || name.starts_with("cas-server-"));
    if is_shared_scope {
        own.parent().unwrap_or(own).to_path_buf()
    } else {
        own.to_path_buf()
    }
}

/// Return whether `dir` is the caller's cgroup or one of its ancestors.
///
/// A persisted cgroup path is not ownership evidence. In particular, the
/// launcher's inherited terminal/session scope is normally an ancestor of the
/// caller, and writing `cgroup.kill` there would terminate the whole session.
fn is_own_or_ancestor_scope(dir: &Path, own: &Path) -> bool {
    dir == own || own.starts_with(dir)
}

/// Return whether `dir` has a Cassy-generated scope name in the caller's
/// delegated containment tree.
///
/// Shared hub and worker scopes are direct children of the containment root.
/// Private registered-server scopes are direct children of the caller's own
/// scope (for a plain shell) or the one intentional nested case below a Cassy
/// worker scope. Keeping the parent checks here prevents an arbitrary
/// directory merely named `cas-server-*` or `cas-private-server-*` from
/// becoming a kill target.
fn is_cassy_owned_scope(dir: &Path, own: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !metadata.file_type().is_dir() {
        return false;
    }
    let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(parent) = dir.parent() else {
        return false;
    };
    let root = containment_root(own);
    if parent == root {
        return name.starts_with("cas-server-")
            || name.starts_with("cas-worker-")
            || (name.starts_with("cas-private-server-") && parent == own);
    }

    name.starts_with("cas-private-server-")
        && parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("cas-worker-"))
        && parent.parent() == Some(root.as_path())
}

pub fn scope_is_safe(dir: &Path, own: &Path) -> bool {
    !is_own_or_ancestor_scope(dir, own) && is_cassy_owned_scope(dir, own)
}

pub fn listening_ports_by_inode() -> HashMap<u64, u16> {
    let mut map = HashMap::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(contents) = std::fs::read_to_string(path) {
            map.extend(parse_listening_ports(&contents));
        }
    }
    map
}

/// TCP ports `pid` is listening on right now (cas-7c93, GH #87).
///
/// The registry needs the same `/proc` answer teardown reports, so
/// `server_list` says "listening on 5173" from observation rather than from
/// what the caller claimed at registration time.
pub fn listening_ports_for_pid_public(pid: u32) -> Vec<u16> {
    listening_ports_for_pid(pid, &listening_ports_by_inode())
}

pub fn listening_ports_for_pid(pid: u32, listening: &HashMap<u64, u16>) -> Vec<u16> {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    let mut ports: Vec<u16> = entries
        .flatten()
        .filter_map(|entry| {
            let target = std::fs::read_link(entry.path()).ok()?;
            let inode = socket_inode(target.to_str()?)?;
            listening.get(&inode).copied()
        })
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Remove the (expected-empty) scope directory once its processes are gone.
pub fn remove_scope(dir: &Path) {
    if !dir.exists() {
        return;
    }
    let Some(own) = own_cgroup_dir() else {
        tracing::warn!(
            cgroup = %dir.display(),
            "cas-1187: refusing to remove cgroup without a verifiable caller scope"
        );
        return;
    };
    if !scope_is_safe(dir, &own) {
        tracing::warn!(
            cgroup = %dir.display(),
            "cas-1187: refusing to remove cgroup that is not a Cassy-owned leaf outside the caller scope"
        );
        return;
    }
    for _ in 0..20 {
        remove_empty_descendant_scopes(dir);
        match std::fs::remove_dir(dir) {
            Ok(()) => return,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            // EBUSY: the kernel has not finished reaping the killed members yet.
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
    tracing::warn!(
        dir = %dir.display(),
        "cas-99f5: worker cgroup scope could not be removed; it may still hold processes"
    );
}

/// Remove empty child cgroups before their Cassy-owned parent. Private server
/// scopes are nested under worker scopes, so worker teardown legitimately
/// leaves an empty hierarchy rather than a leaf.
fn remove_empty_descendant_scopes(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for child in entries.flatten().filter_map(|entry| {
        entry
            .file_type()
            .ok()
            .filter(|kind| kind.is_dir())
            .map(|_| entry.path())
    }) {
        remove_empty_descendant_scopes(&child);
        let _ = std::fs::remove_dir(child);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    // app-test #[test]
    pub fn own_cgroup_path_reads_the_v2_line_only() {
        let v2_only = "0::/user.slice/user-1000.slice/session-3.scope\n";
        assert_eq!(
            parse_own_cgroup_path(v2_only).as_deref(),
            Some("/user.slice/user-1000.slice/session-3.scope")
        );

        let hybrid = "12:pids:/user.slice\n1:name=systemd:/user.slice/session-3.scope\n\
                      0::/user.slice/user-1000.slice/app.slice/app-konsole.scope\n";
        assert_eq!(
            parse_own_cgroup_path(hybrid).as_deref(),
            Some("/user.slice/user-1000.slice/app.slice/app-konsole.scope"),
            "v1 controller lines must never be mistaken for the v2 path"
        );

        let v1_only = "12:pids:/user.slice\n1:name=systemd:/user.slice\n";
        assert_eq!(
            parse_own_cgroup_path(v1_only),
            None,
            "a cgroup v1 host has no v2 tier and must degrade to PGID containment"
        );
    }

    // app-test #[test]
    pub fn listening_ports_are_read_from_proc_net_tcp() {
        // Real shape: sl, local_address, rem_address, st, tx/rx, tr/when,
        // retrnsmt, uid, timeout, inode.
        let net_tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 00000000:1451 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 987654 1 0000 100\n\
             1: 0100007F:C1B7 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 111111 1 0000 100\n";
        let ports = parse_listening_ports(net_tcp);

        assert_eq!(
            ports.get(&987654).copied(),
            Some(5201),
            "0x1451 = 5201 must be reported for the listening socket"
        );
        assert!(
            !ports.contains_key(&111111),
            "an established (st=01) connection is not squatting on a port"
        );
    }

    // app-test #[test]
    pub fn socket_inode_is_extracted_from_the_fd_link() {
        assert_eq!(socket_inode("socket:[987654]"), Some(987654));
        assert_eq!(socket_inode("/dev/pts/3"), None);
        assert_eq!(socket_inode("socket:[]"), None);
    }

    // app-test #[test]
    pub fn shared_scope_root_ascends_out_of_cassy_worker_and_server_scopes() {
        let worker = Path::new("/delegated/session/cas-worker-factory-worker-a");
        assert_eq!(
            containment_root(worker),
            PathBuf::from("/delegated/session")
        );

        let hub = Path::new("/delegated/session/cas-server-factory-hub");
        assert_eq!(containment_root(hub), PathBuf::from("/delegated/session"));

        let ordinary = Path::new("/delegated/session");
        assert_eq!(containment_root(ordinary), ordinary);

        let lookalike = Path::new("/delegated/session/not-cas-worker-a");
        assert_eq!(containment_root(lookalike), lookalike);
    }

    // app-test #[test]
    pub fn private_server_scope_remains_owned_when_nested_under_plain_caller() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("delegated");
        let own = root.join("terminal.scope");
        let private = own.join("cas-private-server-session-dev");
        std::fs::create_dir_all(&private).unwrap();

        assert!(scope_is_safe(&private, &own));
        assert!(!scope_is_safe(&own, &own));
    }

    // app-test #[test]
    pub fn private_server_scope_remains_owned_when_nested_under_worker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("delegated");
        let own = root.join("cas-worker-session-own");
        let private = own.join("cas-private-server-session-dev");
        std::fs::create_dir_all(&private).unwrap();

        assert!(scope_is_safe(&private, &own));
        assert!(!scope_is_safe(&own, &own));
    }
}
