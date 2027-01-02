//! Queued detached runs sharing one real Cargo build.

use super::*;
use crate::store::{open_agent_store, open_prompt_queue_store, open_task_store};

const NAME: &str = "workflow_app_tests::factory_worker_check::batch::queued_runs_share_one_build_and_isolate_failures_cas_947bb796";

/// The detached session's `cas factory worker-check --completion-id <id> -- <args>`.
fn child() {
    let root = PathBuf::from(std::env::var("CAS_947B_ROOT").unwrap());
    if std::env::var("CAS_947B_CHILD").as_deref() == Ok("reclaim") {
        return reclaim(&root, &std::env::var("CAS_947B_NAME").unwrap());
    }
    // The stand-in keeps argv in a file: runs share a build only when the
    // environment their tests inherit is the same.
    let argv = std::env::var("CAS_947B_ARGV").unwrap_or_else(|_| std::fs::read_to_string(root.join(format!("argv.{}", std::process::id()))).unwrap());
    let argv: Vec<String> = argv.lines().map(str::to_owned).collect();
    let (options, args) = argv.split_at(argv.iter().position(|arg| arg == "--").unwrap());
    let args = &args[1..];
    let option = |name: &str| options.iter().position(|arg| arg == name).map(|at| options[at + 1].clone());
    let isolated = option("--isolated-test-env").map(PathBuf::from);
    let test_env: Vec<String> = option("--test-env").into_iter().collect();
    if std::env::var("CAS_947B_CHILD").as_deref() == Ok("launch") {
        execute_detached_with(&root.join("cas-stand-in"), &root, args, isolated.as_deref(), &test_env).unwrap();
        return;
    }
    let id = &argv[argv.iter().position(|arg| arg == "--completion-id").unwrap() + 1];
    let cwd = std::env::current_dir().unwrap();
    let result = crate::factory_worker_runs::monitor(&root, id, ||
        execute_at_with_scope_and_environment(&root, args, &cwd, &root.join("counting-cargo"), None, isolated.as_deref(), &test_env));
    if let Err(error) = &result { println!("{error:#}"); }
    std::process::exit(i32::from(result.is_err()));
}

/// End a worker's claim and start another on the same task.
fn reclaim(root: &Path, name: &str) {
    let agents = open_agent_store(root).unwrap();
    assert!(agents.release_lease_for_task(&format!("cas-{name}"), "reclaimed").unwrap());
    agents.try_claim(&format!("cas-{name}"), &format!("{name}-id"), 3600, Some("claimed again")).unwrap();
}

struct Factory { root: PathBuf, project: PathBuf }

impl Factory {
    fn worker(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let repo = self.root.join("worktrees").join(name);
        git(&self.project, &["worktree", "add", "-q", "-b", &format!("factory/{name}"), repo.to_str().unwrap(), "main"]).unwrap();
        for (path, body) in files {
            std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(path), body).unwrap();
        }
        fixture_commit_as(&repo, name);
        let agents = open_agent_store(&self.root).unwrap();
        let mut worker = cas_types::Agent::new_with_role(format!("{name}-id"), name.into(), cas_types::AgentRole::Worker);
        worker.factory_session = Some("batch-session".into());
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        worker.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.register(&worker).unwrap();
        let mut task = cas_types::Task::new(format!("cas-{name}"), "queued capped run".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some(name.into());
        open_task_store(&self.root).unwrap().add(&task).unwrap();
        agents.try_claim(&task.id, &worker.id, 3600, Some("working")).unwrap();
        repo.canonicalize().unwrap()
    }

    fn log(&self, name: &str) -> String { std::fs::read_to_string(self.root.join(format!("{name}.log"))).unwrap_or_default() }

    /// Queue every run behind one held slot, free it, and wait for them all.
    fn queue(&self, runs: &[(&str, &str)], before_release: impl FnOnce()) -> Vec<String> {
        let held = acquire_slot(&self.root.join("worker-check-slots"), 1).unwrap();
        let _ = std::fs::remove_file(self.root.join("builds"));
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "{what}: {:#?}",
                    runs.iter().map(|(name, _)| (name, self.log(name))).collect::<Vec<_>>());
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        };
        for (name, filter) in runs {
            let output = File::create(self.root.join(format!("{name}.log"))).unwrap();
            let option = match *name {
                "reclaim_env" => "--test-env\n-CI\n".to_owned(),
                "reclaim_isolated" => format!("--isolated-test-env\n{}\n", self.root.display()),
                _ => String::new(),
            };
            let argv = option + &["--", "nextest", "run", "-p", "fixture", "--lib", "-E", filter].join("\n");
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .current_dir(self.root.join("worktrees").join(name))
                .env("CAS_947B_CHILD", "launch").env("CAS_947B_ROOT", &self.root).env("CAS_947B_ARGV", argv)
                .envs((*name == "gated").then_some(("CAS_947B_GATE", "1")))
                .stdout(output.try_clone().unwrap()).stderr(output).status().unwrap();
            assert!(status.success(), "{}", self.log(name));
            wait("run queues", &|| crate::factory_capacity_wait::view(&self.root, &format!("{name}-id"), chrono::Utc::now()).unwrap().is_some());
        }
        before_release();
        drop(held);
        wait("runs finish", &|| runs.iter().all(|(name, _)| self.exit(name).is_some()));
        std::fs::read_to_string(self.root.join("builds")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn exit(&self, name: &str) -> Option<i32> {
        crate::factory_worker_runs::snapshot(&self.root, name, None, chrono::Utc::now()).unwrap().completion?.exit_code
    }

    fn wakes(&self, name: &str) -> Vec<String> {
        open_prompt_queue_store(&self.root).unwrap().peek_for_targets(&[name], Some("batch-session"), 10).unwrap()
            .into_iter().map(|row| row.prompt).collect()
    }
}

#[cfg(unix)]
#[test]
fn queued_runs_share_one_build_and_isolate_failures_cas_947bb796() {
    if std::env::var_os("CAS_947B_CHILD").is_some() { return child(); }
    let _ambient_profile = crate::test_env_guard::AmbientEnvRestore::set("NEXTEST_PROFILE", "queue");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("NEXTEST_PROFILE", "default");
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().canonicalize().unwrap().join("project");
    let root = project.join(".cas");
    fixture_commit(&project);
    std::fs::create_dir_all(project.join("src")).unwrap();
    for (path, body) in [
        (".gitignore", "target/\n.cas/\n"),
        ("Cargo.toml", "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n[workspace]\nmembers=['extra']\n"),
        ("extra/Cargo.toml", "[package]\nname='extra'\nversion='0.1.0'\nedition='2024'\n"), ("extra/src/lib.rs", ""),
        ("Cargo.lock", "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"extra\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n"),
        ("src/lib.rs", "pub fn limit() -> u32 { 1 }\n#[cfg(test)] mod a;\n#[cfg(test)] mod b;\n#[cfg(test)] mod c;\n#[cfg(test)] mod d;\n"),
        ("src/a.rs", "#[test] fn old() {}\n"), ("src/b.rs", "#[test] fn old() {}\n"),
        ("src/c.rs", "#[test] fn old() {}\n"), ("src/d.rs", "#[test] fn old() {}\n"),
    ] {
        std::fs::create_dir_all(project.join(path).parent().unwrap()).unwrap();
        std::fs::write(project.join(path), body).unwrap();
    }
    fixture_commit_as(&project, "base");
    git(&project, &["branch", "-M", "main"]).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\nepic_base_branch='main'\n[project]\ncanonical_id='batch-fixture'\n").unwrap();
    open_agent_store(&root).unwrap().init().unwrap();
    open_task_store(&root).unwrap().init().unwrap();
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|dir| dir.join("cargo")).find(|path| executable(path)).unwrap();
    // A run named `reclaim_*` loses its claim while it builds alone.
    fake_cargo(&root.join("counting-cargo"), &format!(r#"args="$*"
echo "$args" >> '{root}/builds'
case "$args" in *"-E test(reclaim_"*)
  name="${{args#*-E test(}}"
  CAS_947B_CHILD=reclaim CAS_947B_ROOT='{root}' CAS_947B_NAME="${{name%%)*}}" '{exe}' --exact {NAME} --test-threads=1 >/dev/null || exit 97;;
esac
exec '{real}' "$@""#, root = root.display(), exe = std::env::current_exe().unwrap().display(), real = real.display()));
    fake_cargo(&root.join("cas-stand-in"), &format!(
        "printf '%s\\n' \"$@\" > '{}'/argv.$$; unset CAS_947B_ARGV; CAS_947B_CHILD=produce exec '{}' --exact {NAME} --nocapture --test-threads=1",
        root.display(), std::env::current_exe().unwrap().display()));
    let factory = Factory { root: root.clone(), project };
    let receipt = |repo: &Path, filter: &str| -> TestReceipt {
        let args = ["nextest", "run", "-p", "fixture", "--lib", "-E", filter].map(str::to_owned);
        let path = test_receipt_path(&root, repo, &fixture_head(repo), &targeted_test(&args).unwrap());
        serde_json::from_slice::<CheckReceipt>(&std::fs::read(path).unwrap()).unwrap().test.unwrap()
    };

    // Three compatible changes, one whose filter matches nothing, one that conflicts, one whose test
    // configuration differs, one whose inherited environment does and one
    // that moved after it queued.
    let one = factory.worker("one", &[("src/a.rs", "#[test] fn shared_one() {}\n#[test] fn extra() {}\n")]);
    let two = factory.worker("two", &[("src/b.rs", "#[test] fn shared_two() {}\n")]);
    let three = factory.worker("three", &[("src/c.rs", "#[test] fn third() {}\n")]);
    let unmatched = factory.worker("unmatched", &[("src/d.rs", "#[test] fn present() {}\n")]);
    let conflict = factory.worker("conflict", &[("src/a.rs", "#[test] fn clashing() {}\n")]);
    let config = factory.worker("config", &[(".config/nextest.toml", "[profile.default]\nretries = 1\n"), ("src/d.rs", "#[test] fn configured() {}\n")]);
    let gated = factory.worker("gated", &[("src/d.rs", "#[test] fn gated() { assert!(std::env::var_os(\"CAS_947B_GATE\").is_some()); }\n")]);
    let moved = factory.worker("moved", &[("src/d.rs", "#[test] fn moved() {}\n")]);
    let builds = factory.queue(&[("one", "test(a::)"), ("two", "test(shared_two)"), ("three", "test(=c::third)"), ("unmatched", "test(absent)"),
        ("conflict", "test(clashing)"), ("config", "test(configured)"), ("gated", "test(gated)"), ("moved", "test(moved)")], || {
            std::fs::write(moved.join("src/d.rs"), "#[test] fn moved() { let _later = 1; }\n").unwrap();
            fixture_commit_as(&moved, "moved after queueing");
        });
    assert_eq!(builds.len(), 5, "one build for four changes, then one each for the unmatched filter and the three that cannot share: {builds:#?}\n{}", factory.log("one"));
    assert!(builds[0].contains("(test(a::)) | (test(shared_two)) | (test(=c::third)) | (test(absent))"), "{}", builds[0]);
    let candidate = receipt(&one, "test(a::)").batch.unwrap().candidate.unwrap();
    assert_eq!(candidate.members.iter().map(|member| (member.task.as_str(), member.head.clone())).collect::<Vec<_>>(),
        [("cas-one", fixture_head(&one)), ("cas-two", fixture_head(&two)), ("cas-three", fixture_head(&three)), ("cas-unmatched", fixture_head(&unmatched))]);
    assert_eq!(candidate.base, git(&factory.project, &["rev-parse", "main"]).unwrap());
    for (name, repo, filter, count) in [("one", &one, "test(a::)", 2), ("two", &two, "test(shared_two)", 1), ("three", &three, "test(=c::third)", 1)] {
        let head = fixture_head(repo);
        let proof = receipt(repo, filter);
        assert_eq!((proof.count, proof.batch.unwrap().candidate.unwrap().commit), (count, candidate.commit.clone()), "{name}");
        let told = format!("test: PASS in batch candidate {} (not an isolated pass of tip {head})", candidate.commit);
        let wakes = factory.wakes(name);
        assert!(wakes.len() == 1 && wakes[0].contains(&told), "{name}: {wakes:#?}");
        let passing = PassingTests::new(&root, repo, &head);
        assert!(passing.receipts()[0].starts_with(&told), "{:?}", passing.receipts());
        let mut synced = passing.portable();
        let elsewhere = temp.path().join("elsewhere");
        assert!(PassingTests::new(&elsewhere, repo, &head).with_synced(&synced).receipts()[0].starts_with(&told));
        assert!(PassingTests::new(&root, repo, &head).with_target("main").receipts()[0].starts_with(&told));
        assert!(PassingTests::new(&root, repo, &head).with_target("release").receipts().is_empty(), "the candidate was merged for main");
        assert!(PassingTests::new(&elsewhere, repo, &head).with_target("release").with_synced(&synced).receipts().is_empty());
        synced[0].batch = None;
        assert!(PassingTests::new(&elsewhere, repo, &head).with_synced(&synced).receipts().is_empty(), "a copy without its candidate proves nothing");
    }
    for (repo, filter) in [(&conflict, "test(clashing)"), (&config, "test(configured)"), (&gated, "test(gated)")] {
        assert!(receipt(repo, filter).batch.is_none(), "{filter} ran alone at its own tip");
    }
    assert_eq!(factory.exit("moved"), Some(1));
    assert_eq!(factory.exit("unmatched"), Some(1), "others passing proves nothing for a filter that ran no test");
    assert!(PassingTests::new(&root, &unmatched, &fixture_head(&unmatched)).receipts().is_empty());

    // A rerun withdraws one of two changed tests; the other keeps its batch.
    let head = fixture_head(&one);
    let proven = receipt(&one, "test(a::)").stability.unwrap().tests;
    assert_eq!(proven.len(), 2);
    crate::factory_worker_check::stability::invalidate(&root, &one, &head, &proven[..1]).unwrap();
    let kept = PassingTests::new(&root, &one, &head).receipts();
    assert!(kept.len() == 1 && kept[0].starts_with(&format!("test: PASS in batch candidate {}", candidate.commit)), "{kept:#?}");

    // `keeps` passes alone, but `drops` unlinks the module its test is in.
    let keeps = factory.worker("keeps", &[("src/a.rs", "#[test] fn kept() {}\n")]);
    let drops = factory.worker("drops", &[("src/lib.rs", "pub fn limit() -> u32 { 1 }\n#[cfg(test)] mod b;\n#[cfg(test)] mod c;\n#[cfg(test)] mod d;\n"),
        ("src/b.rs", "#[test] fn dropping() {}\n")]);
    let builds = factory.queue(&[("keeps", "test(kept)"), ("drops", "test(dropping)")], || {});
    assert_eq!(builds.len(), 2, "one shared build, then the run it did not prove: {builds:#?}\n{}", factory.log("keeps"));
    assert!(receipt(&drops, "test(dropping)").batch.unwrap().candidate.is_some());
    let alone = receipt(&keeps, "test(kept)").batch.unwrap();
    assert!(alone.candidate.is_none() && alone.failed[0].status.contains("cas-keeps was not proven"), "{alone:?}");

    // `raises` and `expects` pass alone and fail together; `broken` fails by
    // itself; `calm` is unrelated.
    let raises = factory.worker("raises", &[("src/lib.rs", "pub fn limit() -> u32 { 2 }\n#[cfg(test)] mod a;\n#[cfg(test)] mod b;\n#[cfg(test)] mod c;\n#[cfg(test)] mod d;\n"),
        ("src/a.rs", "#[test] fn raised() { assert_eq!(crate::limit(), 2); }\n")]);
    let calm = factory.worker("calm", &[("src/b.rs", "#[test] fn calm() {}\n")]);
    let expects = factory.worker("expects", &[("src/c.rs", "#[test] fn expected() { assert_eq!(crate::limit(), 1); }\n")]);
    let broken = factory.worker("broken", &[("src/d.rs", "#[test] fn broken() { panic!(\"own failure\"); }\n")]);
    let builds = factory.queue(&[("raises", "test(raised)"), ("calm", "test(calm)"), ("expects", "test(expected)"), ("broken", "test(broken)")], || {});
    assert_eq!(builds.len(), 5, "4 together, 2 and 2, then the failing pair alone: {builds:#?}");
    for (name, code) in [("raises", 0), ("calm", 0), ("expects", 0), ("broken", 1)] {
        assert_eq!(factory.exit(name), Some(code), "{name}: {}", factory.log(name));
        assert_eq!(factory.wakes(name).len(), 1, "{name} wakes once");
    }
    let pair = receipt(&raises, "test(raised)").batch.unwrap();
    assert_eq!(pair.candidate.as_ref().unwrap().members.len(), 2);
    assert_eq!(receipt(&calm, "test(calm)").batch.unwrap().candidate, pair.candidate);
    let alone = receipt(&expects, "test(expected)").batch.unwrap();
    assert!(alone.candidate.is_none(), "{alone:?}");
    assert!(alone.failed[0].members.iter().any(|member| member.task == "cas-raises"), "the failed combination stays on record");
    let together = &alone.failed[0];
    assert_eq!((together.failures.clone(), together.base.clone()),
        (vec!["fixture c::expected".to_owned(), "fixture d::broken".to_owned()], candidate.base.clone()));
    assert!(together.ran[0].selection.display_selection().contains("test(raised)"), "{:?}", together.ran);
    assert!(factory.wakes("expects")[0].contains(&format!("split from failed batch {}", alone.failed[0].commit)));
    assert!(PassingTests::new(&root, &broken, &fixture_head(&broken)).receipts().is_empty());
    assert!(factory.log("broken").contains("own failure"), "the failure is reported from its own build");

    // When the log points at one change, in any position, it builds apart and
    // the other two share the third build: a failing test, a compile error,
    // and a test that fails only beside `lifts`, which then passes alone.
    for (names, suspect, code, failing) in [
        (["left", "breaks", "right"], 1, 1, vec!["fixture b::own"]),
        (["unbuildable", "near", "far"], 0, 1, vec![]),
        (["lifts", "quiet", "relies"], 2, 0, vec!["fixture c::own"]),
    ] {
        let repos = names.iter().zip(["a", "b", "c"]).map(|(name, module)| {
            let body = match *name {
                "breaks" => "#[test] fn own() { panic!(\"own failure\"); }\n",
                "unbuildable" => "#[test] fn own() { let _: u32 = \"x\"; }\n",
                "relies" => "#[test] fn own() { assert_eq!(crate::limit(), 1); }\n",
                _ => "#[test] fn own() {}\n",
            };
            let path = format!("src/{module}.rs");
            let mut files = vec![(path.as_str(), body)];
            if *name == "lifts" {
                files.push(("src/lib.rs", "pub fn limit() -> u32 { 2 }\n#[cfg(test)] mod a;\n#[cfg(test)] mod b;\n#[cfg(test)] mod c;\n#[cfg(test)] mod d;\n"));
            }
            (factory.worker(name, &files), format!("test({module}::own)"))
        }).collect::<Vec<_>>();
        let runs = names.iter().zip(&repos).map(|(name, (_, filter))| (*name, filter.as_str())).collect::<Vec<_>>();
        let builds = factory.queue(&runs, || {});
        assert_eq!(builds.len(), 3, "all together, the suspect, and the other two: {builds:#?}\n{}", factory.log(names[0]));
        for (index, name) in names.iter().enumerate() {
            let expected = if index == suspect { code } else { 0 };
            assert_eq!((factory.exit(name), factory.wakes(name).len()), (Some(expected), 1), "{name}: {}", factory.log(name));
            let (repo, filter) = &repos[index];
            if expected == 1 {
                assert!(PassingTests::new(&root, repo, &fixture_head(repo)).receipts().is_empty());
                continue;
            }
            let evidence = receipt(repo, filter).batch.unwrap();
            assert_eq!(evidence.candidate.map(|candidate| candidate.members.len()), (index != suspect).then_some(2), "{name}");
            assert_eq!((evidence.failed.len(), evidence.failed[0].members.len()), (1, 3), "{name} keeps the failed combination");
            assert_eq!(evidence.failed[0].failures, failing, "{name}");
        }
    }

    // A group stops at its first failure, so the crate after it never ran.
    let grouped = factory.worker("grouped", &[("cas-cli/Cargo.toml", ""), ("scripts/run-verified-tests.sh", ""),
        ("src/a.rs", "#[test] fn grouped() { assert_eq!(crate::limit(), 1); }\n"), ("extra/src/lib.rs", "#[test] fn later() {}\n")]);
    factory.worker("doubles", &[("src/lib.rs", "pub fn limit() -> u32 { 2 }\n#[cfg(test)] mod a;\n#[cfg(test)] mod b;\n#[cfg(test)] mod c;\n#[cfg(test)] mod d;\n"),
        ("src/b.rs", "#[test] fn doubled() {}\n")]);
    let builds = factory.queue(&[("grouped", "test(grouped)\n--and\nnextest\nrun\n-p\nextra\n--lib\n-E\ntest(later)"), ("doubles", "test(doubled)")], || {});
    assert_eq!(builds.len(), 4, "one failed selection, then two and one alone: {builds:#?}\n{}", factory.log("grouped"));
    let failed = &receipt(&grouped, "test(grouped)").batch.unwrap().failed[0];
    assert_eq!((failed.ran.len(), failed.not_run.len()), (1, 1), "{failed:?}");
    let reviewed = PassingTests::new(&root, &grouped, &fixture_head(&grouped)).with_target("main").receipts();
    assert!(reviewed.len() == 2 && reviewed.iter().all(|line| line.contains(" ran=\"fixture --lib")
        && line.contains(" not_run=\"extra --lib test(later)\"") && !line.contains(" ran=\"extra")), "{reviewed:#?}");

    // A claim replaced during a run's own build, after a split or from the
    // start, publishes nothing, even when its own test environment keeps it
    // from sharing a build. One replaced while queued claims no peer.
    for (name, file) in [("reclaim_split", "src/a.rs"), ("reclaim_solo", "src/a.rs"), ("reclaim_env", "src/a.rs"),
        ("reclaim_isolated", "src/a.rs"), ("lapsed", "src/a.rs"), ("waits", "src/b.rs")] {
        factory.worker(name, &[(file, &format!("#[test] fn {name}() {{}}\n"))]);
    }
    factory.worker("fails", &[("src/b.rs", "#[test] fn fails() { panic!() }\n")]);
    let checkout = |name: &str| root.join("worktrees").join(name).canonicalize().unwrap();
    let refused = |name: &str| {
        assert_eq!(factory.exit(name), Some(1), "{}", factory.log(name));
        assert!(factory.log(name).contains("lease or integration target changed"), "{}", factory.log(name));
        assert!(PassingTests::new(&root, &checkout(name), &fixture_head(&checkout(name))).receipts().is_empty(), "{name}");
        assert_eq!(factory.wakes(name).len(), 1, "{name} wakes once");
    };
    assert_eq!(factory.queue(&[("reclaim_split", "test(reclaim_split)"), ("fails", "test(fails)")], || {}).len(), 3);
    assert!(factory.log("reclaim_split").contains("splitting 2 changes"));
    refused("reclaim_split");
    assert_eq!(factory.queue(&[("reclaim_solo", "test(reclaim_solo)")], || {}).len(), 1);
    refused("reclaim_solo");
    assert_eq!(factory.queue(&[("reclaim_env", "test(reclaim_env)"), ("reclaim_isolated", "test(reclaim_isolated)")], || {}).len(), 2);
    refused("reclaim_env");
    refused("reclaim_isolated");
    assert_eq!(factory.queue(&[("lapsed", "test(lapsed)"), ("waits", "test(waits)")], || reclaim(&root, "lapsed")).len(), 1);
    refused("lapsed");
    assert!(receipt(&checkout("waits"), "test(waits)").batch.is_none());

    // Each child records `main`; its epic's live lane decides unless pinned.
    let target = cas_types::WorkTarget { repo_selector: "project:batch-fixture".into(), target_branch: "main".into() };
    let tasks = open_task_store(&root).unwrap();
    for lane in ["lane-a", "lane-b"] {
        git(&factory.project, &["branch", lane, "main"]).unwrap();
        let mut epic = cas_types::Task::new(format!("cas-{lane}"), lane.into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some(lane.into());
        epic.deliverables.work_target = Some(target.clone());
        tasks.add(&epic).unwrap();
    }
    for (name, file, lane) in [("first", "src/a.rs", "lane-a"), ("second", "src/b.rs", "lane-a"), ("other", "src/c.rs", "lane-b"), ("pinned", "src/d.rs", "lane-b")] {
        factory.worker(name, &[(file, &format!("#[test] fn {name}() {{}}\n"))]);
        let mut task = tasks.get(&format!("cas-{name}")).unwrap();
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.work_target_pinned = name == "pinned";
        tasks.update(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id, format!("cas-{lane}"), cas_types::DependencyType::ParentChild)).unwrap();
    }
    let builds = factory.queue(&[("first", "test(first)"), ("second", "test(second)"), ("other", "test(other)"), ("pinned", "test(pinned)")], || {});
    assert_eq!(builds.len(), 3, "one build per landing target: {builds:#?}");
    let lane = receipt(&checkout("first"), "test(first)").batch.unwrap().candidate.unwrap();
    assert_eq!((lane.target.as_str(), lane.members.len()), ("lane-a", 2));
    assert_eq!(receipt(&checkout("second"), "test(second)").batch.unwrap().candidate.unwrap(), lane);
    for name in ["other", "pinned"] {
        assert!(receipt(&checkout(name), &format!("test({name})")).batch.is_none(), "{name}");
    }

    // No log a batch left records an isolated pass: not the builder's own
    // output, a member's share or the candidate's full log.
    open_agent_store(&root).unwrap().register(&cas_types::Agent::new_with_role(
        "supervisor-id".into(), "supervisor".into(), cas_types::AgentRole::Supervisor)).unwrap();
    let first = checkout("first");
    env.set("CAS_SESSION_ID", "supervisor-id");
    assert_eq!(factory.log("first").matches("Summary [").count(), 1);
    for log in [root.join("first.log"), receipt(&first, "test(first)").selected_log.unwrap(), lane.ran[0].log.clone().unwrap()] {
        let request = temp.path().join("request.json");
        std::fs::write(&request, serde_json::json!({"head": fixture_head(&first), "repo": first, "log_path": log, "exit_code": 0,
            "cargo_args": ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(first)"]}).to_string()).unwrap();
        let refusal = record_supervisor_test_from_cli(&root, "cas-first", &request).unwrap_err().to_string();
        assert!(refusal.contains("is from a batch candidate"), "{}: {refusal}", log.display());
        assert!(PassingTests::new(&root, &first, &fixture_head(&first)).receipts().iter()
            .all(|line| !line.starts_with("test: PASS") || line.starts_with("test: PASS in batch candidate")));
    }
}
