//! A real hub and factory daemon left idle, with a Commander polling them,
//! must stay inside the idle footprint budgets. Every budget here caught a
//! loop that shipped: git per catalog row, a cleanup queue reopened every
//! control tick, and the Codex sessions tree rescanned on every status read.

#![cfg(unix)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cas::factory_daemon_health::{DaemonLoopStatus, read_status};
use cas::footprint_budget::idle;
use cas::hub::{AuthStore, HubRuntimePaths, MachineIdentityStore, PairingExchange, PublicJwk, Scope};
use cas::ui::factory::{
    ClientMessage, DaemonMessage, SessionEndOutcome, SessionManager, SessionMetadata, create_metadata,
};
use notify::Watcher;
use p256::ecdsa::signature::Signer;
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

const WARM_UP: Duration = Duration::from_secs(30);
const WINDOW: Duration = Duration::from_secs(120);
const POLL_EVERY: Duration = Duration::from_secs(5);
const ORIGIN: &str = "https://controller.example";
const LIVE: &str = "soak-live";
const CODEX: &str = "soak-codex";
const PROJECTS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
/// Spawned through `PATH`; each logs `<ppid> <name> <args>` and execs the
/// real tool. The rest are stubs: nothing here may reach a real service.
const PASS_THROUGH: [&str; 20] = [
    "git", "ps", "pgrep", "pkill", "lsof", "sh", "bash", "python3", "node", "kill", "ssh",
    "curl", "sleep", "which", "id", "security", "osascript", "launchctl", "systemctl", "systemd-run",
];

struct Owned(Vec<Child>);

impl Drop for Owned {
    fn drop(&mut self) {
        for child in self.0.iter_mut().rev() {
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && child.try_wait().ok().flatten().is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) {
    let output = Command::new(program).args(args).current_dir(dir).output().unwrap();
    assert!(output.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn settle(dir: &Path) {
    let past = SystemTime::now() - Duration::from_secs(600);
    fs::File::open(dir).unwrap().set_modified(past).unwrap();
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn resolve(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|dir| dir.join(name)).find(|candidate| {
        candidate.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

/// One record per spawn (`<ppid> <cwd> <name> <args>`), so a storm of short-lived children cannot hide
/// between samples.
fn install_shims(bin: &Path, log: &Path, gh_log: &Path, system_path: &std::ffi::OsStr) {
    let record = |name: &str| format!("printf '\\036%s %s {name} %s\\n' \"$PPID\" \"$PWD\" \"$*\" >> '{}'\n", log.display());
    for name in PASS_THROUGH {
        if let Some(real) = resolve(name, system_path) {
            write_script(&bin.join(name), &format!("{}exec '{}' \"$@\"\n", record(name), real.display()));
        }
    }
    write_script(&bin.join("gh"), &format!(
        "{}printf '\\036%s\\n' \"$*\" >> '{}'\necho 'gh: stubbed by the soak test' >&2\nexit 1\n",
        record("gh"), gh_log.display(),
    ));
    write_script(&bin.join("claude"), &format!(
        "{}case \"$1\" in --version) echo 2.1.316; exit;; --help) echo --mcp-config --strict-mcp-config; exit;; esac\nexec /bin/cat >/dev/null\n",
        record("claude"),
    ));
    write_script(&bin.join("codex"), &format!("{}echo 'codex-cli 0.0.0'\n", record("codex")));
    write_script(&bin.join("tailscale"), &format!("{}exit 1\n", record("tailscale")));
    let cas = cas::test_paths::cas_binary();
    write_script(&bin.join("cas"), &format!("{}exec '{}' \"$@\"\n", record("cas"), cas.display()));
}

fn records(log: &Path, from: usize) -> Vec<String> {
    let bytes = fs::read(log).unwrap_or_default();
    String::from_utf8_lossy(&bytes[from.min(bytes.len())..])
        .split('\u{1e}')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .map(str::to_owned)
        .collect()
}

fn len(path: &Path) -> usize {
    fs::metadata(path).map_or(0, |meta| meta.len() as usize)
}

fn seed_project(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    run(&dir, "git", &["init", "-q", "-b", "main"]);
    fs::write(dir.join("README.md"), name).unwrap();
    run(&dir, "git", &["add", "README.md"]);
    run(&dir, "git", &["-c", "user.name=Soak", "-c", "user.email=soak@example.invalid", "commit", "-qm", "seed"]);
    let worktree = root.join(format!("{name}-worker"));
    run(&dir, "git", &["worktree", "add", "-q", "-b", "factory/worker", worktree.to_str().unwrap()]);
    cas::store::init_cas_dir(&dir).unwrap();
    dir
}

fn seed_sessions(projects: &[PathBuf], sessions: &Path) {
    let manager = SessionManager::new();
    fs::create_dir_all(sessions.join("ended")).unwrap();
    for (index, project) in projects.iter().enumerate() {
        for generation in 0..2 {
            let name = format!("soak-ended-{index}-{generation}");
            let metadata = create_metadata(&name, 1, "supervisor", &[], None, project.to_str(), None);
            let receipt = serde_json::json!({
                "metadata": metadata,
                "ended": SessionEndOutcome {
                    at: format!("2026-12-0{}T12:00:00Z", generation + 1),
                    reason: "prompt_input_exit".into(),
                    workers_stopped: vec![],
                    worker_states: vec![],
                    orphans: vec![],
                    unverified: vec![],
                },
            });
            fs::write(sessions.join("ended").join(format!("{name}.json")), receipt.to_string()).unwrap();
        }
    }
    // A live Codex factory whose supervisor has no rollout yet: every status
    // read asks for its transcript.
    let gamma = &projects[2];
    let supervisor = "soak-codex-supervisor";
    let metadata = create_metadata(CODEX, std::process::id(), supervisor, &[], None, gamma.to_str(), None);
    manager.save_metadata(&metadata).unwrap();
    let mut agent = cas_types::Agent::new("soak-codex-supervisor-id".into(), supervisor.into());
    agent.role = cas_types::AgentRole::Supervisor;
    agent.factory_session = Some(CODEX.into());
    agent.metadata.insert("supervisor_cli".into(), "codex".into());
    cas::store::open_agent_store(&gamma.join(".cas")).unwrap().register(&agent).unwrap();
}

fn seed_codex_tree(codex: &Path) {
    let sessions = codex.join("sessions");
    for day in 1..=5 {
        let dir = sessions.join(format!("2026/12/0{day}"));
        fs::create_dir_all(&dir).unwrap();
        for _ in 0..40 {
            let line = r#"{"type":"session_meta","payload":{"cwd":"/elsewhere","source":"cli"}}"#;
            fs::write(dir.join(format!("rollout-2026-12-0{day}T00-00-00-{}.jsonl", uuid::Uuid::new_v4())), format!("{line}\n{{}}\n")).unwrap();
        }
        settle(&dir);
    }
    for dir in [sessions.join("2026/12"), sessions.join("2026"), sessions] {
        settle(&dir);
    }
}

fn public_jwk(key: &p256::ecdsa::SigningKey) -> PublicJwk {
    let point = key.verifying_key().to_encoded_point(false);
    PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: URL_SAFE_NO_PAD.encode(point.x().unwrap()),
        y: URL_SAFE_NO_PAD.encode(point.y().unwrap()),
    }
}

/// Pair a Commander device before the hub holds the auth lock.
fn pair(hub_root: &Path, key: &p256::ecdsa::SigningKey) -> String {
    let machine = MachineIdentityStore::new(hub_root).load_or_create().unwrap();
    let auth = AuthStore::open(hub_root, machine.id.clone()).unwrap();
    let now = chrono::Utc::now();
    let scopes: std::collections::BTreeSet<Scope> = [Scope::SessionRead].into();
    let invitation = auth.mint_pairing(ORIGIN, scopes.clone(), now).unwrap();
    auth.exchange_pairing(PairingExchange {
        installation: None,
        token: invitation.token,
        hub_id: machine.id,
        controller_origin: ORIGIN.into(),
        public_key_jwk: public_jwk(key),
        device_label: "soak".into(),
        operator_label: "soak".into(),
        requested_scopes: scopes,
        source: "local".into(),
    }, now).unwrap().credential
}

fn get(port: u16, key: &p256::ecdsa::SigningKey, credential: &str, path: &str) -> u16 {
    let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({
        "typ": "dpop+jwt", "alg": "ES256", "jwk": public_jwk(key),
    })).unwrap());
    let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({
        "htm": "GET",
        "htu": path,
        "iat": chrono::Utc::now().timestamp(),
        "jti": uuid::Uuid::new_v4().to_string(),
        "ath": URL_SAFE_NO_PAD.encode(Sha256::digest(credential.as_bytes())),
    })).unwrap());
    let input = format!("{header}.{claims}");
    let signature: p256::ecdsa::Signature = key.sign(input.as_bytes());
    let proof = format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()));
    match ureq::get(&format!("http://127.0.0.1:{port}{path}"))
        .timeout(Duration::from_secs(30))
        .set("Origin", ORIGIN)
        .set("Authorization", &format!("DPoP {credential}"))
        .set("DPoP", &proof)
        .call()
    {
        Ok(response) => response.status(),
        Err(ureq::Error::Status(status, _)) => status,
        Err(_) => 0,
    }
}

/// CPU seconds of each root's process tree, from `ps` (both platforms).
fn tree_cpu(roots: &[u32]) -> f64 {
    let output = Command::new("ps").args(["-A", "-o", "pid=,ppid=,time="]).output().unwrap();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut cpu = HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [pid, ppid, time] = fields[..] else { continue };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<u32>(), ppid.parse::<u32>()) else { continue };
        children.entry(ppid).or_default().push(pid);
        cpu.insert(pid, cpu_seconds(time));
    }
    let mut queue = roots.to_vec();
    let mut total = 0.0;
    while let Some(pid) = queue.pop() {
        total += cpu.get(&pid).copied().unwrap_or_default();
        queue.extend(children.get(&pid).into_iter().flatten());
    }
    total
}

/// `[DD-]HH:MM:SS` (procps) or `M:SS.cc` (BSD).
fn cpu_seconds(time: &str) -> f64 {
    let (days, clock) = time.split_once('-').map_or((0.0, time), |(days, clock)| (days.parse().unwrap_or(0.0), clock));
    clock.split(':').fold(0.0, |total, part| total * 60.0 + part.parse::<f64>().unwrap_or(0.0)) + days * 86_400.0
}

#[derive(Default)]
struct FsCounts {
    opens: u64,
    writes: u64,
    by_path: HashMap<PathBuf, (u64, u64)>,
}

fn watch(roots: &[PathBuf], counting: Arc<AtomicBool>, counts: Arc<Mutex<FsCounts>>) -> notify::RecommendedWatcher {
    use notify::event::{AccessKind, AccessMode, EventKind};
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        if !counting.load(Ordering::SeqCst) { return; }
        let (open, write) = match event.kind {
            EventKind::Access(AccessKind::Open(_)) => (1, 0),
            EventKind::Access(AccessKind::Close(AccessMode::Write))
            | EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) => (0, 1),
            _ => return,
        };
        let mut counts = counts.lock().unwrap();
        counts.opens += open;
        counts.writes += write;
        for path in event.paths {
            let entry = counts.by_path.entry(path).or_default();
            entry.0 += open;
            entry.1 += write;
        }
    }).unwrap();
    for root in roots {
        watcher.watch(root, notify::RecursiveMode::Recursive).unwrap();
    }
    watcher
}

/// Every row of every table, so the report can name what an idle write changed.
fn db_rows(db: &Path) -> BTreeMap<String, Vec<String>> {
    let Ok(conn) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return BTreeMap::new();
    };
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut statement| {
            let names = statement.query_map([], |row| row.get(0))?.collect();
            names
        })
        .unwrap_or_default();
    tables.into_iter().map(|table| {
        let rows = conn.prepare(&format!("SELECT * FROM \"{table}\"")).and_then(|mut statement| {
            let columns = statement.column_count();
            let rows = statement.query_map([], |row| {
                (0..columns).map(|index| row.get::<_, rusqlite::types::Value>(index).map(|value| format!("{value:?}")))
                    .collect::<rusqlite::Result<Vec<_>>>().map(|values| values.join("|"))
            })?.collect();
            rows
        }).unwrap_or_default();
        (table, rows)
    }).collect()
}

/// Rows added or removed per table between two snapshots.
fn db_changes(before: &BTreeMap<String, Vec<String>>, after: &BTreeMap<String, Vec<String>>) -> Vec<(String, usize)> {
    after.iter().filter_map(|(table, rows)| {
        let old = before.get(table).cloned().unwrap_or_default();
        let changed = rows.iter().filter(|row| !old.contains(row)).count()
            + old.iter().filter(|row| !rows.contains(row)).count();
        (changed > 0).then(|| (table.clone(), changed))
    }).collect()
}

/// Pages in `db`'s WAL under its current salt, oldest first. A read held
/// open across the window keeps the WAL from restarting, so the frames a
/// window appends follow the ones counted before it.
fn wal_pages(db: &Path) -> Vec<u32> {
    let wal = fs::read(db.with_extension("db-wal")).unwrap_or_default();
    let Some(header) = wal.get(..32) else { return Vec::new() };
    let page_size = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
    wal[32..].chunks_exact(24 + page_size)
        .take_while(|frame| frame[8..16] == header[16..24])
        .map(|frame| u32::from_be_bytes(frame[..4].try_into().unwrap()))
        .collect()
}

/// The table or index each page belongs to, so the report can name what an
/// idle write rewrote even when it changed no row.
fn page_owners(db: &Path) -> HashMap<u32, String> {
    let Ok(conn) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return HashMap::new();
    };
    conn.prepare("SELECT pageno, name FROM dbstat")
        .and_then(|mut statement| {
            let owners = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect();
            owners
        })
        .unwrap_or_default()
}

fn top<K: std::fmt::Debug, V: Ord + Copy + std::fmt::Display>(items: impl IntoIterator<Item = (K, V)>) -> String {
    let mut items: Vec<_> = items.into_iter().collect();
    items.sort_by(|left, right| right.1.cmp(&left.1));
    items.iter().take(20).map(|(key, value)| format!("    {value:>6}  {key:?}\n")).collect()
}

fn commander_ping(client: &mut WebSocket<TcpStream>) -> Duration {
    let started = Instant::now();
    let ping = serde_json::to_vec(&ClientMessage::Ping).unwrap();
    client.send(Message::Binary(ping.into())).unwrap();
    loop {
        assert!(started.elapsed() < Duration::from_secs(3), "Commander Pong was never delivered");
        if let Message::Binary(bytes) = client.read().unwrap()
            && matches!(serde_json::from_slice(&bytes), Ok(DaemonMessage::Pong))
        {
            return started.elapsed();
        }
    }
}

fn check_attached_commander(cas_dir: &Path, ws_port: u16) {
    let socket = TcpStream::connect(("127.0.0.1", ws_port)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    socket.set_nodelay(true).unwrap();
    let (mut commander, _) = tungstenite::client(format!("ws://127.0.0.1:{ws_port}"), socket).unwrap();

    let snapshot = |after: Option<&DaemonLoopStatus>| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = read_status(cas_dir, LIVE)
                && status.commander_clients == Some(1)
                && after.is_none_or(|before| status.written_at > before.written_at)
            {
                break status;
            }
            assert!(Instant::now() < deadline, "loop.json never reported the attached Commander");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let before = snapshot(None);
    let after = snapshot(Some(&before));
    let quiet_seconds = (after.written_at - before.written_at).as_seconds_f64();
    assert!(after.passes > before.passes, "daemon made no progress with Commander attached");
    let rate = (after.passes - before.passes) as f64 / quiet_seconds;
    eprintln!("Attached Commander quiet cadence measured {rate:.2} passes/s");
    assert!(rate <= 20.0, "attached Commander caused {rate:.2} quiet passes/s");

    commander_ping(&mut commander);
    let mut round_trips: Vec<_> = (0..10).map(|_| {
        // Let the loop settle between requests so the next input arrives idle.
        std::thread::sleep(Duration::from_millis(20));
        commander_ping(&mut commander)
    }).collect();
    round_trips.sort_unstable();
    eprintln!("Commander Ping round trips in idle daemon: {round_trips:?}");
    assert!(round_trips[round_trips.len() / 2] < Duration::from_millis(40),
        "Commander input waited for the quiet timer: {round_trips:?}");
}

/// An idle factory with a Commander attached costs almost nothing per
/// minute: no process storms, no file churn, no GitHub calls, little CPU.
#[test]
fn idle_hub_and_daemon_stay_inside_idle_footprint_budgets() {
    let socket_home = cas::test_paths::short_socket_tempdir();
    let home = socket_home.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let fixture = tempfile::tempdir_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let projects_root = fixture.path().canonicalize().unwrap().join("projects");
    let tools = fixture.path().canonicalize().unwrap().join("tools");
    let bin = tools.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let spawn_log = tools.join("spawns.log");
    let gh_log = tools.join("gh.log");

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    let system_path = std::env::var_os("PATH").unwrap_or_default();
    install_shims(&bin, &spawn_log, &gh_log, &system_path);
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&system_path))).unwrap();

    let projects: Vec<PathBuf> = PROJECTS.iter().map(|name| seed_project(&projects_root, name)).collect();
    let alpha = &projects[0];
    // The daemon polls its cleanup queue every control tick once it exists.
    let incoming = alpha.join(".cas/worker-cleanups/incoming");
    fs::create_dir_all(&incoming).unwrap();
    settle(&incoming);
    settle(incoming.parent().unwrap());
    seed_sessions(&projects, &home.join(".cas/sessions"));
    let codex = home.join(".codex");
    seed_codex_tree(&codex);

    let hub_root = home.join(".cas/hub");
    fs::create_dir_all(&hub_root).unwrap();
    for dir in [home.join(".cas"), hub_root.clone()] {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let key = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
    let credential = pair(&hub_root, &key);

    let command = |args: &[&str]| {
        let mut command = Command::new(cas::test_paths::cas_binary());
        command
            .env_clear()
            .env("HOME", &home)
            .env("PATH", &path)
            .env("CAS_TEST_HUB_PATH", &path)
            .env("TAILSCALE", bin.join("tailscale"))
            .env("CODEX_HOME", &codex)
            .env("CAS_SKIP_FACTORY_TOOLING", "1")
            .env("NO_COLOR", "1")
            .args(args);
        command
    };
    let hub_log = tools.join("hub.log");
    let daemon_log = tools.join("daemon.log");
    let mut owned = Owned(Vec::new());
    owned.0.push(
        command(&["hub", "serve", "--no-tailscale-serve", "--port", "0"])
            .stdout(fs::File::create(&hub_log).unwrap())
            .stderr(fs::File::create(tools.join("hub.err")).unwrap())
            .spawn()
            .unwrap(),
    );
    let hub_pid = owned.0[0].id();
    let logs = || {
        ["hub.log", "hub.err", "daemon.log", "daemon.err"].iter()
            .map(|name| format!("--- {name}\n{}", fs::read_to_string(tools.join(name)).unwrap_or_default()))
            .collect::<String>()
    };
    let paths = HubRuntimePaths::new(&hub_root);
    let deadline = Instant::now() + Duration::from_secs(60);
    let port = loop {
        if let Ok(record) = paths.read_process_record() && record.pid == hub_pid && record.port != 0 {
            break record.port;
        }
        assert!(Instant::now() < deadline, "hub never published its port\n{}", logs());
        std::thread::sleep(Duration::from_millis(100));
    };

    owned.0.push(
        command(&[
            "factory", "daemon", "--session", LIVE, "--cwd", alpha.to_str().unwrap(),
            "--workers", "0", "--supervisor-cli", "claude", "--no-worktrees", "--foreground",
            "--no-phone-home",
        ])
        .current_dir(alpha)
        .env("CAS_ROOT", alpha.join(".cas"))
        .env("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--mcp-config --strict-mcp-config")
        .stdout(fs::File::create(&daemon_log).unwrap())
        .stderr(fs::File::create(tools.join("daemon.err")).unwrap())
        .spawn()
        .unwrap(),
    );
    let daemon_pid = owned.0[1].id();
    let deadline = Instant::now() + Duration::from_secs(90);
    let session_path = home.join(format!(".cas/sessions/{LIVE}.json"));
    let ws_port = loop {
        if let Ok(bytes) = fs::read(&session_path)
            && let Ok(metadata) = serde_json::from_slice::<SessionMetadata>(&bytes)
            && let Some(port) = metadata.ws_port
        {
            break port;
        }
        assert!(owned.0[1].try_wait().unwrap().is_none(), "daemon exited during startup\n{}", logs());
        assert!(Instant::now() < deadline, "daemon never published its WebSocket port\n{}", logs());
        std::thread::sleep(Duration::from_millis(200));
    };
    // Proofs dated inside the hub's start second are refused by design.
    std::thread::sleep(Duration::from_secs(2));

    let counting = Arc::new(AtomicBool::new(false));
    let counts = Arc::new(Mutex::new(FsCounts::default()));
    let _watcher = watch(&[projects_root.clone(), home.join(".cas"), codex.clone()], counting.clone(), counts.clone());
    let polls: Arc<Mutex<Vec<(bool, String, u16)>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let poller = {
        let (polls, stop, counting, key, credential) = (polls.clone(), stop.clone(), counting.clone(), key.clone(), credential.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let started = Instant::now();
                for path in ["/v1/sessions".to_owned(), format!("/v1/sessions/{LIVE}/status"), format!("/v1/sessions/{CODEX}/status")] {
                    let status = get(port, &key, &credential, &path);
                    polls.lock().unwrap().push((counting.load(Ordering::SeqCst), path, status));
                }
                while started.elapsed() < POLL_EVERY && !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
    };

    let warm_up = Instant::now();
    check_attached_commander(&alpha.join(".cas"), ws_port);
    std::thread::sleep(WARM_UP.saturating_sub(warm_up.elapsed()));
    let (spawn_from, gh_from) = (len(&spawn_log), len(&gh_log));
    let cpu_before = tree_cpu(&[hub_pid, daemon_pid]);
    let databases: Vec<PathBuf> = projects.iter().map(|project| project.join(".cas/cas.db")).chain([home.join(".cas/cas.db")]).collect();
    let rows_before: Vec<_> = databases.iter().map(|db| db_rows(db)).collect();
    let held_reads: Vec<_> = databases.iter().filter_map(|db| {
        let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        conn.execute_batch("BEGIN").ok()?;
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get::<_, i64>(0)).ok()?;
        Some(conn)
    }).collect();
    let wal_before: Vec<_> = databases.iter().map(|db| wal_pages(db).len()).collect();
    counting.store(true, Ordering::SeqCst);
    let started = Instant::now();
    std::thread::sleep(WINDOW);
    counting.store(false, Ordering::SeqCst);
    let minutes = started.elapsed().as_secs_f64() / 60.0;
    let cpu = tree_cpu(&[hub_pid, daemon_pid]) - cpu_before;
    let changed_rows: Vec<_> = databases.iter().zip(&rows_before)
        .flat_map(|(db, before)| db_changes(before, &db_rows(db)).into_iter().map(move |(table, changed)| (format!("{} {table}", db.display()), changed)))
        .collect();
    let mut wal_writes: BTreeMap<String, u64> = BTreeMap::new();
    for (db, before) in databases.iter().zip(&wal_before) {
        let owners = page_owners(db);
        for page in wal_pages(db).into_iter().skip(*before) {
            let owner = owners.get(&page).map_or("unowned page", String::as_str);
            *wal_writes.entry(format!("{} {owner}", db.display())).or_default() += 1;
        }
    }
    drop(held_reads);
    let spawns = records(&spawn_log, spawn_from);
    let gh_calls = records(&gh_log, gh_from);
    stop.store(true, Ordering::SeqCst);
    poller.join().unwrap();
    let hub_alive = owned.0[0].try_wait().unwrap().is_none();
    let daemon_alive = owned.0[1].try_wait().unwrap().is_none();
    drop(owned);

    let counts = counts.lock().unwrap();
    let polls = polls.lock().unwrap();
    let window_polls: Vec<_> = polls.iter().filter(|(window, _, _)| *window).collect();
    let mut spawn_kinds: BTreeMap<String, u64> = BTreeMap::new();
    for spawn in &spawns {
        let mut fields = spawn.splitn(3, ' ');
        let parent = match fields.next().and_then(|pid| pid.parse::<u32>().ok()) {
            Some(pid) if pid == hub_pid => "hub",
            Some(pid) if pid == daemon_pid => "daemon",
            _ => "other",
        };
        let (cwd, command) = (fields.next().unwrap_or_default(), fields.next().unwrap_or_default());
        let short = |text: &str| text.replace(projects_root.to_str().unwrap(), "<projects>").replace(home.to_str().unwrap(), "~");
        *spawn_kinds.entry(format!("{parent} in {}: {}", short(cwd), short(command))).or_default() += 1;
    }
    let rate = |count: f64| count / minutes;
    let report = format!(
        "quiet factory over {minutes:.2} min (hub {hub_pid}, daemon {daemon_pid}):\n\
         spawns {:.1}/min (budget {}), writes {:.1}/min (budget {}), opens {:.1}/min (budget {}{}), \
         GitHub {:.1}/min (budget {}), CPU {:.2} s/min (budget {})\n\
         polls in window: {} ({} not 200)\n\
         spawns by parent and command:\n{}\
         files by opens:\n{}\
         files by writes:\n{}\
         database rows changed:\n{}\
         WAL pages written by table or index:\n{}",
        rate(spawns.len() as f64), idle::SPAWNS_PER_MIN,
        rate(counts.writes as f64), idle::WRITES_PER_MIN,
        rate(counts.opens as f64), idle::OPENS_PER_MIN,
        if cfg!(target_os = "linux") { "" } else { ", not reported on this platform" },
        rate(gh_calls.len() as f64), idle::GH_CALLS_PER_MIN,
        cpu / minutes, idle::CPU_SECS_PER_MIN,
        window_polls.len(),
        window_polls.iter().filter(|(_, _, status)| *status != 200).count(),
        top(spawn_kinds),
        top(counts.by_path.iter().map(|(path, (opens, _))| (path, *opens))),
        top(counts.by_path.iter().map(|(path, (_, writes))| (path, *writes))),
        top(changed_rows.iter().map(|(table, changed)| (table, *changed))),
        top(wal_writes),
    );
    eprintln!("{report}");

    assert!(hub_alive && daemon_alive, "hub alive {hub_alive}, daemon alive {daemon_alive}\n{report}\n{}", logs());
    assert!(
        window_polls.len() >= 3 * (WINDOW.as_secs() / POLL_EVERY.as_secs() - 1) as usize
            && window_polls.iter().all(|(_, _, status)| *status == 200),
        "the Commander poll must succeed for the window to mean anything: {window_polls:?}\n{report}\n{}", logs()
    );
    assert!(rate(spawns.len() as f64) <= idle::SPAWNS_PER_MIN as f64, "{report}");
    assert!(rate(counts.opens as f64) <= idle::OPENS_PER_MIN as f64, "{report}");
    assert!(rate(gh_calls.len() as f64) <= idle::GH_CALLS_PER_MIN as f64, "{report}");
    assert!(cpu / minutes <= idle::CPU_SECS_PER_MIN, "{report}");
}
