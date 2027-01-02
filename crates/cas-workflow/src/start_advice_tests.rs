use super::*;
use crate::bounded_process::Command;
use crate::types::{Dependency, FactoryBranchStart, Priority, WorkTarget};
use cas_store::{SqliteTaskStore, TaskStore};

/// The accepted cut map's file lists, delivery number to files.
fn cut_map() -> BTreeMap<u8, Vec<String>> {
    let mut deliveries: BTreeMap<u8, Vec<String>> = BTreeMap::new();
    let mut current = 0;
    for line in include_str!("start_advice_cut_map.txt").lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            current = heading.split('.').next().unwrap().parse().unwrap();
        } else if let Some(row) = line.strip_prefix("| `") {
            deliveries.entry(current).or_default().push(row.split('`').next().unwrap().to_owned());
        }
    }
    deliveries
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "replay fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "replay fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Where a file the cut map names lives. The map leaves out `crates/`, where
/// every crate but cas-cli is.
fn real(short: &str) -> String {
    if short.starts_with("cas-cli/") { short.to_owned() } else { format!("crates/{short}") }
}

/// What delivery 3's branch really changed: its 20 listed files and 89 more.
fn branch_3() -> Vec<String> {
    include_str!("start_advice_branch_3.txt").lines().skip(3).map(str::to_owned).collect()
}

/// 2026-12-22, 2 PM: the supervisor had put the breakup deliveries in a row,
/// "one moving delivery at a time". Delivery 3 was running on its branch and
/// two workers of eight were busy, with the file lists known.
#[test]
fn replay_of_2026_12_22_respects_start_links_then_fills_approved_slots() {
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let deliveries = cut_map();
    assert_eq!(deliveries.keys().copied().collect::<Vec<_>>(), (3..=10).collect::<Vec<_>>());
    let branch_3 = branch_3();
    assert_eq!(branch_3.len(), 109);
    for file in deliveries.values().flatten().map(|short| real(short)).chain(branch_3.iter().cloned()) {
        std::fs::create_dir_all(repo.join(&file).parent().unwrap()).unwrap();
        std::fs::write(repo.join(&file), "before\n").unwrap();
    }
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "main"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "-b", "factory/subtle-jay-42"]);
    for file in &branch_3 {
        std::fs::write(repo.join(file), "split\n").unwrap();
    }
    // A file only the branch has: main cannot place its name.
    std::fs::write(repo.join("crates/cas-sessions/src/roster.rs"), "new\n").unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "split the session files"]);
    git(repo, &["checkout", "-q", "main"]);

    let cas = repo.join(".cas");
    std::fs::create_dir_all(&cas).unwrap();
    let store = SqliteTaskStore::open(&cas).unwrap();
    store.init().unwrap();
    let link = |from: &str, to: &str, kind| {
        store.add_dependency(&Dependency::new(from.into(), to.into(), kind)).unwrap();
    };
    let mut epic = Task::new("cas-epic".into(), "Finish the crate split".into());
    epic.task_type = TaskType::Epic;
    store.add(&epic).unwrap();
    for (delivery, files) in &deliveries {
        let id = format!("cas-delivery-{delivery}");
        let mut task = Task::new(id.clone(), format!("Cut map delivery {delivery}"));
        task.priority = Priority(if matches!(delivery, 6 | 7) { 2 } else { 1 });
        // Every delivery cites the plan. A shared document keeps none back.
        task.description = format!("Plan: cut-map.md. **Files:** `{}`", files.join("`, `"));
        if *delivery == 3 {
            task.status = TaskStatus::InProgress;
            task.assignee = Some("subtle-jay-42".into());
            let work_target = WorkTarget { repo_selector: "project:cas-src".into(), target_branch: "main".into() };
            task.deliverables.factory_branch_start = Some(FactoryBranchStart {
                work_target,
                assignee: "subtle-jay-42".into(),
                branch: "factory/subtle-jay-42".into(),
                base_sha: base.clone(),
            });
        }
        store.add(&task).unwrap();
        link(&id, "cas-epic", DependencyType::ParentChild);
        if *delivery > 3 {
            link(&id, &format!("cas-delivery-{}", delivery - 1), DependencyType::RequiresStart);
        }
    }
    // Outside the focused epic and more urgent: still offered after it. It
    // names two files no list has and delivery 3's branch changed anyway.
    // `cas-cli` is a directory every list has files in: it names no file.
    let mut other =
        Task::new("cas-other".into(), "Rework `cas-cli/src/cli/hub.rs` and `cas-cli/src/mcp/host.rs` in cas-cli.".into());
    other.priority = Priority(0);
    store.add(&other).unwrap();
    // Names a directory and a document, no code file: "files unknown", which
    // keeps nothing back. Its start link still applies without a reason.
    store.add(&Task::new("cas-audit".into(), "Audit the tests in cas-cli, as cut-map.md says.".into())).unwrap();
    link("cas-audit", "cas-delivery-3", DependencyType::RequiresStart);
    // Both name a file that is not in the repository, one by a longer path:
    // compared as written, ending against ending.
    for (id, title) in [
        ("cas-store-a", "Fix the query in verification_store.rs, for roster.rs"),
        ("cas-store-b", "Index `crates/cas-store/src/verification_store.rs`"),
    ] {
        let mut task = Task::new(id.into(), title.into());
        task.priority = Priority(0);
        store.add(&task).unwrap();
    }

    let mut needs = Task::new("cas-needs".into(), "Report on the split".into());
    needs.status = TaskStatus::Blocked;
    store.add(&needs).unwrap();
    link("cas-needs", "cas-delivery-3", DependencyType::Blocks);
    let reasoned = Task::new("cas-reasoned".into(), "Tidy after the split".into());
    store.add(&reasoned).unwrap();
    let mut edge = Dependency::new(reasoned.id.clone(), "cas-delivery-3".into(), DependencyType::RequiresStart);
    edge.created_at = "2026-12-22T14:00:01.123456789Z".parse().unwrap();
    store.add_dependency(&edge).unwrap();
    assert_eq!(store.get_dependencies(&reasoned.id).unwrap()[0].created_at, edge.created_at);
    store.append_note(&reasoned.id, &link_reason_note(&edge, "it deletes what delivery 3 still reads")).unwrap();

    static GATES: StaffingGates = StaffingGates {
        list_ready_tasks: |_, store| Ok((store.list_ready()?, vec![])),
        delivery_wait: |_, _, _| None,
        ensure_staffing_allowed: |_, _| Ok(()),
        repair_refusal: |_, _| None,
    };
    let plan = |slots, ids: &[&str]| {
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        read(&cas, &store, &store.list(None).unwrap(), None, Some(&ids), Admission::Dispatch, |_| Ok((slots, &GATES))).unwrap()
    };
    let chained = plan(6, &["cas-delivery-4", "cas-delivery-5", "cas-reasoned"]);
    assert!(chained.start.is_empty());
    assert_eq!(chained.waits[0].1, "cas-delivery-3");
    assert_eq!(chained.waits[1].1, "cas-delivery-4");
    assert_eq!(chained.waits[2].2, "it deletes what delivery 3 still reads");
    store.remove_dependency(&edge.from_id, &edge.to_id).unwrap();
    edge.created_at += chrono::Duration::nanoseconds(1);
    store.add_dependency(&edge).unwrap();
    store.append_note(&reasoned.id, "[2026-12-22 14:00] 🔗 START AFTER cas-delivery-3: legacy reason").unwrap();
    assert_eq!(plan(1, &["cas-reasoned"]).waits[0].2, "requires-start link still open");
    store.append_note(&reasoned.id, &link_reason_note(&edge, "needs the new schema")).unwrap();
    assert_eq!(plan(1, &["cas-reasoned"]).waits[0].2, "needs the new schema");
    for n in 4..=10 {
        store.remove_dependency(&format!("cas-delivery-{n}"), &format!("cas-delivery-{}", n - 1)).unwrap();
    }
    let wake = |focus, slots| {
        read(&cas, &store, &store.list(None).unwrap(), focus, None, Admission::Dispatch, |_| Ok((slots, &GATES))).unwrap()
    };
    let advice = wake(Some("cas-epic"), 6);
    let clear = |n| format!("cas-delivery-{n} (no common code file)");
    assert_eq!(advice.start.len(), 6);
    assert_eq!(advice.names(), format!("{}, {}, {} (+3 more)", clear(4), clear(5), clear(8)));
    assert!(advice.sentence().matches(" waits for ").count() <= NAMED);
    assert_eq!(wake(Some("cas-epic"), 2).names(), [clear(4), clear(5)].join(", "));
    assert_eq!(wake(None, 0), Advice::default());
    assert!(wake(None, 6).names().starts_with(
        "cas-other (no common code file; cas-delivery-3's branch also changed hub.rs and 1 more), \
         cas-store-a (no common code file; 2 file names not placed; \
         cas-delivery-3's branch also changed roster.rs), "
    ));

    let mut held = Task::new("cas-held".into(), "Await the decision".into());
    held.status = TaskStatus::Blocked;
    store.add(&held).unwrap();
    store.patch_execution_state(&held.id, &serde_json::json!({
        "blocked_hold": {"who":"operator", "reason":"freeze rollout", "when":"2026-12-22T14:00:00Z"}
    })).unwrap();
    let mut decision = Task::new("cas-decision".into(), "Confirm scope".into());
    decision.notes = "[2026-12-22 14:00] 🚫 BLOCKER waiting for approval".into();
    store.add(&decision).unwrap();
    link("cas-held", "cas-delivery-3", DependencyType::Blocks);
    let mut parent = Task::new("cas-paused".into(), "Paused".into());
    parent.task_type = TaskType::Epic;
    parent.labels.push("backlog".into());
    store.add(&parent).unwrap();
    link("cas-delivery-7", &parent.id, DependencyType::ParentChild);
    cas_store::ExternalTaskDependencyStore::open(&cas).unwrap().upsert(&cas_store::ExternalTaskDependencyProjection {
        origin_task_id: "cas-delivery-6".into(), proposal_id: "proposal".into(),
        target_project_canonical_id: "elsewhere".into(), target_task_id: "cas-external".into(),
        proposal_state: "accepted".into(), target_task_status: Some("open".into()),
        resolution_state: "unresolved".into(), resolved_at: None,
    }).unwrap();
    let ids = [
        "cas-delivery-3", "cas-delivery-4", "cas-delivery-5", "cas-delivery-6", "cas-delivery-7",
        "cas-store-a", "cas-store-b", "cas-needs", "cas-held", "cas-decision", "cas-audit", "cas-reasoned",
    ];
    let full = plan(8, &ids);
    assert_eq!(full.start.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["cas-store-a", "cas-delivery-4", "cas-delivery-5", "cas-needs", "cas-store-b"]);
    assert!(full.start[3].1.contains("completion needs cas-delivery-3"));
    assert!(full.start[4].1.contains("both name verification_store.rs"));
    let reasons: BTreeMap<_, _> = full.waits.iter().map(|(id, on, _)| (id.as_str(), on.as_str())).collect();
    assert_eq!(reasons, BTreeMap::from([
        ("cas-delivery-3", "assignment"), ("cas-delivery-6", "cas-external"),
        ("cas-delivery-7", "cas-paused"), ("cas-held", "hold"), ("cas-decision", "decision"),
        ("cas-audit", "cas-delivery-3"), ("cas-reasoned", "cas-delivery-3"),
    ]));
    assert!(full.waits.iter().any(|(id, _, why)| id == "cas-held" && why == "freeze rollout"));
    for slots in [0, 4] {
        let limited = plan(slots, &ids);
        assert_eq!(limited.start, full.start[..slots]);
        assert_eq!(limited.waits.len(), ids.len() - slots);
        assert_eq!(limited.waits.iter().filter(|(_, on, _)| on == "capacity").count(), 5 - slots);
    }
    // 2027-01-02: an approval on the epic said one child waited for a worker
    // slot, and every other child was refused. Only a real pause parks the epic.
    for (note, starts) in [
        ("Approved for immediate delivery. Child cas-6fc9dea2 held at worker cap. Assign on next available slot.", true),
        ("Operator: pause this epic. Child cas-6fc9dea2 held at worker cap.", false),
        ("Child cas-6fc9dea2 held at worker cap. Assign on next available slot.", false),
        ("Operator: pause lifted.", true),
        ("Operator holds this epic while child cas-6fc9dea2 is held at worker cap.", false),
        ("Hold lifted.", true),
    ] {
        store.append_note(&epic.id, &format!("[2027-01-02 12:54] ✅ DECISION {note}")).unwrap();
        let advice = plan(1, &["cas-delivery-4"]);
        assert_eq!(advice.start.len() == 1, starts, "{note}: {:?}", advice.waits);
        assert!(starts || advice.waits[0].1 == epic.id, "{note}: {:?}", advice.waits);
    }
    let now = chrono::Utc::now();
    cas_store::insert_epic_split(&cas, &cas_store::EpicSplit {
        id: "split-1".into(), epic_id: epic.id, local_agent_id: "local".into(), peer_agent_id: "peer".into(),
        peer_name: "lead".into(), peer_machine: "beta".into(), direction: cas_store::SplitDirection::Outgoing,
        mine: vec!["cas-delivery-5".into()], theirs: vec!["cas-delivery-4".into()],
        state: cas_store::SplitState::Accepted, reason: None, message_id: None,
        expires_at: now + chrono::Duration::minutes(30), created_at: now, decided_at: Some(now),
        decided_by: None, cleanup_pending: false, expiry_notice_pending: false,
    }).unwrap();
    let split = plan(1, &["cas-delivery-4", "cas-delivery-5"]);
    assert_eq!(split.start[0].0, "cas-delivery-5");
    assert_eq!(split.waits[0].0, "cas-delivery-4");
    assert!(split.waits[0].2.contains("lead@beta"));
    crate::store::open_spawn_queue_store(&cas).unwrap().enqueue_spawn_with_task_queue(
        1, &[], true, None, Some("fixture"), Some("cas-store-a"), None, None, &["cas-store-b".into()],
    ).unwrap();
    let replay = plan(8, &["cas-store-a", "cas-store-b"]);
    assert!(replay.start.is_empty());
    assert_eq!(replay.waits.iter().filter(|(_, on, _)| on == "assignment").count(), 2);

    for invalid in [vec![], vec![" ".into()], vec!["cas-audit".into(), "cas-audit".into()],
        vec!["cas-needs".into(), "cas-missing".into()]] {
        assert!(staffing_plan(&cas, &invalid).is_err());
    }
    let path = cas.join(cas_store::project_hold::STATE_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, r#"{"active":{"operator":"fixture","reason":"freeze","set_at":"2026-12-22T14:00:00Z"},"history":[]}"#).unwrap();
    let stopped = staffing_plan(&cas, &["cas-needs".into()]).unwrap();
    assert!(stopped.start.is_empty());
    assert!(stopped.waits[0].2.contains("freeze"));
}
