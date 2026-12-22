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
fn replay_of_2026_12_22_offers_deliveries_4_5_and_8_beside_3_and_says_why_9_waits() {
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
    // keeps nothing back, and neither does its start link with no reason.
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

    // The two things a task waits for: a result it needs, and a start link
    // that states its reason.
    store.add(&Task::new("cas-needs".into(), "Report on the split".into())).unwrap();
    link("cas-needs", "cas-delivery-3", DependencyType::Blocks);
    let mut reasoned = Task::new("cas-reasoned".into(), "Tidy after the split".into());
    reasoned.notes = link_reason_note("cas-delivery-3", "it deletes what delivery 3 still reads");
    store.add(&reasoned).unwrap();
    link("cas-reasoned", "cas-delivery-3", DependencyType::RequiresStart);

    let tasks = store.list(None).unwrap();
    let read = |focus, slots, whole, only: &[&str]| {
        let held = |task: &Task, _: Option<&Task>| !only.is_empty() && !only.contains(&task.id.as_str());
        advise(repo, &store, &tasks, focus, slots, &held, whole).unwrap()
    };
    let advise = |focus, slots| read(focus, slots, true, &[]);
    let advice = advise(Some("cas-epic"), 6);

    // The map writes paths without `crates/`; each is the one tracked file
    // ending so. 4, 5 and 8 share no code file with delivery 3 or each other.
    // Each stands behind a start link with no reason, which keeps none back.
    let clear = |delivery: u8| {
        format!(
            "cas-delivery-{delivery} (no common code file; start link to cas-delivery-{} still set)",
            delivery - 1
        )
    };
    assert_eq!(advice.names(), [clear(4), clear(5), clear(8)].join(", "));
    assert_eq!(
        advice.sentence(),
        format!(
            "Can start now, side by side: {}, {}, {}. cas-needs waits for cas-delivery-3: needs its result. \
             cas-reasoned waits for cas-delivery-3: the start link gives a reason.",
            clear(4),
            clear(5),
            clear(8)
        )
    );
    // Nothing else waits: not 9, which shares a file with 8, and not the
    // audit, whose files are unknown.
    assert_eq!(advice.waits.len(), 2, "{:?}", advice.waits);

    // A shared file orders the offer and blocks nothing: 9 comes after every
    // task that shares none, with the file named.
    assert_eq!(
        read(Some("cas-epic"), 6, true, &["cas-delivery-8", "cas-delivery-9", "cas-audit"]).names(),
        format!(
            "{}, cas-audit (files unknown; start link to cas-delivery-3 still set), \
             cas-delivery-9 (both name task.rs; second to land merges; start link to cas-delivery-8 still set)",
            clear(8)
        )
    );

    // The lists are not the real overlap. A file only the running branch
    // shows is named beside the task. A name with no file to place it on is
    // counted beside the task; the second task that writes it comes after
    // the tasks that share nothing, here past the last place.
    assert_eq!(
        advise(None, 6).names(),
        format!(
            "cas-other (no common code file; cas-delivery-3's branch also changed hub.rs and 1 more), \
             cas-store-a (no common code file; 2 file names not placed; \
             cas-delivery-3's branch also changed roster.rs), {}",
            clear(4)
        )
    );
    assert_eq!(
        read(None, 6, true, &["cas-store-a", "cas-store-b"]).start[1],
        (
            "cas-store-b".to_owned(),
            "both name verification_store.rs; second to land merges; 1 file name not placed".to_owned()
        )
    );
    assert_eq!(advise(Some("cas-epic"), 2).names(), [clear(4), clear(5)].join(", "));
    // The turn state's read stops at its last offer: the same offer, and no
    // wait past it.
    let turn = read(Some("cas-epic"), 6, false, &[]);
    assert_eq!(turn.start, advice.start);
    assert!(turn.waits.is_empty(), "{:?}", turn.waits);
    assert_eq!(advise(Some("cas-epic"), 0), Advice::default());
}
