//! cas-c24e: the GitHub API budget.
//!
//! Every `gh` run through `bounded_process` is counted: one line per call
//! (caller file:line, endpoint class, milliseconds, exit code) in the
//! machine's `~/.cas/logs/gh-calls-<date>.tsv`, and `cas doctor` prints the
//! last hour's top callers. One user token serves every Cassy process on both
//! machines, so a rate-limit response sets a shared backoff stamp and every
//! Cassy `gh` call on this machine fails fast until it expires, instead of
//! each caller retrying into the limit.
use std::ffi::OsStr;
use std::io::Write;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::bounded_process::Command;
use crate::footprint_budget::note_write;
use crate::fs_stamp::{self, atomic_write};

/// How long every caller stays off GitHub after a rate-limit response.
/// GitHub asks secondary-limit clients to wait at least a minute.
pub const BACKOFF: Duration = Duration::from_secs(120);
/// The longest a spent hourly quota holds callers off: its reset is at most
/// an hour away.
const QUOTA_WINDOW: Duration = Duration::from_secs(3600);
const QUOTA_REFUSAL: &str = "GitHub API quota exhausted";
const BACKOFF_REFUSAL: &str = "GitHub rate-limit backoff";
const UNAUTHENTICATED: &str = "GitHub credential unavailable";
const STAMP: &str = "gh-backoff";
/// Beside the stamp, so an older binary still reads the stamp as one number.
const CAUSE: &str = "gh-backoff.cause";
const LOG_PREFIX: &str = "gh-calls-";
const LOG_RETENTION_DAYS: i64 = 7;
const BACKGROUND_CALL_INTERVAL_SECS: u64 = 3;
const BACKGROUND_BURST: u64 = 30;
const BACKGROUND_NEXT: &str = "gh-background.next";
const BACKGROUND_REFUSAL: &str = "GitHub background polling budget";
const TEMPFAIL_EXIT: i32 = 75;
/// The ledger outcome of a conditional read GitHub answered 304.
const NOT_MODIFIED: &str = "304";

/// The machine's `~/.cas`: the token, and so the limit, is per user.
fn cas_home() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".cas"))
}

fn now_secs() -> u64 {
    if crate::in_unit_test_process()
        && let Some(now) = std::env::var("CAS_TEST_GH_BUDGET_NOW").ok().and_then(|value| value.parse().ok())
    {
        return now;
    }
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

thread_local! {
    static BACKGROUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Held by a standing poll (the CI watch, the history sync, a merge alert's
/// CI read): the `gh` calls this thread makes while it lives are background.
/// Every other call is priority (merge admission, release, bug filing).
#[must_use]
pub struct Background(bool);

pub fn background() -> Background {
    Background(BACKGROUND.with(|flag| flag.replace(true)))
}

impl Drop for Background {
    fn drop(&mut self) {
        BACKGROUND.with(|flag| flag.set(self.0));
    }
}

// The first session that could not make progress gets room for an origin,
// a page, a SHA and its check on the next refill. Other calls can spend the
// rest. Expire abandoned turns after two normal watcher intervals.
thread_local! {
    static CI_SESSION: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

pub struct CiTurn(Option<u64>);

pub fn ci_turn(session: &str) -> CiTurn {
    CiTurn(CI_SESSION.with(|id| id.replace(Some(fnv(session.as_bytes())))))
}

impl Drop for CiTurn {
    fn drop(&mut self) {
        CI_SESSION.with(|id| id.set(self.0));
    }
}

fn waiters(home: &Path) -> Vec<(u64, u64)> {
    let mut queue: Vec<(u64, u64)> = std::fs::read(home.join("gh-ci-waiters")).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let now = now_secs();
    queue.retain(|(_, at)| now.saturating_sub(*at) < 120);
    queue
}

fn protected_slots(home: &Path) -> u64 {
    match waiters(home).first() {
        Some(&(head, _)) if CI_SESSION.with(|id| id.get()) != Some(head) => 4,
        _ => 0,
    }
}

fn update_waiters(home: &Path, waiting: bool) -> anyhow::Result<()> {
    let Some(session) = CI_SESSION.with(|id| id.get()) else { return Ok(()) };
    let mut queue = waiters(home);
    let index = queue.iter().position(|(id, _)| *id == session);
    match (waiting, index) {
        (true, None) => queue.push((session, now_secs())),
        (true, Some(index)) => queue[index].1 = now_secs(),
        (false, Some(index)) => { queue.remove(index); }
        (false, None) => return Ok(()),
    }
    atomic_write(&home.join("gh-ci-waiters"), &serde_json::to_string(&queue)?)
}

pub fn ci_waiting(waiting: bool) {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() { return; }
    let Some(home) = cas_home() else { return };
    if !waiting && !home.join("gh-ci-waiters").exists() { return; }
    if let Ok(_held) = background_lock(&home) {
        let _ = update_waiters(&home, waiting);
    }
}

/// Burst slots still available. The reservation under the shared lock is
/// authoritative if another poll spends a slot between planning and launch.
pub fn background_slots() -> u64 {
    let next = cas_home().and_then(|home| std::fs::read_to_string(home.join(BACKGROUND_NEXT)).ok())
        .and_then(|stamp| stamp.parse::<u64>().ok()).unwrap_or_default();
    let used = next.saturating_sub(now_secs()).div_ceil(BACKGROUND_CALL_INTERVAL_SECS);
    BACKGROUND_BURST.saturating_sub(used + cas_home().map_or(0, |home| protected_slots(&home)))
}

pub fn background_refill(interval: Duration) -> u64 {
    interval.as_secs() / BACKGROUND_CALL_INTERVAL_SECS
}

fn background_lock(home: &Path) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(home)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("gh-background.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    Ok(lock)
}

fn reserve_background_call() -> anyhow::Result<bool> {
    let home = cas_home().ok_or_else(|| anyhow::anyhow!("Cassy home is unavailable"))?;
    let _held = background_lock(&home)?;

    let now = now_secs();
    let path = home.join(BACKGROUND_NEXT);
    let next: u64 = match std::fs::read_to_string(&path) {
        Ok(value) => value.parse()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => now,
        Err(error) => return Err(error.into()),
    };
    let reserved_until = next.max(now).saturating_add(BACKGROUND_CALL_INTERVAL_SECS);
    if reserved_until - now > (BACKGROUND_BURST - protected_slots(&home)) * BACKGROUND_CALL_INTERVAL_SECS {
        update_waiters(&home, true)?;
        return Ok(false);
    }
    atomic_write(&path, &reserved_until.to_string())?;
    Ok(true)
}

/// One `gh` invocation being measured.
pub struct GhCall {
    caller: String,
    class: String,
    started: Instant,
    background: bool,
    agent: String,
    program: PathBuf,
}

/// Who spends a call (cas-2c0b8): the agent this process serves, else the
/// daemon's standing polls, else a CLI run.
fn agent(background: bool) -> String {
    match std::env::var("CAS_AGENT_NAME").ok().map(|name| name.trim().to_string()).filter(|name| !name.is_empty()) {
        Some(name) => name,
        None if background => "daemon".into(),
        None => "cli".into(),
    }
}

impl GhCall {
    /// `None` unless `command` runs the GitHub CLI.
    pub fn start(command: &Command, caller: &Location<'_>) -> Option<Self> {
        // Unit tests run `gh` stubs; only a test that opts in is measured,
        // so no test writes the real machine's log or obeys its backoff.
        if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
            return None;
        }
        let program = Path::new(command.get_program());
        let gh = crate::github_repo::gh_binary();
        if program.file_name() != Some(OsStr::new("gh")) && program != gh {
            return None;
        }
        let file = caller.file().rsplit_once("src/").map_or(caller.file(), |(_, file)| file);
        let background = BACKGROUND.with(std::cell::Cell::get);
        Some(Self {
            caller: format!("{file}:{}", caller.line()),
            class: endpoint_class(&command.get_args().collect::<Vec<_>>()),
            started: Instant::now(),
            background,
            agent: agent(background),
            program: program.to_path_buf(),
        })
    }

    pub fn refused_output(&self) -> Option<Output> {
        if self.class == "api rate_limit" || self.class.starts_with("auth ") {
            return None;
        }
        let (outcome, message) = if let Some(remaining) = backoff_for(|| self.class.clone()) {
            ("backoff", refusal(remaining))
        } else if self.background {
            let reason = match reserve_background_call() {
                Ok(true) => return None,
                Ok(false) => "exhausted",
                Err(_) => "unavailable",
            };
            (
                "throttled",
                format!("{BACKGROUND_REFUSAL} {reason}. Cassy retries on the next poll."),
            )
        } else {
            return None;
        };
        record_line(&self.agent, &self.caller, &self.class, 0, outcome);
        Some(failed_output(message))
    }

    /// Records the call; a rate-limit response arms the hold and comes back
    /// as the same reset-bearing refusal every held call gets. One that came
    /// from a call `gh` sent without a credential arms nothing (cas-5f03).
    pub fn finish<E>(self, result: Result<Output, E>) -> Result<Output, E> {
        let ms = self.started.elapsed().as_millis();
        let limit = result
            .as_ref()
            .ok()
            .filter(|output| !output.status.success())
            .and_then(|output| rate_limit_kind(output, &self.class));
        let wait = limit.map(|limit| (limit, quota_wait(&self.program, limit)));
        let outcome = match (&result, wait) {
            (_, Some((_, None))) => "unauthenticated".to_string(),
            (_, Some((limit, Some(wait)))) => {
                arm(wait, Some((limit, &self.class, &self.caller)));
                "rate-limited".to_string()
            }
            (Ok(output), None) if output.status.success() => "ok".to_string(),
            // GitHub does not count a 304 against the quota (cas-2c0b8).
            (Ok(output), None) if String::from_utf8_lossy(&output.stderr).trim() == "gh: HTTP 304" => NOT_MODIFIED.to_string(),
            (Ok(output), None) => format!("exit {}", output.status.code().unwrap_or(-1)),
            (Err(_), None) => "error".to_string(),
        };
        record_line(&self.agent, &self.caller, &self.class, ms, &outcome);
        match wait {
            Some((_, Some(_))) => Ok(failed_output(refusal(backoff_remaining().unwrap_or(BACKOFF)))),
            Some((_, None)) => result.map(|output| self.without_credential(output)),
            None => result,
        }
    }

    /// GitHub's anonymous refusal, which can name this machine's address,
    /// replaced by what failed and how to supply the missing credential.
    fn without_credential(&self, output: Output) -> Output {
        let message = format!(
            "{UNAUTHENTICATED}: `{}` from {} reached GitHub without a credential and was refused. \
             No machine-wide hold was set, so authenticated Cassy processes keep their quota. \
             Supply GH_TOKEN or GITHUB_TOKEN to this process, or repair `gh auth login` for its user.",
            self.class, self.caller
        );
        Output { stderr: message.into_bytes(), ..output }
    }
}

/// `Command::output` for a `gh` call site outside `bounded_process`: the
/// same budget log, backoff and process-group bound (cas-c24e).
#[track_caller]
pub fn output(command: &mut Command, timeout: Duration) -> std::io::Result<Output> {
    use crate::bounded_process::{BoundedCommandError, Deadline, run_command};
    run_command(command, Deadline::after(timeout), timeout).map_err(|error| match error {
        BoundedCommandError::TimedOut => std::io::Error::new(std::io::ErrorKind::TimedOut, "gh timed out"),
        BoundedCommandError::Io => std::io::Error::new(std::io::ErrorKind::NotFound, "gh could not start"),
    })
}

/// A spent core or GraphQL quota stays spent until GitHub's reset,
/// read from the free `rate_limit` endpoint, so callers wait for it instead
/// of probing every two minutes into a refusal. A secondary limit, or an
/// unreadable reset, keeps [`BACKOFF`].
///
/// `None` when `gh` holds no credential (cas-5f03): the limit it hit is this
/// process's anonymous allowance, not the user's quota, and a machine-wide
/// hold would stop authenticated processes that still have quota.
fn quota_wait(program: &Path, limit: Limit) -> Option<Duration> {
    let resource = match limit {
        Limit::Core => "core",
        Limit::GraphQl => "graphql",
        Limit::Secondary => return Some(BACKOFF),
    };
    let Some(answer) = rate_limit(program) else { return Some(BACKOFF) };
    if unauthenticated(&answer) {
        return None;
    }
    Some(budget(&answer, resource).map_or(BACKOFF, |quota| {
        Duration::from_secs(quota.reset.saturating_sub(now_secs())).clamp(BACKOFF, QUOTA_WINDOW)
    }))
}

/// One of GitHub's hourly quotas for this user, as its free `rate_limit`
/// endpoint reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreBudget {
    pub remaining: u64,
    pub limit: u64,
    pub reset: u64,
}

fn quota(program: &Path, resource: &str) -> Option<CoreBudget> {
    budget(&rate_limit(program)?, resource)
}

/// The free `rate_limit` answer. Only an authenticated answer is kept for
/// other processes to name in their refusals: an anonymous one describes
/// this process alone (cas-5f03).
fn rate_limit(program: &Path) -> Option<serde_json::Value> {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return None;
    }
    let timeout = Duration::from_secs(5);
    let mut command = Command::new(program);
    command.args(["api", "rate_limit"]);
    let output =
        crate::bounded_process::run_command(&mut command, crate::bounded_process::Deadline::after(timeout), timeout)
            .ok()
            .filter(|output| output.status.success())?;
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    if !unauthenticated(&answer) {
        remember(RATE_LIMIT_KEY, &output.stdout);
    }
    Some(answer)
}

fn budget(answer: &serde_json::Value, resource: &str) -> Option<CoreBudget> {
    let field = |name: &str| answer["resources"][resource][name].as_u64();
    Some(CoreBudget { remaining: field("remaining")?, limit: field("limit")?, reset: field("reset")? })
}

/// GitHub grants an anonymous caller no GraphQL quota at all.
fn unauthenticated(answer: &serde_json::Value) -> bool {
    answer["resources"]["graphql"]["limit"].as_u64() == Some(0)
}

fn refusal(remaining: Duration) -> String {
    let cause = backoff_cause();
    if let Some(cause) = cause.as_ref().filter(|cause| cause.limit != Limit::Secondary) {
        let until = chrono::DateTime::from_timestamp((now_secs() + remaining.as_secs()) as i64, 0).unwrap_or_default();
        return format!(
            "{QUOTA_REFUSAL} until {} ({} quota, spent at `{}` from {}): not sent; Cassy retries after the reset",
            fs_stamp::eastern_time(until),
            cause.limit.name(),
            cause.class,
            cause.caller
        );
    }
    let origin = cause.map_or_else(
        || "after a rate-limit response on this machine".to_string(),
        |cause| {
            format!(
                "armed {}s ago by GitHub's {} rate limit on `{}` from {}; held calls do not extend it",
                now_secs().saturating_sub(cause.armed_at),
                cause.limit.name(),
                cause.class,
                cause.caller
            )
        },
    );
    format!(
        "{BACKOFF_REFUSAL}: not sent; rate limited until {}; Cassy retries GitHub in {}s ({origin})",
        eastern_time(rate_limited_until(now_secs() + remaining.as_secs())),
        remaining.as_secs().max(1)
    )
}

/// The later of the local backoff and GitHub's core reset when the last
/// `/rate_limit` read found no requests left.
fn rate_limited_until(backoff_until: u64) -> u64 {
    remembered_core_budget()
        .filter(|core| core.remaining == 0)
        .map_or(backoff_until, |core| core.reset.max(backoff_until))
}

pub fn eastern_time(unix_secs: u64) -> String {
    chrono::DateTime::from_timestamp(unix_secs as i64, 0)
        .map_or_else(|| "an unknown time".into(), fs_stamp::eastern_time)
}

const RATE_LIMIT_KEY: &str = "rate_limit";

fn parse_core_budget(bytes: &[u8]) -> Option<CoreBudget> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let core = &value["resources"]["core"];
    Some(CoreBudget {
        limit: core["limit"].as_u64()?,
        remaining: core["remaining"].as_u64()?,
        reset: core["reset"].as_u64()?,
    })
}

/// Read the core budget from `/rate_limit`, which costs no request, and keep
/// it for every `gh` caller on the machine to name in its refusals.
pub fn read_core_budget() -> Option<CoreBudget> {
    quota(&crate::github_repo::gh_binary(), "core")
}

pub fn remembered_core_budget() -> Option<CoreBudget> {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return None;
    }
    let path = cas_home()?.join("gh-cache").join(format!("{}.json", cache_name(RATE_LIMIT_KEY)));
    let modified = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
    let core = parse_core_budget(&std::fs::read(path).ok()?)?;
    let valid = if core.remaining < crate::footprint_budget::GH_CORE_REMAINING_FLOOR {
        now_secs() < core.reset
    } else {
        modified.elapsed().ok()? < Duration::from_secs(600)
    };
    valid.then_some(core)
}

/// Which of GitHub's limits answered a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Core,
    GraphQl,
    Secondary,
}

impl Limit {
    /// Whether a call of `class` spends what this limit ran out of: the core
    /// quota holds REST calls, the GraphQL quota GraphQL ones, and a secondary
    /// limit every call.
    fn holds(self, class: &str) -> bool {
        match self {
            Self::Core => !graphql_class(class),
            Self::GraphQl => graphql_class(class),
            Self::Secondary => true,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::GraphQl => "GraphQL",
            Self::Secondary => "secondary",
        }
    }
}

/// The GitHub response that armed the standing backoff (cas-86d6).
#[derive(Debug, PartialEq, Eq)]
pub struct Cause {
    pub limit: Limit,
    pub class: String,
    pub caller: String,
    pub armed_at: u64,
}

/// The locked reservation failed before launch. A remote 429 also returns
/// a temporary failure, but it has already spent a call.
pub fn background_refusal(output: &Output) -> Option<String> {
    local_refusal(output).filter(|message| message.starts_with(BACKGROUND_REFUSAL))
}

pub fn local_refusal(output: &Output) -> Option<String> {
    (output.status.code() == Some(TEMPFAIL_EXIT))
        .then(|| String::from_utf8_lossy(&output.stderr).trim().to_string())
        .filter(|text| {
            [BACKOFF_REFUSAL, QUOTA_REFUSAL, BACKGROUND_REFUSAL].iter().any(|prefix| text.starts_with(prefix))
        })
}

#[cfg(unix)]
fn failed_output(stderr: String) -> Output {
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw(TEMPFAIL_EXIT << 8);
    Output { status, stdout: Vec::new(), stderr: stderr.into_bytes() }
}

#[cfg(not(unix))]
fn failed_output(stderr: String) -> Output {
    use std::os::windows::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw(TEMPFAIL_EXIT as u32);
    Output { status, stdout: Vec::new(), stderr: stderr.into_bytes() }
}

/// GitHub's own refusal phrases on `gh`'s stderr: core ("API rate limit
/// exceeded"), secondary ("secondary rate limit") and GraphQL ("already
/// exceeded", `RATE_LIMITED`). Response bodies on stdout are never read.
/// The generic phrase on a GraphQL call is the GraphQL quota (cas-5f03).
fn rate_limit_kind(output: &Output, class: &str) -> Option<Limit> {
    let text = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let has = |phrase: &str| text.contains(phrase);
    if has("secondary rate limit") {
        Some(Limit::Secondary)
    } else if has("api rate limit already exceeded") || has("rate_limited") {
        Some(Limit::GraphQl)
    } else if has("api rate limit exceeded") {
        Some(if graphql_class(class) { Limit::GraphQl } else { Limit::Core })
    } else {
        None
    }
}

/// A failure message that carries GitHub's rate-limit refusal or this
/// machine's backoff refusal, as opposed to an auth or transport failure.
pub fn names_rate_limit(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    ["github rate-limit backoff", "github api quota exhausted", "api rate limit exceeded", "api rate limit already exceeded", "secondary rate limit", "rate_limited"]
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// cas-c24e: one answer per `key` per `ttl` for every Cassy process on this
/// machine (the merge-queue listing). The first caller past the TTL fetches
/// under a file lock; the others read its answer. Failures are not cached.
pub fn shared_read<E>(
    key: &str,
    ttl: Duration,
    fetch: impl FnOnce() -> Result<Vec<u8>, E>,
) -> Result<Vec<u8>, E> {
    shared_read_by(key, |_| ttl, fetch)
}

/// [`shared_read`] where the cached answer decides how long it stays fresh
/// (cas-0bc1): `ttl_for` sees the bytes and returns their lifetime, so a
/// commit's unfinished checks can be re-read in three minutes and its finished
/// ones in ten.
pub fn shared_read_by<E>(
    key: &str,
    ttl_for: impl Fn(&[u8]) -> Duration,
    fetch: impl FnOnce() -> Result<Vec<u8>, E>,
) -> Result<Vec<u8>, E> {
    shared_observation(key, UNIX_EPOCH, ttl_for, fetch).map(|(bytes, _)| bytes)
}

/// Bind the observation time to the same file as its body. A concurrent
/// replacement must not give an old answer the timestamp of a newer one.
fn shared_observation<E>(
    key: &str,
    since: SystemTime,
    ttl_for: impl Fn(&[u8]) -> Duration,
    fetch: impl FnOnce() -> Result<Vec<u8>, E>,
) -> Result<(Vec<u8>, SystemTime), E> {
    let read = || {
        let started = SystemTime::now();
        fetch().map(|bytes| (bytes, started))
    };
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return read();
    }
    let Some(dir) = cas_home().map(|home| home.join("gh-cache")) else { return read() };
    let name = cache_name(key);
    let path = dir.join(format!("{name}.json"));
    let fresh = || {
        use std::io::Read;
        let mut file = std::fs::File::open(&path).ok()?;
        let observed = file.metadata().ok()?.modified().ok()?;
        if observed < since { return None; }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        (observed.elapsed().ok()? < ttl_for(&bytes)).then_some((bytes, observed))
    };
    if let Some(answer) = fresh() {
        return Ok(answer);
    }
    let _ = std::fs::create_dir_all(&dir);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{name}.lock")));
    let _held = lock.ok().filter(|file| fs2::FileExt::lock_exclusive(file).is_ok());
    if let Some(answer) = fresh() {
        return Ok(answer);
    }
    let (bytes, observed) = read()?;
    remember_at(key, &bytes, observed);
    let _ = std::fs::remove_file(path.with_extension("prior"));
    Ok((bytes, observed))
}

/// A conditional GitHub read's answer (cas-2c0b8).
pub enum Conditional {
    Modified { body: Vec<u8>, etag: Option<String> },
    /// 304: the stored answer is still current, at no quota cost.
    NotModified,
}

/// [`shared_read_by`] whose refresh sends the stored answer's ETag as
/// `If-None-Match` (cas-2c0b8). GitHub answers an unchanged resource 304 and
/// does not count it against the quota; the stored answer is then shared for
/// another lifetime. `fetch` gets the ETag only when its answer is stored.
pub fn conditional_read_by<E>(
    key: &str,
    ttl_for: impl Fn(&[u8]) -> Duration,
    fetch: impl FnOnce(Option<&str>) -> Result<Conditional, E>,
) -> Result<Vec<u8>, E> {
    conditional_read_since(key, UNIX_EPOCH, ttl_for, fetch).map(|(bytes, _)| bytes)
}

/// Only reuse an answer validated since the observation it depends on.
/// A 304 advances the observation time just like a new body.
pub fn conditional_read_since<E>(
    key: &str,
    since: SystemTime,
    ttl_for: impl Fn(&[u8]) -> Duration,
    fetch: impl FnOnce(Option<&str>) -> Result<Conditional, E>,
) -> Result<(Vec<u8>, SystemTime), E> {
    shared_observation(key, since, ttl_for, || {
        let stored = stored_with_etag(key);
        match fetch(stored.as_ref().map(|(_, etag)| etag.as_str()))? {
            Conditional::NotModified => Ok(stored.map(|(body, _)| body).unwrap_or_default()),
            Conditional::Modified { body, etag } => {
                // Under the read's lock, before the body lands: the tag names
                // its body by hash, so a torn write is never sent.
                if let Some(path) = etag_path(key) {
                    let _ = match etag {
                        Some(etag) => std::fs::write(path, format!("{:016x}\t{etag}", fnv(&body))),
                        None => std::fs::remove_file(path),
                    };
                }
                Ok(body)
            }
        }
    })
}

fn etag_path(key: &str) -> Option<PathBuf> {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return None;
    }
    Some(cas_home()?.join("gh-cache").join(format!("{}.etag", cache_name(key))))
}

/// The stored answer and its ETag, when the tag names this body.
fn stored_with_etag(key: &str) -> Option<(Vec<u8>, String)> {
    let path = etag_path(key)?;
    let tag = std::fs::read_to_string(&path).ok()?;
    let (hash, etag) = tag.split_once('\t')?;
    let body = std::fs::read(path.with_extension("json"))
        .or_else(|_| std::fs::read(path.with_extension("prior"))).ok()?;
    (hash == format!("{:016x}", fnv(&body))).then(|| (body, etag.to_string()))
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3))
}

/// `gh api --include` output split into its status, ETag and body. Output
/// without a status line is all body.
pub fn included(stdout: &[u8]) -> (Option<u16>, Option<String>, &[u8]) {
    if !stdout.starts_with(b"HTTP/") {
        return (None, None, stdout);
    }
    let split = stdout.windows(4).position(|window| window == b"\r\n\r\n").map(|at| (at, at + 4))
        .or_else(|| stdout.windows(2).position(|window| window == b"\n\n").map(|at| (at, at + 2)));
    let (head, body) = split.map_or((stdout, &[][..]), |(end, start)| (&stdout[..end], &stdout[start..]));
    let head = String::from_utf8_lossy(head);
    let status = head.lines().next().and_then(|line| line.split_whitespace().nth(1)).and_then(|code| code.parse().ok());
    let etag = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("etag").then(|| value.trim().to_string())
    });
    (status, etag, body)
}

/// cas-cf7d: keep one answer under `key` for [`remembered`] to return,
/// including a failure, which [`shared_read_by`] never shares.
pub fn remember(key: &str, bytes: &[u8]) {
    remember_at(key, bytes, SystemTime::now());
}

fn remember_at(key: &str, bytes: &[u8], observed: SystemTime) {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return;
    }
    let Some(dir) = cas_home().map(|home| home.join("gh-cache")) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let name = cache_name(key);
    let staging = dir.join(format!("{name}.{}", std::process::id()));
    // A subscription created while the request was in flight must revalidate.
    if let Ok(mut file) = std::fs::File::create(&staging)
        && file.write_all(bytes).is_ok()
        && file.set_modified(observed).is_ok()
    {
        let _ = std::fs::rename(&staging, dir.join(format!("{name}.json")));
    }
}

/// The answer [`remember`] kept under `key`, while it is under `ttl` old.
pub fn remembered(key: &str, ttl: Duration) -> Option<Vec<u8>> {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return None;
    }
    let path = cas_home()?.join("gh-cache").join(format!("{}.json", cache_name(key)));
    let age = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok()?.elapsed().ok()?;
    if age < ttl { std::fs::read(path).ok() } else { None }
}

/// A fixed-length file name per key: distinct keys never share a file, and a
/// long key never exceeds the file system's name limit.
fn cache_name(key: &str) -> String {
    format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(key.as_bytes()))
}

/// Drop one shared answer so the next reader fetches (cas-0bc1).
pub fn invalidate(key: &str) {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return;
    }
    if let Some(dir) = cas_home().map(|home| home.join("gh-cache")) {
        let path = dir.join(format!("{}.json", cache_name(key)));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("prior"));
    }
}

/// How long a commit's unfinished check-runs answer is shared, and so how long
/// a commit GitHub does not have stays remembered (cas-cf7d).
pub const UNFINISHED_CHECK_RUNS_TTL: Duration = Duration::from_secs(180);

pub fn check_runs_ttl(bytes: &[u8], unfinished: Duration) -> Duration {
    let finished = serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|answer| {
        answer["check_runs"].as_array().is_some_and(|runs| {
            !runs.is_empty() && runs.iter().all(|run| run["status"] == "completed" && run["conclusion"].is_string())
        })
    });
    if finished { Duration::from_secs(600) } else { unfinished }
}

/// A shared answer's lifetime less up to a tenth, by a fixed share of its key
/// (cas-a9eb): answers cached in one poll expire spread over that tenth, not
/// together in one later poll. It only shortens, so no refresh comes after
/// `ttl`, and a zero lifetime stays zero.
pub fn jittered(ttl: Duration, key: &str) -> Duration {
    let share = key.bytes().fold(0u32, |hash, byte| hash.wrapping_mul(31).wrapping_add(u32::from(byte))) % 100;
    ttl.mul_f64(1.0 - f64::from(share) / 1000.0)
}

pub fn ci_host() -> String {
    std::env::var("GH_HOST").ok().filter(|host| !host.is_empty()).unwrap_or_else(|| "github.com".into())
}

/// Share watcher answers only within the same gh host and credential context.
/// A gh auth switch rewrites hosts.yml even when the token lives in a keyring.
pub fn ci_cache_key(key: &str) -> String {
    ci_cache_key_for_host(key, &ci_host())
}

pub fn ci_cache_key_for_host(key: &str, host: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(host.as_bytes());
    digest.update([0]);
    for name in ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"] {
        digest.update(std::env::var_os(name).unwrap_or_default().as_encoded_bytes());
        digest.update([0]);
    }
    let config = std::env::var_os("GH_CONFIG_DIR").map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(|dir| PathBuf::from(dir).join("gh")))
        .or_else(|| dirs::home_dir().map(|dir| dir.join(".config/gh")));
    if let Some(dir) = config {
        digest.update(dir.as_os_str().as_encoded_bytes());
        if let Ok(stamp) = std::fs::metadata(dir.join("hosts.yml")).and_then(|meta| meta.modified()) {
            digest.update(format!("{stamp:?}"));
        }
    }
    format!("{key} {:x}", digest.finalize())
}

/// Keep a pending standing read at its original age only for the same
/// (run, attempt, suite) set. A newer check fetch wins the race.
pub fn fence_check_runs(
    repo: &str, sha: &str, observed: SystemTime, attempts: &[(u64, u64, u64)],
    pending: impl FnOnce(&[u8]) -> bool,
) {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() { return; }
    let Some(dir) = cas_home().map(|home| home.join("gh-cache")) else { return };
    let key = check_runs_key(repo, sha, &ci_host());
    let name = cache_name(&key);
    let path = dir.join(format!("{name}.json"));
    let lock = dir.join(format!("{name}.lock"));
    if !path.exists() && !lock.exists() { return; }
    let Ok(mut held) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock) else { return };
    if fs2::FileExt::lock_exclusive(&held).is_err() { return; }
    // The lock belongs to this check key across both listing paths. Keep
    // attempt identity here without touching the check body's timestamp.
    type Observation = (SystemTime, Vec<(u64, u64, u64)>);
    let previous = std::fs::read(&lock).ok().and_then(|bytes| serde_json::from_slice::<Observation>(&bytes).ok());
    if previous.as_ref().is_some_and(|(time, _)| *time > observed) { return; }
    let same = previous.as_ref().is_some_and(|(_, runs)| runs == attempts);
    if previous.as_ref().is_none_or(|(time, _)| *time < observed) && held.set_len(0).is_ok() {
        let _ = serde_json::to_writer(&mut held, &(observed, attempts));
    }
    if std::fs::metadata(&path).and_then(|meta| meta.modified()).is_ok_and(|time| time < observed) {
        // A suite identifies the initial attempt. Reruns can reuse it.
        let initial = previous.is_none() && attempts.iter().all(|(_, attempt, _)| *attempt == 1);
        if !attempts.is_empty() && (same || initial) && std::fs::read(&path).is_ok_and(|bytes| pending(&bytes)) {
            return;
        }
        if path.with_extension("etag").exists() {
            let _ = std::fs::rename(&path, path.with_extension("prior"));
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The shared key of one commit's check-runs answer, for every reader.
pub fn check_runs_key(repo: &str, sha: &str, host: &str) -> String {
    ci_cache_key_for_host(&format!("check-runs {repo} {sha}"), host)
}

pub fn stored_check_runs(repo: &str, sha: &str) -> Option<Vec<u8>> {
    let name = cache_name(&check_runs_key(repo, sha, "github.com"));
    std::fs::read(cas_home()?.join("gh-cache").join(format!("{name}.json"))).ok()
}

/// A stable, id-free name for what a call asks GitHub for.
pub fn endpoint_class(args: &[&OsStr]) -> String {
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    match words.as_slice() {
        ["api", "graphql", ..] => {
            let query = args.iter().find_map(|a| a.strip_prefix("query=")).unwrap_or("");
            format!("api graphql {}", graphql_fields(query))
        }
        ["api", rest @ ..] => {
            // The path, not an HTTP method or a `-f key=value` field.
            let path = rest
                .iter()
                .find(|a| !a.chars().all(|c| c.is_ascii_uppercase()) && (a.contains('/') || !a.contains('=')))
                .copied()
                .unwrap_or("?");
            format!("api {}", mask_path(path.split('?').next().unwrap_or(path)))
        }
        [group, verb, ..] => format!("{group} {verb}"),
        [group] => (*group).to_string(),
        [] => "gh".to_string(),
    }
}

/// Whether a call of `class` spends the GraphQL quota: `gh api graphql`, and
/// `gh pr`, `gh repo` and `gh issue`, which read through GraphQL.
fn graphql_class(class: &str) -> bool {
    class.starts_with("api graphql") || ["pr ", "repo ", "issue "].iter().any(|group| class.starts_with(group))
}

/// The first two top-level field names of a query, e.g. `repository.pullRequests`.
fn graphql_fields(query: &str) -> String {
    let Some(body) = query.split_once('{').map(|(_, body)| body) else { return "?".into() };
    let (mut depth, mut word, mut fields) = (0, String::new(), Vec::new());
    for ch in body.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 && (c.is_ascii_alphanumeric() || c == '_') => {
                word.push(c);
                continue;
            }
            _ => {}
        }
        if !word.is_empty() {
            fields.push(std::mem::take(&mut word));
            if fields.len() == 2 {
                break;
            }
        }
    }
    if fields.is_empty() { "?".into() } else { fields.join(".") }
}

/// `repos/o/r/commits/<sha>/check-runs` -> `repos/:repo/commits/:id/check-runs`.
fn mask_path(path: &str) -> String {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        if parts[i] == "repos" && parts.len() > i + 2 {
            out.push("repos/:repo".to_string());
            i += 3;
            continue;
        }
        let part = parts[i];
        let id = part.chars().all(|c| c.is_ascii_digit())
            || (part.len() >= 7 && part.chars().all(|c| c.is_ascii_hexdigit()));
        out.push(if id { ":id".into() } else { part.to_string() });
        i += 1;
    }
    out.join("/")
}

fn read_stamp() -> Option<u64> {
    std::fs::read_to_string(cas_home()?.join(STAMP)).ok()?.trim().parse().ok()
}

pub fn backoff_remaining() -> Option<Duration> {
    let until = read_stamp()?;
    let now = now_secs();
    (until > now).then(|| Duration::from_secs(until - now))
}

/// Allow a standing watcher to defer before submitting a known-held call.
pub fn backoff_for(class: impl FnOnce() -> String) -> Option<Duration> {
    if crate::in_unit_test_process() && std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return None;
    }
    backoff_remaining().filter(|_| backoff_cause().is_none_or(|cause| cause.limit.holds(&class())))
}

/// What armed the standing backoff, or `None` when none stands or its stamp
/// was written without a cause (an older binary, or [`set_backoff`]).
pub fn backoff_cause() -> Option<Cause> {
    let until = read_stamp().filter(|until| *until > now_secs())?;
    let text = std::fs::read_to_string(cas_home()?.join(CAUSE)).ok()?;
    let mut fields = text.trim_end().split('\t');
    let (cause_until, armed_at, limit, class, caller) =
        (fields.next()?, fields.next()?, fields.next()?, fields.next()?, fields.next()?);
    let limit = [Limit::Core, Limit::GraphQl, Limit::Secondary].into_iter().find(|l| l.name() == limit)?;
    let armed_at = armed_at.parse().ok()?;
    // A cause names its own stamp: a later stamp without one is not blamed on it.
    (cause_until.parse::<u64>().ok()? == until).then(|| Cause {
        limit,
        class: class.to_string(),
        caller: caller.to_string(),
        armed_at,
    })
}

pub fn set_backoff(duration: Duration) {
    arm(duration, None);
}

/// Write the stamp, after the cause that names it so no reader sees a stamp
/// whose cause is still the previous arm's.
fn arm(duration: Duration, cause: Option<(Limit, &str, &str)>) {
    let Some(home) = cas_home() else { return };
    let _ = std::fs::create_dir_all(&home);
    let now = now_secs();
    let until = now + duration.as_secs();
    let write = |name: &str, text: String| {
        let staging = home.join(format!("{name}.{}", std::process::id()));
        if std::fs::write(&staging, text).is_ok() {
            let _ = std::fs::rename(&staging, home.join(name));
        }
    };
    if let Some((limit, class, caller)) = cause {
        write(CAUSE, format!("{until}\t{now}\t{}\t{class}\t{caller}", limit.name()));
    }
    write(STAMP, until.to_string());
}

fn log_path(date: chrono::NaiveDate) -> Option<PathBuf> {
    Some(cas_home()?.join("logs").join(format!("{LOG_PREFIX}{date}.tsv")))
}

fn record_line(agent: &str, caller: &str, class: &str, ms: u128, outcome: &str) {
    note_write();
    let now = chrono::Utc::now();
    let Some(path) = log_path(now.date_naive()) else { return };
    let fresh = !path.exists();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
        if fresh {
            sweep_old_logs(dir, now.date_naive());
        }
    }
    // One short O_APPEND write per call keeps concurrent writers' lines whole.
    // The agent is the last field, so an older binary's lines still parse.
    let line = format!("{}\t{caller}\t{class}\t{ms}\t{outcome}\t{agent}\n", now.timestamp());
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn sweep_old_logs(dir: &Path, today: chrono::NaiveDate) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(date) = name.strip_prefix(LOG_PREFIX).and_then(|rest| rest.strip_suffix(".tsv")) else {
            continue;
        };
        if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .is_ok_and(|date| (today - date).num_days() > LOG_RETENTION_DAYS)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Calls in the last `window`, grouped by caller and class, most first.
pub struct Usage {
    pub total: usize,
    pub graphql: usize,
    pub refused: usize,
    /// 304 answers to conditional reads, which cost no quota (cas-2c0b8).
    pub not_modified: usize,
    pub top: Vec<(String, String, usize)>,
    /// Calls by agent, most first (cas-2c0b8).
    pub agents: Vec<(String, usize)>,
}

pub fn usage(window: Duration, top: usize) -> Usage {
    let now = chrono::Utc::now();
    let since = now.timestamp() - window.as_secs() as i64;
    let mut counts = std::collections::BTreeMap::<(String, String), usize>::new();
    let mut agents = std::collections::BTreeMap::<String, usize>::new();
    let (mut total, mut graphql, mut refused, mut not_modified) = (0, 0, 0, 0);
    for date in [now.date_naive() - chrono::Duration::days(1), now.date_naive()] {
        let Some(text) = log_path(date).and_then(|path| std::fs::read_to_string(path).ok()) else {
            continue;
        };
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let (at, caller, class, outcome, agent) = match fields.as_slice() {
                [at, caller, class, _, outcome] => (at, caller, class, outcome, "unknown"),
                [at, caller, class, _, outcome, agent] => (at, caller, class, outcome, *agent),
                _ => continue,
            };
            if at.parse::<i64>().map_or(true, |at| at < since) {
                continue;
            }
            if matches!(*outcome, "backoff" | "throttled") {
                refused += 1;
                continue;
            }
            if *outcome == NOT_MODIFIED {
                not_modified += 1;
                continue;
            }
            *agents.entry(agent.to_string()).or_default() += 1;
            total += 1;
            if graphql_class(class) {
                graphql += 1;
            }
            *counts.entry((caller.to_string(), class.to_string())).or_default() += 1;
        }
    }
    let mut ranked: Vec<_> = counts.into_iter().map(|((caller, class), n)| (caller, class, n)).collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(top);
    let mut agents: Vec<_> = agents.into_iter().collect();
    agents.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Usage { total, graphql, refused, not_modified, top: ranked, agents }
}

/// Calls by agent, most first, for `worker_status` and `cas doctor`
/// (cas-2c0b8). A `gh` an agent's shell runs directly is not Cassy's and is
/// not counted.
pub fn by_agent(usage: &Usage) -> String {
    const SHOWN: usize = 8;
    let mut shown: Vec<String> = usage.agents.iter().take(SHOWN).map(|(agent, n)| format!("{agent} {n}")).collect();
    if usage.agents.len() > SHOWN {
        shown.push(format!("+{} more", usage.agents.len() - SHOWN));
    }
    format!("by agent: {}", if shown.is_empty() { "none".to_string() } else { shown.join(", ") })
}

/// `worker_status`'s line: the last hour's Cassy GitHub calls by agent.
pub fn worker_status_line() -> String {
    let usage = usage(Duration::from_secs(3600), 0);
    format!(
        "GitHub API, last hour on this machine: {} calls, {} free 304s; {}",
        usage.total,
        usage.not_modified,
        by_agent(&usage)
    )
}

/// `cas doctor`'s line: last hour's calls, GraphQL share and top callers,
/// and the shared core quota, which warns under a fifth left.
pub fn doctor_summary() -> (bool, String) {
    let usage = usage(Duration::from_secs(3600), 5);
    let backoff = backoff_remaining();
    let mut message = format!(
        "last hour on this machine: {} gh calls ({} GraphQL), {} free 304s, {} deferred locally",
        usage.total,
        usage.graphql,
        usage.not_modified,
        usage.refused,
    );
    let core = remembered_core_budget().or_else(read_core_budget);
    let limited = backoff.map(|remaining| now_secs() + remaining.as_secs()).map(rate_limited_until).or_else(|| {
        core.filter(|core| core.remaining == 0 && core.reset > now_secs()).map(|core| core.reset)
    });
    if let Some(until) = limited {
        message.push_str(&format!("; rate limited until {}", eastern_time(until)));
    }
    let low = core.as_ref().is_some_and(|core| core.remaining * 5 < core.limit);
    if let Some(core) = core {
        let reset = chrono::DateTime::from_timestamp(core.reset as i64, 0).unwrap_or_default();
        let state = if core.remaining == 0 { "exhausted" } else if low { "low" } else { "ok" };
        message.push_str(&format!(
            "; GitHub API quota {state}: {} of {} left, resets {}",
            core.remaining,
            core.limit,
            fs_stamp::eastern_time(reset)
        ));
    }
    message.push_str(&format!("\n  {}", by_agent(&usage)));
    for (caller, class, n) in &usage.top {
        message.push_str(&format!("\n  {n:>5}  {class}  ({caller})"));
    }
    (limited.is_some() || low, message)
}

#[cfg(test)]
#[path = "gh_budget_tests.rs"]
mod tests;
