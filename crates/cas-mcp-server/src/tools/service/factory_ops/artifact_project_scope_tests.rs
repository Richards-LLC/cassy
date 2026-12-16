use super::*;


#[test]
fn reports_only_checkouts_with_missing_gitdir_cas_1a7a8() {
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    for (name, target) in [
        ("orphan", "../deleted/worktrees/orphan"),
        ("healthy", "../gitdir"),
    ] {
        let checkout = cas_root.join(name);
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join(".git"), format!("gitdir: {target}\n")).unwrap();
    }
    std::fs::create_dir_all(cas_root.join("gitdir")).unwrap();
    let nested = cas_root.join("worktrees/orphan");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join(".git"), "gitdir: /missing-cas-1a7a8\n").unwrap();
    let found = missing_gitdir_checkouts(&cas_root);
    assert_eq!(found.len(), 2);
    assert!(
        found
            .iter()
            .any(|(path, _)| path == &cas_root.join("orphan"))
    );
    assert!(found.iter().any(|(path, _)| path == &nested));
    assert!(
        cas_root.join("orphan/.git").is_file(),
        "report is read-only"
    );
    let target = cas_root.join("orphan/target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("artifact"), b"rebuildable").unwrap();
    let report = crate::factory_target_cache::inspect(
        &cas_root,
        crate::factory_target_cache::TargetCachePolicy {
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
    let cache = report
        .caches
        .iter()
        .find(|cache| cache.path == target.canonicalize().unwrap())
        .expect("missing-gitdir targets must be measured, even outside worktrees/");
    assert_eq!(cache.bytes, 11);
    assert!(cache.newest_write_unix_secs.is_some());
    assert_eq!(
        cache.disposition,
        crate::factory_target_cache::CacheDisposition::OwnershipUncertain
    );

    assert_eq!(report.selected_bytes, 0);
    assert!(target.join("artifact").is_file());

    let git = crate::bounded_process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(temp.path())
        .output()
        .unwrap();
    assert!(git.status.success());
    let retired = cas_root.join("merge-sweeps/assembly-target");
    std::fs::create_dir_all(&retired).unwrap();
    std::fs::write(retired.join("artifact"), b"legacy").unwrap();
    let scratch = crate::factory_target_cache::scratch::render(&cas_root, false);
    let raw = scratch
        .lines()
        .find_map(|line| line.strip_prefix("RELEASE_SCRATCH_STATUS_JSON="))
        .expect("retired cache remains inventoried");
    let value: serde_json::Value = serde_json::from_str(raw).unwrap();
    let row = value["caches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"] == retired.display().to_string())
        .unwrap();
    assert_eq!(row["bytes"], 6);
    assert!(row["newest_write_unix_secs"].as_u64().is_some());
    assert_eq!(row["reclaimable_bytes"], 0);
    assert!(
        row["remediation"]
            .as_str()
            .is_some_and(|text| text.contains("--adopt-legacy-cache")),
        "{row}"
    );
    assert!(retired.join("artifact").is_file());
}
