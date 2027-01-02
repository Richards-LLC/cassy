use super::*;

#[test]
fn cleanup_summary_bounds_inventory_and_keeps_largest_items() {
    let artifacts = (0..1_000).map(|index| format!("  - /artifact-{index}")).collect::<Vec<_>>().join("\n");
    let items = (0..1_000)
        .map(|index| format!("  - /tmp/{}/cache-{index} bytes={index}", "long-path/".repeat(30)))
        .collect::<Vec<_>>()
        .join("\n");
    let status = serde_json::json!({"dry_run": true, "caches": ["all original data"]});
    let full = format!("Factory GC cleanup complete.\n\nStale agents marked: 0\n\nDurable task artifacts: root=/{} closed-task candidates=0 stray inventory=1000 mode=review-only\n{artifacts}\n\nCargo target caches: mode=dry-run\n{items}\nTARGET_CACHE_STATUS_JSON={status}\n", "é/".repeat(100));
    let summary = render_gc_report_response(&full, GcReportView::Summary);
    // Repeating a cleanup for details would mutate again.
    assert!(!summary.contains("gc cleanup --full") && !summary.contains("gc cleanup --json"), "{summary}");

    assert!(summary.is_ascii() && summary.lines().all(|line| line.len() <= 79));
    assert!(summary.lines().count() < 40, "inventory must stay bounded");
    assert!(regex::Regex::new(r"\b1000\b").unwrap().is_match(&summary));
    assert!(summary.contains("bytes=999") && summary.contains("bytes=998") && summary.contains("bytes=997"));
    assert!(!summary.contains("bytes=996") && !summary.contains("TARGET_CACHE_STATUS_JSON="));

    assert_eq!(render_gc_report_response(&full, GcReportView::Full), full);
    let json: serde_json::Value = serde_json::from_str(&render_gc_report_response(&full, GcReportView::Json)).unwrap();
    assert_eq!(json["full_report"], full);
    assert_eq!(json["machine_status"]["TARGET_CACHE_STATUS_JSON"], status);
}

#[test]
fn summary_bounds_inventory_and_preserves_opt_in_machine_status() {
    let caches = (0..1_000)
        .map(|index| {
            serde_json::from_value::<crate::factory_target_cache::TargetCacheRecord>(
                serde_json::json!({
                    "path": format!("/tmp/factory/cache-{index}"),
                    "worktree": "/tmp/factory",
                    "bytes": index,
                    "newest_write_unix_secs": null,
                    "disposition": "selected",
                    "reason": "stale regenerable cache; review before cleanup",
                    "interrupted_cleanup": false,
                }),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let machine_json = crate::factory_target_cache::TargetCacheReport {
        schema_version: 1,
        filesystem: crate::factory_target_cache::FilesystemCapacity {
            total_bytes: 10_000,
            available_bytes: 5_000,
            used_percent: 50,
            high_watermark_percent: 85,
            low_watermark_percent: 70,
            pressure: false,
        },
        filesystem_path: "/tmp/factory".into(),
        reserved_builders: 0,
        candidate_bytes: 499_500,
        inventory_complete: true,
        selected_bytes: 499_500,
        reclaimed_bytes: 0,
        pending_reclaim_bytes: 0,
        dry_run: true,
        remediation: "Review gc_report before cleanup.".into(),
        terminal_reclaim_command: None,
        caches,
        lane_previews: Vec::new(),
    }
    .machine_json();
    let status: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
    let report = format!(
        "Factory GC Report\n=================\n\nStale agents: 0\n\nCargo target cache pressure:\n  - /tmp/factory/cache-0 bytes=0\nTARGET_CACHE_STATUS_JSON={machine_json}\n"
    );

    let report = format!("{report}\nPaths \u{00e9}:\n  - /{}\n\nNote: these are not auto-deleted. Inspect, then commit/salvage/discard.\n", "a".repeat(200));
    let summary = render_gc_report_response(&report, GcReportView::Summary);
    assert!(
        summary.is_ascii(),
        "shared human output has an ASCII fallback"
    );
    assert!(
        summary.lines().all(|line| line.len() <= 79),
        "human report overflows an 80-column terminal: {summary}"
    );
    assert!(
        !summary
            .lines()
            .any(|line| line.starts_with("TARGET_CACHE_STATUS_JSON=")),
        "raw status belongs behind the explicit machine/full view"
    );

    assert!(summary.contains("Cargo target cache pressure"));
    assert!(summary.contains("Note: these are not auto-deleted."));

    assert!(summary.len() < 1_500);
    assert!(!summary.contains("Inventory incomplete"), "complete scans carry no warning: {summary}");
    // The deadline follows several entries that each carry recovery advice.
    let entries = (0..6).map(|index| format!(
        "  - worker-{index} task=cas-{index} dirty=1 path=/fixture/{index}\n    Recovery (owner): review/commit dirty files, then git -C /fixture/{index} push origin HEAD\n"
    )).collect::<String>();
    let partial = format!(
        "{report}\nRetained worker worktrees with local work: 6 (partial)\n{entries}  Inventory incomplete: deadline reached; remaining worker checkouts were not inspected\n{}",
        "\n\nExtra inventory:\n  - /tmp/cache\n".repeat(200),
    );
    let partial = render_gc_report_response(&partial, GcReportView::Summary);
    let words = partial.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(partial.len() < 1_500, "{partial}");
    assert!(words.contains("- Retained worker worktrees with local work: Inventory incomplete: deadline reached; remaining worker checkouts were not inspected"), "{partial}");
    assert!(words.contains("Retry (read-only): cas factory gc report --full"), "{partial}");
    // A limit on the fourth-ranked temp root falls outside the three samples.
    let root = |index: u64, bytes, truncated| crate::temp_hygiene::StaleTempRoot {
        path: format!("/tmp/cas-fixture-{index}").into(),
        prefix: "cas-",
        age: std::time::Duration::from_secs(7_200),
        bytes,
        truncated,
    };
    for (fourth, unsized_roots, limit) in [
        (root(4, Some(1), true), 0, Some("1 root(s) cut short, 0 not sized")),
        (root(4, None, false), 1, Some("0 root(s) cut short, 1 not sized")),
        (root(4, Some(1), false), 0, None),
    ] {
        let inventory = crate::temp_hygiene::TempRootInventory {
            dir: "/tmp".into(),
            roots: vec![root(1, Some(9), false), root(2, Some(8), false), root(3, Some(7), false), fourth],
            total_bytes: 24,
            unsized_roots,
            ..Default::default()
        };
        let summary = render_gc_report_response(&format!("{report}{}", inventory.render()), GcReportView::Summary);
        let words = summary.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(words.contains("[WARN] Inventory incomplete"), limit.is_some(), "{summary}");
        if let Some(limit) = limit {
            assert!(words.contains(&format!("Measured bytes: >=24 (partial inventory: {limit})")), "{summary}");
        }
    }
    let many = format!("{report}{}", "\n\nExtra inventory:\n  - /tmp/α🧪\n".repeat(200));
    assert!(render_gc_report_response(&many, GcReportView::Summary).len() < 1_500);
    // The size cap can cut at any column; its marker must not widen a line.
    let paths = format!("\n\nExtra inventory:\n  - /{}\n", "a".repeat(200)).repeat(20);
    for shift in 0..120 {
        let report = format!("Factory GC Report\n=================\n\n{}{paths}", "b\n".repeat(shift));
        let summary = render_gc_report_response(&report, GcReportView::Summary);
        assert!(summary.len() < 1_500 && summary.contains("...\nFull: "), "{summary}");
        assert!(summary.lines().all(|line| line.len() <= 79), "shift {shift}: {summary}");
    }
    assert_eq!(render_gc_report_response(&many, GcReportView::Full), many);
    assert_eq!(
        render_gc_report_response(&report, GcReportView::Full),
        report
    );
    let machine: serde_json::Value =
        serde_json::from_str(&render_gc_report_response(&report, GcReportView::Json)).unwrap();
    assert_eq!(machine["report_text"], summary);
    assert_eq!(machine["full_report"], report);
    assert_eq!(
        machine["machine_status"]["TARGET_CACHE_STATUS_JSON"],
        status
    );
    assert_eq!(
        machine["machine_status"]["TARGET_CACHE_STATUS_JSON"]["caches"]
            .as_array()
            .unwrap()
            .len(),
        1_000
    );
    for (flags, valid) in [
        (serde_json::json!({"json": true, "full": true}), true),
        (serde_json::json!({"json": true, "offset": 0}), false),
        (serde_json::json!({"full": true, "limit": 1}), false),
        (serde_json::json!({"limit": 0}), false),
    ] {
        let mut request = flags;
        request["action"] = serde_json::json!("gc_report");
        let request = serde_json::from_value(request).unwrap();
        assert_eq!(GcReportView::from_request(&request).is_ok(), valid);
    }
}
