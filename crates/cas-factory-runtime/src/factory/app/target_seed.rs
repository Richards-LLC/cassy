use super::*;

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TargetSeedStats {
    pub snapshot: String,
    pub source_commit: String,
    pub age_secs: u64,
    pub skipped_crates: Vec<String>,
    pub files: u64,
    pub bytes: u64,
}

pub(super) const TARGET_SEED_METADATA_FILE: &str = ".cas-build-cache-metadata";

pub(super) const DEFAULT_TARGET_SEED_MAX_AGE_SECS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
struct TargetSeedMetadata {
    source_commit: String,
    created_at_unix: i64,
}

fn read_target_seed_metadata(source: &Path) -> anyhow::Result<TargetSeedMetadata> {
    let path = source.join(TARGET_SEED_METADATA_FILE);
    let contents = std::fs::read_to_string(&path).map_err(|error| {
        anyhow::anyhow!(
            "worker build-cache snapshot is missing {} at {}; refresh with scripts/refresh-worker-build-cache.sh: {error}",
            TARGET_SEED_METADATA_FILE,
            path.display()
        )
    })?;
    let mut source_commit = None;
    let mut created_at_unix = None;
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "source_commit" => source_commit = Some(value.trim().to_string()),
            "created_at_unix" => {
                created_at_unix = Some(value.trim().parse::<i64>().map_err(|error| {
                    anyhow::anyhow!("invalid target seed created_at_unix: {error}")
                })?)
            }
            _ => {}
        }
    }
    let source_commit = source_commit
        .filter(|commit| !commit.is_empty())
        .ok_or_else(|| anyhow::anyhow!("target seed metadata has no source_commit"))?;
    let created_at_unix = created_at_unix
        .ok_or_else(|| anyhow::anyhow!("target seed metadata has no created_at_unix"))?;
    Ok(TargetSeedMetadata {
        source_commit,
        created_at_unix,
    })
}

pub(super) fn git_head(path: &Path) -> anyhow::Result<String> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(path)
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git rev-parse HEAD failed in {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn git_common_dir(repo: &Path) -> anyhow::Result<PathBuf> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(repo).output()?;
    anyhow::ensure!(output.status.success(), "cannot resolve seed repository");
    Ok(PathBuf::from(String::from_utf8(output.stdout)?.trim()).canonicalize()?)
}

fn git_changed_paths(repo: &Path, from: &str, to: &str) -> anyhow::Result<Vec<String>> {
    let output = crate::bounded_process::Command::new("git")
        .args(["diff", "--name-only", from, to, "--"])
        .current_dir(repo)
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git diff between target seed commits failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn package_name(manifest: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(manifest).ok()?;
    let in_package = contents.lines().scan(false, |seen, line| {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            *seen = trimmed == "[package]";
        }
        Some((*seen, trimmed.to_string()))
    });
    for (in_package, line) in in_package {
        if in_package && line.starts_with("name") {
            let value = line.split_once('=')?.1.trim();
            return value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .map(ToOwned::to_owned);
        }
    }
    None
}

fn workspace_crates(repo: &Path) -> Vec<(String, PathBuf)> {
    let mut crates = Vec::new();
    let candidates = [repo.join("cas-cli")].into_iter().chain(
        repo.join("crates")
            .read_dir()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path()),
    );
    for root in candidates {
        let manifest = root.join("Cargo.toml");
        if let Some(name) = package_name(&manifest) {
            crates.push((name, root));
        }
    }
    crates
}

fn changed_workspace_crates(repo: &Path, from: &str, to: &str) -> anyhow::Result<Vec<String>> {
    if !git_is_ancestor(repo, from, to) {
        anyhow::bail!(
            "target seed source commit '{from}' is not an ancestor of worker base '{to}'; refusing stale artifacts"
        );
    }
    let crates = workspace_crates(repo);
    let changed = git_changed_paths(repo, from, to)?;
    let mut skipped = HashSet::new();
    for path in changed {
        if path == "Cargo.toml"
            || path == "Cargo.lock"
            || path.starts_with(".cargo/")
            || path == "rust-toolchain.toml"
            || path == "rust-toolchain"
        {
            anyhow::bail!(
                "target seed workspace configuration changed between '{from}' and '{to}'; refusing stale artifacts"
            );
        }
        let mut matched = false;
        for (name, root) in &crates {
            let relative = root.strip_prefix(repo).unwrap_or(root).to_string_lossy();
            if path == relative || path.starts_with(&format!("{relative}/")) {
                skipped.insert(name.clone());
                matched = true;
                break;
            }
        }
        if !matched && (path.starts_with("cas-cli/") || path.starts_with("crates/")) {
            anyhow::bail!(
                "changed Rust workspace path '{path}' is not mapped to a crate; refusing stale artifacts"
            );
        }
    }
    let mut skipped: Vec<_> = skipped.into_iter().collect();
    skipped.sort();
    Ok(skipped)
}

fn target_seed_max_age_secs() -> i64 {
    std::env::var("CAS_FACTORY_TARGET_SEED_MAX_AGE_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_TARGET_SEED_MAX_AGE_SECS)
}

fn target_seed_age(created_at_unix: i64) -> u64 {
    Utc::now()
        .timestamp()
        .saturating_sub(created_at_unix)
        .max(0) as u64
}

pub(super) fn target_seed_staleness_warning(stats: &TargetSeedStats) -> Option<String> {
    let max_age_secs = target_seed_max_age_secs().max(0) as u64;
    (stats.age_secs > max_age_secs).then(|| {
        format!(
            "worker target seed snapshot '{}' from commit {} is {} seconds old (threshold {}); refresh with scripts/refresh-worker-build-cache.sh",
            stats.snapshot, stats.source_commit, stats.age_secs, max_age_secs
        )
    })
}

/// Seed a new worker's private Cargo target from the immutable baseline named
/// by `.cas/build-cache/current`.
///
/// The refresh script builds the named snapshot to completion before
/// atomically publishing the pointer, so this never clones another worker's
/// live target. A temporary sibling also keeps failed seeds from leaving a
/// partial `target/` that Cargo could mistake as valid.
pub fn seed_worker_target_from_baseline(
    cas_dir: &Path,
    worktree_path: &Path,
) -> anyhow::Result<Option<TargetSeedStats>> {
    if std::env::var("CAS_FACTORY_DISABLE_TARGET_SEED").as_deref() == Ok("1") {
        return Ok(None);
    }
    let build_cache = crate::factory_scratch::build_cache_dir(cas_dir);
    let pointer = build_cache.join("current");
    let Ok(snapshot_name) = std::fs::read_to_string(&pointer) else {
        return Ok(None);
    };
    let snapshot_name = snapshot_name.trim();
    let mut components = Path::new(snapshot_name).components();
    let safe_name = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if snapshot_name.is_empty() || !safe_name {
        anyhow::bail!(
            "invalid worker build-cache pointer {}: expected one snapshot directory name",
            pointer.display()
        );
    }

    let source = build_cache.join("snapshots").join(snapshot_name);
    if !source.is_dir() {
        anyhow::bail!(
            "worker build-cache snapshot '{}' does not exist at {}",
            snapshot_name,
            source.display()
        );
    }

    let metadata = read_target_seed_metadata(&source)?;

    let target = crate::factory_scratch::worker_target_dir(worktree_path);
    if target.join("debug").exists() {
        return Ok(None);
    }
    if std::fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        anyhow::bail!("worker target is a symlink; refusing baseline re-seed");
    }
    // Hard links cannot cross filesystems; refuse before any byte moves.
    crate::factory_scratch::ensure_same_filesystem(&source, &target)?;
    let relocated = crate::factory_scratch::is_relocated(worktree_path, &target);
    // Reject invalid snapshots before creating target provenance or seed data.
    let base_commit = git_head(worktree_path)?;
    let skipped_crates =
        changed_workspace_crates(worktree_path, &metadata.source_commit, &base_commit)?;
    #[cfg(unix)]
    let _target_lease = crate::factory_target_cache::owner::acquire(cas_dir, worktree_path)?;
    let staging = if relocated {
        // A sibling of the relocated target, so the final rename stays on
        // the scratch filesystem.
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        target.with_file_name(format!(".{name}.target-seed-in-progress"))
    } else {
        worktree_path.join(".target-seed-in-progress")
    };
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    if let Some(parent) = staging.parent().filter(|_| relocated) {
        std::fs::create_dir_all(parent)?;
    }

    let age_secs = target_seed_age(metadata.created_at_unix);
    let mut stats = TargetSeedStats {
        snapshot: snapshot_name.to_string(),
        source_commit: metadata.source_commit,
        age_secs,
        skipped_crates: skipped_crates.clone(),
        ..TargetSeedStats::default()
    };
    if let Err(error) =
        hardlink_seed_tree_with_skips(&source, &staging, &target, &mut stats, &skipped_crates)
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    publish_target_seed(&staging, &target)?;
    Ok(Some(stats))
}

/// A review can reuse its assigned worker's completed target even when no
/// immutable baseline has been published. Hold every writer/retirement lock
/// until the private seed is published; never borrow a live Cargo target.
pub fn seed_review_target_from_worker(
    cas_dir: &Path,
    worker: &Path,
    review: &Path,
    lane_held: bool,
) -> anyhow::Result<Option<TargetSeedStats>> {
    use fs2::FileExt;
    if std::env::var("CAS_FACTORY_DISABLE_TARGET_SEED").as_deref() == Ok("1") {
        return Ok(None);
    }
    let worker = worker.canonicalize()?;
    let worktree_root = crate::config::worktree_root_for_cas_root(cas_dir).canonicalize()?;
    anyhow::ensure!(
        worker.parent() == Some(worktree_root.as_path()),
        "review seed must belong to a managed worker"
    );
    let target = review.join("target");
    if target.join("debug").exists() {
        return Ok(None);
    }
    let source = crate::factory_scratch::worker_target_dir(&worker);
    if !source.join("debug").is_dir() {
        return Ok(None);
    }
    // A batch builder seeds from its own worker and already holds that lane.
    let lane = if lane_held { None } else { crate::factory_worker_check::try_lock_lane(cas_dir, &worker)? };
    if lane.is_none() && !lane_held {
        return Ok(None);
    }
    #[cfg(unix)]
    let Some(_target_lease) = crate::factory_target_cache::owner::for_retirement(cas_dir, &worker)? else {
        return Ok(None);
    };
    for path in [&source, &source.join("debug"), &target] {
        anyhow::ensure!(
            !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()),
            "review seed target must not be a symlink"
        );
    }
    // Capped writers own the lane and target lease. Cargo's own lock also
    // fences any uncapped writer before we inspect provenance or link files.
    let cargo_lock_path = source.join("debug/.cargo-lock");
    anyhow::ensure!(
        !std::fs::symlink_metadata(&cargo_lock_path).is_ok_and(|meta| meta.file_type().is_symlink()),
        "review seed Cargo lock must not be a symlink"
    );
    let cargo_lock = std::fs::OpenOptions::new().read(true).write(true)
        .create(true).truncate(false).open(cargo_lock_path)?;
    if cargo_lock.try_lock_exclusive().is_err() {
        return Ok(None);
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&worker).output()?;
    anyhow::ensure!(status.status.success() && status.stdout.is_empty(), "worker seed source changed");
    anyhow::ensure!(
        git_common_dir(&worker)? == git_common_dir(review)?,
        "worker seed belongs to another repository"
    );
    crate::factory_scratch::ensure_same_filesystem(&source, &target)?;
    let source_commit = git_head(&worker)?;
    let skipped_crates = changed_workspace_crates(review, &source_commit, &git_head(review)?)?;
    // Keep interrupted seeds in the owned scratch wrapper, outside Git. An
    // aborted seed must not make its review checkout appear source-dirty.
    let staging = review.with_file_name(".target-seed-in-progress");
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    let mut stats = TargetSeedStats {
        snapshot: source.display().to_string(),
        source_commit,
        skipped_crates: skipped_crates.clone(),
        ..TargetSeedStats::default()
    };
    if let Err(error) = hardlink_seed_tree_with_skips(&source, &staging, &target, &mut stats, &skipped_crates) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    publish_target_seed(&staging, &target)?;
    Ok(Some(stats))
}

fn publish_target_seed(staging: &Path, target: &Path) -> anyhow::Result<()> {
    if target.exists() {
        // Keep proof logs/reports at their original paths. Re-seeding only
        // supplies missing output entries and never overwrites evidence.
        for entry in std::fs::read_dir(&staging)? {
            let entry = entry?;
            let destination = target.join(entry.file_name());
            if std::fs::symlink_metadata(&destination).is_err() {
                std::fs::rename(entry.path(), destination)?;
            }
        }
        std::fs::remove_dir_all(&staging)?;
    } else {
        std::fs::rename(&staging, &target)?;
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn hardlink_seed_tree(
    source: &Path,
    destination: &Path,
    published_destination: &Path,
    stats: &mut TargetSeedStats,
) -> anyhow::Result<()> {
    hardlink_seed_tree_with_skips(source, destination, published_destination, stats, &[])
}

fn hardlink_seed_tree_with_skips(
    source: &Path,
    destination: &Path,
    published_destination: &Path,
    stats: &mut TargetSeedStats,
    skipped_crates: &[String],
) -> anyhow::Result<()> {
    hardlink_seed_tree_inner(
        source,
        destination,
        source,
        published_destination,
        stats,
        skipped_crates,
    )
}

fn hardlink_seed_tree_inner(
    source: &Path,
    destination: &Path,
    source_root: &Path,
    destination_root: &Path,
    stats: &mut TargetSeedStats,
    skipped_crates: &[String],
) -> anyhow::Result<()> {
    std::fs::create_dir(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let destination_entry = destination.join(entry.file_name());
        if file_type.is_dir() {
            hardlink_seed_tree_inner(
                &entry.path(),
                &destination_entry,
                source_root,
                destination_root,
                stats,
                skipped_crates,
            )?;
        } else if file_type.is_file() {
            // Cargo recreates its locks on first use. Sharing their inodes
            // would serialize independently seeded targets. Keep every Cargo
            // lock private, including other .lock files within a profile.
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if matches!(
                name.as_ref(),
                ".cargo-lock" | ".cargo-build-lock" | ".cargo-artifact-lock"
            ) || (source != source_root && name.ends_with(".lock"))
            {
                continue;
            }
            #[cfg(unix)]
            if entry.file_name() == crate::factory_target_cache::owner::MARKER {
                continue; // A snapshot's ownership generation never seeds another target.
            }
            if entry.file_name() == TARGET_SEED_METADATA_FILE
                || skipped_crates.iter().any(|crate_name| {
                    let normalized = crate_name.replace('-', "_");
                    let file_name_binding = entry.file_name();
                    let file_name = file_name_binding.to_string_lossy();
                    let stem = file_name
                        .rsplit_once('.')
                        .map(|(stem, _)| stem)
                        .unwrap_or(&file_name);
                    let stem = stem.strip_prefix("lib").unwrap_or(stem);
                    stem == normalized
                        || stem.starts_with(&format!("{normalized}-"))
                        || stem.starts_with(&format!("{normalized}_"))
                })
            {
                continue;
            }
            let metadata = entry.metadata()?;
            if entry
                .path()
                .strip_prefix(source_root)?
                .components()
                .any(|part| matches!(part.as_os_str().to_str(), Some(".fingerprint" | "build")))
            {
                // Cargo rewrites fingerprint and build-script outputs in place.
                // Sharing their inode lets one lane change another's target.
                // Keep the original mtime: making dep-info newer during a
                // seed would also hide source changes from Cargo's mtime check.
                std::fs::copy(entry.path(), &destination_entry)?;
                std::fs::File::open(&destination_entry)?
                    .set_times(std::fs::FileTimes::new().set_modified(metadata.modified()?))?;
            } else if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "d")
            {
                let dep_info = std::fs::read_to_string(entry.path())?;
                let rebased = dep_info.replace(
                    &source_root.to_string_lossy().to_string(),
                    &destination_root.to_string_lossy(),
                );
                std::fs::write(&destination_entry, rebased)?;
            } else {
                std::fs::hard_link(entry.path(), &destination_entry)?;
            }
            stats.files += 1;
            stats.bytes += metadata.len();
        } else if file_type.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, destination_entry)?;
            #[cfg(not(unix))]
            anyhow::bail!(
                "worker target cache contains a symlink unsupported on this platform: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}
