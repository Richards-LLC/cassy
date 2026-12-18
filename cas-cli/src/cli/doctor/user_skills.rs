//! User skill diagnostics, install parity, and repairs.

use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::cli::Cli;

use super::{Check, CheckStatus, DoctorArgs, confirm_doctor_consent};

// ---------------------------------------------------------------------------
// Stray user-level skills (cas-332f)
// ---------------------------------------------------------------------------

/// Skills that were once hand-installed into a user skills directory and are
/// now owned by a builtin. Each entry names the builtin that supersedes it.
///
/// This list exists because [`crate::builtins::prune_stale_cas_skill_dirs`]
/// only ever removes `cas-*` directories and the builtin names in
/// [`crate::builtins::SHIPPED_NON_CAS_SKILL_DIRS`], so any other
/// hand-installed skill is never written by `cas update` **and** never pruned by it —
/// it simply persists forever, unreachable by any test in this repo. That is
/// exactly how `retired posting skill` kept documenting a retired hub tool contract
/// after every in-repo copy had been corrected.
static RETIRED_USER_SKILLS: std::sync::LazyLock<Vec<(&'static str, &'static str)>> =
    std::sync::LazyLock::new(|| {
        vec![(
            cas_types::violet_compatibility::violet_compatibility()
                .retired_post_skill
                .as_str(),
            "violet",
        )]
    });

/// Why a user-level skill directory should not be on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StrayReason {
    /// Retired in favour of the named builtin, which now owns the contract.
    RetiredBy(&'static str),
    /// Carries the `managed_by: cas` marker but is not in the builtin catalog,
    /// so `cas update` will never refresh it again.
    OrphanedManagedCopy,
}

/// Filesystem identity captured while a stale skill is reported. Paths and
/// canonical strings are not enough for a destructive follow-up: the same
/// path can be retargeted to a different root between the report and `--yes`.
/// Unix device/inode pairs identify the directory and marker object that were
/// actually scanned. Platforms without a stable identity primitive fail
/// closed at cleanup rather than treating a path as ownership proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StaleSkillIdentity {
    root: FileIdentity,
    skill_dir: FileIdentity,
    ownership_file: FileIdentity,
}

fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let metadata = fs::metadata(path)?;
        return Ok(FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        });
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "filesystem identity is unavailable on this platform",
        ))
    }
}

fn stale_skill_identity(
    root: &Path,
    skill_dir: &Path,
    ownership_file: &Path,
) -> Option<StaleSkillIdentity> {
    Some(StaleSkillIdentity {
        root: file_identity(root).ok()?,
        skill_dir: file_identity(skill_dir).ok()?,
        ownership_file: file_identity(ownership_file).ok()?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StrayUserSkill {
    name: String,
    path: PathBuf,
    reason: StrayReason,
    scan_identity: Option<StaleSkillIdentity>,
}

/// Decide a single skill directory's fate from its name and `SKILL.md` body.
///
/// A user skill that merely shares a name with a builtin is **not** flagged:
/// that is the normal case for a builtin projected into the user directory,
/// and calling it a shadow would make this check cry wolf on every machine.
fn classify_user_skill(
    name: &str,
    content: &str,
    builtin_skill_names: &std::collections::HashSet<String>,
) -> Option<StrayReason> {
    if crate::builtins::is_managed_by_cas(content) && !builtin_skill_names.contains(name) {
        return Some(StrayReason::OrphanedManagedCopy);
    }
    if let Some((_, superseded_by)) = RETIRED_USER_SKILLS.iter().find(|(n, _)| *n == name) {
        return Some(StrayReason::RetiredBy(superseded_by));
    }
    None
}

/// Skill names one catalog ships, taken from the embedded catalog rather than
/// from disk, so the comparison is against what this binary would actually
/// write.
///
/// Per-catalog and not merged: each harness gets its own set. Codex ships
/// skills Claude does not (`cas-codex-supervisor-checklist`), so comparing a
/// `~/.codex/skills` directory against the Claude catalog reports a perfectly
/// current builtin as an orphan.
fn catalog_skill_names(
    catalog: &[crate::builtins::BuiltinFile],
) -> std::collections::HashSet<String> {
    catalog
        .iter()
        .filter_map(|file| file.path.strip_prefix("skills/"))
        .filter_map(|rest| rest.split('/').next())
        .map(str::to_string)
        .collect()
}

/// Scan the given user skills directories. Results are deduplicated by
/// **canonical** path: several Claude account directories symlink a single
/// shared `skills/` directory, so a naive walk reports the same file three
/// times and an operator "fixes" one file over and over.
pub(super) fn scan_user_skill_dirs(
    targets: &[(PathBuf, std::collections::HashSet<String>)],
) -> Vec<StrayUserSkill> {
    let mut seen = std::collections::HashSet::new();
    let mut strays = Vec::new();
    for (dir, builtin_skill_names) in targets {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let skill_file = path.join("SKILL.md");
            let canonical = skill_file
                .canonicalize()
                .unwrap_or_else(|_| skill_file.clone());
            if !seen.insert(canonical) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let content = fs::read_to_string(&skill_file).unwrap_or_default();
            if let Some(reason) = classify_user_skill(name, &content, builtin_skill_names) {
                strays.push(StrayUserSkill {
                    name: name.to_string(),
                    path: skill_file,
                    reason,
                    scan_identity: stale_skill_identity(dir, &path, &path.join("SKILL.md")),
                });
            }
        }
    }
    strays.sort_by(|a, b| a.path.cmp(&b.path));
    strays
}

/// One skill name present in more than one user-level skills directory with
/// differing `SKILL.md` content (GH #810, cas-d019). Identical copies are not
/// reported: they are the normal projected state. The embedded catalogs are
/// the canonical source; their deliberate per-harness tool namespace spelling
/// is normalized before comparing copies, while every other difference remains
/// a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DivergentUserSkill {
    name: String,
    canonical: PathBuf,
    others: Vec<PathBuf>,
}

/// The directory that owns a user skill when copies disagree: the Claude
/// user scope (`~/.claude/skills`, or `CLAUDE_CONFIG_DIR` when set).
pub(super) fn canonical_user_skills_dir() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(configured).join("skills"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude").join("skills"))
}

/// Return whether a skill body belongs to one of the embedded harness
/// projections for `name`. The managed marker is the normal ownership proof;
/// the catalog match also recognizes an older exact projection that predates
/// the marker. A user-authored skill is never normalized merely because it
/// happens to mention two Cassy tool prefixes.
fn is_embedded_skill_projection(name: &str, content: &str) -> bool {
    let expected_path = format!("skills/{name}/SKILL.md");
    let normalized = crate::builtins::normalize_harness_skill_content(content);
    [
        crate::builtins::BUILTIN_SKILLS,
        crate::builtins::CODEX_BUILTIN_SKILLS,
        crate::builtins::GROK_BUILTIN_SKILLS,
    ]
    .into_iter()
    .flat_map(|catalog| catalog.iter())
    .filter(|builtin| builtin.path == expected_path)
    .any(|builtin| crate::builtins::normalize_harness_skill_content(builtin.content) == normalized)
}

/// Group `SKILL.md` files by skill name across `dirs` (canonical-path
/// deduplicated like [`scan_user_skill_dirs`]) and keep the names whose
/// copies differ. The canonical copy is the one under `canonical_dir` when
/// present, else the lexically first path.
pub(super) fn find_divergent_user_skills(dirs: &[PathBuf], canonical_dir: &Path) -> Vec<DivergentUserSkill> {
    let mut by_name: std::collections::BTreeMap<String, Vec<(PathBuf, String)>> =
        std::collections::BTreeMap::new();
    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let skill_file = path.join("SKILL.md");
            if !path.is_dir() || !skill_file.is_file() {
                continue;
            }
            let canonical = skill_file.canonicalize().unwrap_or_else(|_| skill_file.clone());
            if !seen.insert(canonical) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(content) = fs::read_to_string(&skill_file) else {
                continue;
            };
            // Namespace normalization is a Cassy-owned projection rule, not
            // permission to disregard arbitrary user-authored content. An
            // unmarked skill that happens to use two harness prefixes remains
            // a real divergence.
            let normalized = if crate::builtins::is_managed_by_cas(&content)
                || is_embedded_skill_projection(name, &content)
            {
                crate::builtins::normalize_harness_skill_content(&content)
            } else {
                content
            };
            by_name
                .entry(name.to_string())
                .or_default()
                .push((skill_file, normalized));
        }
    }
    by_name
        .into_iter()
        .filter_map(|(name, mut copies)| {
            if copies.len() < 2 || copies.iter().all(|(_, body)| *body == copies[0].1) {
                return None;
            }
            copies.sort_by(|a, b| a.0.cmp(&b.0));
            let canonical_index = copies
                .iter()
                .position(|(path, _)| path.starts_with(canonical_dir))
                .unwrap_or(0);
            let (canonical, canonical_body) = copies.remove(canonical_index);
            Some(DivergentUserSkill {
                name,
                canonical,
                // Only the copies that actually disagree with the canonical
                // file are named; identical projections are fine where they are.
                others: copies
                    .into_iter()
                    .filter(|(_, body)| *body != canonical_body)
                    .map(|(path, _)| path)
                    .collect(),
            })
        })
        .collect()
}

pub(super) fn divergent_user_skills_check(divergent: &[DivergentUserSkill]) -> Check {
    if divergent.is_empty() {
        return Check::new(
            "duplicate skills",
            CheckStatus::Ok,
            "no user-level skill has unexpected drift after harness namespace normalization",
        );
    }
    let detail = divergent
        .iter()
        .map(|entry| {
            format!(
                "{} (canonical {}; differs: {})",
                entry.name,
                entry.canonical.display(),
                entry
                    .others
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Check::new(
        "duplicate skills",
        CheckStatus::Warning,
        format!(
            "{} skill(s) have unexpected drift from the canonical Cassy source: {detail}. \
             Intentional Claude/Codex/Grok tool-namespace twins are ignored. Review the differing copy, then run `cas update --user`",
            divergent.len()
        ),
    )
}

/// Every user-level skills directory this machine might carry.
///
/// `cas update --user` writes into `~/.claude`, `~/.codex` and `~/.grok`, and
/// a Claude install may additionally use per-account directories selected by
/// `CLAUDE_CONFIG_DIR`. Several of those commonly symlink one shared
/// `skills/`, which [`scan_user_skill_dirs`] deduplicates.
pub(super) fn user_skill_scan_targets() -> Vec<(PathBuf, std::collections::HashSet<String>)> {
    let claude = catalog_skill_names(&crate::builtins::user_skill_catalog_for_harness(
        cas_mux::SupervisorCli::Claude,
    ));
    let codex = catalog_skill_names(&crate::builtins::user_skill_catalog_for_harness(
        cas_mux::SupervisorCli::Codex,
    ));
    let grok = catalog_skill_names(&crate::builtins::user_skill_catalog_for_harness(
        cas_mux::SupervisorCli::Grok,
    ));

    let mut targets = Vec::new();
    if let Some(configured) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        targets.push((PathBuf::from(configured).join("skills"), claude.clone()));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        targets.push((home.join(".claude").join("skills"), claude.clone()));
        targets.push((home.join(".codex").join("skills"), codex));
        targets.push((home.join(".grok").join("skills"), grok));
        // Per-account Claude profiles (`~/.claude-alt`, `~/.claude-<email>`).
        if let Ok(entries) = fs::read_dir(&home) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".claude-"))
                {
                    targets.push((path.join("skills"), claude.clone()));
                }
            }
        }
    }
    targets
}

/// Render the scan as a doctor row. Warning, never Error: a stale skill misleads
/// an agent but breaks nothing on its own. Only positively identified
/// `managed_by: cas` entries are eligible for the supported `--fix --yes` path;
/// unmarked user skills stay under the user's control.
pub(super) fn stray_user_skills_check(strays: &[StrayUserSkill]) -> Check {
    if strays.is_empty() {
        return Check::new(
            "user skills",
            CheckStatus::Ok,
            "no stale or orphaned user-level skills",
        );
    }
    let detail = strays
        .iter()
        .map(|stray| match &stray.reason {
            StrayReason::RetiredBy(builtin) => {
                format!("{} (retired; {builtin} owns it now)", stray.path.display())
            }
            StrayReason::OrphanedManagedCopy => {
                format!(
                    "{} (managed_by: cas but no longer a builtin)",
                    stray.path.display()
                )
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let managed_count = strays
        .iter()
        .filter(|stray| matches!(stray.reason, StrayReason::OrphanedManagedCopy))
        .count();
    let retired_user_count = strays
        .iter()
        .filter(|stray| matches!(stray.reason, StrayReason::RetiredBy(_)))
        .count();
    let remediation = if managed_count > 0 && retired_user_count > 0 {
        format!(
            "Review then run `cas doctor --fix --yes` to remove the {managed_count} managed_by: cas entry; {retired_user_count} retired user-authored skill(s) require manual review and are preserved"
        )
    } else if managed_count > 0 {
        "Review then run `cas doctor --fix --yes` to remove only managed_by: cas entries; unmarked user skills are preserved".to_string()
    } else {
        "Review and remove retired user-authored skill directories manually after confirming they are no longer needed; `cas doctor --fix --yes` preserves unmarked user skills".to_string()
    };
    Check::new(
        "user skills",
        CheckStatus::Warning,
        format!(
            "{} stale user-level skill file(s) no `cas update` will ever refresh: {detail}. {remediation}",
            strays.len()
        ),
    )
}

/// Remove only stale managed skill directories that were found under the
/// current scanner's known user-skill roots. Re-read the marker immediately
/// before deletion and refuse symlinks or paths that no longer belong to one
/// of those roots, so a changed fixture cannot turn a report into an escape.
fn remove_stale_managed_user_skills(
    strays: &[StrayUserSkill],
    targets: &[(PathBuf, std::collections::HashSet<String>)],
) -> std::io::Result<Vec<String>> {
    let trusted_roots: Vec<PathBuf> = targets
        .iter()
        .filter_map(|(root, _)| root.canonicalize().ok())
        .collect();
    let mut removed = Vec::new();
    for stray in strays {
        if !matches!(stray.reason, StrayReason::OrphanedManagedCopy) {
            continue;
        }
        let Some(scan_identity) = stray.scan_identity else {
            continue;
        };
        let Some(skill_dir) = stray.path.parent() else {
            continue;
        };
        let Some(root) = skill_dir.parent() else {
            continue;
        };
        let Ok(canonical_root) = root.canonicalize() else {
            continue;
        };
        if !trusted_roots.iter().any(|candidate| *candidate == canonical_root) {
            continue;
        }
        let Ok(current_root_identity) = file_identity(root) else {
            continue;
        };
        if current_root_identity != scan_identity.root {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(skill_dir) else {
            continue;
        };
        if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
            continue;
        }
        let Ok(canonical_skill_dir) = skill_dir.canonicalize() else {
            continue;
        };
        let Ok(relative) = canonical_skill_dir.strip_prefix(&canonical_root) else {
            continue;
        };
        if relative.components().count() != 1 {
            continue;
        }
        // Ownership must be an ordinary file in the selected directory. A
        // symlink can point at a managed marker elsewhere while the enclosing
        // directory remains user-owned; following it would make --yes delete
        // that user's directory.
        let Ok(ownership_metadata) = fs::symlink_metadata(&stray.path) else {
            continue;
        };
        if !ownership_metadata.file_type().is_file()
            || ownership_metadata.file_type().is_symlink()
        {
            continue;
        }
        let Ok(canonical_ownership_file) = stray.path.canonicalize() else {
            continue;
        };
        if canonical_ownership_file != canonical_skill_dir.join("SKILL.md") {
            continue;
        }
        let Ok(current_skill_identity) = file_identity(skill_dir) else {
            continue;
        };
        let Ok(current_ownership_identity) = file_identity(&stray.path) else {
            continue;
        };
        if current_skill_identity != scan_identity.skill_dir
            || current_ownership_identity != scan_identity.ownership_file
        {
            continue;
        }
        let Ok(content) = fs::read_to_string(&stray.path) else {
            continue;
        };
        if !crate::builtins::is_managed_by_cas(&content) {
            continue;
        }
        // Revalidate both the ownership file and the root immediately before
        // the destructive operation. This keeps a report from authorizing a
        // replacement file, symlink, or moved root after it was scanned.
        let Ok(final_skill_metadata) = fs::symlink_metadata(skill_dir) else {
            continue;
        };
        let Ok(final_ownership_metadata) = fs::symlink_metadata(&stray.path) else {
            continue;
        };
        let Ok(final_root) = root.canonicalize() else {
            continue;
        };
        let Ok(final_skill_dir) = skill_dir.canonicalize() else {
            continue;
        };
        let Ok(final_ownership_file) = stray.path.canonicalize() else {
            continue;
        };
        let Ok(final_root_identity) = file_identity(root) else {
            continue;
        };
        let Ok(final_skill_identity) = file_identity(skill_dir) else {
            continue;
        };
        let Ok(final_ownership_identity) = file_identity(&stray.path) else {
            continue;
        };
        if !final_skill_metadata.file_type().is_dir()
            || final_skill_metadata.file_type().is_symlink()
            || !final_ownership_metadata.file_type().is_file()
            || final_ownership_metadata.file_type().is_symlink()
            || final_root != canonical_root
            || final_skill_dir != canonical_skill_dir
            || final_ownership_file != canonical_skill_dir.join("SKILL.md")
            || final_root_identity != scan_identity.root
            || final_skill_identity != scan_identity.skill_dir
            || final_ownership_identity != scan_identity.ownership_file
        {
            continue;
        }
        fs::remove_dir_all(skill_dir)?;
        removed.push(stray.name.clone());
    }
    Ok(removed)
}

/// Apply the supported stale-skill cleanup, or return a dry-run row when the
/// explicit destructive consent flag was not supplied.
pub(super) fn stale_user_skills_autofix(args: &DoctorArgs, cli: &Cli) -> Option<Check> {
    let targets = user_skill_scan_targets();
    let strays = scan_user_skill_dirs(&targets);
    let managed_count = strays
        .iter()
        .filter(|stray| matches!(stray.reason, StrayReason::OrphanedManagedCopy))
        .count();
    if managed_count == 0 {
        return None;
    }

    let summary = format!(
        "Doctor found {managed_count} stale managed skill(s); only entries marked `managed_by: cas` will be removed, and user-authored skills will be preserved."
    );
    if !confirm_doctor_consent(cli, args.yes, &summary) {
        return Some(Check::new(
            "auto-fix",
            CheckStatus::Info,
            format!(
                "{summary} Dry run only; re-run `cas doctor --fix --yes` to apply."
            ),
        ));
    }

    match remove_stale_managed_user_skills(&strays, &targets) {
        Ok(removed) if removed.len() == managed_count => Some(Check::new(
            "auto-fix",
            CheckStatus::Ok,
            format!(
                "fixed: user skills — removed {} stale managed skill {}; unmarked user skills were preserved",
                removed.len(),
                if removed.len() == 1 {
                    "directory"
                } else {
                    "directories"
                }
            ),
        )),
        Ok(removed) => Some(Check::new(
            "auto-fix",
            CheckStatus::Warning,
            format!(
                "stale managed skill cleanup skipped {} candidate(s) because ownership or scan-root safety could not be verified; removed {} and preserved the rest",
                managed_count.saturating_sub(removed.len()),
                removed.len()
            ),
        )),
        Err(error) => Some(Check::new(
            "auto-fix",
            CheckStatus::Warning,
            format!("stale managed skill cleanup failed: {error}"),
        )),
    }
}

/// The harness homes `cas update --user` writes, compared against the
/// embedded catalogs. A home is skipped when it has no `skills/` tree: that
/// harness is not installed (or never synced) on this machine.
pub(super) fn gather_install_parity() -> Vec<(String, crate::builtins::InstallParity)> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    [
        ("~/.claude", cas_mux::SupervisorCli::Claude, ".claude"),
        ("~/.codex", cas_mux::SupervisorCli::Codex, ".codex"),
        ("~/.grok", cas_mux::SupervisorCli::Grok, ".grok"),
    ]
    .into_iter()
    .filter_map(|(label, harness, dir)| {
        let dir = home.join(dir);
        dir.join("skills").is_dir().then(|| {
            (
                label.to_string(),
                crate::builtins::install_parity_for_harness(harness, &dir),
            )
        })
    })
    .collect()
}

/// Render installed-vs-catalog parity (cas-57c02). Warning, never Error: a
/// stale copy misleads an agent but `cas update --user` repairs it. Local
/// edits are named but do not fail the check, because sync preserves them on
/// purpose.
pub(super) fn install_parity_check(reports: &[(String, crate::builtins::InstallParity)]) -> Check {
    const NAME: &str = "host install parity";
    const SAMPLE: usize = 3;
    if reports.is_empty() {
        return Check::new(NAME, CheckStatus::Ok, "no user-level Cassy skill install found");
    }
    let sample = |paths: &[String]| {
        let mut shown = paths.iter().take(SAMPLE).cloned().collect::<Vec<_>>().join(", ");
        if paths.len() > SAMPLE {
            shown.push_str(&format!(", +{} more", paths.len() - SAMPLE));
        }
        shown
    };
    let local_edits = reports
        .iter()
        .filter(|(_, parity)| !parity.local_edits.is_empty())
        .map(|(label, parity)| {
            format!(
                "{label}: {} local edit(s) preserved ({})",
                parity.local_edits.len(),
                sample(parity.local_edits.as_slice())
            )
        })
        .collect::<Vec<_>>();
    let drift = reports
        .iter()
        .filter(|(_, parity)| !parity.is_current())
        .map(|(label, parity)| {
            let mut parts = Vec::new();
            for (count, kind, paths) in [
                (parity.stale.len(), "stale", &parity.stale),
                (parity.missing.len(), "missing", &parity.missing),
                (parity.retired.len(), "no longer shipped", &parity.retired),
            ] {
                if count > 0 {
                    parts.push(format!("{count} {kind} ({})", sample(paths.as_slice())));
                }
            }
            format!("{label}: {}", parts.join(", "))
        })
        .collect::<Vec<_>>();
    let checked: usize = reports.iter().map(|(_, parity)| parity.checked).sum();
    let edits_note = if local_edits.is_empty() {
        String::new()
    } else {
        format!("; {}", local_edits.join("; "))
    };
    if drift.is_empty() {
        let labels = reports.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>();
        return Check::new(
            NAME,
            CheckStatus::Ok,
            format!(
                "{} match the embedded catalog ({checked} files){edits_note}",
                labels.join(", ")
            ),
        );
    }
    Check::new(
        NAME,
        CheckStatus::Warning,
        format!(
            "installed built-ins differ from this binary's catalog: {}{edits_note}. Run `cas update --user` to refresh and prune them",
            drift.join("; ")
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    use crate::config::Config;

    use super::super::CheckGroup;

    // -----------------------------------------------------------------
    // Stale user-level skills (cas-332f)
    // -----------------------------------------------------------------

    fn claude_names() -> std::collections::HashSet<String> {
        catalog_skill_names(crate::builtins::BUILTIN_SKILLS)
    }

    /// GH #810 (cas-d019): the same skill name in two account directories is
    /// only a finding when the bodies differ, and the Claude user scope is
    /// named as the copy to keep.
    #[test]
    fn divergent_duplicate_user_skills_are_flagged_with_the_canonical_copy() {
        let home = TempDir::new().unwrap();
        let claude = home.path().join(".claude").join("skills");
        let alt_profile = ".claude-alt";
        let alt = home.path().join(alt_profile).join("skills");
        let codex = home.path().join(".codex").join("skills");
        let body = "---\nname: exa-search\n---\n\nRun `exa-search \"query\"`.\n";
        let canonical = write_skill(&claude, "exa-search", body);
        write_skill(&codex, "exa-search", body);
        let drifted = write_skill(&alt, "exa-search", "---\nname: exa-search\n---\n\nOld text.\n");
        write_skill(&claude, "cas-worker", "same");
        write_skill(&alt, "cas-worker", "same");

        let dirs = vec![alt.clone(), claude.clone(), codex.clone()];
        let divergent = find_divergent_user_skills(&dirs, &claude);
        assert_eq!(
            divergent,
            vec![DivergentUserSkill {
                name: "exa-search".to_string(),
                canonical,
                others: vec![drifted],
            }]
        );
        let check = divergent_user_skills_check(&divergent);
        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(check.message.contains("exa-search"), "{}", check.message);
        assert!(check.message.contains(alt_profile), "{}", check.message);

        let identical = find_divergent_user_skills(&[claude.clone(), codex], &claude);
        assert!(identical.is_empty(), "identical copies are not findings");
        assert!(matches!(divergent_user_skills_check(&identical).status, CheckStatus::Ok));
    }

    /// cas-57c02: installed-vs-catalog parity is a host row. Drift names the
    /// harness, the kind and a sample path and points at `cas update --user`;
    /// preserved local edits are reported without failing the check.
    #[test]
    fn install_parity_check_reports_drift_per_harness_and_tolerates_local_edits() {
        use crate::builtins::InstallParity;

        assert_eq!(CheckGroup::for_name("host install parity"), CheckGroup::Host);
        assert!(matches!(install_parity_check(&[]).status, CheckStatus::Ok));

        let current = InstallParity {
            checked: 10,
            ..InstallParity::default()
        };
        let edited = InstallParity {
            checked: 10,
            local_edits: vec!["skills/cas-wizard/template.sh".to_string()],
            ..InstallParity::default()
        };
        let check = install_parity_check(&[
            ("~/.claude".to_string(), current.clone()),
            ("~/.codex".to_string(), edited.clone()),
        ]);
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);

        let drifted = InstallParity {
            checked: 10,
            stale: vec!["skills/cas-wizard/template.sh".to_string()],
            missing: vec!["skills/cas-worker/SKILL.md".to_string()],
            retired: (0..5).map(|n| format!("agents/retired-{n}.md")).collect(),
            ..InstallParity::default()
        };
        let check = install_parity_check(&[
            ("~/.claude".to_string(), current),
            ("~/.grok".to_string(), drifted),
            ("~/.codex".to_string(), edited),
        ]);
        assert!(matches!(check.status, CheckStatus::Warning), "{}", check.message);
        for needle in [
            "~/.grok: 1 stale (skills/cas-wizard/template.sh)",
            "1 missing (skills/cas-worker/SKILL.md)",
            "5 no longer shipped (agents/retired-0.md, agents/retired-1.md, agents/retired-2.md, +2 more)",
            "~/.codex: 1 local edit(s) preserved",
            "cas update --user",
        ] {
            assert!(check.message.contains(needle), "missing {needle:?}: {}", check.message);
        }
        assert!(
            !check.message.contains("~/.claude:"),
            "a current harness is not listed as drift: {}",
            check.message
        );
    }

    #[test]
    fn intentional_harness_skill_twins_are_not_duplicate_findings() {
        let home = TempDir::new().unwrap();
        let claude = home.path().join(".claude").join("skills");
        let codex = home.path().join(".codex").join("skills");
        let grok = home.path().join(".grok").join("skills");
        write_skill(
            &claude,
            "cas-worker",
            "---\nname: cas-worker\nmanaged_by: cas\n---\n\nCall `mcp__cas__task action=show`.\n",
        );
        write_skill(
            &codex,
            "cas-worker",
            "---\nname: cas-worker\nmanaged_by: cas\n---\n\nCall `mcp__cs__task action=show`.\n",
        );
        write_skill(
            &grok,
            "cas-worker",
            "---\nname: cas-worker\nmanaged_by: cas\n---\n\nCall `cas__task action=show`.\n",
        );

        let divergent = find_divergent_user_skills(
            &[claude.clone(), codex, grok],
            &claude,
        );
        assert!(
            divergent.is_empty(),
            "intentional harness namespace twins must be ignored: {divergent:?}"
        );
        assert!(matches!(
            divergent_user_skills_check(&divergent).status,
            CheckStatus::Ok
        ));
    }

    #[test]
    fn codex_supervisor_checklist_name_is_intentional_projection_gh_1009() {
        let home = TempDir::new().unwrap();
        let claude = home.path().join(".claude").join("skills");
        let codex = home.path().join(".codex").join("skills");
        write_skill(
            &claude,
            "cas-supervisor",
            "---\nname: cas-supervisor\nmanaged_by: cas\n---\n\nUse `cas-supervisor-checklist`.\nCall `mcp__cas__factory`.\n",
        );
        write_skill(
            &codex,
            "cas-supervisor",
            "---\nname: cas-supervisor\nmanaged_by: cas\n---\n\nUse `cas-codex-supervisor-checklist`.\nCall `mcp__cs__factory`.\n",
        );
        assert!(find_divergent_user_skills(&[claude.clone(), codex], &claude).is_empty());
    }

    #[test]
    fn unexpected_skill_drift_remains_a_duplicate_finding_after_normalization() {
        let home = TempDir::new().unwrap();
        let claude = home.path().join(".claude").join("skills");
        let codex = home.path().join(".codex").join("skills");
        write_skill(
            &claude,
            "cas-worker",
            "---\nname: cas-worker\nmanaged_by: cas\n---\n\nCall `mcp__cas__task action=show`.\n",
        );
        let drifted = write_skill(
            &codex,
            "cas-worker",
            "---\nname: cas-worker\nmanaged_by: cas\n---\n\nCall `mcp__cs__task action=show`.\n\nUnapproved change.\n",
        );

        let divergent = find_divergent_user_skills(&[claude.clone(), codex], &claude);
        assert_eq!(divergent.len(), 1);
        assert_eq!(divergent[0].others, vec![drifted]);
        let check = divergent_user_skills_check(&divergent);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[test]
    fn unmarked_user_skill_prefix_difference_is_not_treated_as_a_cassy_twin() {
        let home = TempDir::new().unwrap();
        let claude = home.path().join(".claude").join("skills");
        let codex = home.path().join(".codex").join("skills");
        write_skill(
            &claude,
            "my-skill",
            "---\nname: my-skill\n---\n\nCall `mcp__cas__task`.\n",
        );
        write_skill(
            &codex,
            "my-skill",
            "---\nname: my-skill\n---\n\nCall `mcp__cs__task`.\n",
        );

        let divergent = find_divergent_user_skills(&[claude.clone(), codex], &claude);
        assert_eq!(divergent.len(), 1);
        assert_eq!(divergent[0].canonical, claude.join("my-skill/SKILL.md"));
    }

    fn write_skill(dir: &Path, name: &str, body: &str) -> PathBuf {
        let skill_dir = dir.join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        let file = skill_dir.join("SKILL.md");
        fs::write(&file, body).unwrap();
        file
    }

    /// A retired skill is named even though it carries no `managed_by: cas`
    /// marker — which is the whole point, since the marker-based pruner is
    /// exactly what failed to see `retired posting skill` for its entire life.
    #[test]
    fn retired_user_skill_is_reported_with_the_builtin_that_replaced_it() {
        let dir = TempDir::new().unwrap();
        let skills = dir.path().join("skills");
        let retired = write_skill(
            &skills,
            cas_types::violet_compatibility::violet_compatibility()
                .retired_post_skill
                .as_str(),
            "---\nname: retired-poster\n---\n\nPost release notes.\n",
        );

        let strays = scan_user_skill_dirs(&[(skills, claude_names())]);
        assert_eq!(strays.len(), 1);
        assert_eq!(
            strays[0].name,
            cas_types::violet_compatibility::violet_compatibility()
                .retired_post_skill
                .as_str()
        );
        assert_eq!(strays[0].path, retired);
        assert_eq!(strays[0].reason, StrayReason::RetiredBy("violet"));

        let check = stray_user_skills_check(&strays);
        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(
            check.message.contains(
                cas_types::violet_compatibility::violet_compatibility()
                    .retired_post_skill
                    .as_str()
            ),
            "{}",
            check.message
        );

        assert_eq!(check.group(), CheckGroup::Config);
        // The guidance must reach doctor's remediation column, not stay buried.
        assert!(check.parts().1.is_some(), "{:?}", check.parts());
    }

    /// A builtin projected into the user directory is the normal case and must
    /// never be flagged, or this check cries wolf on every machine.
    #[test]
    fn a_current_builtin_present_at_user_scope_is_not_a_stray() {
        let dir = TempDir::new().unwrap();
        let skills = dir.path().join("skills");
        let builtin_name = claude_names()
            .into_iter()
            .next()
            .expect("catalog ships at least one skill");
        write_skill(
            &skills,
            &builtin_name,
            "---\nname: x\nmanaged_by: cas\n---\n\nbody\n",
        );
        // An unrelated hand-written skill with no cas marker is the user's own
        // business and is also left alone.
        write_skill(&skills, "my-own-notes", "---\nname: my-own-notes\n---\n");

        let strays = scan_user_skill_dirs(&[(skills, claude_names())]);
        assert!(strays.is_empty(), "{strays:?}");
        assert!(matches!(
            stray_user_skills_check(&strays).status,
            CheckStatus::Ok
        ));
    }

    /// A directory carrying `managed_by: cas` that the catalog no longer ships
    /// will never be refreshed again, so it is reported even though its name is
    /// not on the retired list.
    #[test]
    fn orphaned_managed_copy_is_reported_even_without_a_cas_prefix() {
        let dir = TempDir::new().unwrap();
        let skills = dir.path().join("skills");
        write_skill(
            &skills,
            "some-retired-builtin",
            "---\nname: some-retired-builtin\nmanaged_by: cas\n---\n\nbody\n",
        );

        let strays = scan_user_skill_dirs(&[(skills, claude_names())]);
        assert_eq!(strays.len(), 1, "{strays:?}");
        assert_eq!(strays[0].reason, StrayReason::OrphanedManagedCopy);
    }

    #[cfg(unix)]
    #[test]
    fn stale_skill_cleanup_removes_only_managed_entries_in_scanned_roots() {
        let dir = TempDir::new().unwrap();
        let skills = dir.path().join("skills");
        let managed = write_skill(
            &skills,
            "retired-managed",
            "---\nname: retired-managed\nmanaged_by: cas\n---\n\nold\n",
        );
        let user = write_skill(
            &skills,
            "my-skill",
            "---\nname: my-skill\n---\n\nkeep\n",
        );
        let targets = vec![(skills.clone(), std::collections::HashSet::new())];
        let strays = scan_user_skill_dirs(&targets);
        let removed = remove_stale_managed_user_skills(&strays, &targets).unwrap();
        assert_eq!(removed, vec!["retired-managed"]);
        assert!(!managed.parent().unwrap().exists());
        assert!(user.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn retired_managed_skill_is_actionable_but_retired_user_skill_is_preserved() {
        let dir = TempDir::new().unwrap();
        let managed_root = dir.path().join("managed-skills");
        let user_root = dir.path().join("user-skills");
        let managed = write_skill(
            &managed_root,
            cas_types::violet_compatibility::violet_compatibility()
                .retired_post_skill
                .as_str(),
            "---\nname: retired-poster\nmanaged_by: cas\n---\n\nold\n",
        );
        let user = write_skill(
            &user_root,
            cas_types::violet_compatibility::violet_compatibility()
                .retired_post_skill
                .as_str(),
            "---\nname: retired-poster\n---\n\noperator notes\n",
        );
        let targets = vec![
            (managed_root.clone(), claude_names()),
            (user_root.clone(), claude_names()),
        ];
        let strays = scan_user_skill_dirs(&targets);
        assert!(strays.iter().any(|stray| {
            stray.path == managed && stray.reason == StrayReason::OrphanedManagedCopy
        }));
        assert!(strays.iter().any(|stray| {
            stray.path == user && stray.reason == StrayReason::RetiredBy("violet")
        }));
        let message = stray_user_skills_check(&strays).message;
        assert!(message.contains("cas doctor --fix --yes"), "{message}");

        let removed = remove_stale_managed_user_skills(&strays, &targets).unwrap();
        assert_eq!(
            removed,
            vec![
                cas_types::violet_compatibility::violet_compatibility()
                    .retired_post_skill
                    .as_str()
            ]
        );
        assert!(!managed.parent().unwrap().exists());
        assert!(user.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn stale_cleanup_preserves_user_directory_with_symlinked_ownership_file() {
        let dir = TempDir::new().unwrap();
        let skills = dir.path().join("skills");
        let outside = dir.path().join("outside");
        let managed_marker = write_skill(
            &outside,
            "managed-source",
            "---\nname: managed-source\nmanaged_by: cas\n---\n\nowned elsewhere\n",
        );
        let linked_dir = skills.join("user-owned");
        fs::create_dir_all(&linked_dir).unwrap();
        std::os::unix::fs::symlink(&managed_marker, linked_dir.join("SKILL.md")).unwrap();

        let targets = vec![(skills.clone(), std::collections::HashSet::new())];
        let strays = scan_user_skill_dirs(&targets);
        assert_eq!(strays.len(), 1, "{strays:?}");
        assert_eq!(strays[0].reason, StrayReason::OrphanedManagedCopy);
        assert!(remove_stale_managed_user_skills(&strays, &targets)
            .unwrap()
            .is_empty());
        assert!(linked_dir.exists(), "user-owned directory must survive");
        assert!(managed_marker.exists(), "external managed marker must survive");
    }

    #[test]
    fn stale_cleanup_refuses_when_scan_root_changes_before_cleanup() {
        let dir = TempDir::new().unwrap();
        let original_root = dir.path().join("original-skills");
        let changed_root = dir.path().join("changed-skills");
        let managed = write_skill(
            &original_root,
            "retired-managed",
            "---\nname: retired-managed\nmanaged_by: cas\n---\n\nold\n",
        );
        let scanned = scan_user_skill_dirs(&[(
            original_root.clone(),
            std::collections::HashSet::new(),
        )]);
        let changed_targets = vec![(changed_root, std::collections::HashSet::new())];
        assert!(remove_stale_managed_user_skills(&scanned, &changed_targets)
            .unwrap()
            .is_empty());
        assert!(managed.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn stale_cleanup_refuses_same_path_root_replacement() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("skills");
        write_skill(
            &root,
            "retired-managed",
            "---\nname: retired-managed\nmanaged_by: cas\n---\n\noriginal\n",
        );
        let scanned = scan_user_skill_dirs(&[(
            root.clone(),
            std::collections::HashSet::new(),
        )]);

        let replacement_root = dir.path().join("replacement-skills");
        write_skill(
            &replacement_root,
            "retired-managed",
            "---\nname: retired-managed\nmanaged_by: cas\n---\n\nuser replacement\n",
        );
        let old_root = dir.path().join("original-skills");
        fs::rename(&root, &old_root).unwrap();
        fs::rename(&replacement_root, &root).unwrap();

        let identical_targets = vec![(root.clone(), std::collections::HashSet::new())];
        assert!(remove_stale_managed_user_skills(&scanned, &identical_targets)
            .unwrap()
            .is_empty());
        let replacement_marker = root.join("retired-managed/SKILL.md");
        assert!(replacement_marker.exists());
        assert_eq!(
            fs::read_to_string(replacement_marker).unwrap(),
            "---\nname: retired-managed\nmanaged_by: cas\n---\n\nuser replacement\n"
        );
        assert!(old_root.join("retired-managed/SKILL.md").exists());
    }

    /// Codex ships skills Claude does not. Comparing a `~/.codex/skills`
    /// directory against the Claude catalog reported the perfectly current
    /// `cas-codex-supervisor-checklist` as an orphan on a real machine, so the
    /// catalog must be chosen per harness.
    #[test]
    fn a_codex_only_builtin_is_not_an_orphan_against_the_codex_catalog() {
        let dir = TempDir::new().unwrap();
        let skills = dir.path().join("skills");
        write_skill(
            &skills,
            "cas-codex-supervisor-checklist",
            "---\nname: cas-codex-supervisor-checklist\nmanaged_by: cas\n---\n",
        );

        let codex = catalog_skill_names(crate::builtins::CODEX_BUILTIN_SKILLS);
        assert!(
            codex.contains("cas-codex-supervisor-checklist"),
            "fixture assumes this ships in the Codex catalog"
        );
        assert!(
            scan_user_skill_dirs(&[(skills.clone(), codex)]).is_empty(),
            "a current Codex builtin must not be flagged"
        );
        // …and the same directory judged against the wrong catalog is exactly
        // the false positive this guards against.
        assert_eq!(scan_user_skill_dirs(&[(skills, claude_names())]).len(), 1);
    }

    /// Several Claude account directories symlink one shared `skills/`. A naive
    /// walk reports the same file once per account and an operator "fixes" the
    /// same file repeatedly; the scan must dedupe by canonical path.
    #[test]
    fn a_skills_directory_shared_by_symlink_is_reported_once() {
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real-account").join("skills");
        write_skill(
            &real,
            cas_types::violet_compatibility::violet_compatibility()
                .retired_post_skill
                .as_str(),
            "---\nname: retired-poster\n---\n",
        );
        let linked = dir.path().join("linked-account-skills");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        #[cfg(not(unix))]
        return;

        let strays =
            scan_user_skill_dirs(&[(real.clone(), claude_names()), (linked, claude_names())]);
        assert_eq!(
            strays.len(),
            1,
            "symlinked duplicate double-counted: {strays:?}"
        );
    }
}
