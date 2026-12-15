//! Branch and tag reminders backed by bounded reads of the Git remote.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use crate::bounded_process::{Command, Deadline, run_command};

use super::CiWatchError;

/// External reminder conditions use the same low-frequency cadence as the
/// GitHub watcher. Their state is the pending reminder row, so a daemon
/// restart simply evaluates the row again rather than losing an in-memory
/// edge detector.
pub(crate) const EXTERNAL_WAKE_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const EXTERNAL_BRANCH_CONTAINED_EVENT: &str = "branch_contained_in";
pub(crate) const EXTERNAL_TAG_EXISTS_EVENT: &str = "tag_exists";
const EXTERNAL_GIT_TIMEOUT: Duration = Duration::from_secs(2);

/// A durable condition encoded in an event reminder's JSON filter. The
/// commit form is preferred for branch containment because a merge queue may
/// delete the source branch after landing; callers may still use a branch ref
/// in `commit` when that ref is intentionally retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExternalWakeCondition {
    BranchContained {
        commit: String,
        target_branch: String,
    },
    TagExists { tag: String },
}

/// The ref and commit that an external condition actually compared. Keeping
/// this separate from the user-supplied filter makes the fired reminder
/// explain which remote state caused the wake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalWakeObservation {
    pub(crate) compared_ref: String,
    pub(crate) compared_sha: String,
    pub(crate) landed_sha: Option<String>,
}

impl ExternalWakeCondition {
    /// The remote read this condition depends on. Conditions sharing a key
    /// share one fetch or `ls-remote` per scan (GH #1208).
    pub(crate) fn probe_key(&self) -> ExternalProbeKey {
        match self {
            Self::BranchContained { target_branch, .. } => {
                ExternalProbeKey::Branch(target_branch.clone())
            }
            Self::TagExists { tag } => ExternalProbeKey::Tag(tag.clone()),
        }
    }

    pub(crate) fn event_type(&self) -> &'static str {
        match self {
            Self::BranchContained { .. } => EXTERNAL_BRANCH_CONTAINED_EVENT,
            Self::TagExists { .. } => EXTERNAL_TAG_EXISTS_EVENT,
        }
    }

    pub(crate) fn to_json(&self) -> serde_json::Value {
        match self {
            Self::BranchContained {
                commit,
                target_branch,
            } => serde_json::json!({
                "commit": commit,
                "target_branch": target_branch,
            }),
            Self::TagExists { tag } => serde_json::json!({"tag": tag}),
        }
    }



    pub(crate) fn description_with_observation(
        &self,
        observation: &ExternalWakeObservation,
    ) -> String {
        match self {
            Self::BranchContained { commit, .. } => format!(
                "external condition satisfied: commit {commit} is contained in {}@{}",
                observation.compared_ref, observation.compared_sha
            ),
            Self::TagExists { tag } => format!(
                "external condition satisfied: tag {tag} exists at {}@{}",
                observation.compared_ref, observation.compared_sha
            ),
        }
    }
}

/// GH #1208: `target_branch` names a branch on origin. A remote-tracking
/// spelling (`origin/staging`, `refs/remotes/origin/staging`) or a full branch
/// ref (`refs/heads/staging`) becomes the bare branch name. Unnormalised, it
/// fetched `+refs/heads/origin/staging`, which fails on every probe, so the
/// reminder could never fire. One prefix is stripped; an empty result is the
/// caller's to reject.
pub(crate) fn normalize_external_target_branch(target: &str) -> &str {
    let target = target.trim();
    ["refs/remotes/origin/", "refs/heads/", "origin/"]
        .iter()
        .find_map(|prefix| target.strip_prefix(prefix))
        .unwrap_or(target)
}

/// Select the first usable alias, shared by reminder creation and execution.
/// A present but empty or malformed preferred key must not hide a valid alias.
pub(crate) fn external_filter_string(
    filter: &serde_json::Value,
    names: &[&str],
) -> Option<String> {
    let object = filter.as_object()?;
    names.iter().find_map(|name| {
        object
            .get(*name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_whitespace))
            .map(str::to_string)
    })
}

/// Parse the stable JSON contract accepted by `coordination.remind` for an
/// external condition. Keep this strict so a typo remains pending and visible
/// rather than silently becoming an always-true wake.
pub(crate) fn parse_external_wake_condition(
    event_type: &str,
    filter: &serde_json::Value,
) -> Result<ExternalWakeCondition, String> {
    filter
        .as_object()
        .ok_or_else(|| "external remind_filter must be a JSON object".to_string())?;
    let string_field = |name: &str| {
        external_filter_string(filter, &[name])
            .ok_or_else(|| format!("external remind_filter requires non-empty string field {name:?}"))
    };

    match event_type {
        EXTERNAL_BRANCH_CONTAINED_EVENT => {
            // `sha` names the commit for ci_completed and branch containment.
            let commit = external_filter_string(filter, &["commit", "branch_tip", "branch", "sha"])
                .ok_or_else(|| {
                    "branch_contained_in remind_filter requires string field `commit` (or `branch_tip`/`branch`/`sha`)".to_string()
                })?;
            let target_branch = external_filter_string(filter, &["target_branch", "target"])
                .ok_or_else(|| {
                    "branch_contained_in remind_filter requires string field `target_branch`".to_string()
                })?;
            let target_branch = normalize_external_target_branch(&target_branch).to_string();
            if target_branch.is_empty() {
                return Err(
                    "branch_contained_in target_branch must name a branch on origin".to_string(),
                );
            }
            if commit.starts_with('-') || target_branch.starts_with('-') {
                return Err("external git refs may not start with '-'".to_string());
            }
            Ok(ExternalWakeCondition::BranchContained {
                commit,
                target_branch,
            })
        }
        EXTERNAL_TAG_EXISTS_EVENT => {
            let tag = string_field("tag")?;
            if tag.starts_with('-') || tag.ends_with('/') {
                return Err("external tag must be a valid git ref name".to_string());
            }
            Ok(ExternalWakeCondition::TagExists { tag })
        }
        _ => Err(format!("unsupported external reminder event: {event_type}")),
    }
}

/// Evaluate one external condition using bounded git reads. Branch containment
/// refreshes the named origin branch, and tag existence queries origin directly,
/// so local refs cannot satisfy a reminder for unpublished state.
/// A normal non-zero git status means the condition is false (for example the
/// target branch or tag is not present yet); process failures/timeouts are
/// surfaced so the daemon can retain the pending row and retry on a later
/// cadence.
#[cfg(test)]
pub(crate) fn external_wake_condition_satisfied(
    project: &Path,
    condition: &ExternalWakeCondition,
) -> Result<bool, CiWatchError> {
    Ok(external_wake_condition_observation(project, condition)?.is_some())
}

/// Evaluate an external condition and return the exact ref/SHA that was
/// compared when it is satisfied. For branch conditions, the fetch is forced
/// into `refs/remotes/origin/<target>`; for tags, the remote is queried without
/// updating local refs. Failures return false without consulting local state.
#[cfg(test)]
pub(crate) fn external_wake_condition_observation(
    project: &Path,
    condition: &ExternalWakeCondition,
) -> Result<Option<ExternalWakeObservation>, CiWatchError> {
    ExternalWakeProbe::new(|args: &[String]| run_external_git_command(project, args))
        .observe(condition)
}

/// The remote read an external condition depends on: one origin branch or one
/// origin tag.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum ExternalProbeKey {
    Branch(String),
    Tag(String),
}

impl std::fmt::Display for ExternalProbeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Branch(branch) => write!(f, "origin branch {branch}"),
            Self::Tag(tag) => write!(f, "origin tag {tag}"),
        }
    }
}

/// The parts of one bounded git invocation an external probe reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalGitOutput {
    pub(crate) success: bool,
    pub(crate) stdout: String,
}

/// What one scan learned about a remote ref.
#[derive(Debug, Clone)]
enum RemoteRead {
    /// The ref exists on origin at this commit or tag object.
    Tip(String),
    /// Origin answered and the ref is absent, or its name is invalid.
    Absent,
    /// The fetch or `ls-remote` exited non-zero, for example a missing
    /// remote branch or an unreachable origin.
    Unreachable,
    /// git timed out or could not run.
    Unavailable(CiWatchError),
}

impl RemoteRead {
    fn failed(&self) -> bool {
        matches!(self, Self::Unreachable | Self::Unavailable(_))
    }
}

/// One scan's view of origin (GH #1208). Each remote branch is fetched, and
/// each tag listed, at most once per probe however many reminders name it;
/// the per-reminder work after that is local (`rev-parse`, `merge-base`).
/// `run` executes one bounded git command in the project, so tests can count
/// and fail the network calls.
pub(crate) struct ExternalWakeProbe<R> {
    run: R,
    reads: BTreeMap<ExternalProbeKey, RemoteRead>,
}

impl<R> ExternalWakeProbe<R>
where
    R: FnMut(&[String]) -> Result<ExternalGitOutput, CiWatchError>,
{
    pub(crate) fn new(run: R) -> Self {
        Self {
            run,
            reads: BTreeMap::new(),
        }
    }

    fn git(&mut self, args: &[&str]) -> Result<ExternalGitOutput, CiWatchError> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        (self.run)(&args)
    }

    fn resolve_commit(&mut self, revision: &str) -> Result<Option<String>, CiWatchError> {
        let output = self.git(&["rev-parse", "--verify", "--quiet", &format!("{revision}^{{commit}}")])?;
        let sha = output.stdout.trim();
        Ok((output.success && !sha.is_empty()).then(|| sha.to_string()))
    }

    fn read_branch(&mut self, target_branch: &str) -> RemoteRead {
        match self.git(&["check-ref-format", "--branch", target_branch]) {
            Err(error) => return RemoteRead::Unavailable(error),
            Ok(output) if !output.success => return RemoteRead::Absent,
            Ok(_) => {}
        }
        let target_ref = format!("refs/remotes/origin/{target_branch}");
        // Never fall back to an existing remote-tracking ref if the refresh
        // fails: that ref may be exactly the stale state that caused a false
        // positive such as reminder #1179.
        let refspec = format!("+refs/heads/{target_branch}:{target_ref}");
        match self.git(&["fetch", "--no-tags", "origin", &refspec]) {
            Err(error) => return RemoteRead::Unavailable(error),
            Ok(output) if !output.success => return RemoteRead::Unreachable,
            Ok(_) => {}
        }
        match self.resolve_commit(&target_ref) {
            Err(error) => RemoteRead::Unavailable(error),
            Ok(None) => RemoteRead::Absent,
            Ok(Some(sha)) => RemoteRead::Tip(sha),
        }
    }

    fn read_tag(&mut self, tag: &str) -> RemoteRead {
        let tag_ref = format!("refs/tags/{tag}");
        let output = match self.git(&["ls-remote", "--tags", "--refs", "origin", &tag_ref]) {
            Err(error) => return RemoteRead::Unavailable(error),
            Ok(output) if !output.success => return RemoteRead::Unreachable,
            Ok(output) => output,
        };
        // ls-remote patterns can match suffixes and globs. Accept only the
        // exact ref requested, including for annotated tags.
        output
            .stdout
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find_map(|(sha, remote_ref)| {
                (remote_ref == tag_ref && !sha.is_empty()).then(|| sha.to_string())
            })
            .map_or(RemoteRead::Absent, RemoteRead::Tip)
    }

    fn remote_read(&mut self, key: &ExternalProbeKey) -> RemoteRead {
        if let Some(read) = self.reads.get(key) {
            return read.clone();
        }
        let read = match key {
            ExternalProbeKey::Branch(branch) => self.read_branch(branch),
            ExternalProbeKey::Tag(tag) => self.read_tag(tag),
        };
        self.reads.insert(key.clone(), read.clone());
        read
    }

    /// Evaluate one condition against this scan's view of origin. A normal
    /// non-zero git status means the condition is false (for example the
    /// target branch or tag is not present yet); timeouts and spawn failures
    /// are returned so the caller retains the pending row.
    pub(crate) fn observe(
        &mut self,
        condition: &ExternalWakeCondition,
    ) -> Result<Option<ExternalWakeObservation>, CiWatchError> {
        let compared_sha = match self.remote_read(&condition.probe_key()) {
            RemoteRead::Tip(sha) => sha,
            RemoteRead::Absent | RemoteRead::Unreachable => return Ok(None),
            RemoteRead::Unavailable(error) => return Err(error),
        };
        match condition {
            ExternalWakeCondition::BranchContained {
                commit,
                target_branch,
            } => {
                let Some(commit_sha) = self.resolve_commit(commit)? else {
                    return Ok(None);
                };
                let contained = self
                    .git(&["merge-base", "--is-ancestor", &commit_sha, &compared_sha])?
                    .success;
                Ok(contained.then(|| ExternalWakeObservation {
                    compared_ref: format!("refs/remotes/origin/{target_branch}"),
                    compared_sha,
                    landed_sha: None,
                }))
            }
            ExternalWakeCondition::TagExists { tag } => Ok(Some(ExternalWakeObservation {
                compared_ref: format!("refs/tags/{tag}"),
                compared_sha,
                landed_sha: None,
            })),
        }
    }

    /// First appearance of a delivery on the target's first-parent history,
    /// rather than a later target tip observed by the completion scan.
    pub(crate) fn delivery_landing(&mut self, commit: &str, target: &str) -> Result<String, CiWatchError> {
        let source = self.resolve_commit(commit)?.ok_or_else(|| CiWatchError::Unavailable("delivery commit unavailable".into()))?;
        if source == target { return Ok(source); }
        let output = self.git(&["rev-list", "--first-parent", "--reverse",
            "--ancestry-path", &format!("{source}..{target}")])?;
        let candidate = output.stdout.lines().next().filter(|_| output.success)
            .ok_or_else(|| CiWatchError::Unavailable("delivery landing unavailable".into()))?.trim().to_string();
        if self.resolve_commit(&format!("{candidate}^1"))?.as_deref() == Some(source.as_str()) {
            Ok(source)
        } else { Ok(candidate) }
    }

    /// Each remote read this probe made, and whether it failed (a fetch or
    /// `ls-remote` that exited non-zero, timed out or could not run).
    pub(crate) fn read_outcomes(&self) -> Vec<(ExternalProbeKey, bool)> {
        self.reads
            .iter()
            .map(|(key, read)| (key.clone(), read.failed()))
            .collect()
    }
}

/// Run one bounded git command for an external reminder probe.
pub(crate) fn run_external_git_command(
    project: &Path,
    args: &[String],
) -> Result<ExternalGitOutput, CiWatchError> {
    // Reported when it runs on a daemon lane (cas-4491f): the reminder tests
    // count these instead of timing the pass.
    cas_store::lane_guard::note_blocking_call(
        cas_store::lane_guard::BlockingKind::Command,
        "git external reminder probe",
    );
    let mut command = Command::new("git");
    command.args(args).current_dir(project);
    run_command(
        &mut command,
        Deadline::after(EXTERNAL_GIT_TIMEOUT),
        EXTERNAL_GIT_TIMEOUT,
    )
    .map(|output| ExternalGitOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
    .map_err(|error| {
        CiWatchError::Unavailable(match error {
            crate::bounded_process::BoundedCommandError::TimedOut => {
                "git external reminder probe timed out".to_string()
            }
            crate::bounded_process::BoundedCommandError::Io => {
                "git is unavailable for external reminder probe".to_string()
            }
        })
    })
}
