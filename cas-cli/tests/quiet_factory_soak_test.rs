//! A real hub and factory daemon left idle, with a Commander polling them,
//! must stay inside the idle footprint budgets. Every budget here caught a
//! loop that shipped: git per catalog row, a cleanup queue reopened every
//! control tick, and the Codex sessions tree rescanned on every status read.

#![cfg(unix)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cas::footprint_budget::idle;
use cas::hub::{AuthStore, HubRuntimePaths, MachineIdentityStore, PairingExchange, PublicJwk, Scope};
use cas::ui::factory::{SessionEndOutcome, SessionManager, create_metadata};
use notify::Watcher;
use p256::ecdsa::signature::Signer;
use sha2::{Digest, Sha256};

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

/// Legacy Rust symbol to a readable path without the hash.
fn demangle(symbol: &str) -> String {
    let Some(mut rest) = symbol.strip_prefix("_ZN") else { return symbol.to_owned() };
    let mut parts = Vec::new();
    while let Some(digits) = rest.find(|c: char| !c.is_ascii_digit()).filter(|n| *n > 0) {
        let n: usize = rest[..digits].parse().unwrap();
        if rest.len() < digits + n { break; }
        let part = &rest[digits..digits + n];
        rest = &rest[digits + n..];
        if part.starts_with('h') && part.len() == 17 { continue; }
        parts.push(part.replace("$LT$", "<").replace("$GT$", ">").replace("$u20$", " ").replace("..", "::").replace("$C$", ","));
    }
    parts.join("::")
}

/// Count syscalls by kind, path and the innermost Cassy frames.
fn diag_stacks(text: &str) -> String {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut current: Option<(String, Vec<String>)> = None;
    let flush = |current: &mut Option<(String, Vec<String>)>, counts: &mut BTreeMap<String, u64>| {
        if let Some((head, frames)) = current.take() {
            *counts.entry(format!("{head}\n        {}", frames.join("\n        "))).or_default() += 1;
        }
    };
    for line in text.lines() {
        if let Some(frame) = line.trim_start().strip_prefix("> ") {
            if let Some((_, frames)) = current.as_mut()
                && frames.len() < 14
                && let Some(symbol) = frame.split_once('(').and_then(|(_, rest)| rest.split_once('+').map(|(sym, _)| sym))
            {
                let name = demangle(symbol);
                if !name.starts_with("std::") && !name.starts_with("core::") && !name.starts_with("tokio::") && !name.starts_with("alloc::") {
                    frames.push(name);
                }
            }
            continue;
        }
        flush(&mut current, &mut counts);
        let call = line.split_once(' ').map_or(line, |(_, rest)| rest);
        let kind = call.split('(').next().unwrap_or_default().to_owned();
        let file = if kind == "openat" { call.split('"').nth(1) } else { call.split_once('<').and_then(|(_, r)| r.split('>').next()) }.unwrap_or("?");
        let file = Path::new(file).file_name().map_or(file.to_owned(), |n| n.to_string_lossy().into_owned());
        current = Some((format!("{kind} {file}"), Vec::new()));
    }
    flush(&mut current, &mut counts);
    let mut items: Vec<_> = counts.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1));
    items.into_iter().take(25).map(|(stack, count)| format!("{count:>6}  {stack}\n")).collect()
}

/// The first two stacks of each syscall kind and file, Cassy frames resolved
/// with addr2line against the traced binary.
fn diag_resolved(text: &str) -> String {
    let binary = cas::test_paths::cas_binary();
    let mut records: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        if let Some(frame) = line.trim_start().strip_prefix("> ") {
            if let Some((_, frames)) = records.last_mut() { frames.push(frame.to_owned()); }
            continue;
        }
        let call = line.split_once(' ').map_or(line, |(_, rest)| rest);
        let kind = call.split('(').next().unwrap_or_default().to_owned();
        let file = if kind == "openat" { call.split('"').nth(1) } else { call.split_once('<').and_then(|(_, r)| r.split('>').next()) }.unwrap_or("?");
        records.push((format!("{kind} {}", Path::new(file).file_name().map_or(file.to_owned(), |n| n.to_string_lossy().into_owned())), Vec::new()));
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let picked: Vec<&(String, Vec<String>)> = records.iter().filter(|(head, frames)| {
        let count = seen.entry(head.clone()).or_default();
        *count += 1;
        *count <= 2 && !frames.is_empty() && !head.starts_with("---") && !head.starts_with("<...")
    }).collect();
    let address = |frame: &str| frame.contains("target/debug/cas(").then(|| frame.rsplit('[').next().unwrap_or_default().trim_end_matches(']').to_owned());
    let addresses: Vec<String> = picked.iter().flat_map(|(_, frames)| frames.iter().filter_map(|f| address(f))).collect();
    let output = Command::new("addr2line").arg("-f").arg("-C").arg("-e").arg(&binary).args(&addresses).output();
    let resolved: HashMap<String, String> = match &output {
        Ok(output) => {
            let lines: Vec<String> = String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect();
            addresses.iter().cloned().zip(lines.chunks(2).map(|pair| format!("{} @ {}", pair.first().cloned().unwrap_or_default(), pair.get(1).cloned().unwrap_or_default()))).collect()
        }
        Err(error) => { return format!("addr2line failed: {error}\n"); }
    };
    picked.iter().map(|(head, frames)| {
        let body: String = frames.iter().filter_map(|f| address(f).map(|a| resolved.get(&a).cloned().unwrap_or(a))).filter(|f| !f.starts_with("std::") && !f.starts_with("core::") && !f.starts_with("tokio::") && !f.starts_with("alloc::")).take(18)
            .map(|f| format!("        {}\n", &f[..f.len().min(200)])).collect();
        format!("RESOLVED {head}\n{body}")
    }).collect()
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

fn top<K: std::fmt::Debug, V: Ord + Copy + std::fmt::Display>(items: impl IntoIterator<Item = (K, V)>) -> String {
    let mut items: Vec<_> = items.into_iter().collect();
    items.sort_by(|left, right| right.1.cmp(&left.1));
    items.iter().take(20).map(|(key, value)| format!("    {value:>6}  {key:?}\n")).collect()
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
            "--workers", "0", "--no-worktrees", "--foreground", "--no-phone-home",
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
    while !home.join(format!(".cas/sessions/{LIVE}.json")).is_file() {
        assert!(owned.0[1].try_wait().unwrap().is_none(), "daemon exited during startup\n{}", logs());
        assert!(Instant::now() < deadline, "daemon never registered its session\n{}", logs());
        std::thread::sleep(Duration::from_millis(200));
    }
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

    std::thread::sleep(WARM_UP);
    let (spawn_from, gh_from) = (len(&spawn_log), len(&gh_log));
    let cpu_before = tree_cpu(&[hub_pid, daemon_pid]);
    let databases: Vec<PathBuf> = projects.iter().map(|project| project.join(".cas/cas.db")).chain([home.join(".cas/cas.db")]).collect();
    let rows_before: Vec<_> = databases.iter().map(|db| db_rows(db)).collect();
    let traced_paths = [alpha.join(".cas/cas.db-wal"), alpha.join(".cas/config.toml"), alpha.join(".cas/cas.db")];
    let mut tracers: Vec<Child> = [("hub", hub_pid), ("factory", daemon_pid)].iter().filter_map(|(name, pid)| {
        let mut command = Command::new("sudo");
        command.args(["-n", "strace", "-f", "-k", "-y", "-qq", "-o"]).arg(tools.join(format!("strace-{name}.log")))
            .args(["-e", "trace=openat,write,pwrite64,pwritev,writev,fsync,fdatasync", "-p", &pid.to_string()]);
        for path in &traced_paths { command.arg("-P").arg(path); }
        let child = command.stderr(fs::File::create(tools.join(format!("strace-{name}.err"))).unwrap()).spawn();
        eprintln!("DIAG tracer for {name}: {:?}", child.as_ref().map(|c| c.id()));
        child.ok()
    }).collect();
    std::thread::sleep(Duration::from_secs(5));
    let trace_from: HashMap<&str, usize> = ["hub", "factory"].iter().map(|name| (*name, len(&tools.join(format!("strace-{name}.log"))))).collect();
    counting.store(true, Ordering::SeqCst);
    let started = Instant::now();
    std::thread::sleep(WINDOW);
    counting.store(false, Ordering::SeqCst);
    let minutes = started.elapsed().as_secs_f64() / 60.0;
    let cpu = tree_cpu(&[hub_pid, daemon_pid]) - cpu_before;
    let changed_rows: Vec<_> = databases.iter().zip(&rows_before)
        .flat_map(|(db, before)| db_changes(before, &db_rows(db)).into_iter().map(move |(table, changed)| (format!("{} {table}", db.display()), changed)))
        .collect();
    for tracer in &mut tracers {
        let _ = Command::new("sudo").args(["-n", "pkill", "-INT", "-P", &tracer.id().to_string()]).status();
        let _ = Command::new("sudo").args(["-n", "kill", "-INT", &tracer.id().to_string()]).status();
        let _ = tracer.wait();
    }
    for name in ["hub", "factory"] {
        eprintln!("DIAG {name} strace stderr: {}", fs::read_to_string(tools.join(format!("strace-{name}.err"))).unwrap_or_default());
    }
    let trace_report: String = ["hub", "factory"].iter().map(|name| {
        let path = tools.join(format!("strace-{name}.log"));
        let text = String::from_utf8_lossy(&fs::read(&path).unwrap_or_default()[trace_from.get(name).copied().unwrap_or(0)..]).into_owned();
        format!("DIAG stacks for {name}:\n{}\n{}", diag_stacks(&text), diag_resolved(&text))
    }).collect();
    eprintln!("{trace_report}");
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
         database rows changed:\n{}",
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
    );
    eprintln!("{report}");

    assert!(hub_alive && daemon_alive, "hub alive {hub_alive}, daemon alive {daemon_alive}\n{report}\n{}", logs());
    assert!(
        window_polls.len() >= 3 * (WINDOW.as_secs() / POLL_EVERY.as_secs() - 1) as usize
            && window_polls.iter().all(|(_, _, status)| *status == 200),
        "the Commander poll must succeed for the window to mean anything: {window_polls:?}\n{report}\n{}", logs()
    );
    assert!(rate(spawns.len() as f64) <= idle::SPAWNS_PER_MIN as f64, "{report}");
    assert!(rate(counts.writes as f64) <= idle::WRITES_PER_MIN as f64, "{report}");
    assert!(rate(counts.opens as f64) <= idle::OPENS_PER_MIN as f64, "{report}");
    assert!(rate(gh_calls.len() as f64) <= idle::GH_CALLS_PER_MIN as f64, "{report}");
    assert!(cpu / minutes <= idle::CPU_SECS_PER_MIN, "{report}");
}
