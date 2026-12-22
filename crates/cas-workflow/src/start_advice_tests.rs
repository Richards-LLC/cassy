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
    // Names a directory and a document, no code file, so its start link is
    // never passed over.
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

    let tasks = store.list(None).unwrap();
    let read = |focus, slots, whole| {
        advise(repo, &store, &tasks, focus, slots, &|_: &Task, _: Option<&Task>| false, whole).unwrap()
    };
    let advise = |focus, slots| read(focus, slots, true);
    let advice = advise(Some("cas-epic"), 6);

    // Each is offered past a start link, which `task start` still refuses.
    let linked = |delivery: u8| format!("cas-delivery-{delivery} (start link to cas-delivery-{} still set)", delivery - 1);
    assert_eq!(advice.names(), [linked(4), linked(5), linked(8)].join(", "));
    let waits = |advice: &Advice, task: &str| {
        let (_, on, why) = advice.waits.iter().find(|(waiting, _, _)| waiting == task).unwrap();
        format!("{on}: {why}")
    };
    // 9 and 8 name the same file, so they are never both offered. The map
    // writes it without `crates/`; it is the one tracked file ending so.
    assert_eq!(
        waits(&advice, "cas-delivery-9"),
        "cas-delivery-8: both name crates/cas-mcp-server/src/tools/core/task.rs"
    );
    assert_eq!(waits(&advice, "cas-delivery-7"), "cas-delivery-3: both name cas-cli/src/ui/message_delivery.rs");
    assert_eq!(waits(&advice, "cas-audit"), "cas-delivery-3: files unknown, so the start link stands");
    assert!(
        advice.sentence().starts_with(&format!(
            "Can start now, side by side (no common code file in their task text): {}, {}, {}. \
             cas-delivery-9 waits for cas-delivery-8: both name",
            linked(4),
            linked(5),
            linked(8)
        )),
        "{}",
        advice.sentence()
    );

    // The lists are not the real overlap. A file only the running branch
    // shows is named beside the task, which is still offered.
    // A name with no file to place it on is counted beside the task, and
    // the second task that writes the same name waits for the first.
    let unfocused = advise(None, 6);
    assert_eq!(
        unfocused.names(),
        "cas-other (cas-delivery-3's branch also changed hub.rs and 1 more), \
         cas-store-a (2 file names not placed; cas-delivery-3's branch also changed roster.rs), \
         cas-delivery-4 (start link to cas-delivery-3 still set)"
    );
    assert_eq!(
        waits(&unfocused, "cas-store-b"),
        "cas-store-a: both name crates/cas-store/src/verification_store.rs"
    );
    assert_eq!(advise(Some("cas-epic"), 2).names(), [linked(4), linked(5)].join(", "));
    // The turn state's read stops at its last offer: the same offer, and no
    // wait past it.
    let turn = read(Some("cas-epic"), 6, false);
    assert_eq!(turn.start, advice.start);
    assert!(turn.waits.len() < advice.waits.len(), "{:?}", turn.waits);
    assert_eq!(advise(Some("cas-epic"), 0), Advice::default());
}
