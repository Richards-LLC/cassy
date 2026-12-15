//! Through the real path: an MCP `factory action=candidate_request` from a
//! registered worker holding a lease, then the daemon's runner. Only the
//! compile is substituted, by a stub at the `cas qa candidate build` boundary.

use std::path::Path;
use crate::bounded_process::Command;

use cas_mcp::types::CoordinationRequest;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ContentBlock;
use tempfile::TempDir;

use super::*;
use crate::mcp::{CasCore, CasService};
use crate::test_env_guard::TestEnvGuard;
use crate::types::{Agent, AgentRole, Task, TaskStatus};

const OWN_TASK: &str = "cas-own1";
const OTHER_TASK: &str = "cas-oth1";
const WORKER: &str = "robin";

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Fixture {
    _env: TestEnvGuard,
    temp: TempDir,
    project: std::path::PathBuf,
    checkout: std::path::PathBuf,
    cas_root: std::path::PathBuf,
    service: CasService,
    /// The commit at the worker's HEAD.
    head: String,
    /// The commit before it, also reachable.
    parent: String,
    /// origin's default branch, which the project's main checkout lacks.
    source_tip: String,
}

impl Fixture {
    fn new() -> Self {
        let env = TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let origin = temp.path().join("origin.git");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        git(
            temp.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["config", "user.name", "Fixture"]);
        git(
            &project,
            &["config", "user.email", "fixture@example.invalid"],
        );
        git(
            &project,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        std::fs::create_dir(project.join("scripts")).unwrap();
        std::fs::write(project.join("scripts/qa-candidate-build.py"), "# builder\n").unwrap();
        git(&project, &["add", "."]);
        git(&project, &["commit", "-qm", "builder"]);
        let stale = git(&project, &["rev-parse", "HEAD"]);
        git(
            &project,
            &["commit", "-q", "--allow-empty", "-m", "fixed builder"],
        );
        let source_tip = git(&project, &["rev-parse", "HEAD"]);
        git(&project, &["push", "-q", "origin", "main"]);
        git(&project, &["reset", "-q", "--hard", &stale]);

        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        let checkout = cas_root.join("worktrees").join(WORKER);
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "factory/robin",
                checkout.to_str().unwrap(),
            ],
        );
        git(
            &checkout,
            &["commit", "-q", "--allow-empty", "-m", "first proof"],
        );
        let parent = git(&checkout, &["rev-parse", "HEAD"]);
        git(
            &checkout,
            &["commit", "-q", "--allow-empty", "-m", "second proof"],
        );
        let head = git(&checkout, &["rev-parse", "HEAD"]);

        let agents = crate::store::open_agent_store(&cas_root).unwrap();
        let worker = Agent::new_with_role("robin-id".into(), WORKER.into(), AgentRole::Worker);
        agents.register(&worker).unwrap();
        agents
            .register(&Agent::new_with_role(
                "other-id".into(),
                "other".into(),
                AgentRole::Worker,
            ))
            .unwrap();
        let tasks = crate::store::open_task_store(&cas_root).unwrap();
        for (id, assignee, holder) in [
            (OWN_TASK, WORKER, "robin-id"),
            (OTHER_TASK, "other", "other-id"),
        ] {
            let mut task = Task::new(id.into(), "fixture".into());
            task.status = TaskStatus::InProgress;
            task.assignee = Some(assignee.into());
            tasks.add(&task).unwrap();
            agents.try_claim(id, holder, 600, None).unwrap();
        }
        let core = CasCore::with_daemon(cas_root.clone(), None, None);
        core.set_agent_id_for_testing("robin-id".to_string());
        mark_runner_live(&cas_root).unwrap();
        Self {
            _env: env,
            project,
            checkout,
            service: CasService::new(core, None),
            cas_root,
            head,
            parent,
            source_tip,
            temp,
        }
    }

    async fn request(&self, task: &str, revision: &str) -> String {
        let request: CoordinationRequest = serde_json::from_value(serde_json::json!({
            "action": "candidate_request", "task_id": task, "revision": revision,
        }))
        .unwrap();
        match self.service.factory(Parameters(request)).await {
            Ok(result) => result
                .content
                .iter()
                .filter_map(|content| match content {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                })
                .collect(),
            Err(error) => format!("MCP_ERROR: {error}"),
        }
    }

    /// A stand-in for `cas qa candidate build`: records how it was invoked,
    /// then runs `body`, where `$7` is the revision.
    fn runner(&self, body: &str) -> Runner {
        let program = self.temp.path().join("cas-stub");
        let calls = self.temp.path().join("calls");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$* | $(pwd) | $(git rev-parse HEAD) | $CAS_AGENT_ROLE | $CAS_ROOT\" >> '{}'\n{body}\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        Runner {
            cas_root: self.cas_root.clone(),
            program,
            shutdown: Arc::new(AtomicBool::new(false)),
            admit: |root| {
                let slot = open_lock(&root.join("test-slot")).map_err(|error| error.to_string())?;
                slot.try_lock_exclusive()
                    .map_err(|error| error.to_string())?;
                Ok(slot)
            },
            build_elapsed: |started| started.elapsed(),
            heartbeat_interval: HEARTBEAT_INTERVAL,
            git_program: PathBuf::from("git"),
            // The compile boundary is a fixture process. Real namespace
            // isolation is exercised explicitly by the sandbox regression.
            build_command: |program| Ok(Command::new(program)),
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.temp.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn messages(&self) -> Vec<(String, String)> {
        crate::store::open_prompt_queue_store(&self.cas_root)
            .unwrap()
            .peek_all(100)
            .unwrap()
            .into_iter()
            .map(|prompt| (prompt.target, prompt.prompt))
            .collect()
    }
}

macro_rules! fixture_sha256 {
    () => {
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    };
}

const BUILT: &str = concat!(
    r#"echo "{\"candidate_dir\":\"/art/$7\",\"receipt_file\":\"/art/$7/RECEIPT.json\",\"revision\":\"$7\",\"version\":\"cas 9.9.9 ($(echo $7 | cut -c1-7) 2026-12-08)\",\"sha256\":\""#,
    fixture_sha256!(),
    r#"\"}""#
);

fn sandbox_available() -> bool {
    let probe = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "true"])
            .output()
    } else {
        Command::new("bwrap")
            .args([
                "--dev-bind",
                "/",
                "/",
                "--unshare-user",
                "--unshare-pid",
                "--proc",
                "/proc",
                "--",
                "true",
            ])
            .output()
    };
    match probe {
        Ok(output) if output.status.success() => true,
        outcome => {
            let reason = match outcome {
                Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                Err(error) => error.to_string(),
            };
            eprintln!(
                "SKIP candidate sandbox/detached-session coverage: sandbox unavailable ({reason}); run on the supervisor host"
            );
            false
        }
    }
}

#[tokio::test]
async fn worker_request_builds_in_the_daemon_and_tells_only_the_worker() {
    let sandbox = sandbox_available();
    for sandboxed in [false, true] {
        if sandboxed && !sandbox {
            continue;
        }
        let mut fixture = Fixture::new();
        fixture._env.set("CAS_AGENT_ROLE", "supervisor");
        fixture._env.set("NEON_API_KEY", "fixture-secret");
        let store = fixture.temp.path().join("operator-store");
        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join("auth.json"), "fixture credential").unwrap();
        fixture._env.set("VERCEL_CONFIG_DIR", &store);
        let reply = fixture.request(OWN_TASK, &fixture.head).await;

        assert!(fixture.calls().is_empty(), "the request path never builds");

        let mask_assertion = if sandboxed {
            format!("test ! -s '{}/auth.json' || exit 42\n", store.display())
        } else {
            String::new()
        };
        let mut runner = fixture.runner(&format!(
            "test -z \"$NEON_API_KEY\" || exit 41\n{mask_assertion}{BUILT}"
        ));
        if sandboxed {
            runner.build_command = sandboxed_builder_command;
        }
        assert!(runner.run_next().unwrap());

        let calls = fixture.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let builder = fixture.cas_root.join(BUILDER_CHECKOUT);
        let expected = format!(
            "qa candidate build --task {OWN_TASK} --rev {} --json | {} | {} |  | {}",
            fixture.head,
            builder.canonicalize().unwrap().display(),
            fixture.source_tip,
            fixture.cas_root.display(),
        );
        assert_eq!(calls[0], expected, "fixed builder, no supervisor authority");

        let messages = fixture.messages();
        assert_eq!(messages.len(), 1, "no supervisor turn: {messages:?}");
        assert_eq!(messages[0].0, WORKER);
        for part in [
            format!("/art/{}/cas", fixture.head),
            format!("cas 9.9.9 ({} 2026-12-08)", &fixture.head[..7]),
            fixture.head.clone(),
            fixture_sha256!().to_owned(),
            format!("/art/{}/RECEIPT.json", fixture.head),
            format!("candidate-build-{}.log", &fixture.head[..12]),
        ] {
            assert!(messages[0].1.contains(&part), "{part} in {}", messages[0].1);
        }
        assert!(!runner.run_next().unwrap(), "the queue is drained");
        assert_eq!(fixture.calls().len(), 1);
    }
}

#[tokio::test]
async fn refused_requests_name_why_and_queue_nothing() {
    use clap::CommandFactory;
    let fixture = Fixture::new();
    // The supervisor copies this command into the real CLI. Check its parsed
    // task/revision payload, independent of the surrounding refusal prose.
    let candidate_target = |reply: &str| {
        reply.split('`').find_map(|command| {
            let argv = shell_words::split(command).ok()?;
            let parsed = crate::cli::Cli::command().try_get_matches_from(argv).ok()?;
            let build = parsed.subcommand_matches("qa")?
                .subcommand_matches("candidate")?.subcommand_matches("build")?;
            Some((build.get_one::<String>("task")?.clone(), build.get_one::<String>("rev")?.clone()))
        })
    };
    // Reachable from the project's own history, never from this worker's HEAD.
    git(
        &fixture.project,
        &["commit", "-q", "--allow-empty", "-m", "not the worker's"],
    );
    let foreign = git(&fixture.project, &["rev-parse", "HEAD"]);
    for (task, revision) in [
        (OTHER_TASK, fixture.head.as_str()), (OWN_TASK, "HEAD"), (OWN_TASK, foreign.as_str()),
    ] {
        let request: CoordinationRequest = serde_json::from_value(serde_json::json!({
            "action": "candidate_request", "task_id": task, "revision": revision,
        })).unwrap();
        let error = fixture.service.factory(Parameters(request)).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    }
    std::fs::remove_file(queue_dir(&fixture.cas_root).join(RUNNER_HEARTBEAT)).unwrap();
    let reply = fixture.request(OWN_TASK, &fixture.head).await;
    assert_eq!(candidate_target(&reply), Some((OWN_TASK.into(), fixture.head.clone())));

    // The daemon's own context decides: a worker's `cas serve` is confined
    // differently from the process that builds.
    mark_runner_live(&fixture.cas_root).unwrap();
    record_sandbox_state(
        &fixture.cas_root,
        sandbox_problem("macos", "cas-test-no-such-sandbox-exec", Path::new("true")).as_deref(),
    )
    .unwrap();
    let reply = fixture.request(OWN_TASK, &fixture.head).await;
    assert_eq!(candidate_target(&reply), Some((OWN_TASK.into(), fixture.head.clone())));
    let queued = fixture.runner(BUILT).queued();
    assert!(queued.is_empty(), "{queued:?}");
    assert!(fixture.checkout.is_dir());
}

#[test]
fn sandbox_probe_runs_the_real_sandbox_from_this_process() {
    let os = std::env::consts::OS;
    if !matches!(os, "linux" | "macos") {
        let reason = sandbox_problem(os, sandbox_tool(os), Path::new("true")).unwrap();
        eprintln!("SKIP real sandbox probe: {reason}");
        return;
    }
    assert_eq!(
        sandbox_problem(os, sandbox_tool(os), Path::new("true")).is_none(),
        sandbox_available()
    );
    assert!(sandbox_problem(os, "cas-test-no-such-sandbox", Path::new("true")).is_some());
}

#[test]
fn macos_builds_in_a_seatbelt_sandbox_that_hides_the_credential_stores() {
    let mut env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let store = temp.path().join("operator-store");
    std::fs::create_dir(&store).unwrap();
    env.set("VERCEL_CONFIG_DIR", &store);
    // Takes `sandbox-exec`'s `-D name=value` and `-p profile` flags, then runs the program.
    let stand_in = temp.path().join("sandbox-exec");
    crate::test_paths::warm_stub(
        &stand_in,
        "#!/bin/sh\nwhile [ \"$1\" = -D ] || [ \"$1\" = -p ]; do shift 2; done\nexec \"$@\"\n",
    );
    let stand_in = stand_in.to_str().unwrap();

    assert_eq!(sandbox_problem("macos", stand_in, Path::new("/bin/echo")), None);
    let command = sandboxed_command("macos", stand_in, Path::new("/opt/cas")).unwrap();
    let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let parameter = args
        .iter()
        .find(|arg| arg.ends_with(&format!("={}", store.display())))
        .expect("the store is passed as a parameter");
    let name = parameter.split('=').next().unwrap();
    let profile = &args[args.iter().position(|arg| arg == "-p").unwrap() + 1];
    assert!(profile.contains("(allow default)"), "{profile}");
    assert!(
        profile.contains(&format!("(deny file-read* file-write* (subpath (param \"{name}\")))")),
        "{profile}"
    );
    assert_eq!(args.last().unwrap(), "/opt/cas");

    assert!(sandbox_problem("windows", "bwrap", Path::new("/bin/echo")).is_some());
}

#[test]
fn only_the_runner_owner_can_publish_sandbox_availability() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let owner = initialize_runner(root, || Some("owner sandbox unavailable".into())).unwrap().unwrap();
    assert!(initialize_runner(root, || panic!("a second daemon must not probe or publish")).unwrap().is_none());
    assert_eq!(sandbox_refusal(root).as_deref(), Some("owner sandbox unavailable"));
    drop(owner);
    let _successor = initialize_runner(root, || None).unwrap().unwrap();
    assert!(sandbox_refusal(root).is_none(), "the new owner clears the old refusal");
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_probe_has_a_heartbeat_and_an_execution_deadline() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let _owner = initialize_runner(root, || {
        assert!(runner_is_live(root), "publish a heartbeat before probing");
        let result = run_sandbox_probe(Command::new("true"), |_| Duration::MAX);
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        Some("sandbox probe timed out".into())
    }).unwrap().unwrap();
    let _ = sandbox_refusal(root).unwrap();
}

/// bwrap execs the program itself, so `/proc/self/exe` there names bwrap, which
/// then re-enters with the build's arguments and fails to nest its namespace.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_never_runs_a_proc_self_path() {
    let command = sandboxed_builder_command(Path::new("/proc/self/exe")).unwrap();
    let args: Vec<_> = command.get_args().collect();
    let separator = args.iter().position(|arg| *arg == "--").unwrap();
    assert_eq!(
        Path::new(args[separator + 1]),
        std::env::current_exe().unwrap()
    );
}

#[tokio::test]
async fn newer_request_supersedes_the_queued_one() {
    let fixture = Fixture::new();
    fixture.request(OWN_TASK, &fixture.parent).await;
    let reply = fixture.request(OWN_TASK, &fixture.head).await;
    assert!(
        reply.contains(&format!("replacing queued {}", fixture.parent)),
        "{reply}"
    );

    let queued = read_request(&queued_path(&fixture.cas_root, OWN_TASK)).unwrap();
    let session = queued.factory_session.as_deref();
    assert!(worker_build_pending(&fixture.cas_root, WORKER, session));
    assert!(!worker_build_pending(&fixture.cas_root, "another-worker", session));
    assert!(!worker_build_pending(&fixture.cas_root, WORKER, Some("another-session")));

    let runner = fixture.runner(BUILT);
    assert!(runner.run_next().unwrap());
    assert!(!runner.run_next().unwrap());
    assert!(!worker_build_pending(&fixture.cas_root, WORKER, session));
    let calls = fixture.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains(&fixture.head), "{calls:?}");
}

#[tokio::test]
async fn failed_build_tells_the_worker_the_exact_error() {
    let fixture = Fixture::new();
    fixture.request(OWN_TASK, &fixture.head).await;
    fixture
        .runner("echo 'error[E0425]: exact compiler words' >&2; exit 3")
        .run_next()
        .unwrap();
    let messages = fixture.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].0, WORKER);

    assert!(
        messages[0].1.contains("error[E0425]: exact compiler words"),
        "{}",
        messages[0].1
    );
    // An unstamped row is recorded as an unknown wake with no notice kind.
    let rows = crate::store::open_prompt_queue_store(&fixture.cas_root).unwrap().peek_all(100).unwrap();
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(notice_kind(&rows[0].prompt), Some("candidate_build_failed"));
}

#[tokio::test]
async fn busy_machine_or_refused_admission_keeps_the_request_queued() {
    let fixture = Fixture::new();
    fixture.request(OWN_TASK, &fixture.head).await;
    let mut runner = fixture.runner(BUILT);

    let holder = hold_machine_build_lock().unwrap();
    assert!(!runner.run_next().unwrap(), "one build per machine");
    drop(holder);
    assert!(fixture.messages().is_empty());

    // A new MCP request arrives after the runner's read, during admission.
    runner.admit = |root| {
        let mut newer = read_request(&queued_path(root, OWN_TASK)).unwrap();
        newer.revision = git(&root.join("worktrees/robin"), &["rev-parse", "HEAD^"]);
        newer.requested_at += chrono::Duration::seconds(1);
        enqueue(root, &newer).unwrap();
        Err("disk below the watermark".to_owned())
    };
    assert!(!runner.run_next().unwrap());
    assert_eq!(
        read_request(&queued_path(&fixture.cas_root, OWN_TASK))
            .unwrap()
            .revision,
        fixture.parent
    );
    runner.admit = |_| Err("disk below the watermark".to_owned());
    assert!(!runner.run_next().unwrap());
    assert!(!runner.run_next().unwrap());
    let messages = fixture.messages();
    assert_eq!(messages.len(), 1, "told once: {messages:?}");
    assert!(
        messages[0].1.contains("disk below the watermark"),
        "{}",
        messages[0].1
    );
    assert!(fixture.calls().is_empty());

    let runner = fixture.runner(BUILT);
    assert!(
        runner.run_next().unwrap(),
        "starts on its own once admitted"
    );
    assert_eq!(fixture.calls().len(), 1);
    assert!(
        fixture.calls()[0].contains(&fixture.parent),
        "build the newer queued request"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn peer_pid(stream: &std::os::unix::net::UnixStream) -> libc::pid_t {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    unsafe {
        let mut credentials: libc::ucred = std::mem::zeroed();
        let mut size = std::mem::size_of_val(&credentials) as libc::socklen_t;
        assert_eq!(
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut size,
            ),
            0
        );
        credentials.pid
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let mut pid: libc::pid_t = 0;
        let mut size = std::mem::size_of_val(&pid) as libc::socklen_t;
        assert_eq!(
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut size,
            ),
            0
        );
        pid
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn hung_build_kills_detached_children_releases_locks_and_reports_timeout() {
    let sandbox = sandbox_available();
    for sandboxed in [false, true] {
        if sandboxed && !sandbox {
            continue;
        }
        let mut fixture = Fixture::new();
        let pids = fixture.temp.path().join("hung-pids");
        let socket_dir = crate::test_paths::short_socket_tempdir();
        let socket = socket_dir.path().join("pids.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let recorded = pids.clone();
        // The socket peer's credentials give the test's PID view even when the build
        // mounts a private /proc. Capture owned PIDs without opening the host /proc to it.
        let recorder = std::thread::spawn(move || {
            use std::os::fd::AsRawFd;
            let mut pids = Vec::new();
            for _ in 0..3 {
                let mut poll = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert!(
                    unsafe { libc::poll(&mut poll, 1, 30000) } > 0,
                    "hung child did not register"
                );
                let (stream, _) = listener.accept().unwrap();
                pids.push(peer_pid(&stream).to_string());
            }
            std::fs::write(recorded, pids.join(" ")).unwrap();
        });
        fixture._env.set("CANDIDATE_TEST_PIDS", &pids);
        fixture.request(OWN_TASK, &fixture.head).await;
        let body = r#"exec python3 - <<'PY'
import fcntl, os, signal, socket, subprocess
from pathlib import Path
lock = open(Path(os.environ['HOME'])/'.cas/candidate-build.lock', 'w')
fcntl.flock(lock, fcntl.LOCK_EX)
hold = "import signal,socket; s=socket.socket(socket.AF_UNIX); s.connect('__SOCKET__'); signal.pause()"
subprocess.Popen(['python3','-c', hold], start_new_session=True)
orphan = "import subprocess,sys; subprocess.Popen(['python3','-c',sys.argv[1]], start_new_session=True, pass_fds=[%d])" % lock.fileno()
subprocess.run(['python3','-c', orphan, hold], pass_fds=[lock.fileno()])
s = socket.socket(socket.AF_UNIX)
s.connect('__SOCKET__')
signal.pause()
PY"#.replace("__SOCKET__", socket.to_str().unwrap());
        let mut runner = fixture.runner(&body);
        if sandboxed {
            runner.build_command = sandboxed_builder_command;
        }
        // Advance the deadline only once the complete hung process tree exists.
        runner.build_elapsed = |_| {
            if Path::new(&std::env::var_os("CANDIDATE_TEST_PIDS").unwrap()).exists() {
                Duration::MAX
            } else {
                Duration::ZERO
            }
        };
        // Bound a broken runner as well: the red control must not leave a build behind.
        let (done, cancelled) = std::sync::mpsc::channel();
        let shutdown = runner.shutdown.clone();
        let watchdog = std::thread::spawn(move || {
            if cancelled.recv_timeout(Duration::from_secs(30)).is_err() {
                shutdown.store(true, Ordering::Relaxed);
            }
        });
        runner.run_next().unwrap();
        let _ = done.send(());
        watchdog.join().unwrap();
        recorder.join().unwrap();
        let mut survivors = Vec::new();
        for pid in std::fs::read_to_string(&pids).unwrap().split_whitespace() {
            let state = Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
            let state = String::from_utf8_lossy(&state.stdout);
            if !state.trim().is_empty() && !state.trim_start().starts_with('Z') {
                survivors.push(pid.to_owned());
                unsafe {
                    libc::kill(pid.parse().unwrap(), libc::SIGKILL);
                }
            }
        }
        assert!(survivors.is_empty(), "surviving build PIDs: {survivors:?}");
        assert!(machine_lock_is_free().unwrap());
        let slot = open_lock(&fixture.cas_root.join("test-slot")).unwrap();
        assert!(slot.try_lock_exclusive().is_ok());
        assert!(!building_path(&fixture.cas_root, OWN_TASK).exists());
        let messages = fixture.messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, WORKER);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn runner_heartbeats_while_fetch_is_waiting() {
    let fixture = Fixture::new();
    fixture.request(OWN_TASK, &fixture.head).await;
    let tools = fixture.temp.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let real_git =
        String::from_utf8(Command::new("which").arg("git").output().unwrap().stdout).unwrap();
    let wrapper = tools.join("git");
    std::fs::write(
        &wrapper,
        format!(
            r#"#!/usr/bin/env python3
import ctypes, os, select, sys
from pathlib import Path
if 'fetch' in sys.argv:
    heartbeat = Path({heartbeat:?})
    libc = ctypes.CDLL(None)
    fd = libc.inotify_init1(os.O_CLOEXEC)
    assert fd >= 0
    assert libc.inotify_add_watch(fd, os.fsencode(heartbeat), 2) >= 0
    os.utime(heartbeat, (1, 1))
    if not select.select([fd], [], [], 5)[0]:
        Path({missed:?}).touch()
        sys.exit(1)
    os.close(fd)
os.execv({git:?}, [{git:?}] + sys.argv[1:])
"#,
            heartbeat = queue_dir(&fixture.cas_root)
                .join(RUNNER_HEARTBEAT)
                .to_str()
                .unwrap(),
            missed = fixture
                .temp
                .path()
                .join("missed-heartbeat")
                .to_str()
                .unwrap(),
            git = real_git.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &wrapper,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let mut runner = fixture.runner(BUILT);
    runner.git_program = wrapper;
    runner.heartbeat_interval = Duration::ZERO;
    runner.run_next().unwrap();
    assert!(
        !fixture.temp.path().join("missed-heartbeat").exists(),
        "fetch received no heartbeat"
    );
    assert!(runner_is_live(&fixture.cas_root));
}

#[tokio::test]
async fn a_dead_daemons_claim_is_built_by_the_next_one() {
    let fixture = Fixture::new();
    fixture.request(OWN_TASK, &fixture.head).await;
    std::fs::rename(
        queued_path(&fixture.cas_root, OWN_TASK),
        building_path(&fixture.cas_root, OWN_TASK),
    )
    .unwrap();
    assert!(fixture.runner(BUILT).run_next().unwrap());
    assert_eq!(fixture.calls().len(), 1);
    assert!(!building_path(&fixture.cas_root, OWN_TASK).exists());
    assert_eq!(fixture.messages().len(), 1);
}
