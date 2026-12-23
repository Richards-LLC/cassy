//! `factory_target_cache_unknown_target` tests that need nothing from the `cas` application.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::time::{Duration, SystemTime};

use crate::factory_target_cache::*;
use std::fs;
use std::path::PathBuf;
use walkdir::WalkDir;

fn policy() -> TargetCachePolicy {
    TargetCachePolicy {
        high_watermark_percent: 80,
        low_watermark_percent: 60,
        min_idle_secs: 60,
        retention_count: 1,
    }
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
#[test]
fn cas_49b9_exact_unknown_target_opt_in_reclaims_only_quiet_regenerable_subtree() {
    #[cfg(target_os = "macos")]
    let _trace = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).finish(),
    );
    let (_temp, cas, target, _proc, policy) = unknown_cache_fixture();
    let retired = cas.join("merge-sweeps/assembly-target");
    for (cache, expected_bytes) in [(&target, 11), (&retired, 7)] {
        let report = inspect(&cas, policy, &[], &[], false).unwrap();
        let row = report.caches.iter().find(|row| &row.path == cache).unwrap();
        assert_eq!(row.disposition, CacheDisposition::OwnershipUncertain);
        #[cfg(target_os = "linux")]
        let report = {
            let mut report = report;
            cleanup_with_proc_for_tests(&cas, &mut report, policy, Some(cache), &_proc).unwrap();
            report
        };
        #[cfg(target_os = "macos")]
        let report = deep_reclaim_target(&cas, cache).unwrap();
        let row = report.caches.iter().find(|row| &row.path == cache).unwrap();
        assert!(
            !cache.exists(),
            "exact opt-in plus proven quietness must reclaim {}: {:?} {}",
            cache.display(),
            row.disposition,
            row.reason
        );
        assert_eq!(row.disposition, CacheDisposition::Reclaimed);
        assert_eq!(report.reclaimed_bytes, expected_bytes);
        assert_eq!(
            report
                .caches
                .iter()
                .filter(|row| row.disposition == CacheDisposition::Reclaimed)
                .count(),
            1
        );
        if cache == &target {
            assert_eq!(
                fs::read(retired.join("output.rlib")).unwrap(),
                b"scratch",
                "consent names only one cache"
            );
        }
    }
    assert_eq!(
        fs::read(retired.parent().unwrap().join("source.rs")).unwrap(),
        b"keep assembly source"
    );
    assert_eq!(
        fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
        b"uncommitted WIP"
    );
    assert_eq!(
        fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
        b"durable evidence"
    );
}
