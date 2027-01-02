use super::*;

pub(super) fn reclamation_available() -> bool {
    // No process can reference this fresh, nonexistent output path. A live
    // result means the native process table cannot establish idle safely.
    let probe = tempfile::tempdir().unwrap();
    let path = probe.path().join("nonexistent-output");
    let available = !live_process_uses(&path, &path);
    if !available {
        eprintln!(
            "RECLAIM PROOF UNAVAILABLE: native process evidence is unreadable; asserting preservation only"
        );
    }
    available
}

pub(super) fn git(repo: &Path, args: &[&str]) {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("git must be available for worktree discovery coverage");
    assert!(
        output.status.success(),
        "git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn policy() -> TargetCachePolicy {
    TargetCachePolicy {
        high_watermark_percent: 80,
        low_watermark_percent: 60,
        min_idle_secs: 60,
        retention_count: 1,
    }
}

fn record(name: &str, bytes: u64, newest: u64) -> TargetCacheRecord {
    TargetCacheRecord {
        path: PathBuf::from(format!("/repo/.cas/worktrees/{name}/target")),
        worktree: PathBuf::from(format!("/repo/.cas/worktrees/{name}")),
        bytes,
        scan_elapsed_ms: 0,
        newest_write_unix_secs: Some(newest),
        disposition: CacheDisposition::Eligible,
        reason: String::new(),
        interrupted_cleanup: false,
        ownership: CacheOwnership::Durable,
        release_warm_on_pressure: false,
        git_admin_dir: None,
        git_branch: None,
        git_commit: None,
        named_identity: None,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn scratch_root_gc_inventories_and_reclaims_dead_targets_cas_9725() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("repo");
    let cas = repo.join(".cas");
    let scratch = env.home().join("separate-scratch");
    fs::create_dir_all(cas.join("worktrees")).unwrap();
    fs::write(
        cas.join("config.toml"),
        format!(
            "[factory]\nmax_concurrent_builders = 4\nscratch_root = {:?}\n",
            scratch.display().to_string()
        ),
    )
    .unwrap();
    let mut targets = Vec::new();
    for (name, age) in [("old", 300), ("warm", 200), ("live", 100)] {
        let worker = cas.join("worktrees").join(name);
        fs::create_dir_all(&worker).unwrap();
        fs::write(worker.join("source.txt"), "keep source").unwrap();
        drop(owner::acquire(&cas, &worker).unwrap().unwrap());
        let target = crate::factory_scratch::worker_target_dir(&worker);
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        fs::write(target.join("debug/output"), vec![0u8; 32]).unwrap();
        let time = filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(age));
        for entry in WalkDir::new(&target).contents_first(true) {
            filetime::set_file_mtime(entry.unwrap().path(), time).unwrap();
        }
        targets.push((worker, target));
    }
    // A held lifetime lease protects output even without a registry row.
    let _live_lease = owner::acquire(&cas, &targets[2].0).unwrap().unwrap();
    let live = Vec::new();
    let orphan = targets[0].1.parent().unwrap().join("missing-checkout");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("output"), vec![0u8; 32]).unwrap();
    let unmanaged = scratch.join("verify-leftover");
    fs::create_dir_all(&unmanaged).unwrap();
    fs::write(unmanaged.join("evidence"), "review only").unwrap();
    let policy = TargetCachePolicy {
        high_watermark_percent: 85,
        low_watermark_percent: 75,
        min_idle_secs: 60,
        retention_count: 1,
    };
    // Below the watermark, but four builders cannot reserve 40 GiB.
    let probe = |path: &Path, policy| {
        assert_eq!(path, scratch, "GC must probe the admission filesystem");
        Ok(capacity_from_bytes(
            100 * 1024u64.pow(3),
            (if targets[0].1.exists() { 16 } else { 18 }) * 1024u64.pow(3),
            policy,
        ))
    };
    let mut report = inspect_with_probe(&cas, policy, &[], &live, false, probe).unwrap();
    assert_eq!(report.filesystem_path, scratch);
    assert_eq!(report.filesystem.used_percent, 84);
    assert!(
        report.filesystem.pressure,
        "projected admission pressure must trigger GC"
    );
    let dispositions: Vec<_> = targets
        .iter()
        .map(|(_, path)| {
            report
                .caches
                .iter()
                .find(|record| record.path == *path)
                .unwrap_or_else(|| {
                    panic!("scratch target missing from inventory: {}", path.display())
                })
                .disposition
        })
        .collect();
    assert_eq!(
        dispositions,
        [
            CacheDisposition::Selected,
            CacheDisposition::Retained,
            CacheDisposition::LiveProcess
        ]
    );
    assert!(report.caches.iter().all(|record| record.bytes >= 32));
    assert_eq!(report.caches.iter().find(|record| record.path == orphan).unwrap().disposition,
        CacheDisposition::OwnershipUncertain);
    let cargo = OpenOptions::new().read(true).write(true).open(targets[0].1.join("debug/.cargo-lock")).unwrap();
    cargo.lock_exclusive().unwrap();
    cleanup_selected(&cas, &mut report, policy, &live).unwrap();
    assert!(targets[0].1.exists(), "contended Cargo output must survive");
    drop(cargo);
    report = inspect_with_probe(&cas, policy, &[], &live, false, probe).unwrap();
    cleanup_selected_with_capacity(&cas, &mut report, policy, &live, None, Path::new("/proc"), Some(&probe)).unwrap();
    assert_eq!(report.filesystem.used_percent, 82);
    assert!(report.filesystem.pressure, "four builder reservations still exceed available space");
    assert!(!targets[0].1.exists(), "dead scratch target must be reclaimed");
    assert!(report.reclaimed_bytes >= 32);
    assert!(targets[1].1.exists(), "warm cache retained");
    assert!(targets[2].1.exists(), "live cache retained");
    assert_eq!(fs::read_to_string(targets[0].0.join("source.txt")).unwrap(), "keep source");
    assert_eq!(fs::read_to_string(unmanaged.join("evidence")).unwrap(), "review only");
    assert!(orphan.exists(), "unknown checkout must remain review-only");
    // A live owner's lifetime lease survives its checkout disappearing.
    fs::remove_dir_all(&targets[2].0).unwrap();
    let mut live_missing = inspect_with_probe(&cas, policy, &[], &[], false, probe).unwrap();
    cleanup_selected(&cas, &mut live_missing, policy, &[]).unwrap();
    assert!(
        targets[2].1.exists(),
        "live output must survive a missing checkout"
    );
    // Idle workers may release their build lease while their registered
    // process remains alive. Session age never removes that protection.
    drop(_live_lease);
    let mut registered = cas_types::Agent::new("live-id".into(), "live".into());
    registered.pid = Some(std::process::id());
    registered.pid_starttime = cas_runtime::process_liveness::read_pid_starttime(std::process::id());
    registered.metadata.insert("clone_path".into(), targets[2].0.display().to_string());
    registered.metadata.insert("factory_session".into(), "previous-session".into());
    crate::store::open_agent_store(&cas).unwrap().register(&registered).unwrap();
    let mut live_missing = inspect_with_probe(&cas, policy, &[], &[], false, probe).unwrap();
    cleanup_selected(&cas, &mut live_missing, policy, &[]).unwrap();
    assert!(targets[2].1.exists(), "a registered live owner must retain its unleased target");
    // An expired inventory budget retains every unmeasured cache.
    let partial = inspect_until(&cas, policy, &[], &[], Instant::now()).unwrap();
    assert!(!partial.inventory_complete);
    assert!(!partial.caches.is_empty());
    assert!(partial.caches.iter().all(|cache| {
        cache.disposition == CacheDisposition::Indeterminate && cache.bytes == 0
    }));
    // Resume an interrupted scratch quarantine without crossing devices.
    let quarantine = targets[1].1.with_file_name(format!("{QUARANTINE_PREFIX}warm--{}", uuid::Uuid::new_v4()));
    fs::rename(&targets[1].1, &quarantine).unwrap();
    report = inspect_with_probe(&cas, policy, &[], &live, false, probe).unwrap();
    assert_eq!(report.caches.iter().find(|record| record.path == quarantine).unwrap().disposition,
        CacheDisposition::Selected);
    cleanup_selected(&cas, &mut report, policy, &live).unwrap();
    assert!(!quarantine.exists(), "interrupted scratch quarantine must be reclaimed");
    let rendered = crate::factory_scratch::render_relocated(&cas);
    assert!(rendered.contains(&unmanaged.display().to_string()), "unmanaged scratch review item absent: {rendered}");
}

/// cas-49163: without disk pressure, an idle worker target is reclaimed
/// past 30 minutes even though the configured window is 2 hours, despite an
/// unreadable process and an MCP server working in its checkout. A test
/// binary running from a target, a recent build and the newest idle cache
/// are kept.
#[cfg(target_os = "linux")]
#[test]
fn idle_reclaim_frees_quiet_targets_without_pressure_cas_49163() {
    use std::os::unix::fs::symlink;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cas = env.home().join("repo/.cas");
    let scratch = env.home().join("scratch");
    fs::create_dir_all(cas.join("worktrees")).unwrap();
    fs::write(
        cas.join("config.toml"),
        format!("[factory]\nscratch_root = {:?}\n", scratch.display().to_string()),
    )
    .unwrap();
    let mut targets = Vec::new();
    for (name, minutes) in [("recent", 10), ("warm", 35), ("idle", 45), ("busy", 60)] {
        let worker = cas.join("worktrees").join(name);
        fs::create_dir_all(&worker).unwrap();
        drop(owner::acquire(&cas, &worker).unwrap().unwrap());
        let target = crate::factory_scratch::worker_target_dir(&worker);
        fs::create_dir_all(target.join("debug/deps")).unwrap();
        fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        fs::write(target.join("debug/deps/integration-1"), vec![0u8; 32]).unwrap();
        let time = filetime::FileTime::from_system_time(
            SystemTime::now() - Duration::from_secs(minutes * 60),
        );
        for entry in WalkDir::new(&target).contents_first(true) {
            filetime::set_file_mtime(entry.unwrap().path(), time).unwrap();
        }
        targets.push((worker, target));
    }
    // Fake process table: an unreadable (other user's) process, an MCP
    // server working in the idle checkout, and a test binary of `busy`.
    let proc_root = env.home().join("proc");
    let busy_binary = targets[3].1.join("debug/deps/integration-1");
    for (pid, cwd, exe) in [
        (4_000_001, None, None),
        (4_000_002, Some(targets[2].0.clone()), Some(PathBuf::from("/usr/bin/cas"))),
        (4_000_003, Some(PathBuf::from("/")), Some(busy_binary)),
    ] {
        let process = proc_root.join(pid.to_string());
        fs::create_dir_all(process.join("fd")).unwrap();
        fs::write(process.join("stat"), format!("{pid} (fixture) S 0 0 0 0 0 0")).unwrap();
        fs::write(process.join("cmdline"), b"fixture\0").unwrap();
        fs::write(process.join("maps"), b"").unwrap();
        for (link, path) in [("cwd", cwd), ("exe", exe)] {
            match path {
                Some(path) => symlink(path, process.join(link)).unwrap(),
                None => fs::create_dir(process.join(link)).unwrap(),
            }
        }
    }

    let report = reclaim_idle_at(&cas, &proc_root).unwrap();

    let disposition = |target: &Path| {
        report.caches.iter().find(|record| record.path == target).unwrap().disposition
    };
    assert_eq!(
        targets.iter().map(|(_, target)| disposition(target)).collect::<Vec<_>>(),
        [
            CacheDisposition::RecentWrite,
            CacheDisposition::Retained,
            CacheDisposition::Reclaimed,
            CacheDisposition::LiveProcess,
        ]
    );
    assert!(!targets[2].1.exists(), "idle target must be deleted");
    assert!(report.reclaimed_bytes >= 32);
    for index in [0, 1, 3] {
        assert!(targets[index].1.join("debug/deps/integration-1").exists());
    }
    assert!(targets[2].0.exists(), "the checkout itself is never touched");
}

#[cfg(unix)]
#[test]
fn lsof_output_handles_paths_process_identity_and_unknown_evidence_cas_29b0() {
    let cache = Path::new("/repo with spaces/target/debug");
    let other = std::process::id() + 1;
    let artifact = format!("p{other}\0\nf18\0n/repo with spaces/target/debug/output\0");
    assert!(lsof_uses(artifact.as_bytes(), cache, cache, Some(17)));
    assert!(!lsof_uses(
        b"p42\0\nf18\0n/repo with spaces/target/debugger/unrelated\0",
        cache,
        cache,
        None
    ));
    let own_lock = format!(
        "p{}\0\nf17\0n/repo with spaces/target/debug/.cargo-lock\0",
        std::process::id()
    );
    assert!(!lsof_uses(own_lock.as_bytes(), cache, cache, Some(17)));
    assert!(lsof_uses(own_lock.as_bytes(), cache, cache, None));
    let own_output = format!("{own_lock}\nf18\0n/repo with spaces/target/debug/output\0");
    assert!(lsof_uses(own_output.as_bytes(), cache, cache, Some(17)));
    let own_exe = format!("{own_lock}\nftxt\0n/repo with spaces/target/debug/binary\0");
    assert!(lsof_uses(own_exe.as_bytes(), cache, cache, Some(17)));
    assert!(lsof_uses(b"", cache, cache, Some(17)));
    assert!(lsof_uses(b"pinvalid\0", cache, cache, Some(17)));
    assert!(process_arguments_use(b"cargo\0--target-dir\0/repo with spaces/target/debug/output\0", cache, cache));
    assert!(process_arguments_use(b"cargo\0--target-dir=/repo with spaces/target/debug\0", cache, cache));
    assert!(!process_arguments_use(b"cargo\0--target-dir=/repo with spaces/target/debugger\0/nested/repo with spaces/target/debug\0", cache, cache));
    assert!(!process_arguments_use(b"sleep\0--quiet\0", cache, cache));

    #[cfg(target_os = "macos")]
    {
        let gone = std::cell::Cell::new(false);
        assert!(!macos_argv_evidence_blocks(
            [42, 43], cache, cache,
            |pid| (pid == 43).then(|| { gone.set(true); b"sleep\0".to_vec() }),
            |_| gone.get(),
        ));
        assert!(macos_argv_evidence_blocks([42], cache, cache, |_| None, |_| false));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn native_slot_evidence_blocks_original_or_quarantined_paths_and_unavailable_inventory() {
    let slots = Path::new("/repo/.cas/targets");
    let original = slots.join("slot-01");
    let renamed = slots.join(".cas-target-gc-slot-01");
    let mut live = HashSet::new();
    let block = |paths: Option<&HashSet<PathBuf>>| slot_process_block(paths, &original, &renamed);
    assert_eq!(block(None), Some(CacheDisposition::Indeterminate));
    mark_slot_arguments(&mut live, slots, b"cargo\0--target-dir=/repo/.cas/targets/slot-010\0");
    assert_eq!(block(Some(&live)), None);
    mark_slot_arguments(&mut live, slots, b"CARGO_TARGET_DIR=/repo/.cas/targets/slot-01\0");
    assert_eq!(block(Some(&live)), Some(CacheDisposition::LiveProcess));
    live.clear();
    mark_mapped_slots(&mut live, slots, |cursor| match cursor {
        0 => Ok((4096, 4096, None)),
        // An empty region at the end of a gap, as macOS 27 reports it.
        8192 => Ok((1 << 20, 0, None)),
        1_048_576 => Ok((1 << 20, 4096, Some(renamed.join("debug/deps/libtest.dylib")))),
        1_052_672 => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        _ => panic!("incorrect region cursor"),
    }).unwrap();
    assert_eq!(block(Some(&live)), Some(CacheDisposition::LiveProcess));
    assert!(mark_mapped_slots(&mut live, slots, |_| Err(io::ErrorKind::PermissionDenied.into())).is_none());
    assert!(mark_mapped_slots(&mut live, slots, |_| Ok((0, 0, None))).is_none());
    assert!(mark_mapped_slots(&mut live, slots, |_| Ok((4096, 0, None))).is_none(), "no progress past an empty region");
}

#[cfg(target_os = "linux")]
#[test]
fn pressure_reclaims_largest_idle_slots_and_preserves_live_output_cas_1cf7() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cas = env.home().join("repo/.cas");
    let worker = |i| cas.join(format!("worktrees/retired-{i}"));
    let proc_root = env.home().join("proc");
    let pid = proc_root.join("4000001");
    fs::create_dir_all(pid.join("fd")).unwrap();
    let _fixture = ProcessFixture::new(&cas, &proc_root);
    let slots = owner::slot_directory(&cas);
    let slot = |i: usize| slots.join(format!("slot-{i:032x}"));
    let mut total = 0;
    for i in 0..105 {
        let path = slot(i);
        fs::create_dir_all(worker(i)).unwrap();
        let mut lease = owner::open_target(&cas, &worker(i), &path, true).unwrap().unwrap();
        if i != 0 {
            lease.release_slot(None).unwrap();
        }
        let bytes = match i {
            0..=2 | 4 | 5 => 500_000,
            6 => 340_000,
            103 => 320_000,
            104 => 350_000,
            _ => 1_000,
        };
        let output = path.join("debug/incremental/output");
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(&output, vec![0; bytes]).unwrap();
        if matches!(i, 3 | 103 | 104) {
            for n in 0..1024 {
                fs::write(path.join(format!("unit-{n}")), []).unwrap();
            }
        }
        let time = filetime::FileTime::from_system_time(
            SystemTime::now() - Duration::from_secs(600 - i as u64),
        );
        for entry in WalkDir::new(&path) {
            let entry = entry.unwrap();
            if entry.file_type().is_file() {
                total += entry.metadata().unwrap().len();
            }
            if i != 2 || entry.path() != output {
                filetime::set_file_mtime(entry.path(), time).unwrap();
            }
        }
    }
    let mut pair = [3, 102].map(|i| scan_root(&worker(i), &slot(i), false).unwrap());
    let mut visits = 0;
    measure_inventory(&mut pair, || {
        visits += 1;
        visits > 512
    });
    assert!(pair[0].snapshot.is_none());
    assert_eq!(pair[0].bytes, 0);
    assert_eq!(pair[1].bytes, 1_036);

    fs::write(pid.join("stat"), "4000001 (cargo) S 0 0 0 0 0 0").unwrap();
    std::os::unix::fs::symlink(slot(1).join("debug"), pid.join("cwd")).unwrap();
    let cargo = proc_root.join("4000002");
    fs::create_dir_all(cargo.join("fd")).unwrap();
    fs::write(cargo.join("stat"), "4000002 (cargo) S 0 0 0 0 0 0").unwrap();
    let repo = cas.parent().unwrap();
    std::os::unix::fs::symlink(repo, cargo.join("cwd")).unwrap();
    let relative = |i| slot(i).strip_prefix(repo).unwrap().display().to_string();
    fs::write(cargo.join("environ"), format!("CARGO_TARGET_DIR={}\0", relative(4))).unwrap();
    fs::write(cargo.join("cmdline"), format!("cargo\0--target-dir\0{}\0", relative(5))).unwrap();
    let policy = TargetCachePolicy { retention_count: 0, ..policy() };
    let probe = |_: &Path, policy| {
        let free = match (slot(104).exists(), slot(103).exists()) {
            (true, true) => 100_000,
            (false, true) => 220_000,
            (false, false) => 400_000,
            (true, false) => panic!("smaller cache was reclaimed first"),
        };
        Ok(capacity_from_bytes(1_000_000, free, policy))
    };
    let preview = inspect_with_probe(&cas, policy, &[], &[], true, probe).unwrap();
    assert_eq!(preview.caches.len(), 105);
    assert!(preview.inventory_complete);
    assert_eq!(preview.candidate_bytes, total);
    assert_eq!(preview.selected_bytes, 350_036);
    assert_eq!(preview.caches[0].disposition, CacheDisposition::LiveProcess);
    assert_eq!(preview.caches[1].disposition, CacheDisposition::LiveProcess);
    assert_eq!(preview.caches[2].disposition, CacheDisposition::RecentWrite);
    assert_eq!(preview.caches[4].disposition, CacheDisposition::LiveProcess);
    assert_eq!(preview.caches[5].disposition, CacheDisposition::LiveProcess);

    let expired = Some(Instant::now());
    let mut report = inspect_scoped_with_probe(
        &cas, policy, &[], &[], false, false, probe, expired, None,
    ).unwrap();
    assert!(report.inventory_complete);
    assert_eq!(report.candidate_bytes, total);
    assert_eq!(report.selected_bytes, 350_036);
    fs::write(cargo.join("cmdline"), format!("cargo\0--target-dir={}\0", relative(6))).unwrap();
    cleanup_selected_with_capacity(&cas, &mut report, policy, &[], None, &proc_root, Some(&probe)).unwrap();
    assert_eq!(report.caches.iter().find(|r| r.path == slot(6)).unwrap().disposition, CacheDisposition::LiveProcess);
    assert_eq!(report.reclaimed_bytes, 670_072);
    assert_eq!(report.filesystem.available_bytes, 400_000);
    assert!(!slot(104).exists() && !slot(103).exists());
    assert!((0..103).all(|i| slot(i).join("debug/incremental/output").is_file()));
}

#[test]
fn watermark_and_retention_select_largest_until_low_watermark() {
    let capacity = capacity_from_bytes(1_000, 100, policy());
    let mut records = vec![record("old", 250, 10), record("new", 300, 20)];
    plan_records(&mut records, &capacity, policy());
    assert_eq!(records[0].disposition, CacheDisposition::Selected);
    assert_eq!(records[1].disposition, CacheDisposition::Retained);
}

#[test]
fn no_pressure_never_selects_an_eligible_cache() {
    let capacity = capacity_from_bytes(1_000, 500, policy());
    let mut records = vec![record("old", 400, 10)];
    plan_records(
        &mut records,
        &capacity,
        TargetCachePolicy {
            retention_count: 0,
            ..policy()
        },
    );
    assert_eq!(records[0].disposition, CacheDisposition::Eligible);
}

// Native process/registry and destructive-lock checks have their own
// fixtures in legacy::tests. This policy test must not depend on a busy
// host completing a /proc inventory inside the report's time budget.
#[test]
fn terminal_dead_worker_loses_warm_reservation_only_under_pressure_cas_04a9() {
    for (available, release_warm, expected) in [
        (100, false, CacheDisposition::Retained),
        (100, true, CacheDisposition::Selected),
        (500, false, CacheDisposition::Retained),
        (500, true, CacheDisposition::Eligible),
    ] {
        let mut records = vec![record("worker", 400, 10)];
        records[0].release_warm_on_pressure = release_warm;
        let capacity = capacity_from_bytes(1_000, available, policy());
        plan_records(&mut records, &capacity, policy());
        assert_eq!(records[0].disposition, expected);
    }
}

#[test]
fn capacity_probe_crosses_high_watermark_before_enospc() {
    let threshold_policy = TargetCachePolicy {
        high_watermark_percent: 85,
        ..policy()
    };
    let below = capacity_from_bytes(1_000, 160, threshold_policy);
    assert!(!below.pressure);
    let at_watermark = capacity_from_bytes(1_000, 150, threshold_policy);
    assert!(at_watermark.pressure);
    assert_eq!(at_watermark.used_percent, 85);
    assert!(at_watermark.available_bytes > 0);
}

#[cfg(unix)]
#[test]
fn filesystem_capacity_reports_total_and_unprivileged_available_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let (total_bytes, available_bytes) = filesystem_capacity(temp_root.as_path())
        .expect("statvfs should inspect a temp directory");

    assert!(total_bytes > 0);
    assert!(
        available_bytes <= total_bytes,
        "f_bavail-derived capacity cannot exceed total capacity"
    );
}

#[cfg(unix)]
#[test]
fn filesystem_capacity_rejects_nul_path_as_invalid_input() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let path = Path::new(OsStr::from_bytes(b"/tmp/bad\0path"));
    let error = filesystem_capacity(path).expect_err("NUL path must be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn filesystem_capacity_uses_bavail_not_bfree() {
    let capacity = filesystem_capacity_from_space(crate::fs_space::FsSpace {
        total_bytes: 1_000,
        available_bytes: 200,
        free_bytes: 300,
    });

    assert_eq!(capacity, (1_000, 200));
    assert_ne!(
        capacity.1, 300,
        "factory pressure must use unprivileged-available bytes, not all free bytes"
    );
}

#[cfg(unix)]
#[test]
// pin: Read the sentinel fixture to prove cleanup never removed or rewrote source outside the target cache.
fn symlink_target_escape_is_reported_and_never_removed() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let worktree = temp_root.as_path().join("worker");
    let outside = temp_root.as_path().join("source");
    fs::create_dir_all(&worktree).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.rs"), "source").unwrap();
    symlink(&outside, worktree.join("target")).unwrap();

    let scanned = scan_cache(&worktree, &worktree.join("target"), false).unwrap();
    assert!(scanned.unsafe_reason.is_some());
    assert_eq!(
        fs::read_to_string(outside.join("keep.rs")).unwrap(),
        "source"
    );

    let linked_worktree = temp_root.as_path().join("linked-worker");
    fs::create_dir_all(outside.join("target")).unwrap();
    symlink(&outside, &linked_worktree).unwrap();
    let linked = scan_cache(&linked_worktree, &linked_worktree.join("target"), false).unwrap();
    assert!(linked.unsafe_reason.is_some());
    assert!(outside.join("target").exists());
}

#[test]
fn interrupted_quarantine_is_discovered_without_touching_source() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let cas_root = temp_root.as_path().join(".cas");
    let worker = cas_root.join("worktrees/dead-worker");
    let quarantine = worker.join(format!("{QUARANTINE_PREFIX}123-1"));
    fs::create_dir_all(&quarantine).unwrap();
    fs::write(quarantine.join("artifact.rlib"), b"artifact").unwrap();
    fs::write(worker.join("source.rs"), b"source").unwrap();

    let caches = discover_caches(temp_root.as_path(), &cas_root, &[]);
    assert_eq!(caches.len(), 1);
    assert!(caches[0].interrupted_cleanup);
    assert_eq!(fs::read(worker.join("source.rs")).unwrap(), b"source");
}

#[test]
fn configured_or_store_known_worktree_outside_default_root_is_discovered() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let cas_root = temp_root.as_path().join("repo/.cas");
    let custom = temp_root.as_path().join("scratch-worktrees/custom-worker");
    fs::create_dir_all(&cas_root).unwrap();
    fs::create_dir_all(custom.join("target")).unwrap();
    fs::write(custom.join("target/artifact"), b"artifact").unwrap();

    let report = inspect(
        &cas_root,
        TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        },
        std::slice::from_ref(&custom),
        &[],
        true,
    )
    .unwrap();

    assert_eq!(report.caches.len(), 1);
    assert_eq!(report.caches[0].worktree, custom.canonicalize().unwrap());
    assert_eq!(report.caches[0].bytes, 8);
}

#[test]
fn git_managed_epic_and_release_worktree_targets_are_discovered_but_unrelated_are_ignored() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let repo = temp_root.as_path().join("repo");
    let cas_root = repo.join(".cas");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["config", "user.email", "cassy@example.invalid"]);
    git(&repo, &["config", "user.name", "Cassy"]);
    fs::write(repo.join("README"), b"fixture").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "--quiet", "-m", "fixture"]);
    fs::create_dir_all(&cas_root).unwrap();

    let epic = temp_root.as_path().join("external-epic");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "epic/cas-868-gc",
            epic.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(epic.join("target")).unwrap();
    fs::write(epic.join("target/epic-artifact"), b"epic").unwrap();

    let release = cas_root.join("release-v3.25.5");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            release.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::create_dir_all(release.join("target")).unwrap();
    fs::write(release.join("target/release-artifact"), b"release").unwrap();

    let user_release = temp_root.as_path().join("external-release");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "release/user-owned",
            user_release.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(user_release.join("target")).unwrap();
    fs::write(user_release.join("target/user-artifact"), b"user").unwrap();

    let unrelated = temp_root.as_path().join("feature-worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "feature/unrelated",
            unrelated.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(unrelated.join("target")).unwrap();
    fs::write(unrelated.join("target/unrelated-artifact"), b"noise").unwrap();

    let caches = discover_caches(&repo, &cas_root, &[]);
    let worktrees: HashSet<_> = caches.iter().map(|cache| cache.worktree.clone()).collect();
    assert!(worktrees.contains(&epic.canonicalize().unwrap()));
    assert!(worktrees.contains(&release.canonicalize().unwrap()));
    assert!(worktrees.contains(&user_release.canonicalize().unwrap()));
    assert!(!worktrees.contains(&unrelated.canonicalize().unwrap()));
    assert_eq!(caches.len(), 3);

    let report = inspect(
        &cas_root,
        TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        },
        &[],
        &[],
        true,
    )
    .unwrap();
    assert_eq!(report.caches.len(), 3);
    assert_eq!(report.candidate_bytes, 15);
    if reclamation_available() {
        assert!(report.caches.iter().any(|cache| {
            cache.worktree == epic.canonicalize().unwrap()
                && cache.disposition == CacheDisposition::OwnershipUncertain
        }));
        assert!(report.caches.iter().any(|cache| {
            cache.worktree == user_release.canonicalize().unwrap()
                && cache.disposition == CacheDisposition::OwnershipUncertain
        }));
        assert!(report.caches.iter().any(|cache| {
            cache.worktree == release.canonicalize().unwrap()
                && cache.disposition == CacheDisposition::Selected
        }));
        assert_eq!(report.selected_bytes, 7);
    } else {
        // Without process liveness evidence, GC stays report-only.
        assert!(
            report
                .caches
                .iter()
                .all(|cache| cache.disposition == CacheDisposition::Indeterminate)
        );
        assert_eq!(report.selected_bytes, 0);
    }
    for (path, artifact, expected) in [
        (&epic, "epic-artifact", b"epic".as_slice()),
        (&release, "release-artifact", b"release".as_slice()),
        (&user_release, "user-artifact", b"user".as_slice()),
    ] {
        assert_eq!(
            fs::read(path.join("target").join(artifact)).unwrap(),
            expected
        );
        assert_eq!(fs::read(path.join("README")).unwrap(), b"fixture");
    }
}

#[test]
fn stale_git_worktree_path_reuse_is_not_treated_as_owned() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let repo = temp_root.as_path().join("repo");
    let cas_root = repo.join(".cas");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["config", "user.email", "cassy@example.invalid"]);
    git(&repo, &["config", "user.name", "Cassy"]);
    fs::write(repo.join("README"), b"fixture").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "--quiet", "-m", "fixture"]);
    fs::create_dir_all(&cas_root).unwrap();

    let reused = temp_root.as_path().join("reused-epic");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "epic/cas-868-reused",
            reused.to_str().unwrap(),
        ],
    );
    fs::remove_dir_all(&reused).unwrap();
    fs::create_dir_all(reused.join("target")).unwrap();
    fs::write(reused.join("target/unrelated-artifact"), b"keep").unwrap();

    let report = inspect(
        &cas_root,
        TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        },
        &[],
        &[],
        true,
    )
    .unwrap();
    assert!(report.caches.is_empty());
    assert!(reused.join("target/unrelated-artifact").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_rechecks_git_ownership_after_report_and_deserialization_before_rename() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let repo = temp_root.as_path().join("repo");
    let cas_root = repo.join(".cas");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["config", "user.email", "cassy@example.invalid"]);
    git(&repo, &["config", "user.name", "Cassy"]);
    fs::write(repo.join("README"), b"fixture").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "--quiet", "-m", "fixture"]);
    fs::create_dir_all(&cas_root).unwrap();

    let owned = temp_root.as_path().join("owned-epic");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "epic/cas-868-owned",
            owned.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(owned.join("target")).unwrap();
    fs::write(owned.join("target/before-replacement"), b"old").unwrap();

    let policy = TargetCachePolicy {
        high_watermark_percent: 1,
        low_watermark_percent: 0,
        min_idle_secs: 0,
        retention_count: 0,
    };
    let mut report =
        inspect(&cas_root, policy, std::slice::from_ref(&owned), &[], false).unwrap();
    assert_eq!(report.caches.len(), 1);
    assert_eq!(report.caches[0].bytes, 3);
    // Model a selected report predating ownership replacement even when
    // this host cannot establish idle; ownership is checked before probes.
    report.caches[0].disposition = CacheDisposition::Selected;
    let serialized = serde_json::to_string(&report).unwrap();
    let mut deserialized: TargetCacheReport = serde_json::from_str(&serialized).unwrap();
    let mut trusted_report = report;
    git(
        &repo,
        &["worktree", "remove", "--force", owned.to_str().unwrap()],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            owned.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::create_dir_all(owned.join("target")).unwrap();
    fs::write(owned.join("target/after-replacement"), b"keep").unwrap();

    cleanup_selected(&cas_root, &mut trusted_report, policy, &[]).unwrap();
    assert_eq!(
        trusted_report.caches[0].disposition,
        CacheDisposition::OwnershipChanged
    );
    cleanup_selected(&cas_root, &mut deserialized, policy, &[]).unwrap();
    assert_eq!(
        deserialized.caches[0].disposition,
        CacheDisposition::OwnershipChanged
    );
    assert_eq!(
        fs::read(owned.join("target/after-replacement")).unwrap(),
        b"keep"
    );
    assert_eq!(trusted_report.reclaimed_bytes, 0);
    assert_eq!(deserialized.reclaimed_bytes, 0);
}

// Git-linked worktrees are task-owned fixtures. The explicit live root
// models an active worker; the detached release checkout is stale and is
// safe to reclaim after normal liveness/recency revalidation.
#[cfg(target_os = "linux")]
#[test]
fn git_discovered_stale_release_target_is_reclaimed_while_active_epic_is_preserved() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let reclaim = reclamation_available();
    let repo = temp_root.as_path().join("repo");
    let cas_root = repo.join(".cas");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["config", "user.email", "cassy@example.invalid"]);
    git(&repo, &["config", "user.name", "Cassy"]);
    fs::write(repo.join("README"), b"fixture").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "--quiet", "-m", "fixture"]);
    fs::create_dir_all(&cas_root).unwrap();

    let epic = temp_root.as_path().join("external-epic");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "epic/cas-868-active",
            epic.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(epic.join("target")).unwrap();
    fs::write(epic.join("target/active-artifact"), b"keep").unwrap();

    let release = cas_root.join("release-v3.25.5");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            release.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::create_dir_all(release.join("target")).unwrap();
    fs::write(release.join("target/stale-artifact"), b"drop").unwrap();
    let stale_bytes = fs::read(release.join("target/stale-artifact")).unwrap();
    let sources: Vec<_> = [&epic, &release]
        .into_iter()
        .map(|path| (path.clone(), fs::read(path.join("README")).unwrap()))
        .collect();

    let policy = TargetCachePolicy {
        high_watermark_percent: 1,
        low_watermark_percent: 0,
        min_idle_secs: 0,
        retention_count: 0,
    };
    let mut report =
        inspect(&cas_root, policy, &[], std::slice::from_ref(&epic), false).unwrap();
    assert_eq!(report.caches.len(), 2);
    assert!(report.caches.iter().any(|cache| {
        cache.worktree == epic.canonicalize().unwrap()
            && cache.disposition == CacheDisposition::LiveProcess
    }));
    assert!(report.caches.iter().any(|cache| {
        cache.worktree == release.canonicalize().unwrap()
            && cache.disposition
                == if reclaim {
                    CacheDisposition::Selected
                } else {
                    CacheDisposition::Indeterminate
                }
    }));
    assert_eq!(report.candidate_bytes, 8);
    assert_eq!(report.selected_bytes, if reclaim { 4 } else { 0 });

    cleanup_selected(&cas_root, &mut report, policy, std::slice::from_ref(&epic)).unwrap();
    assert_eq!(
        fs::read(epic.join("target/active-artifact")).unwrap(),
        b"keep"
    );
    assert_eq!(release.join("target").exists(), !reclaim);
    assert_eq!(report.reclaimed_bytes, if reclaim { 4 } else { 0 });
    if !reclaim {
        assert_eq!(
            fs::read(release.join("target/stale-artifact")).unwrap(),
            stale_bytes
        );
    }
    for (path, before) in sources {
        assert_eq!(fs::read(path.join("README")).unwrap(), before);
    }
}

// Unreadable Linux process evidence takes precedence over recency.
#[cfg(target_os = "linux")]
#[test]
fn live_and_recent_caches_are_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let cas_root = temp_root.as_path().join(".cas");
    let worker = cas_root.join("worktrees/live-worker");
    fs::create_dir_all(worker.join("target")).unwrap();
    fs::write(worker.join("target/artifact"), b"artifact").unwrap();

    let live_report = inspect(
        &cas_root,
        TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        },
        &[],
        std::slice::from_ref(&worker),
        true,
    )
    .unwrap();
    assert_eq!(
        live_report.caches[0].disposition,
        CacheDisposition::LiveProcess
    );

    let recent_report = inspect(
        &cas_root,
        TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: u64::MAX,
            retention_count: 0,
        },
        &[],
        &[],
        true,
    )
    .unwrap();
    assert_eq!(
        recent_report.caches[0].disposition,
        CacheDisposition::RecentWrite
    );
    assert_eq!(recent_report.caches.len(), 1);
    assert_eq!(recent_report.candidate_bytes, 8);
    assert_eq!(recent_report.selected_bytes, 0);
    assert_eq!(
        fs::read(worker.join("target/artifact")).unwrap(),
        b"artifact"
    );
}

// The implementation discovers process cwd through Linux `/proc`.
#[cfg(target_os = "linux")]
#[test]
fn os_process_cwd_marks_cache_live_without_registry_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let cas_root = temp_root.as_path().join(".cas");
    let worker = cas_root.join("worktrees/process-worker");
    fs::create_dir_all(worker.join("target")).unwrap();
    fs::write(worker.join("target/artifact"), b"artifact").unwrap();
    let mut child = crate::bounded_process::Command::new("sleep")
        .arg("30")
        .current_dir(&worker)
        .spawn()
        .unwrap();

    let report = inspect(
        &cas_root,
        TargetCachePolicy {
            high_watermark_percent: 1,
            low_watermark_percent: 0,
            min_idle_secs: 0,
            retention_count: 0,
        },
        &[],
        &[],
        true,
    )
    .unwrap();
    let _ = child.kill();
    let _ = child.wait();

    assert_eq!(report.caches[0].disposition, CacheDisposition::LiveProcess);
    assert!(worker.join("target/artifact").exists());
}

// Destructive cleanup requires readable native process evidence.
#[cfg(target_os = "linux")]
#[test]
fn cleanup_removes_only_target_and_resumes_interrupted_quarantine() {
    let temp = tempfile::tempdir().unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let reclaim = reclamation_available();
    let cas_root = temp_root.as_path().join(".cas");
    let worker = cas_root.join("worktrees/dead-worker");
    fs::create_dir_all(worker.join("target/deps")).unwrap();
    fs::write(worker.join("target/deps/artifact.rlib"), vec![0u8; 32]).unwrap();
    fs::write(worker.join("source.rs"), b"source").unwrap();
    let source = fs::read(worker.join("source.rs")).unwrap();

    let policy = TargetCachePolicy {
        high_watermark_percent: 1,
        low_watermark_percent: 0,
        min_idle_secs: 0,
        retention_count: 0,
    };
    let mut report = inspect(&cas_root, policy, &[], &[], false).unwrap();
    assert_eq!(report.caches[0].bytes, 32);
    assert_eq!(report.caches[0].disposition, CacheDisposition::Selected);
    cleanup_selected(&cas_root, &mut report, policy, &[]).unwrap();
    assert_eq!(report.caches[0].disposition, CacheDisposition::Reclaimed);
    assert!(!worker.join("target").exists());
    assert_eq!(report.reclaimed_bytes, 32);
    assert_eq!(fs::read(worker.join("source.rs")).unwrap(), source);

    let quarantine = worker.join(format!("{QUARANTINE_PREFIX}interrupted"));
    fs::create_dir_all(&quarantine).unwrap();
    fs::write(quarantine.join("partial"), b"partial").unwrap();
    let resume_policy = TargetCachePolicy {
        retention_count: 1,
        ..policy
    };
    let mut resumed = inspect(&cas_root, resume_policy, &[], &[], false).unwrap();
    let interrupted = resumed
        .caches
        .iter()
        .position(|cache| cache.interrupted_cleanup)
        .unwrap();
    assert_eq!(resumed.caches[interrupted].bytes, 7);
    assert_eq!(resumed.candidate_bytes, 7);
    assert_eq!(
        resumed.caches[interrupted].disposition,
        if reclaim {
            CacheDisposition::Selected
        } else {
            CacheDisposition::Indeterminate
        }
    );
    cleanup_selected(&cas_root, &mut resumed, resume_policy, &[]).unwrap();
    assert_eq!(quarantine.exists(), !reclaim);
    assert_eq!(resumed.reclaimed_bytes, if reclaim { 7 } else { 0 });
    if !reclaim {
        assert_eq!(fs::read(quarantine.join("partial")).unwrap(), b"partial");
        assert!(
            resumed
                .caches
                .iter()
                .all(|cache| cache.disposition == CacheDisposition::Indeterminate)
        );
    }
    assert_eq!(fs::read(worker.join("source.rs")).unwrap(), source);
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unknown_cache_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    PathBuf,
    TargetCachePolicy,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let cas = crate::store::init_cas_dir(&root).unwrap();
    let checkout = cas.join("epic-missing-gitdir");
    let target = checkout.join("target");
    fs::create_dir_all(target.join("debug")).unwrap();
    fs::write(
        checkout.join(".git"),
        "gitdir: /nonexistent-cas-49b9/git-admin\n",
    )
    .unwrap();
    fs::write(checkout.join("source.rs"), b"uncommitted WIP").unwrap();
    fs::write(target.join("debug/output.rlib"), b"regenerable").unwrap();
    fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
    fs::create_dir_all(cas.join("artifacts/cas-proof")).unwrap();
    fs::write(
        cas.join("artifacts/cas-proof/LEDGER.md"),
        b"durable evidence",
    )
    .unwrap();
    let retired = cas.join("merge-sweeps/assembly-target");
    fs::create_dir_all(&retired).unwrap();
    fs::write(retired.join("output.rlib"), b"scratch").unwrap();
    fs::write(
        retired.parent().unwrap().join("source.rs"),
        b"keep assembly source",
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(4 * 3600);
    for cache in [&target, &retired] {
        for entry in WalkDir::new(cache).contents_first(true) {
            let path = entry.unwrap().into_path();
            fs::File::open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(old))
                .unwrap();
        }
    }
    let proc = root.join("proc");
    #[cfg(target_os = "linux")]
    fs::create_dir_all(&proc).unwrap();
    let policy = TargetCachePolicy {
        min_idle_secs: 2 * 3600,
        retention_count: 0,
        ..policy()
    };
    (temp, cas, target, proc, policy)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cleanup_unknown_fixture(
    cas: &Path,
    report: &mut TargetCacheReport,
    policy: TargetCachePolicy,
    opt_in: Option<&Path>,
    proc: &Path,
) {
    #[cfg(target_os = "linux")]
    cleanup_selected_using(cas, report, policy, &[], opt_in, proc).unwrap();
    #[cfg(target_os = "macos")]
    {
        let _ = proc;
        cleanup_selected_with_opt_in(cas, report, policy, &[], opt_in).unwrap();
    }
}

#[cfg(target_os = "macos")]
struct NativeHandleChild(std::process::Child);

#[cfg(target_os = "macos")]
impl NativeHandleChild {
    fn holding(path: &Path) -> Self {
        use std::io::BufRead;
        use crate::bounded_process::Command;
        use std::process::Stdio;
        // FD 2 holds the artifact without putting its path in argv. The
        // readiness pipe proves the shell is running; stdin keeps it live.
        let child = Command::new("/bin/sh")
            .args(["-c", "test -f /dev/fd/2 || exit 2; printf 'ready\\n'; read release"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::open(path).unwrap())
            .spawn()
            .unwrap();
        let mut child = Self(child);
        let mut ready = String::new();
        std::io::BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        child
    }
}

#[cfg(target_os = "macos")]
impl Drop for NativeHandleChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn cas_49b9_unknown_target_refuses_without_exact_opt_in_or_with_live_handle() {
    #[cfg(target_os = "macos")]
    if std::env::var_os("CAS_C334_DENY_LSOF").is_some() {
        // Real OS denial, scoped to this disposable subprocess. Neither
        // parser bytes nor the production command paths are substituted.
        let error = crate::bounded_process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-F0pfn"])
            .output()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let (_temp, cas, target, proc, policy) = unknown_cache_fixture();
        let mut report = inspect(&cas, policy, &[], &[], false).unwrap();
        cleanup_unknown_fixture(&cas, &mut report, policy, Some(&target), &proc);
        let row = report.caches.iter().find(|row| row.path == target).unwrap();
        assert_eq!(
            row.disposition,
            CacheDisposition::Indeterminate,
            "{}",
            row.reason
        );

        assert_eq!(report.reclaimed_bytes, 0);
        assert_eq!(
            fs::read(target.join("debug/output.rlib")).unwrap(),
            b"regenerable"
        );
        assert_eq!(
            fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
            b"uncommitted WIP"
        );
        assert_eq!(
            fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
            b"durable evidence"
        );
        return;
    }
    let (_temp, cas, target, proc, policy) = unknown_cache_fixture();
    for opt_in in [None, Some(target.parent().unwrap())] {
        let mut report = inspect(&cas, policy, &[], &[], false).unwrap();
        cleanup_unknown_fixture(&cas, &mut report, policy, opt_in, &proc);
        assert!(target.join("debug/output.rlib").is_file());
        assert_eq!(
            report.reclaimed_bytes, 0,
            "absent/ancestor opt-in is review only"
        );
    }
    // A child or build retaining a target handle vetoes explicit consent.
    #[cfg(target_os = "linux")]
    {
        let pid = proc.join("123");
        fs::create_dir_all(pid.join("fd")).unwrap();
        fs::write(pid.join("stat"), "123 (child) S 1 1 1 0 0 0 0 0 0").unwrap();
        std::os::unix::fs::symlink("/unrelated", pid.join("cwd")).unwrap();
        std::os::unix::fs::symlink("/bin/cat", pid.join("exe")).unwrap();
        fs::write(pid.join("cmdline"), b"cat\0").unwrap();
        fs::write(pid.join("maps"), b"").unwrap();
        std::os::unix::fs::symlink(target.join("debug/output.rlib"), pid.join("fd/7")).unwrap();
    }
    #[cfg(target_os = "macos")]
    let child = NativeHandleChild::holding(&target.join("debug/output.rlib"));
    let mut report = inspect(&cas, policy, &[], &[], false).unwrap();
    cleanup_unknown_fixture(&cas, &mut report, policy, Some(&target), &proc);
    let row = report.caches.iter().find(|row| row.path == target).unwrap();
    #[cfg(target_os = "linux")]
    assert_eq!(
        row.disposition,
        CacheDisposition::LiveProcess,
        "explicit consent cannot waive a live target handle: {}",
        row.reason
    );
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            row.disposition,
            CacheDisposition::Indeterminate,
            "native open handle must refuse: {}",
            row.reason
        );

        drop(child);
    }
    assert!(target.exists());
    for scenario in [
        "preview",
        "recent",
        "zero-window",
        "opaque",
        "cargo-lock",
        "assembly-lock",
        "evidence",
        "symlink",
    ] {
        #[cfg(target_os = "macos")]
        if scenario == "opaque" {
            // This case depends on deprecated macOS sandbox-exec; the
            // required command below fails loudly if the tool disappears.
            let output = crate::bounded_process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", "(version 1)(allow default)(deny process-exec (literal \"/usr/sbin/lsof\"))"])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", "factory_target_cache::tests::cas_49b9_unknown_target_refuses_without_exact_opt_in_or_with_live_handle", "--nocapture"])
                .env("CAS_C334_DENY_LSOF", "1")
                .output().unwrap();
            assert!(
                output.status.success(),
                "opaque native child: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            continue;
        }
        let (_temp, cas, target, proc, mut policy) = unknown_cache_fixture();
        let target = if scenario == "assembly-lock" {
            cas.join("merge-sweeps/assembly-target")
        } else {
            target
        };
        let lock_path = if scenario == "assembly-lock" {
            target.with_file_name("assembly-target.lock")
        } else {
            target.join("debug/.cargo-lock")
        };
        let held = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)
            .unwrap();
        match scenario {
            "zero-window" => policy.min_idle_secs = 0,
            "recent" => fs::write(target.join("debug/output.rlib"), b"just written").unwrap(),
            "opaque" => fs::remove_dir(&proc).unwrap(),
            "cargo-lock" | "assembly-lock" => {
                held.lock_exclusive().unwrap();
                let scan = scan_cache(target.parent().unwrap(), &target, false).unwrap();
                let error = legacy::acquire_explicit(
                    &cas,
                    target.parent().unwrap(),
                    &target,
                    scan.snapshot.as_ref().unwrap(),
                )
                .err()
                .expect("held lock must refuse admission");
                let expected = if scenario == "assembly-lock" {
                    "assembly target lease"
                } else {
                    "Cargo lock"
                };
                assert!(error.to_string().contains(expected), "{scenario}: {error}");
            }
            "evidence" => {
                let alias = cas.join("artifact-alias");
                std::os::unix::fs::symlink(&target, &alias).unwrap();
                fs::write(
                    cas.join("config.toml"),
                    format!(
                        "[factory]\nartifacts_root = {:?}\n",
                        alias.join("proof").to_str().unwrap()
                    ),
                )
                .unwrap();
            }
            "symlink" => std::os::unix::fs::symlink(
                target.parent().unwrap().join("source.rs"),
                target.join("source-link"),
            )
            .unwrap(),
            _ => {}
        }
        // An open, unlocked fixture descriptor is itself live native
        // evidence. Keep a descriptor only for the two lock scenarios.
        let _held = if matches!(scenario, "cargo-lock" | "assembly-lock") {
            Some(held)
        } else {
            drop(held);
            None
        };
        let mut report = inspect(&cas, policy, &[], &[], scenario == "preview").unwrap();
        cleanup_unknown_fixture(&cas, &mut report, policy, Some(&target), &proc);
        let row = report.caches.iter().find(|row| row.path == target).unwrap();
        let expected = match scenario {
            "preview" => CacheDisposition::OwnershipUncertain,
            "recent" | "zero-window" => CacheDisposition::RecentWrite,
            "opaque" | "cargo-lock" | "assembly-lock" => CacheDisposition::Indeterminate,
            _ => CacheDisposition::UnsafePath,
        };
        assert_eq!(row.disposition, expected, "{scenario}: {}", row.reason);
        assert!(target.exists(), "{scenario}: refusal must preserve target");
        assert_eq!(report.reclaimed_bytes, 0);
        let (artifact, bytes): (_, &[u8]) = match scenario {
            "recent" => (target.join("debug/output.rlib"), b"just written"),
            "assembly-lock" => (target.join("output.rlib"), b"scratch"),
            _ => (target.join("debug/output.rlib"), b"regenerable"),
        };
        assert_eq!(
            fs::read(artifact).unwrap(),
            bytes,
            "{scenario}: artifact bytes changed"
        );
        let source: &[u8] = if scenario == "assembly-lock" {
            b"keep assembly source"
        } else {
            b"uncommitted WIP"
        };
        assert_eq!(
            fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
            source
        );
        assert_eq!(
            fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
            b"durable evidence"
        );
    }
}
