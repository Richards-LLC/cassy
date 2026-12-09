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
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long every caller stays off GitHub after a rate-limit response.
/// GitHub asks secondary-limit clients to wait at least a minute.
pub(crate) const BACKOFF: Duration = Duration::from_secs(120);
/// The longest a spent hourly quota holds callers off: its reset is at most
/// an hour away.
const QUOTA_WINDOW: Duration = Duration::from_secs(3600);
const QUOTA_REFUSAL: &str = "GitHub API quota exhausted";
const BACKOFF_REFUSAL: &str = "GitHub rate-limit backoff";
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

/// The machine's `~/.cas`: the token, and so the limit, is per user.
fn cas_home() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".cas"))
}

fn now_secs() -> u64 {
    #[cfg(test)]
    if let Some(now) = std::env::var("CAS_TEST_GH_BUDGET_NOW").ok().and_then(|value| value.parse().ok()) {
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
pub(crate) struct Background(bool);

pub(crate) fn background() -> Background {
    Background(BACKGROUND.with(|flag| flag.replace(true)))
}

impl Drop for Background {
    fn drop(&mut self) {
        BACKGROUND.with(|flag| flag.set(self.0));
    }
}

fn reserve_background_call() -> anyhow::Result<bool> {
    let home = cas_home().ok_or_else(|| anyhow::anyhow!("Cassy home is unavailable"))?;
    std::fs::create_dir_all(&home)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("gh-background.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;

    let now = now_secs();
    let path = home.join(BACKGROUND_NEXT);
    let next: u64 = match std::fs::read_to_string(&path) {
        Ok(value) => value.parse()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => now,
        Err(error) => return Err(error.into()),
    };
    let reserved_until = next.max(now).saturating_add(BACKGROUND_CALL_INTERVAL_SECS);
    if reserved_until - now > BACKGROUND_BURST * BACKGROUND_CALL_INTERVAL_SECS {
        return Ok(false);
    }
    crate::cli::integrate::fs::atomic_write(&path, &reserved_until.to_string())?;
    Ok(true)
}

/// One `gh` invocation being measured.
pub(crate) struct GhCall {
    caller: String,
    class: String,
    started: Instant,
    background: bool,
    program: PathBuf,
}

impl GhCall {
    /// `None` unless `command` runs the GitHub CLI.
    pub(crate) fn start(command: &Command, caller: &Location<'_>) -> Option<Self> {
        // Unit tests run `gh` stubs; only a test that opts in is measured,
        // so no test writes the real machine's log or obeys its backoff.
        #[cfg(test)]
        if std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
            return None;
        }
        let program = Path::new(command.get_program());
        let gh = crate::github_repo::gh_binary();
        if program.file_name() != Some(OsStr::new("gh")) && program != gh {
            return None;
        }
        let file = caller.file().rsplit_once("src/").map_or(caller.file(), |(_, file)| file);
        Some(Self {
            caller: format!("{file}:{}", caller.line()),
            class: endpoint_class(&command.get_args().collect::<Vec<_>>()),
            started: Instant::now(),
            background: BACKGROUND.with(std::cell::Cell::get),
            program: program.to_path_buf(),
        })
    }

    pub(crate) fn refused_output(&self) -> Option<Output> {
        if self.class == "api rate_limit" || self.class.starts_with("auth ") {
            return None;
        }
        let (outcome, message) = if let Some(remaining) = backoff_remaining()
            && backoff_cause().is_none_or(|cause| cause.limit.holds(&self.class))
        {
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
        record_line(&self.caller, &self.class, 0, outcome);
        Some(failed_output(message))
    }

    /// Records the call; a rate-limit response arms the hold and comes back
    /// as the same reset-bearing refusal every held call gets.
    pub(crate) fn finish<E>(self, result: Result<Output, E>) -> Result<Output, E> {
        let ms = self.started.elapsed().as_millis();
        let limit = result.as_ref().ok().filter(|output| !output.status.success()).and_then(rate_limit_kind);
        let outcome = match (&result, limit) {
            (_, Some(limit)) => {
                arm(quota_wait(&self.program, limit), Some((limit, &self.class, &self.caller)));
                "rate-limited".to_string()
            }
            (Ok(output), None) if output.status.success() => "ok".to_string(),
            (Ok(output), None) => format!("exit {}", output.status.code().unwrap_or(-1)),
            (Err(_), None) => "error".to_string(),
        };
        record_line(&self.caller, &self.class, ms, &outcome);
        match limit {
            Some(_) => Ok(failed_output(refusal(backoff_remaining().unwrap_or(BACKOFF)))),
            None => result,
        }
    }
}

/// `Command::output` for a `gh` call site outside `bounded_process`: the
/// same budget log, backoff and process-group bound (cas-c24e).
#[track_caller]
pub(crate) fn output(command: &mut Command, timeout: Duration) -> std::io::Result<Output> {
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
fn quota_wait(program: &Path, limit: Limit) -> Duration {
    let resource = match limit {
        Limit::Core => "core",
        Limit::GraphQl => "graphql",
        Limit::Secondary => return BACKOFF,
    };
    quota(program, resource).map_or(BACKOFF, |quota| {
        Duration::from_secs(quota.reset.saturating_sub(now_secs())).clamp(BACKOFF, QUOTA_WINDOW)
    })
}

/// One of GitHub's hourly quotas for this user, as its free `rate_limit`
/// endpoint reports it.
struct Quota {
    remaining: u64,
    limit: u64,
    reset: u64,
}

fn quota(program: &Path, resource: &str) -> Option<Quota> {
    #[cfg(test)]
    if std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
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
    let field = |name: &str| answer["resources"][resource][name].as_u64();
    Some(Quota { remaining: field("remaining")?, limit: field("limit")?, reset: field("reset")? })
}

fn refusal(remaining: Duration) -> String {
    let cause = backoff_cause();
    if let Some(cause) = cause.as_ref().filter(|cause| cause.limit != Limit::Secondary) {
        let until = chrono::DateTime::from_timestamp((now_secs() + remaining.as_secs()) as i64, 0).unwrap_or_default();
        return format!(
            "{QUOTA_REFUSAL} until {} ({} quota, spent at `{}` from {}): not sent; Cassy retries after the reset",
            crate::cli::release_report::eastern_time(until),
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
        "{BACKOFF_REFUSAL}: not sent; Cassy retries GitHub in {}s ({origin})",
        remaining.as_secs().max(1)
    )
}

/// Which of GitHub's limits answered a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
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
pub(crate) struct Cause {
    pub limit: Limit,
    pub class: String,
    pub caller: String,
    pub armed_at: u64,
}

pub(crate) fn local_refusal(output: &Output) -> Option<String> {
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
fn rate_limit_kind(output: &Output) -> Option<Limit> {
    let text = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let has = |phrase: &str| text.contains(phrase);
    if has("secondary rate limit") {
        Some(Limit::Secondary)
    } else if has("api rate limit already exceeded") || has("rate_limited") {
        Some(Limit::GraphQl)
    } else if has("api rate limit exceeded") {
        Some(Limit::Core)
    } else {
        None
    }
}

/// A failure message that carries GitHub's rate-limit refusal or this
/// machine's backoff refusal, as opposed to an auth or transport failure.
pub(crate) fn names_rate_limit(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    ["github rate-limit backoff", "github api quota exhausted", "api rate limit exceeded", "api rate limit already exceeded", "secondary rate limit", "rate_limited"]
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// cas-c24e: one answer per `key` per `ttl` for every Cassy process on this
/// machine (the merge-queue listing). The first caller past the TTL fetches
/// under a file lock; the others read its answer. Failures are not cached.
pub(crate) fn shared_read<E>(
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
pub(crate) fn shared_read_by<E>(
    key: &str,
    ttl_for: impl Fn(&[u8]) -> Duration,
    fetch: impl FnOnce() -> Result<Vec<u8>, E>,
) -> Result<Vec<u8>, E> {
    #[cfg(test)]
    if std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return fetch();
    }
    let Some(dir) = cas_home().map(|home| home.join("gh-cache")) else { return fetch() };
    let name = cache_name(key);
    let path = dir.join(format!("{name}.json"));
    let fresh = |path: &Path| -> Option<Vec<u8>> {
        let age = std::fs::metadata(path).and_then(|meta| meta.modified()).ok()?.elapsed().ok()?;
        let bytes = std::fs::read(path).ok()?;
        (age < ttl_for(&bytes)).then_some(bytes)
    };
    if let Some(bytes) = fresh(&path) {
        return Ok(bytes);
    }
    let _ = std::fs::create_dir_all(&dir);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{name}.lock")));
    let _held = lock.ok().filter(|file| fs2::FileExt::lock_exclusive(file).is_ok());
    if let Some(bytes) = fresh(&path) {
        return Ok(bytes);
    }
    let bytes = fetch()?;
    remember(key, &bytes);
    Ok(bytes)
}

/// cas-cf7d: keep one answer under `key` for [`remembered`] to return,
/// including a failure, which [`shared_read_by`] never shares.
pub(crate) fn remember(key: &str, bytes: &[u8]) {
    #[cfg(test)]
    if std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return;
    }
    let Some(dir) = cas_home().map(|home| home.join("gh-cache")) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let name = cache_name(key);
    let staging = dir.join(format!("{name}.{}", std::process::id()));
    if std::fs::write(&staging, bytes).is_ok() {
        let _ = std::fs::rename(&staging, dir.join(format!("{name}.json")));
    }
}

/// The answer [`remember`] kept under `key`, while it is under `ttl` old.
pub(crate) fn remembered(key: &str, ttl: Duration) -> Option<Vec<u8>> {
    #[cfg(test)]
    if std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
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
pub(crate) fn invalidate(key: &str) {
    #[cfg(test)]
    if std::env::var_os("CAS_TEST_GH_BUDGET").is_none() {
        return;
    }
    if let Some(dir) = cas_home().map(|home| home.join("gh-cache")) {
        let _ = std::fs::remove_file(dir.join(format!("{}.json", cache_name(key))));
    }
}

/// How long a commit's unfinished check-runs answer is shared, and so how long
/// a commit GitHub does not have stays remembered (cas-cf7d).
pub(crate) const UNFINISHED_CHECK_RUNS_TTL: Duration = Duration::from_secs(180);

/// How long a commit's check-runs answer is shared (cas-0bc1, cas-ce88): three
/// minutes while any check is unfinished, ten once all have completed. The CI
/// watch reads the run list every poll and answers any change in a commit's
/// runs, a finish included, with [`invalidate`]; the lifetimes only bound a
/// change it cannot see. Each pending commit costs about 20 reads an hour.
pub(crate) fn check_runs_ttl(bytes: &[u8]) -> Duration {
    let finished = serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|answer| answer.get("check_runs")?.as_array().cloned())
        .is_some_and(|runs| {
            !runs.is_empty()
                && runs.iter().all(|run| run.get("status").and_then(|status| status.as_str()) == Some("completed"))
        });
    if finished { Duration::from_secs(600) } else { UNFINISHED_CHECK_RUNS_TTL }
}

/// A shared answer's lifetime less up to a tenth, by a fixed share of its key
/// (cas-a9eb): answers cached in one poll expire spread over that tenth, not
/// together in one later poll. It only shortens, so no refresh comes after
/// `ttl`, and a zero lifetime stays zero.
pub(crate) fn jittered(ttl: Duration, key: &str) -> Duration {
    let share = key.bytes().fold(0u32, |hash, byte| hash.wrapping_mul(31).wrapping_add(u32::from(byte))) % 100;
    ttl.mul_f64(1.0 - f64::from(share) / 1000.0)
}

/// The shared key of one commit's check-runs answer, for every reader.
pub(crate) fn check_runs_key(repo: &str, sha: &str) -> String {
    format!("check-runs {repo} {sha}")
}

pub(crate) fn stored_check_runs(repo: &str, sha: &str) -> Option<Vec<u8>> {
    let name = cache_name(&check_runs_key(repo, sha));
    std::fs::read(cas_home()?.join("gh-cache").join(format!("{name}.json"))).ok()
}

/// A stable, id-free name for what a call asks GitHub for.
pub(crate) fn endpoint_class(args: &[&OsStr]) -> String {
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

pub(crate) fn backoff_remaining() -> Option<Duration> {
    let until = read_stamp()?;
    let now = now_secs();
    (until > now).then(|| Duration::from_secs(until - now))
}

/// What armed the standing backoff, or `None` when none stands or its stamp
/// was written without a cause (an older binary, or [`set_backoff`]).
pub(crate) fn backoff_cause() -> Option<Cause> {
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

pub(crate) fn set_backoff(duration: Duration) {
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

fn record_line(caller: &str, class: &str, ms: u128, outcome: &str) {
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
    let line = format!("{}\t{caller}\t{class}\t{ms}\t{outcome}\n", now.timestamp());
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
pub(crate) struct Usage {
    pub total: usize,
    pub graphql: usize,
    pub refused: usize,
    pub top: Vec<(String, String, usize)>,
}

pub(crate) fn usage(window: Duration, top: usize) -> Usage {
    let now = chrono::Utc::now();
    let since = now.timestamp() - window.as_secs() as i64;
    let mut counts = std::collections::BTreeMap::<(String, String), usize>::new();
    let (mut total, mut graphql, mut refused) = (0, 0, 0);
    for date in [now.date_naive() - chrono::Duration::days(1), now.date_naive()] {
        let Some(text) = log_path(date).and_then(|path| std::fs::read_to_string(path).ok()) else {
            continue;
        };
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let [at, caller, class, _, outcome] = fields.as_slice() else { continue };
            if at.parse::<i64>().map_or(true, |at| at < since) {
                continue;
            }
            if matches!(*outcome, "backoff" | "throttled") {
                refused += 1;
                continue;
            }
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
    Usage { total, graphql, refused, top: ranked }
}

/// `cas doctor`'s line: last hour's calls, GraphQL share and top callers,
/// and the shared core quota, which warns under a fifth left.
pub(crate) fn doctor_summary() -> (bool, String) {
    let usage = usage(Duration::from_secs(3600), 5);
    let backoff = backoff_remaining();
    let mut message = format!(
        "last hour on this machine: {} gh calls ({} GraphQL), {} deferred locally",
        usage.total, usage.graphql, usage.refused
    );
    if let Some(remaining) = backoff {
        message.push_str(&format!("; rate-limit backoff active for {}s", remaining.as_secs()));
    }
    let core = quota(&crate::github_repo::gh_binary(), "core");
    let low = core.as_ref().is_some_and(|core| core.remaining * 5 < core.limit);
    if let Some(core) = core {
        let reset = chrono::DateTime::from_timestamp(core.reset as i64, 0).unwrap_or_default();
        let state = if core.remaining == 0 { "exhausted" } else if low { "low" } else { "ok" };
        message.push_str(&format!(
            "; GitHub API quota {state}: {} of {} left, resets {}",
            core.remaining,
            core.limit,
            crate::cli::release_report::eastern_time(reset)
        ));
    }
    for (caller, class, n) in &usage.top {
        message.push_str(&format!("\n  {n:>5}  {class}  ({caller})"));
    }
    (backoff.is_some() || low, message)
}

/// `cas factory ci-watch-dry-run`: the daemon poll's GitHub reads at the
/// daemon's cadence for `minutes`, persisting nothing; returns the calls spent.
pub(crate) fn ci_watch_dry_run(cas_dir: &Path, session: &str, minutes: u64) -> anyhow::Result<String> {
    use crate::ui::factory::daemon::runtime::ci_watch;
    let project = cas_dir.parent().ok_or_else(|| anyhow::anyhow!("project repository missing"))?;
    // The daemon watches main plus its workers' branches.
    let worktrees = Command::new("git").args(["worktree", "list", "--porcelain"]).current_dir(project).output()?;
    let mut watched: std::collections::BTreeSet<String> = String::from_utf8_lossy(&worktrees.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("branch refs/heads/"))
        .filter(|branch| branch.starts_with("factory/"))
        .map(str::to_string)
        .collect();
    watched.insert("main".into());
    let started = Instant::now();
    let window = Duration::from_secs(minutes * 60);
    let (mut queued, mut armed, mut held) = Default::default();
    let lookups = crate::ui::factory::daemon::runtime::merge_queue_ejection::FailedRunLookups::default();
    let mut polls = 0;
    while started.elapsed() < window {
        let poll = ci_watch::read_github(cas_dir, project, session, &watched, &queued, &armed, &held, &lookups);
        polls += 1;
        let pending = match poll {
            Ok(poll) => {
                queued = poll.queue_poll.queued_prs;
                armed = poll.queue_poll.auto_merge_prs;
                held = poll.queue_poll.held_exits;
                poll.ci_wakes.1
            }
            Err(error) => {
                eprintln!("poll {polls}: {error}");
                false
            }
        };
        std::thread::sleep(ci_watch::ci_watch_interval(pending, !queued.is_empty()));
    }
    let usage = usage(started.elapsed() + Duration::from_secs(1), 10);
    let hours = started.elapsed().as_secs_f64() / 3600.0;
    let mut report = format!(
        "{polls} polls over {:.1} min, {} branches watched: {} gh calls ({:.0}/h), {} GraphQL ({:.0}/h), {} deferred locally",
        started.elapsed().as_secs_f64() / 60.0,
        watched.len(),
        usage.total,
        usage.total as f64 / hours,
        usage.graphql,
        usage.graphql as f64 / hours,
        usage.refused
    );
    for (caller, class, n) in &usage.top {
        report.push_str(&format!("\n  {n:>5}  {:>6.0}/h  {class}  ({caller})", *n as f64 / hours));
    }
    Ok(report)
}

#[cfg(test)]
#[path = "gh_budget_tests.rs"]
mod tests;
