use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use crate::bounded_process::Command;
use std::process::Output;
use std::time::Duration;

use cas_store::TaskStore;
use cas_types::{DeliveryMode, Task};

use crate::bounded_process::{Deadline, run_command};
use crate::gates::claims;
use crate::gates::declarations::{SCAN_ROOTS, is_declaration_source, parse};
use crate::git_evidence::{is_safe_git_refname, resolve_branch_sha};

use super::{freshest_target_ref, origin_remote_configured, remote_branch_name, task_delivery_branch_candidates};

/// Gate codes this delivery adds against the target, with the target's current tip.
fn added(probe: &GitProbe, repo: &Path, target: &str, head: &str) -> Result<Option<(String, BTreeSet<String>)>, String> {
    if !repo.join("cas-cli/build.rs").is_file() {
        return Ok(None);
    }
    let current_target = resolve_branch_sha(repo, &freshest_target_ref(repo, target))
        .ok_or_else(|| format!("Could not resolve the gate allocation target {target}."))?;
    let base = probe.text(&["merge-base", head, &current_target])?;
    let ours = probe.added_codes(&base, head)?;
    Ok((!ours.is_empty()).then_some((current_target, ours)))
}

/// The refusal for a delivery that declares a gate code another task reserved in the Cassy
/// store (GH #2496). A claim is explicit, so unlike the branch comparison in [`check`] this
/// blocks; an unreadable repository or store never does.
pub(super) fn claim_refusal(repo: &Path, store: &dyn TaskStore, task: &Task, target: &str, head: &str) -> Option<String> {
    let probe = GitProbe { repo, deadline: Deadline::after(Duration::from_secs(12)) };
    let (_, ours) = added(&probe, repo, target, head).ok()??;
    let tasks = store.list(None).ok()?;
    ours.into_iter().find_map(|code| {
        let claimant = claims::claimant(&tasks, task, &code)?;
        Some(format!(
            "Gate code {code} is reserved by task {} ({}). Run `cas gates next --task {}` for a free code, declare that one and push the corrected delivery.",
            claimant.id, claimant.title, task.id,
        ))
    })
}

pub(super) fn check(repo: &Path, store: &dyn TaskStore, task: &Task, target: &str, head: &str) -> Result<(), String> {
    let probe = GitProbe { repo, deadline: Deadline::after(Duration::from_secs(12)) };
    let Some((current_target, ours)) = added(&probe, repo, target, head)? else { return Ok(()) };

    let peers: Vec<_> = store.list(None).map_err(|error| error.to_string())?
        .into_iter()
        .filter(|peer| peer.id != task.id && !peer.is_terminal()
            && !matches!((&peer.origin_project, &task.origin_project), (Some(peer), Some(own)) if peer != own))
        .map(|peer| (peer.delivery_mode, task_delivery_branch_candidates(&peer)))
        .collect();
    let target = remote_branch_name(target);
    let remote = origin_remote_configured(repo);
    let published = if remote {
        probe.published_branches(std::iter::once(target).chain(peers.iter()
            .filter(|(mode, _)| *mode != DeliveryMode::LocalMerge)
            .flat_map(|(_, branches)| branches.iter().map(|branch| remote_branch_name(branch)))))?
    } else {
        BTreeMap::new()
    };
    let mut comparisons = vec![(target.to_string(), published.get(target).cloned().unwrap_or(current_target))];
    for (mode, branches) in peers {
        if let Some(peer) = branches.into_iter().find_map(|branch| {
            let branch = remote_branch_name(&branch);
            let tip = if remote && mode != DeliveryMode::LocalMerge {
                published.get(branch).cloned()
            } else {
                resolve_branch_sha(repo, &format!("refs/heads/{branch}"))
            }?;
            Some((branch.to_string(), tip))
        }) {
            comparisons.push(peer);
        }
    }
    let mut checked = BTreeSet::new();
    for (branch, tip) in comparisons {
        if tip == head || !checked.insert(tip.clone()) {
            continue;
        }
        let shared = probe.text(&["merge-base", head, &tip])?;
        if shared == head || shared == tip {
            continue;
        }
        let theirs = probe.added_codes(&shared, &tip)?;
        if let Some(code) = ours.intersection(&theirs).next() {
            return Err(format!("Gate code {code} is also allocated on {branch} at {}. Pick an unused code and push the corrected delivery.", &tip[..12]));
        }
    }
    Ok(())
}

struct GitProbe<'a> {
    repo: &'a Path,
    deadline: Deadline,
}

impl GitProbe<'_> {
    fn run(&self, args: &[&str]) -> Result<Output, String> {
        cas_store::lane_guard::note_blocking_call(cas_store::lane_guard::BlockingKind::Command, "git");
        let mut command = Command::new("git");
        command.args(args).current_dir(self.repo).env("GIT_TERMINAL_PROMPT", "0");
        run_command(&mut command, self.deadline, Duration::from_secs(5))
            .map_err(|error| format!("Could not check gate allocations: git {}: {error:?}", args[0]))
    }

    fn text(&self, args: &[&str]) -> Result<String, String> {
        let output = self.run(args)?;
        if !output.status.success() {
            return Err(format!("Could not check gate allocations: git {}: {}", args[0], String::from_utf8_lossy(&output.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn published_branches<'a>(&self, branches: impl Iterator<Item = &'a str>) -> Result<BTreeMap<String, String>, String> {
        let refs: BTreeSet<_> = branches.filter(|branch| is_safe_git_refname(branch))
            .map(|branch| format!("refs/heads/{branch}")).collect();
        if refs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut args = vec!["ls-remote", "--heads", "origin"];
        args.extend(refs.iter().map(String::as_str));
        let listing = self.text(&args)?;
        let mut published = BTreeMap::new();
        for (sha, reference) in listing.lines().filter_map(|line| line.split_once('\t')) {
            if refs.contains(reference) && matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                published.insert(reference["refs/heads/".len()..].to_string(), sha.to_string());
            }
        }
        let mut missing = BTreeSet::new();
        for sha in published.values() {
            if !self.run(&["cat-file", "-e", &format!("{sha}^{{commit}}")])?.status.success() {
                missing.insert(sha.as_str());
            }
        }
        if !missing.is_empty() {
            let mut fetch = vec!["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--refmap=", "origin"];
            fetch.extend(missing);
            self.text(&fetch)?;
        }
        Ok(published)
    }

    fn added_codes(&self, base: &str, tip: &str) -> Result<BTreeSet<String>, String> {
        let mut name_diff = vec!["diff", "--name-only", "--no-renames", "-z", base, tip, "--"];
        name_diff.extend(SCAN_ROOTS);
        let names = self.text(&name_diff)?;
        let paths: Vec<_> = names.split('\0').filter(|path| is_declaration_source(Path::new(path)))
            .map(|path| format!(":(literal){path}")).collect();
        if paths.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut diff = vec!["diff", "--unified=0", "--no-renames", "--no-ext-diff", "--no-textconv", "--no-color", base, tip, "--"];
        diff.extend(paths.iter().map(String::as_str));
        let mut added = BTreeSet::new();
        let mut removed = BTreeSet::new();
        for line in self.text(&diff)?.lines() {
            if let Some((code, ..)) = line.strip_prefix('+').and_then(|line| parse(line).ok().flatten()) {
                added.insert(code);
            } else if let Some((code, ..)) = line.strip_prefix('-').and_then(|line| parse(line).ok().flatten()) {
                removed.insert(code);
            }
        }
        added.retain(|code| !removed.contains(code));
        Ok(added)
    }
}
