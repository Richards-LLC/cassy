//! Park evidence manifest, report and local file inventory.
use std::path::{Path, PathBuf};

pub const EVIDENCE_REPORT: &str = "evidence-sync-report.json";
pub const EVIDENCE_SAMPLE: usize = 20;

pub fn short_evidence_text(text: &str, bytes: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.len() <= bytes {
        return clean;
    }
    let end = clean
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= bytes - 3)
        .last()
        .unwrap_or(0);
    format!("{}...", &clean[..end])
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct EvidenceReportRef {
    pub path: String,
    pub artifact_id: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct EvidenceReport {
    pub manifest: EvidenceSync,
    pub skipped: Vec<String>,
    pub unpublished: Vec<String>,
    pub excluded: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_only: Vec<String>,
}

pub fn evidence_summary(report: &EvidenceReport) -> String {
    let mut summary = format!(
        "Files: {}; optional not published: {}; required not published: {}; excluded trees: {}. Full report: {EVIDENCE_REPORT}",
        report.manifest.files.len(),
        report.skipped.len(),
        report.unpublished.len(),
        report.excluded.len()
    );
    if !report.local_only.is_empty() {
        summary.push_str(&format!(
            " Local-only files: {} (Cloud could not find the task).",
            report.local_only.len()
        ));
    }
    // One shared sample budget, including errors and excluded directories.
    for item in report
        .unpublished
        .iter()
        .chain(&report.local_only)
        .chain(&report.skipped)
        .chain(&report.excluded)
        .chain(
            report
                .manifest
                .files
                .iter()
                .filter(|_| report.unpublished.is_empty())
                .map(|file| &file.name),
        )
        .take(EVIDENCE_SAMPLE)
    {
        summary.push_str("\n- ");
        summary.push_str(&short_evidence_text(item, 256));
    }
    summary
}

/// What a routed build's park published: its evidence directory and the
/// exact bytes the reviewing machine must hold before review (cas-e571).
#[derive(serde::Serialize, serde::Deserialize)]
pub struct EvidenceSync {
    pub machine_id: String,
    pub root: String,
    pub files: Vec<SyncedFile>,
    /// A routed build's manifest must arrive byte-identical before review.
    /// An ordinary park's manifest restores what it can and never refuses
    /// (cas-dae1: no new admission gate). Manifests written before this
    /// field existed were all routed.
    #[serde(default = "strict_by_default")]
    pub strict: bool,
    #[serde(default)]
    pub local_only: bool,
    /// Large manifests live in a verified artifact, rather than a synced row.
    /// Absent on legacy and small inline manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<EvidenceReportRef>,
}

fn strict_by_default() -> bool {
    true
}

/// One evidence file by its `/`-separated path under the task evidence
/// directory. Empty files carry no artifact: their bytes are the hash.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncedFile {
    pub name: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
}

/// A manifest path is task-relative and stays inside the directory.
pub fn safe_relative(name: &str) -> bool {
    !name.is_empty()
        && Path::new(name)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// The top-level name `fetch_task` gives a downloaded artifact.
fn fetched_copy(name: &str) -> bool {
    name.strip_prefix("art-")
        .and_then(|rest| rest.get(..9))
        .is_some_and(|id| id.ends_with('-') && id[..8].bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Every regular file under `dir`, recursively, by task-relative path.
pub fn evidence_files(dir: &Path) -> std::io::Result<(Vec<(String, PathBuf)>, Vec<String>)> {
    let mut files = Vec::new();
    let mut excluded = Vec::new();
    let walker = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            if entry.file_type().is_dir()
                && matches!(
                    entry.file_name().to_str(),
                    Some("node_modules" | ".git" | "vendor" | ".venv")
                )
            {
                excluded.push(
                    entry
                        .path()
                        .strip_prefix(dir)
                        .unwrap_or(entry.path())
                        .display()
                        .to_string(),
                );
                return false;
            }
            true
        });
    for entry in walker {
        let entry = entry.map_err(std::io::Error::other)?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(dir)
            .map_err(std::io::Error::other)?;
        // Never recursively publish the previous report or a fetched copy.
        // A fetched copy (`art-<id>-<name>`, `fetch_task`) is already an
        // artifact; republishing it nests a new copy on every park (cas-7c35).
        if relative.components().count() == 1
            && relative
                .to_str()
                .is_some_and(|name| name == EVIDENCE_REPORT || fetched_copy(name))
        {
            continue;
        }
        let name = relative
            .to_str()
            .filter(|name| safe_relative(name))
            .ok_or_else(|| {
                std::io::Error::other(format!(
                    "{} has no portable task-relative name",
                    entry.path().display()
                ))
            })?;
        files.push((
            name.replace(std::path::MAIN_SEPARATOR, "/"),
            entry.path().to_path_buf(),
        ));
    }
    Ok((files, excluded))
}
