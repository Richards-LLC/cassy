//! Configuration repair previews and consent-gated writes.

use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::Cli;
use crate::config::Config;

use super::{Check, CheckStatus, DoctorArgs, confirm_doctor_consent};

/// The result of a malformed project-config repair. The proposed output is
/// kept in the report so a non-interactive `--fix` can show the exact dry-run
/// without touching either the config or its preserved corrupt copy.
#[derive(Debug, Clone)]
struct ConfigRepairReport {
    corrupt_copy: PathBuf,
    preview: String,
    repaired_lines: Vec<usize>,
    restored_backup: Option<PathBuf>,
    applied: bool,
}

fn config_corrupt_copy_path(path: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut candidate = parent.join(format!("config.toml.corrupt-{stamp}"));
    let mut suffix = 1;
    while candidate.exists() {
        candidate = parent.join(format!("config.toml.corrupt-{stamp}-{suffix}"));
        suffix += 1;
    }
    candidate
}

fn newest_config_backup(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let name = path.file_name()?.to_str()?;
    let mut candidates = fs::read_dir(parent)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_file())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|candidate| candidate.starts_with(&format!("{name}.bak")))
        })
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    candidates
        .into_iter()
        .rev()
        .map(|(_, path)| path)
        .find(|candidate| {
            fs::read_to_string(candidate)
                .ok()
                .is_some_and(|content| toml::from_str::<Config>(&content).is_ok())
        })
}

/// Parse one independent TOML fragment, removing only a line identified by
/// the parser as malformed. Returning the absolute lines makes the doctor
/// report precise instead of saying merely "config repaired".
fn parse_config_fragment(
    lines: &[&str],
    first_line: usize,
) -> anyhow::Result<(toml::Value, Vec<usize>)> {
    let mut remaining = lines.to_vec();
    let mut repaired_lines = Vec::new();
    loop {
        let content = remaining.join("\n");
        match toml::from_str::<toml::Value>(&content) {
            Ok(value) => return Ok((value, repaired_lines)),
            Err(error) => {
                let Some(span) = error.span() else {
                    return Err(anyhow::anyhow!("cannot locate malformed config line: {error}"));
                };
                let line = content[..span.start]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count();
                if line >= remaining.len() {
                    return Err(anyhow::anyhow!("cannot isolate malformed config fragment: {error}"));
                }
                repaired_lines.push(first_line + line);
                remaining.remove(line);
                if remaining.is_empty() {
                    return Ok((toml::Value::Table(toml::map::Map::new()), repaired_lines));
                }
            }
        }
    }
}

fn merge_config_values(destination: &mut toml::Value, source: toml::Value) {
    match (destination, source) {
        (toml::Value::Table(destination), toml::Value::Table(source)) => {
            for (key, value) in source {
                if let Some(existing) = destination.get_mut(&key) {
                    merge_config_values(existing, value);
                } else {
                    destination.insert(key, value);
                }
            }
        }
        (destination, source) => *destination = source,
    }
}

/// Re-serialize the parseable TOML sections of a malformed config. Duplicate
/// table headers are merged rather than deleting the later block (which would
/// silently lose `[project].canonical_id` in the corruption shape seen in
/// cas-826a). A valid newest `config.toml.bak*` wins when no section can be
/// recovered.
fn repaired_config_preview(
    content: &str,
) -> anyhow::Result<(String, Vec<usize>, Option<PathBuf>)> {
    let lines = content.lines().collect::<Vec<_>>();
    let header_indices = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let trimmed = line.trim();
            (trimmed.starts_with('[') && trimmed.ends_with(']')).then_some(index)
        })
        .collect::<Vec<_>>();

    let mut root = toml::Value::Table(toml::map::Map::new());
    let mut repaired_lines = Vec::new();
    let root_end = header_indices.first().copied().unwrap_or(lines.len());
    let (root_value, mut root_repairs) = parse_config_fragment(&lines[..root_end], 1)?;
    merge_config_values(&mut root, root_value);
    repaired_lines.append(&mut root_repairs);

    let mut seen_headers = std::collections::HashSet::new();
    for (position, header_index) in header_indices.iter().copied().enumerate() {
        let end = header_indices
            .get(position + 1)
            .copied()
            .unwrap_or(lines.len());
        let header = lines[header_index].trim().to_string();
        let duplicate = !seen_headers.insert(header.clone());
        if duplicate {
            // The output contains one canonical header; retain the later
            // block's values but report the discarded duplicate header line.
            repaired_lines.push(header_index + 1);
        }
        let (value, mut section_repairs) =
            parse_config_fragment(&lines[header_index..end], header_index + 1)?;
        merge_config_values(&mut root, value);
        repaired_lines.append(&mut section_repairs);
    }

    let preview = toml::to_string_pretty(&root)
        .map_err(|error| anyhow::anyhow!("cannot serialize repaired config: {error}"))?;
    toml::from_str::<Config>(&preview)
        .map_err(|error| anyhow::anyhow!("repaired config does not match Config: {error}"))?;
    repaired_lines.sort_unstable();
    repaired_lines.dedup();
    Ok((preview, repaired_lines, None))
}

fn repair_config_toml(path: &Path, apply: bool) -> anyhow::Result<Option<ConfigRepairReport>> {
    let content = fs::read_to_string(path)?;
    if toml::from_str::<Config>(&content).is_ok() {
        return Ok(None);
    }

    let (preview, repaired_lines, restored_backup) = match repaired_config_preview(&content) {
        Ok((preview, repaired_lines, _)) => (preview, repaired_lines, None),
        Err(section_error) => {
            let Some(backup) = newest_config_backup(path) else {
                return Err(section_error);
            };
            let backup_content = fs::read_to_string(&backup)?;
            (backup_content, Vec::new(), Some(backup))
        }
    };

    let corrupt_copy = config_corrupt_copy_path(path);
    let mut report = ConfigRepairReport {
        corrupt_copy,
        preview,
        repaired_lines,
        restored_backup,
        applied: false,
    };
    if apply {
        fs::copy(path, &report.corrupt_copy)?;
        let cas_dir = path.parent().unwrap_or(Path::new("."));
        let _lock = crate::config::lock_project_config(cas_dir)?;
        crate::config::atomic_replace_project_config(path, &report.preview)?;
        report.applied = true;
    }
    Ok(Some(report))
}

pub(super) fn config_repair_fix(path: &Path, args: &DoctorArgs, cli: &Cli) -> Option<Check> {
    let report = match repair_config_toml(path, false) {
        Ok(report) => report?,
        Err(error) => {
            return Some(Check::new(
                "config repair",
                CheckStatus::Warning,
                format!("cannot prepare config.toml repair: {error}"),
            ));
        }
    };
    let lines = if report.repaired_lines.is_empty() {
        "a valid backup will be restored".to_string()
    } else {
        format!(
            "line(s) {} will be repaired",
            report
                .repaired_lines
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let summary = format!(
        "Malformed .cas/config.toml: {lines}; preserve a copy at {}.",
        report.corrupt_copy.display()
    );
    if !confirm_doctor_consent(cli, args.yes, &summary) {
        return Some(Check::new(
            "config repair",
            CheckStatus::Info,
            format!(
                "{summary} Dry run only; re-run `cas doctor --fix --yes` to apply."
            ),
        ));
    }

    match repair_config_toml(path, true) {
        Ok(Some(applied)) => {
            let recovery = applied
                .repaired_lines
                .first()
                .map(|line| format!("; repaired line {line}"))
                .or_else(|| {
                    applied
                        .restored_backup
                        .as_ref()
                        .map(|backup| format!("; restored valid backup {}", backup.display()))
                })
                .unwrap_or_else(|| "; repaired parseable sections".to_string());
            Some(Check::new(
                "config repair",
                CheckStatus::Ok,
                format!(
                    "repaired config.toml; preserved corrupt copy at {}{recovery}",
                    applied.corrupt_copy.display(),
                ),
            ))
        }
        Ok(None) => Some(Check::new(
            "config repair",
            CheckStatus::Ok,
            "config.toml was already valid after the dry run",
        )),
        Err(error) => Some(Check::new(
            "config repair",
            CheckStatus::Warning,
            format!("config.toml repair failed: {error}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_repair_preserves_corrupt_copy_and_reserializes_valid_sections() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("config.toml");
        let original =
            "[hooks]\nai_context = false\nlse\n\n[project]\ncanonical_id = \"github.com/acme/repo\"\n";
        fs::write(&path, original).unwrap();

        let report = repair_config_toml(&path, true).unwrap().expect("repair");
        assert!(report.applied);
        assert_eq!(report.repaired_lines, vec![3]);
        assert!(report.corrupt_copy.exists());
        assert_eq!(fs::read_to_string(&report.corrupt_copy).unwrap(), original);
        let repaired = fs::read_to_string(&path).unwrap();
        assert!(repaired.contains("ai_context = false"));
        assert!(repaired.contains("canonical_id = \"github.com/acme/repo\""));
        toml::from_str::<toml::Value>(&repaired).expect("repaired config is valid TOML");
    }

    #[test]
    fn config_repair_merges_duplicate_sections_without_losing_later_keys() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("config.toml");
        fs::write(
            &path,
            "[project]\naliases = [\"legacy\"]\n\n[hooks]\nai_context = false\n\n[project]\ncanonical_id = \"repo\"\n",
        )
        .unwrap();

        let report = repair_config_toml(&path, false).unwrap().expect("repair");
        assert!(!report.applied);
        assert_eq!(report.repaired_lines, vec![7]);
        assert!(!report.corrupt_copy.exists(), "dry-run must not copy or write");
        assert!(report.preview.contains("canonical_id = \"repo\""));
        assert!(report.preview.contains("aliases = [\"legacy\"]"));
    }
}
