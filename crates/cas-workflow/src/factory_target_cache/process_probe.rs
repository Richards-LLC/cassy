//! Linux process evidence. Missing/inaccessible evidence is never proof of idle.
use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Evidence {
    Idle,
    Live {
        pid: Option<u32>,
        field: &'static str,
    },
    Opaque {
        pid: Option<u32>,
    },
}

pub(super) fn linux_evidence_many(
    proc_root: &Path,
    worktree: &Path,
    cache: &Path,
    own_lock_fds: &[i32],
) -> Evidence {
    if worktree.as_os_str().is_empty() || cache.as_os_str().is_empty() {
        return Evidence::Opaque { pid: None };
    }
    visit_processes(proc_root, own_lock_fds, None, false, |path, argument| {
        if argument {
            [worktree, cache].iter().any(|root| {
                let bytes = root.as_os_str().as_encoded_bytes();
                path.as_os_str().as_encoded_bytes().windows(bytes.len()).any(|part| part == bytes)
            })
        } else {
            path.starts_with(worktree) || path.starts_with(cache)
        }
    })
}

#[cfg(target_os = "linux")]
pub(super) fn live_slots(
    proc_root: &Path,
    slots: &Path,
    descriptors: &[i32],
    deadline: Option<Instant>,
) -> Option<HashSet<PathBuf>> {
    let mut live = HashSet::new();
    let evidence = visit_processes(proc_root, descriptors, deadline, true, |path, argument| {
        if argument {
            mark_slot_arguments(&mut live, slots, path.as_os_str().as_encoded_bytes());
        } else {
            mark_slot_path(&mut live, slots, path);
        }
        false // Collect every match, including multiple slots in one PID.
    });
    (!matches!(evidence, Evidence::Opaque { pid: None })).then_some(live)
}

fn visit_processes(
    proc_root: &Path,
    own_lock_fds: &[i32],
    deadline: Option<Instant>,
    check_target_env: bool,
    mut uses: impl FnMut(&Path, bool) -> bool,
) -> Evidence {
    let Ok(processes) = fs::read_dir(proc_root) else {
        return Evidence::Opaque { pid: None };
    };
    let mut opaque = None;
    let mut unavailable = false;
    for entry in processes {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Evidence::Opaque { pid: None };
        }
        let Ok(entry) = entry else {
            unavailable = true;
            continue;
        };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let process = entry.path();
        match process_evidence(&process, pid, own_lock_fds, check_target_env, &mut uses) {
            Ok(evidence @ Evidence::Live { .. }) => return evidence,
            Ok(Evidence::Opaque { .. }) => {
                opaque = Some(pid);
            }
            Ok(Evidence::Idle) => {}
            // A PID can exit after stat is opened: Linux then returns ESRCH,
            // not NotFound. Its vanished directory proves it cannot use output.
            Err(_) if vanished(&process) => {}
            Err(error) => {
                tracing::warn!(pid, %error, "process evidence unavailable");
                unavailable = true;
            }
        }
    }
    if unavailable {
        Evidence::Opaque { pid: None }
    } else if let Some(pid) = opaque {
        Evidence::Opaque { pid: Some(pid) }
    } else {
        Evidence::Idle
    }
}

#[cfg(all(test, unix))]
pub(super) fn linux_uses(
    proc_root: &Path,
    worktree: &Path,
    cache: &Path,
    own_lock_fd: Option<i32>,
) -> bool {
    let descriptors: Vec<_> = own_lock_fd.into_iter().collect();
    linux_uses_many(proc_root, worktree, cache, &descriptors)
}

pub(super) fn linux_uses_many(
    proc_root: &Path,
    worktree: &Path,
    cache: &Path,
    own_lock_fds: &[i32],
) -> bool {
    linux_uses_many_owned(proc_root, worktree, cache, own_lock_fds, false)
}

pub(super) fn linux_uses_many_owned(
    proc_root: &Path,
    worktree: &Path,
    cache: &Path,
    own_lock_fds: &[i32],
    lease_managed: bool,
) -> bool {
    match linux_evidence_many(proc_root, worktree, cache, own_lock_fds) {
        Evidence::Idle => false,
        Evidence::Live { .. } => true,
        Evidence::Opaque { pid } => !lease_managed || pid.is_none(),
    }
}

/// [`linux_uses_many_owned`] with a held lifetime lease, naming what it saw.
#[cfg(target_os = "linux")]
pub(super) fn linux_holder(proc_root: &Path, cache: &Path, target: &Path, own_lock_fds: &[i32]) -> Option<String> {
    match linux_evidence_many(proc_root, target, cache, own_lock_fds) {
        Evidence::Live { pid: Some(pid), field } => {
            let command = fs::read(proc_root.join(pid.to_string()).join("cmdline")).unwrap_or_default();
            let command = String::from_utf8_lossy(&command).replace('\0', " ");
            let command: String = command.trim().chars().take(80).collect();
            let command = if command.is_empty() { "exited since" } else { &command };
            Some(format!("pid {pid} ({command}) uses {} through its {field}", cache.display()))
        }
        Evidence::Live { pid: None, field } => Some(format!("a process uses {} through its {field}", cache.display())),
        Evidence::Opaque { pid: None } => Some("the process list could not be read completely".into()),
        Evidence::Opaque { pid: Some(_) } | Evidence::Idle => None,
    }
}

fn vanished(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn process_evidence(
    process: &Path,
    pid: u32,
    own_lock_fds: &[i32],
    check_target_env: bool,
    uses: &mut impl FnMut(&Path, bool) -> bool,
) -> io::Result<Evidence> {
    use std::os::unix::ffi::OsStrExt;
    let stat = fs::read_to_string(process.join("stat"))?;
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("malformed proc stat"))?
        .1
        .split_whitespace()
        .collect();
    let flags = fields
        .get(6)
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| io::Error::other("missing proc flags"))?;
    // Zombies and kernel threads cannot hold userspace Cargo artifacts. Their
    // cwd/exe links may legitimately be absent; all live userspace probes below
    // must succeed or the result stays unknown/live.
    if matches!(fields.first().copied(), Some("Z" | "X")) || flags & 0x0020_0000 != 0 {
        return Ok(Evidence::Idle);
    }
    let mut unknown = false;
    let mut cwd = None;
    for link in ["cwd", "exe"] {
        match fs::read_link(process.join(link)) {
            Ok(path) if uses(&path, false) => {
                return Ok(Evidence::Live {
                    pid: Some(pid),
                    field: link,
                });
            }
            Ok(path) if link == "cwd" => cwd = Some(path),
            Ok(_) => {}
            Err(_) => unknown = true,
        }
    }
    let cmdline = fs::read(process.join("cmdline")).unwrap_or_else(|_| {
        unknown = true;
        Vec::new()
    });
    if cmdline.split(|byte| *byte == 0).any(|arg| uses(Path::new(std::ffi::OsStr::from_bytes(arg)), true)) {
        return Ok(Evidence::Live { pid: Some(pid), field: "cmdline" });
    }
    if check_target_env {
        let mut mark = |path: &Path| { uses(path, false); };
        visit_cargo_targets(&cmdline, cwd.as_deref(), &mut mark)?;
        if let Ok(env) = fs::read(process.join("environ")) {
            visit_cargo_targets(&env, cwd.as_deref(), mark)?;
        }
    }
    let maps = fs::read(process.join("maps")).unwrap_or_else(|_| {
        unknown = true;
        Vec::new()
    });
    if maps_use(&maps, uses) {
        return Ok(Evidence::Live {
            pid: Some(pid),
            field: "maps",
        });
    }
    let fds = match fs::read_dir(process.join("fd")) {
        Ok(fds) => Some(fds),
        Err(_) => {
            unknown = true;
            None
        }
    };
    for fd in fds.into_iter().flatten() {
        let fd = match fd {
            Ok(fd) => fd,
            Err(_) => {
                unknown = true;
                continue;
            }
        };
        if pid == std::process::id()
            && own_lock_fds
                .iter()
                .any(|own| fd.file_name() == own.to_string().as_str())
        {
            continue; // Exempt only the eviction lock descriptor, never the PID.
        }
        match fs::read_link(fd.path()) {
            Ok(path) if uses(&path, false) => {
                return Ok(Evidence::Live {
                    pid: Some(pid),
                    field: "fd",
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && vanished(&fd.path()) => {}
            Err(_) => unknown = true,
        }
    }
    // Preserve uncertainty separately from positive evidence. Boolean callers
    // choose whether a held lifetime lease or the narrow GC guard permits it.
    Ok(if unknown {
        Evidence::Opaque { pid: Some(pid) }
    } else {
        Evidence::Idle
    })
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn maps_use(maps: &[u8], uses: &mut impl FnMut(&Path, bool) -> bool) -> bool {
    use std::os::unix::ffi::OsStrExt;
    for line in maps.split(|byte| *byte == b'\n') {
        let Some(start) = line.iter().position(|byte| *byte == b'/') else {
            continue;
        };
        let raw = &line[start..];
        let mut decoded = Vec::with_capacity(raw.len());
        let mut index = 0;
        while index < raw.len() {
            if raw[index] == b'\\'
                && raw
                    .get(index + 1..index + 4)
                    .is_some_and(|digits| digits.iter().all(|byte| (b'0'..=b'7').contains(byte)))
            {
                let digits = &raw[index + 1..index + 4];
                let value = u16::from(digits[0] - b'0') * 64
                    + u16::from(digits[1] - b'0') * 8
                    + u16::from(digits[2] - b'0');
                if let Ok(byte) = u8::try_from(value) {
                    decoded.push(byte);
                    index += 4;
                } else {
                    decoded.push(raw[index]);
                    index += 1;
                }
            } else {
                decoded.push(raw[index]);
                index += 1;
            }
        }
        // Match both kernel-escaped and literal names conservatively.
        if [raw, decoded.as_slice()].into_iter().any(|bytes| {
            uses(Path::new(std::ffi::OsStr::from_bytes(bytes)), false)
        }) {
            return true;
        }
    }
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn opaque_unrelated_process_is_indeterminate_not_positive_cache_evidence() {
        let (_temp, root, process, cache) = fixture();
        fs::remove_file(process.join("maps")).unwrap();
        fs::create_dir(process.join("maps")).unwrap();
        assert!(matches!(
            linux_evidence_many(&root, &cache, &cache, &[]),
            Evidence::Opaque { .. }
        ));
        fs::remove_file(process.join("cwd")).unwrap();
        symlink(&cache, process.join("cwd")).unwrap();
        assert!(matches!(
            linux_evidence_many(&root, &cache, &cache, &[]),
            Evidence::Live { .. }
        ));
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("proc");
        let process = root.join(std::process::id().to_string());
        fs::create_dir_all(process.join("fd")).unwrap();
        fs::write(process.join("stat"), "1 (fixture process) S 0 0 0 0 0 0").unwrap();
        symlink("/worker", process.join("cwd")).unwrap();
        symlink("/usr/bin/program", process.join("exe")).unwrap();
        fs::write(process.join("cmdline"), b"program\0").unwrap();
        fs::write(process.join("maps"), b"").unwrap();
        let cache = PathBuf::from("/worker/target/debug");
        (temp, root, process, cache)
    }

    #[test]
    fn bare_argv_executable_and_mapped_artifact_preserve_cache_cas_29b0() {
        let (_temp, root, process, cache) = fixture();
        assert!(!linux_uses(&root, &cache, &cache, None));
        fs::remove_file(process.join("exe")).unwrap();
        symlink(cache.join("binary"), process.join("exe")).unwrap();
        assert!(linux_uses(&root, &cache, &cache, None));
        fs::remove_file(process.join("exe")).unwrap();
        symlink("/usr/bin/program", process.join("exe")).unwrap();
        fs::write(
            process.join("maps"),
            b"1-2 r-xp 0 00:00 1 /worker/target/debug/library.so (deleted)\n",
        )
        .unwrap();
        assert!(linux_uses(&root, &cache, &cache, None));
    }

    #[test]
    fn retirement_exempts_exact_profile_locks_not_other_handles_cas_72f4() {
        let (_temp, root, process, cache) = fixture();
        symlink(cache.join("debug/.cargo-lock"), process.join("fd/17")).unwrap();
        symlink(cache.join("release/.cargo-lock"), process.join("fd/18")).unwrap();
        assert!(!linux_uses_many(&root, &cache, &cache, &[17, 18]));
        assert!(linux_uses_many(&root, &cache, &cache, &[17]));
        symlink(cache.join("test-output"), process.join("fd/19")).unwrap();
        assert!(linux_uses_many(&root, &cache, &cache, &[17, 18]));
    }

    #[test]
    fn own_lock_descriptor_alone_is_exempt_and_other_own_handles_are_live_cas_29b0() {
        let (_temp, root, process, cache) = fixture();
        symlink(cache.join(".cargo-lock"), process.join("fd/17")).unwrap();
        assert!(!linux_uses(&root, &cache, &cache, Some(17)));
        symlink(cache.join("artifact"), process.join("fd/18")).unwrap();
        assert!(linux_uses(&root, &cache, &cache, Some(17)));
        assert!(linux_uses(&root, &cache, &cache, None));
    }

    #[test]
    fn inaccessible_or_missing_live_process_evidence_preserves_cache_cas_29b0() {
        let (_temp, root, process, cache) = fixture();
        fs::remove_file(process.join("maps")).unwrap();
        fs::create_dir(process.join("maps")).unwrap(); // Reproducible read failure even as root.
        assert!(linux_uses(&root, &cache, &cache, None));
        fs::remove_dir(process.join("maps")).unwrap();
        assert!(linux_uses(&root, &cache, &cache, None));
        assert!(linux_uses(&root.join("unavailable"), &cache, &cache, None));
    }

    #[test]
    fn exited_process_read_error_does_not_block_reclaim_cas_61ab() {
        use std::io::Write;
        let (_temp, root, process, cache) = fixture();
        let stat = process.join("stat");
        fs::remove_file(&stat).unwrap();
        assert!(crate::bounded_process::Command::new("mkfifo").arg(&stat).status().unwrap().success());
        let exited = process.clone();
        let writer = std::thread::spawn(move || {
            // Opening the FIFO waits until the probe opens stat. Remove the
            // PID before completing that read with an error, without sleeps.
            let mut stat = fs::OpenOptions::new().write(true).open(stat).unwrap();
            fs::remove_dir_all(exited).unwrap();
            stat.write_all(&[0xff]).unwrap();
        });
        let evidence = linux_evidence_many(&root, &cache, &cache, &[]);
        writer.join().unwrap();
        assert_eq!(evidence, Evidence::Idle,
            "an errored read of an exited process cannot keep unrelated review trash live");
    }

    #[test]
    fn leased_target_ignores_opaque_only_after_all_positive_evidence_cas_f96d() {
        let (_temp, root, process, cache) = fixture();
        fs::remove_file(process.join("maps")).unwrap();
        fs::create_dir(process.join("maps")).unwrap(); // deterministic opaque read
        assert!(linux_uses_many_owned(&root, &cache, &cache, &[], false));
        assert!(!linux_uses_many_owned(&root, &cache, &cache, &[], true));
        symlink(cache.join("unrelated-output"), process.join("fd/19")).unwrap();
        assert!(linux_uses_many_owned(&root, &cache, &cache, &[], true));
        fs::remove_file(process.join("fd/19")).unwrap();
        fs::remove_file(process.join("exe")).unwrap();
        symlink(cache.join("binary"), process.join("exe")).unwrap();
        assert!(linux_uses_many_owned(&root, &cache, &cache, &[], true));
        fs::remove_file(process.join("stat")).unwrap();
        assert!(linux_uses_many_owned(&root, &cache, &cache, &[], true));
        assert!(linux_uses_many_owned(
            &root.join("unavailable"),
            &cache,
            &cache,
            &[],
            true
        ));
    }
}
