//! Read-only post-release observations, persisted independently of publication.
use crate::qa_ledger::Application;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub epic: String,
    pub sha: String,
    pub started_at: DateTime<Utc>,
    pub window_mins: u32,
    pub interval_mins: u32,
    pub runs: Vec<Run>,
    /// Display only (cas-0b3d): the release's affected live journeys, highest
    /// registry traffic share first, captured at start. Never a gate condition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch_first: Vec<RankedJourney>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedJourney {
    pub id: String,
    pub name: String,
    pub share_pct: Option<f64>,
}

/// Affected live journeys of `sha` against its first parent, in the change
/// impact's order: highest traffic share first, unmeasured last.
pub fn rank_release_journeys(project_root: &std::path::Path, qa: &crate::config::QaConfig, sha: &str) -> anyhow::Result<Vec<RankedJourney>> {
    let base = crate::qa_impact::io::resolve_ref(project_root, &format!("{sha}^1"))?;
    let changes = crate::qa_impact::io::changes_for_diff(project_root, &base, Some(sha))?;
    let impact = crate::qa_impact::analyze(project_root, qa, &changes, Some(&base), Some(sha))?;
    Ok(impact
        .journeys
        .into_iter()
        .filter(|journey| journey.status == "live")
        .map(|journey| RankedJourney { id: journey.id, name: journey.name, share_pct: journey.share_pct })
        .collect())
}

/// One line naming what to watch first, or None when nothing was captured.
pub fn watch_first_line(journeys: &[RankedJourney]) -> Option<String> {
    const SHOWN: usize = 6;
    if journeys.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = journeys
        .iter()
        .take(SHOWN)
        .map(|j| match j.share_pct {
            Some(share) => format!("{} {} ({share}%)", j.id, j.name),
            None => format!("{} {} (unmeasured)", j.id, j.name),
        })
        .collect();
    if journeys.len() > SHOWN {
        parts.push(format!("+{} more", journeys.len() - SHOWN));
    }
    Some(format!("Watch first, by traffic share: {}", parts.join("; ")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub at: DateTime<Utc>,
    pub output: Option<CheckOutput>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckOutput {
    pub ok: bool,
    pub alarms: Vec<Alarm>,
    pub checked_at: DateTime<Utc>,
    pub readback: Option<Readback>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alarm {
    pub id: String,
    pub summary: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Readback {
    pub journey: String,
    pub subject: String,
    pub invariants: Vec<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pending,
    Clean,
    Failed,
}

impl Receipt {
    pub fn expected_runs(&self) -> usize {
        (self.window_mins.div_ceil(self.interval_mins.max(1)) as usize) + 1
    }
    pub fn next_run_at(&self) -> Option<DateTime<Utc>> {
        if self.runs.len() >= self.expected_runs() {
            return None;
        }
        let offset = (self.runs.len() as u64 * u64::from(self.interval_mins))
            .min(u64::from(self.window_mins));
        Some(self.started_at + chrono::Duration::minutes(offset as i64))
    }
    fn has_failure(&self) -> bool {
        self.runs.iter().any(|run| {
            run.error.is_some()
                || run.output.as_ref().is_none_or(|o| {
                    !o.ok || !o.alarms.is_empty() || o.readback.as_ref().is_some_and(|r| !r.ok)
                })
        })
    }
    pub fn verdict(&self, now: DateTime<Utc>) -> Verdict {
        if self.has_failure() || self.interval_mins == 0 || self.window_mins == 0 {
            return Verdict::Failed;
        }
        if now < self.started_at + chrono::Duration::minutes(i64::from(self.window_mins)) {
            return Verdict::Pending;
        }
        if self.runs.len() != self.expected_runs()
            || !self.runs.iter().any(|run| {
                run.output
                    .as_ref()
                    .and_then(|o| o.readback.as_ref())
                    .is_some_and(|r| {
                        r.ok && !r.journey.is_empty()
                            && !r.subject.is_empty()
                            && !r.invariants.is_empty()
                    })
            })
        {
            return Verdict::Failed;
        }
        Verdict::Clean
    }
}

pub trait PostReleaseHooks {
    /// The batch close rule a receipt offer quotes.
    fn batch_close_rule(&self) -> &'static str;
    fn refusal_key(&self, tasks: &dyn cas_store::TaskStore, task: &Task) -> Result<Option<String>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-0b3d: the release's affected journeys come back in measured-share
    /// order (the change impact's ranking), unmeasured last, for display.
    #[test]
    fn release_journeys_rank_by_traffic_share() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let out = crate::bounded_process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "qa@example.test"]);
        git(&["config", "user.name", "QA"]);
        let journey = |id: &str, file: &str, share: &str| {
            format!("  - id: {id}\n    name: Journey {id}\n    status: live\n    entry: {{url: /, trigger: Open}}\n    steps: [Go]\n    owners: ['{file}']\n    invariants: [FLOW]\n    traffic: {{share_pct: {share}, basis: counted actions}}\n")
        };
        let registry = format!(
            "version: 1\nupdated: '2026-10-26'\nsurfaces: ['src/**']\ninvariants:\n  FLOW: {{statement: Arrived, check: Read state}}\njourneys:\n{}{}{}",
            journey("rare", "src/a.ts", "10"),
            journey("unmeasured", "src/b.ts", "null"),
            journey("common", "src/c.ts", "60"),
        );
        fs::create_dir_all(root.join("docs/qa")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("docs/qa/journeys.yaml"), registry).unwrap();
        for file in ["a", "b", "c"] {
            fs::write(root.join(format!("src/{file}.ts")), "one").unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        for file in ["a", "b", "c"] {
            fs::write(root.join(format!("src/{file}.ts")), "two").unwrap();
        }
        git(&["commit", "-qam", "release"]);
        let sha = git(&["rev-parse", "HEAD"]);
        let ranked = rank_release_journeys(root, &crate::config::QaConfig::default(), &sha).unwrap();
        let ids: Vec<_> = ranked.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids, ["common", "rare", "unmeasured"]);
        assert_eq!(
            watch_first_line(&ranked).unwrap(),
            "Watch first, by traffic share: common Journey common (60%); rare Journey rare (10%); unmeasured Journey unmeasured (unmeasured)"
        );
    }
}

use crate::config::Config;
pub use crate::config::PostReleaseConfig;
use anyhow::{Context, Result, ensure};
use cas_types::{Task, TaskType};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

pub fn configured(cas_root: &Path) -> Option<PostReleaseConfig> {
    Config::load(cas_root)
        .ok()?
        .qa()
        .post_release
        .filter(|c| !c.command.trim().is_empty())
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}
fn receipt_path(cas_root: &Path, epic: &str) -> Result<PathBuf> {
    ensure!(valid_id(epic), "Invalid epic id");
    Ok(cas_root.join("post-release").join(format!("{epic}.json")))
}
pub fn load(cas_root: &Path, epic: &str) -> Result<Option<Receipt>> {
    match fs::read(receipt_path(cas_root, epic)?) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn lock(cas_root: &Path, epic: &str) -> Result<File> {
    let path = receipt_path(cas_root, epic)?.with_extension("lock");
    fs::create_dir_all(path.parent().unwrap())?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    fs2::FileExt::try_lock_exclusive(&file)
        .context("Post-release check is being updated; retry")?;
    Ok(file)
}
pub fn save(cas_root: &Path, receipt: &Receipt) -> Result<()> {
    let config = Config::load(cas_root)?;
    let base =
        crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let artifact = crate::config::project_factory_artifacts_root(cas_root, &base)
        .join(&receipt.epic)
        .join("post-release.json");
    let mut value = serde_json::to_value(receipt)?;
    value["verdict"] = serde_json::to_value(receipt.verdict(Utc::now()))?;
    value["next_run_at"] = serde_json::to_value(receipt.next_run_at())?;
    let bytes = serde_json::to_vec_pretty(&value)?;
    for path in [receipt_path(cas_root, &receipt.epic)?, artifact] {
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&tmp, &bytes)?;
        fs::rename(tmp, path)?;
    }
    Ok(())
}
pub fn start(cas_root: &Path, epic: &str, sha: &str) -> Result<Receipt> {
    let config = configured(cas_root).context("No qa.post_release.command configured")?;
    ensure!(
        config.interval_mins > 0 && config.window_mins > 0 && config.timeout_secs > 0,
        "Post-release window, interval and timeout must be positive"
    );
    ensure!(
        sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit()),
        "--sha must be a full 40-character commit SHA"
    );
    let store = crate::store::open_task_store(cas_root)?;
    ensure!(
        store.get(epic)?.task_type == TaskType::Epic,
        "--epic must name an epic"
    );
    let _lock = lock(cas_root, epic)?;
    if let Some(current) = load(cas_root, epic)? {
        if current.sha.eq_ignore_ascii_case(sha) {
            return Ok(current);
        }
        let previous =
            receipt_path(cas_root, epic)?.with_file_name(format!("{epic}-{}.history", current.sha));
        fs::write(previous, serde_json::to_vec_pretty(&current)?)?;
    }
    // Best effort and display only: a release outside a Git checkout, or
    // with no registry, simply names nothing to watch first.
    let watch_first = cas_root
        .parent()
        .and_then(|root| {
            let qa = Config::load(cas_root).ok()?.qa();
            rank_release_journeys(root, &qa, sha).ok()
        })
        .unwrap_or_default();
    let receipt = Receipt {
        epic: epic.into(),
        sha: sha.to_ascii_lowercase(),
        started_at: Utc::now(),
        window_mins: config.window_mins,
        interval_mins: config.interval_mins,
        runs: Vec::new(),
        watch_first,
    };
    save(cas_root, &receipt)?;
    let _ = fs::remove_file(receipt_path(cas_root, epic)?.with_extension("armed"));
    store.append_note(epic,&format!("[{}] POST-RELEASE START {}: {} runs over {} minutes; background job owned by cas serve.",Utc::now().format("%Y-%m-%d %H:%M"),receipt.sha,receipt.expected_runs(),receipt.window_mins))?;
    Ok(receipt)
}
pub const OVERRIDE_MARKER: &str = "POST-RELEASE OVERRIDE:";
fn recent_override(notes: &str, now: DateTime<Utc>) -> Option<&str> {
    notes.lines().rev().find_map(|line| {
        let (stamp, body) = line.trim_start().strip_prefix('[')?.split_once(']')?;
        let body = body.trim_start();
        let body = body
            .strip_prefix("✅ DECISION")
            .or_else(|| body.strip_prefix("DECISION:"))?
            .trim_start();
        let reason = body.strip_prefix(OVERRIDE_MARKER)?.trim();
        if reason.is_empty() {
            return None;
        }
        let when = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M").ok()?;
        let age = now.naive_utc() - when;
        (age >= chrono::Duration::minutes(-5) && age <= chrono::Duration::hours(6))
            .then_some(reason)
    })
}
/// Shared by Violet hook/CLI and epic close. Publish/deploy/merge never call it.
// gate[G-120 epic-close as-of]: Post-release watch before epic close or release notes
#[cfg(any(test, feature = "test-support"))]
pub fn gate(cas_root: &Path, epic: &Task, release_notes: bool) -> Option<String> {
    gate_with_overrides(cas_root, epic, release_notes, &mut Vec::new())
}

// gate-audit[recent_override]: bypass G-120 A recent operator note authorizes release publication/close despite an incomplete watch.
// gate-audit[release_notes]: selector Selects publication vs epic-close diagnostic; both evaluate the same watch.
pub fn gate_with_overrides(cas_root: &Path, epic: &Task, release_notes: bool, accepted_override_codes: &mut Vec<&'static str>) -> Option<String> {
    configured(cas_root)?;
    let now = Utc::now();
    let waiting = fs::read(
        receipt_path(cas_root, &epic.id)
            .ok()?
            .with_extension("armed"),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<ArmedRelease>(&bytes).ok());
    let (verdict, progress) = match load(cas_root, &epic.id) {
        Ok(Some(r)) if waiting.as_ref().is_some_and(|w| w.sha != r.sha) => (
            Verdict::Pending,
            "0 runs; awaiting the new release SHA".into(),
        ),
        Ok(Some(r)) => (
            r.verdict(now),
            format!(
                "{}/{} runs, next {}; last result {}",
                r.runs.len(),
                r.expected_runs(),
                r.next_run_at()
                    .map(format_ct)
                    .unwrap_or_else(|| "complete".into()),
                r.runs
                    .last()
                    .map(run_summary)
                    .unwrap_or_else(|| "not run".into())
            ),
        ),
        Ok(None) => (Verdict::Pending, "0 runs; check has not started".into()),
        Err(_) => (Verdict::Failed, "receipt unreadable".into()),
    };
    if verdict == Verdict::Clean {
        return None;
    }
    if let Some(reason) = recent_override(&epic.notes, now) {
        if let Ok(store) = crate::store::open_task_store(cas_root) {
            if store.append_note(&epic.id,&format!("[{}] DECISION: post-release gate overridden for {} by recorded operator reason: {reason}",now.format("%Y-%m-%d %H:%M"),if release_notes {"release notes"} else {"epic close"})).is_ok() { accepted_override_codes.push("G-120"); return None; }
        }
    }
    let state = if verdict == Verdict::Pending {
        "pending"
    } else {
        "failed"
    };
    let watch = load(cas_root, &epic.id)
        .ok()
        .flatten()
        .and_then(|receipt| watch_first_line(&receipt.watch_first))
        .map(|line| format!(" {line}."))
        .unwrap_or_default();
    Some(crate::gates::tag("G-120", format!(
        "{}: epic {} check {progress}. Run `cas qa post-release start --epic {} --sha <release-sha>` and wait for clean, or record an operator decision note `{OVERRIDE_MARKER} <operator's words>` (valid 6 hours).{watch}",
        if release_notes {
            format!("RELEASE NOTES BLOCKED (post_release_{state})")
        } else {
            format!("POST-RELEASE CHECK {state}")
        },
        epic.id,
        epic.id
    )))
}
fn run_summary(run: &Run) -> String {
    if let Some(error) = &run.error {
        return format!("ERROR {error}");
    }
    match run.output.as_ref() {
        Some(output) if !output.alarms.is_empty() => format!(
            "ALARM {}",
            output
                .alarms
                .iter()
                .map(|a| a
                    .id
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect::<String>())
                .collect::<Vec<_>>()
                .join(",")
        ),
        Some(output) if output.ok && output.readback.as_ref().is_none_or(|r| r.ok) => "ok".into(),
        _ => "ALARM failed invariant or read-back".into(),
    }
}
fn run_check(root: &Path, config: &PostReleaseConfig) -> Run {
    let at = Utc::now();
    let result = (|| -> Result<CheckOutput> {
        let mut words = config.command.split_whitespace();
        let program = words.next().context("Empty check command")?;
        ensure!(
            !Path::new(program).is_absolute(),
            "Check executable must be project-relative"
        );
        let path = root
            .join(program)
            .canonicalize()
            .context("Check executable missing")?;
        ensure!(
            path.starts_with(root.canonicalize()?),
            "Check executable must remain inside the project"
        );
        let mut command = crate::bounded_process::Command::new(path);
        command
            .args(words)
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8");
        for name in &config.env {
            ensure!(
                !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                "Invalid environment allow-list name"
            );
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let timeout = std::time::Duration::from_secs(u64::from(config.timeout_secs));
        let output = crate::bounded_process::run_command(
            &mut command,
            crate::bounded_process::Deadline::after(timeout),
            timeout,
        )
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        ensure!(output.status.success(), "Command exited {}", output.status);
        // Never persist raw stdout/stderr on errors: a broken probe may print credentials.
        ensure!(
            output.stdout.len() <= 1024 * 1024,
            "Check JSON exceeds 1 MiB"
        );
        serde_json::from_slice(&output.stdout).context("Invalid check JSON")
    })();
    match result {
        Ok(output) => Run {
            at,
            output: Some(output),
            error: None,
        },
        Err(error) => Run {
            at,
            output: None,
            error: Some(error.to_string()),
        },
    }
}
/// Each receipt is locked across serve processes. Interrupted windows fail closed.
pub fn tick(cas_root: &Path) -> Result<()> {
    let Some(config) = configured(cas_root) else {
        return Ok(());
    };
    start_landed(cas_root)?;
    let Ok(entries) = fs::read_dir(cas_root.join("post-release")) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Some(epic) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(_lock) = lock(cas_root, epic) else {
            continue;
        };
        let Some(mut receipt) = load(cas_root, epic)? else {
            continue;
        };
        let now = Utc::now();
        // Allow the final observation at the window boundary (the gate stays pending until then).
        let Some(due) = receipt.next_run_at() else {
            save(cas_root, &receipt)?;
            continue;
        };
        if due > now {
            continue;
        }
        // Missing an entire interval is an error, never backfill several observations at once.
        if now - due > chrono::Duration::minutes(i64::from(receipt.interval_mins)) {
            receipt.runs.push(Run {
                at: now,
                output: None,
                error: Some("missed observation interval".into()),
            });
        } else {
            receipt.runs.push(run_check(
                cas_root.parent().context("Missing project root")?,
                &config,
            ));
        }
        let mut summary = run_summary(receipt.runs.last().unwrap());
        if receipt.runs.len() == receipt.expected_runs()
            && !receipt.has_failure()
            && receipt.verdict(Utc::now()) == Verdict::Failed
        {
            summary.push_str("; ERROR no successful journey read-back in the completed window");
        }
        save(cas_root, &receipt)?;
        crate::store::open_task_store(cas_root)?.append_note(
            &receipt.epic,
            &format!(
                "[{}] POST-RELEASE {}/{} {}: {summary}",
                now.format("%Y-%m-%d %H:%M"),
                receipt.runs.len(),
                receipt.expected_runs(),
                receipt.sha
            ),
        )?;
    }
    Ok(())
}
/// One OS lease owns the configured project's runner across all serve processes.
/// Unconfigured projects and contenders spawn no task and produce no warning.
pub fn project_runner_lease(cas_root: &Path) -> Result<Option<File>> {
    if configured(cas_root).is_none() && !batch_offers_pending(cas_root) {
        return Ok(None);
    }
    let directory = cas_root.join("post-release");
    fs::create_dir_all(&directory)?;
    let lease = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("runner.lock"))?;
    match fs2::FileExt::try_lock_exclusive(&lease) {
        Ok(()) => Ok(Some(lease)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn lock_contention(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    })
}

pub fn spawn_runner(cas_root: PathBuf) {
    let lease = match project_runner_lease(&cas_root) {
        Ok(Some(lease)) => lease,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error,"could not acquire post-release project runner lease");
            return;
        }
    };
    tokio::spawn(async move {
        let _lease = lease;
        loop {
            let root = cas_root.clone();
            let result = tokio::task::spawn_blocking(move || {
                let batch = batch_mode(&root);
                if configured(&root).is_none() && !batch {
                    return Ok(false);
                }
                if batch && let Err(error) = offer_batch_receipts(&root) {
                    tracing::warn!(%error, "batch receipt offer failed");
                }
                tick(&root).map(|()| true)
            })
            .await
            .unwrap_or_else(|error| Err(error.into()));
            match result {
                Ok(false) => return,
                Err(error) if !lock_contention(&error) => {
                    tracing::warn!(%error,"post-release background tick failed")
                }
                _ => {}
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
}

fn batch_mode(cas_root: &Path) -> bool {
    Config::load(cas_root).is_ok_and(|config| config.qa().mode == crate::config::QaMode::Batch)
}

/// A batch-mode project starts the runner only once a deferral waits on a receipt.
fn batch_offers_pending(cas_root: &Path) -> bool {
    batch_mode(cas_root)
        && cas_store::pending_qa_batch_deferrals(cas_root).is_ok_and(|ids| !ids.is_empty())
}

/// Explicit verification ownership never falls back to an unrelated local
/// supervisor when that owner is on another machine or no longer live.
fn batch_owner(root: &Path, task: &Task, agents: &[cas_types::Agent]) -> Result<Option<crate::supervisor_notices::Recipient>> {
    let tasks = crate::store::open_task_store_local(root)?;
    let epic = tasks.get_parent_epic(&task.id)?;
    let live = || agents.iter().filter(|agent| crate::supervisor_notices::is_live(agent));
    let candidates: Vec<_> = if let Some(owner) = epic.as_ref().and_then(|epic| epic.epic_verification_owner.as_deref()) {
        live().filter(|agent| agent.id == owner || agent.name == owner || agent.factory_session.as_deref() == Some(owner)).collect()
    } else {
        // Legacy ownerless deliveries may use their lane's supervisor. With
        // no lane association, only a sole local supervisor is unambiguous.
        let worker = task.assignee.as_deref().or_else(|| task.deliverables.factory_branch_start.as_ref().map(|start| start.assignee.as_str()));
        let session = agents.iter().find(|agent| cas_types::task_assignee_matches(worker, &agent.id, &agent.name))
            .and_then(|agent| agent.factory_session.as_deref());
        live().filter(|agent| session.is_none() || agent.factory_session.as_deref() == session).collect()
    };
    Ok((candidates.len() == 1).then(|| crate::supervisor_notices::Recipient::agent(candidates[0])))
}

/// A shipped anchor alone is not missing QA. A valid QA receipt suppresses
/// the offer even while a release-verdict or another close gate holds the task.
fn batch_offer_evidence(root: &Path, task: &Task) -> Result<Option<(String, String)>> {
    use crate::qa_batch::{ancestor, commit, resolved_delivery_anchor, task_context};
    if task.status != cas_types::TaskStatus::AwaitingMerge { return Ok(None); }
    let (repo, target) = task_context(root, task).map_err(anyhow::Error::msg)?;
    let anchor = resolved_delivery_anchor(&repo, task, &target).context("batch delivery anchor unavailable")?;
    let tip = commit(&repo, &format!("origin/{target}")).context("batch target unavailable")?;
    if crate::qa_batch::satisfying_receipt(root, task, &repo, &target, &anchor)
        .map_err(anyhow::Error::msg)?.is_some() { return Ok(None); }
    match ancestor(&repo, &anchor, &tip) {
        Some(true) => Ok(Some((target, tip))),
        Some(false) => Ok(None),
        None => anyhow::bail!("batch delivery integration unreadable"),
    }
}

fn premerge_notice_scope(root: &Path, payload: &serde_json::Value, key: Option<&str>) -> Result<(String, Option<String>)> {
    let context = &payload["context"];
    let dispatch = context["dispatch_id"].as_str().map(str::to_owned).or_else(|| {
        key?.split(':').find(|part| part.starts_with("vdispatch-")).map(str::to_owned)
    });
    let task = match (context["task_id"].as_str(), dispatch.as_deref()) {
        (Some(task), _) => task.to_owned(),
        (None, Some(dispatch)) => cas_store::get_verification_dispatch(root, dispatch)
            .with_context(|| format!("premerge notice dispatch {dispatch} unresolvable"))?.task_id,
        (None, None) => anyhow::bail!("premerge notice names no task or dispatch"),
    };
    Ok((task, dispatch))
}

/// Recheck CAS-authored batch notices at each read/transport boundary. Old
/// hourly overdue notices are obsolete; current offers need both current
/// ownership and outstanding evidence. Unknown state holds rather than routes.
pub fn batch_notice_deliverable(root: &Path, queue: &dyn cas_store::PromptQueueStore, row: &cas_store::QueuedPrompt) -> Result<bool> {
    if row.origin != Some(cas_store::QueueOrigin::Daemon) { return Ok(true); }
    let source_id = if let Some(id) = row.source.strip_prefix("supervisor-notice:") {
        id
    } else if let Some(id) = row.source.strip_prefix("lifecycle-wake:worker-attention:") {
        // Other attention kinds own their wake policy and may have no close
        // outbox record. Never make their delivery depend on this lookup.
        let close_notice = row.prompt.split_once('>').is_some_and(|(tag, _)|
            tag.starts_with("<worker-attention ") && tag.contains(" kind=\"progress_close_refused\""));
        if !close_notice { return Ok(true); }
        id
    } else { return Ok(true); };
    let id = source_id.parse::<i64>().ok()
        .context("batch notice identity unavailable")?;
    let notices = crate::store::open_supervisor_queue_store(root)?;
    let notice = notices.get(id)?.context("batch notice unavailable")?;
    let payload: serde_json::Value = serde_json::from_str(&notice.payload)?;
    let current = if payload["kind"] == "qa_batch_overdue" {
        false
    } else if payload["kind"] == "batch_receipt_offer" {
        if let Some(ids) = payload.get("context").and_then(|context| context.get("task_ids")).and_then(|ids| ids.as_array()) {
            let pending = cas_store::pending_qa_batch_deferrals(root)?;
            let tasks = crate::store::open_task_store_local(root)?;
            let agents = crate::store::open_agent_store(root)?.list(None)?;
            let mut current = !ids.is_empty();
            for id in ids {
                let id = id.as_str().context("invalid batch task identity")?;
                if !pending.iter().any(|pending| pending == id) { current = false; break; }
                let task = tasks.get(id)?;
                let owner = batch_owner(root, &task, &agents)?;
                if !owner.is_some_and(|owner| owner.id == notice.supervisor_id && owner.name == row.target && owner.session == row.factory_session)
                    || batch_offer_evidence(root, &task)?.is_none()
                { current = false; break; }
            }
            current
        } else {
            false // Pre-upgrade offers have no verifiable task scope.
        }
    } else if payload["kind"] == "progress_close_refused" {
        let id = payload["task_id"].as_str().context("close refusal task identity unavailable")?;
        let tasks = crate::store::open_task_store_local(root)?;
        let task = tasks.get(id)?;
        match Application.refusal_key(tasks.as_ref(), &task)? {
            Some(key) => payload["occurrence"].as_str() == Some(format!("close-gate-held:{id}:{key}").as_str()),
            None => false,
        }
    } else if payload["kind"] == "post_merge_close_recovery" {
        // GH #2485: only a delivery still parked at the held tip needs recovery.
        let task = crate::store::open_task_store_local(root)?
            .get(payload["context"]["task_id"].as_str().context("recovery task identity unavailable")?)?;
        matches!(task.status, cas_types::TaskStatus::AwaitingMerge | cas_types::TaskStatus::Blocked)
            && task.deliverables.factory_branch_anchor.as_deref() == payload["context"]["delivery"].as_str()
    } else if payload["kind"] == "premerge_verification" {
        let (task, dispatch) = premerge_notice_scope(root, &payload, notice.transition_key.as_deref())?;
        !crate::store::open_task_store_local(root)?.get(&task)?.is_terminal()
            && match dispatch {
                Some(dispatch) => cas_store::get_latest_verification_dispatch(root, &task)?
                    .is_none_or(|latest| latest.id == dispatch),
                None => true,
            }
    } else if payload["kind"] == "batch_close_hold" {
        let tasks = crate::store::open_task_store_local(root)?;
        let mut context = payload["context"].clone();
        let mut groups = serde_json::Map::new();
        let mut total = 0;
        let mut remaining = Vec::new();
        if let Some(held) = context["held_by_kind"].as_object() {
            for (kind, values) in held {
                let values = values.as_array().context("close hold members unavailable")?;
                let mut live = Vec::new();
                for member in values {
                    total += 1;
                    let id = member["task_id"].as_str().context("close hold task identity unavailable")?;
                    if !tasks.get(id)?.is_terminal() {
                        remaining.push(id.to_string());
                        live.push(member.clone());
                    }
                }
                if !live.is_empty() { groups.insert(kind.clone(), live.into()); }
            }
        }
        if !remaining.is_empty() && remaining.len() < total {
            // Retire the old group rather than repeat a closed member as held.
            // Remaining members keep a fresh, idempotent action notice.
            let mut detail = String::new();
            for members in groups.values().filter_map(|value| value.as_array()) {
                for member in members {
                    detail.push_str(&format!("- {}: {}\nSupervisor action: {}\n",
                        member["task_id"].as_str().unwrap_or_default(),
                        member["reason"].as_str().unwrap_or_default(),
                        member["next_action"].as_str().unwrap_or_default()));
                }
            }
            context["held_by_kind"] = groups.into();
            crate::supervisor_notices::enqueue_keyed(root, &crate::supervisor_notices::Recipient {
                id: notice.supervisor_id.clone(), name: row.target.clone(), session: row.factory_session.clone(),
            }, "batch_close_hold", &detail, &format!("batch-close-hold-current:{}:{}", notice.id, remaining.join(",")), Some(context))?;
            false
        } else { !remaining.is_empty() }
    } else { return Ok(true); };
    if !current {
        // A transported row retains its transport history; skipping its body
        // must not manufacture acknowledgement or rewrite delivered evidence.
        if queue.queued_prompt(row.id)?.is_some_and(|fresh| fresh.processed_at.is_none()) {
            queue.mark_superseded(row.id, "Batch notice superseded by current ownership or evidence")?;
        }
        notices.ack(id)?;
    }
    Ok(current)
}

/// Inbox drains stamp receipt/transport evidence before returning rows. Retire
/// obsolete notices before that transaction, not only before rendering bodies.
/// The supervisor outbox scopes this scan to this recipient's own notices.
pub fn refresh_batch_notices(root: &Path, queue: &dyn cas_store::PromptQueueStore, recipient: &str, session: Option<&str>) -> Result<()> {
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let notices = crate::store::open_supervisor_queue_store(root)?;
    for agent in agents.iter().filter(|agent| agent.role == cas_types::AgentRole::Supervisor && (agent.name == recipient || agent.id == recipient)) {
        for notice in notices.list_pending(&agent.id)? {
            let payload: serde_json::Value = serde_json::from_str(&notice.payload)?;
            let source = match payload["kind"].as_str() {
                Some("qa_batch_overdue" | "batch_receipt_offer" | "batch_close_hold" | "post_merge_close_recovery" | "premerge_verification") => format!("supervisor-notice:{}", notice.id),
                Some("progress_close_refused") => format!("lifecycle-wake:worker-attention:{}", notice.id),
                _ => continue,
            };
            if let Some(row) = queue.latest_from_source_to_targets(&source, &[&agent.name], session)? {
                batch_notice_deliverable(root, queue, &row)?;
            }
        }
    }
    Ok(())
}

/// cas-4b22: offer, never record, the batch QA receipt for parked deliveries
/// whose anchor is already on origin/<target>. A receipt needs a supervisor
/// recorder and an independent ledger author, so Cassy sends the supervisor
/// one notice per distinct uncovered delivery set naming the exact call with
/// the current target tip. Advancing the tip alone stays quiet. Returns notices sent.
pub fn offer_batch_receipts(cas_root: &Path) -> Result<usize> {
    use sha2::{Digest, Sha256};
    let pending = cas_store::pending_qa_batch_deferrals(cas_root)?;
    if pending.is_empty() {
        return Ok(0);
    }
    let tasks = crate::store::open_task_store(cas_root)?;
    let agents = crate::store::open_agent_store(cas_root)?.list(None)?;
    let mut live: std::collections::BTreeMap<(String, String, String, String, Option<String>), Vec<String>> = Default::default();
    for id in pending {
        let Ok(task) = tasks.get(&id) else { continue };
        let Some(recipient) = batch_owner(cas_root, &task, &agents)? else { continue };
        let (target, tip) = match batch_offer_evidence(cas_root, &task) {
            Ok(Some(evidence)) => evidence,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(task_id = id, %error, "batch offer evidence unavailable");
                continue;
            }
        };
        live.entry((target, tip, recipient.id, recipient.name, recipient.session)).or_default().push(id);
    }
    let notices = crate::store::open_supervisor_queue_store(cas_root)?;
    let mut sent = 0;
    for ((target, tip, id, name, session), mut ids) in live {
        ids.sort_unstable();
        ids.dedup();
        // cas-8863: the target tip is payload evidence, not offer identity.
        // cas-3e412: the owner is routing, not identity: one offer per set.
        let occurrence = format!("{:x}", Sha256::digest(serde_json::to_vec(&("set-v1", &target, &ids))?));
        // An undelivered row is repaired under the same key.
        if notices.get_by_transition_key(&format!("supervisor-notice:batch_receipt_offer:{occurrence}"))?
            .is_some_and(|notice| notice.prompt_delivered_at.is_some())
        {
            continue;
        }
        let detail = format!(
            "{} parked deliver{} already live on origin/{target} at {tip}: {}. {batch_close} \
             Initialize with cas qa ledger init --task <qa-task> --covers {covered}; keep every delivery ID in its covers: header. Before publishing, run cas qa ledger check <path> --task <qa-task> --covers {covered}. Walk and publish the ledger, then record: verification action=batch_receipt task_ids=[{}] staging_sha={tip} ledger_artifact_id=<id> ledger_path=<path> ledger_author=<walker>. \
             Cassy did not record it: a receipt needs a supervisor recorder and an independent ledger author.",
            ids.len(),
            if ids.len() == 1 { "y is" } else { "ies are" },
            ids.join(", "),
            ids.join(","),
            covered = ids.join(","),
            batch_close = Application.batch_close_rule(),
        );
        let recipient = crate::supervisor_notices::Recipient { id, name, session };
        crate::supervisor_notices::enqueue_once(cas_root, &recipient, "batch_receipt_offer", &detail, &occurrence, Some(serde_json::json!({"task_ids": ids})))?;
        sent += 1;
    }
    Ok(sent)
}

// US Central switches on March's second Sunday / November's first Sunday.
// Computing the offset avoids process-global TZ mutations.
fn format_ct(at: DateTime<Utc>) -> String {
    use chrono::{Datelike, TimeZone};
    let year = at.year();
    let sunday = |month: u32, ordinal: u32| {
        let first = chrono::NaiveDate::from_ymd_opt(year, month, 1).unwrap();
        1 + (7 - first.weekday().num_days_from_sunday()) % 7 + (ordinal - 1) * 7
    };
    let begin = Utc
        .with_ymd_and_hms(year, 3, sunday(3, 2), 8, 0, 0)
        .unwrap();
    let end = Utc
        .with_ymd_and_hms(year, 11, sunday(11, 1), 7, 0, 0)
        .unwrap();
    let hours = if at >= begin && at < end { 5 } else { 6 };
    at.with_timezone(&chrono::FixedOffset::west_opt(hours * 3600).unwrap())
        .format("at %Y-%m-%d %H:%M CT")
        .to_string()
}
#[derive(Serialize, Deserialize)]
struct ArmedRelease {
    epic: String,
    sha: String,
    branches: Vec<String>,
}
fn git_output(root: &Path, args: &[&str]) -> Result<String> {
    let mut command = crate::bounded_process::Command::new("git");
    command.current_dir(root).args(args);
    let cap = std::time::Duration::from_secs(2);
    let output = crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(cap),
        cap,
    )
    .map_err(|e| anyhow::anyhow!("Git probe: {e:?}"))?;
    ensure!(output.status.success(), "Git probe did not succeed");
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}
/// Durable branch-contained fallback, armed at the epic's merge request.
/// Best effort: arming never holds a merge or publication.
pub fn arm_on_merge(cas_root: &Path, epic: &Task, owner: &str) -> Result<()> {
    let Some(config) = configured(cas_root) else {
        return Ok(());
    };
    let Some(branch) = &epic.branch else {
        return Ok(());
    };
    let project = cas_root.parent().context("Missing project root")?;
    let sha = git_output(
        project,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{branch}^{{commit}}"),
        ],
    )?;
    if load(cas_root, &epic.id)?.is_some_and(|r| {
        r.sha == sha || git_output(project, &["merge-base", "--is-ancestor", &sha, &r.sha]).is_ok()
    }) {
        return Ok(());
    }
    let branches = if config.release_branches.is_empty() {
        vec![crate::worktree::GitOperations::new(project.to_path_buf()).default_branch()?]
    } else {
        config.release_branches
    };
    let _lock = lock(cas_root, &epic.id)?;
    let path = receipt_path(cas_root, &epic.id)?.with_extension("armed");
    let watch = ArmedRelease {
        epic: epic.id.clone(),
        sha,
        branches,
    };
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(&watch)?)?;
    fs::rename(tmp, path)?;
    let reminders = crate::store::open_reminder_store(cas_root)?;
    let pending = reminders.list_all_pending()?;
    for target in &watch.branches {
        let filter = serde_json::json!({"commit":watch.sha,"target_branch":target});
        if pending.iter().any(|r| {
            r.task_id.as_deref() == Some(&epic.id)
                && r.message.starts_with("POST-RELEASE AUTO START")
                && r.trigger_filter.as_ref() == Some(&filter)
        }) {
            continue;
        }
        reminders.create_with_scope(
            owner,
            None,
            "POST-RELEASE AUTO START: observe the landed epic before release notes and close",
            cas_store::ReminderTriggerType::Event,
            None,
            Some("branch_contained_in"),
            Some(&filter),
            7 * 24 * 3600,
            None,
            None,
            true,
            Some(&epic.id),
        )?;
    }
    Ok(())
}
/// Before a reminder is marked fired, so a failed start retries.
pub fn start_from_reminder(cas_root: &Path, reminder: &cas_store::Reminder) -> Result<()> {
    if reminder.trigger_event.as_deref() != Some("branch_contained_in")
        || !reminder.message.starts_with("POST-RELEASE AUTO START")
    {
        return Ok(());
    }
    let Some(epic) = reminder.task_id.as_deref() else {
        return Ok(());
    };
    let path = receipt_path(cas_root, epic)?.with_extension("armed");
    let Ok(bytes) = fs::read(path) else {
        return Ok(());
    };
    let watch: ArmedRelease = serde_json::from_slice(&bytes)?;
    if reminder
        .trigger_filter
        .as_ref()
        .and_then(|v| v.get("commit"))
        .and_then(serde_json::Value::as_str)
        == Some(&watch.sha)
    {
        start(cas_root, epic, &watch.sha)?;
    }
    Ok(())
}
fn start_landed(cas_root: &Path) -> Result<()> {
    let Ok(entries) = fs::read_dir(cas_root.join("post-release")) else {
        return Ok(());
    };
    let project = cas_root.parent().context("Missing project root")?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "armed") {
            continue;
        }
        let watch: ArmedRelease = serde_json::from_slice(&fs::read(path)?)?;
        if watch.branches.iter().any(|branch| {
            git_output(
                project,
                &[
                    "merge-base",
                    "--is-ancestor",
                    &watch.sha,
                    &format!("origin/{branch}"),
                ],
            )
            .is_ok()
        }) {
            start(cas_root, &watch.epic, &watch.sha)?;
        }
    }
    Ok(())
}
