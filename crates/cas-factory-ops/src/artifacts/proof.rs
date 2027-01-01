//! Portable proof references carried by the task's existing synced notes.
//! The bytes still use the published-artifact ledger and Cloud transport.
pub mod manifest;

use super::{Application, ArtifactPolicy};
use super::{SignedView, cloud::ArtifactUploadClient, digest_file, paths::PublishRoots, storage};
use manifest::{
    EVIDENCE_REPORT, EVIDENCE_SAMPLE, EvidenceReport, EvidenceReportRef, EvidenceSync, SyncedFile,
    evidence_files, evidence_summary, safe_relative, short_evidence_text,
};
use cas_store::{NewArtifact, PublishedArtifact, SqliteArtifactStore};
use cas_types::ArtifactRef;
use std::path::{Path, PathBuf};

pub const MARKER: &str = "ARTIFACT_PROOF: ";

/// A missing local pointer says nothing about whether Cloud has the bytes.
#[derive(Debug, thiserror::Error)]
#[error(
    "artifact_metadata_unavailable: {artifact_id}\n{reason}\nCloud bytes have not been checked."
)]
pub struct MetadataUnavailable {
    pub artifact_id: String,
    pub task_id: Option<String>,
    pub reason: &'static str,
}

/// Records that name one artifact id disagree about what it is.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct IdentityConflict(pub String);

/// Local records and synced references cannot establish an exhaustive Cloud
/// inventory. Keep that boundary explicit even when this receiver knows none.
#[derive(serde::Serialize)]
pub struct ArtifactListing {
    pub task_id: String,
    pub state: &'static str,
    pub artifacts: Vec<PublishedArtifact>,
    pub warnings: Vec<&'static str>,
}

pub fn list_task_metadata(cas_root: &Path, task_id: &str) -> anyhow::Result<ArtifactListing> {
    let store = SqliteArtifactStore::open(cas_root)?;
    let notes = match crate::store::open_task_store_local(cas_root)
        .and_then(|tasks| tasks.get(task_id).map_err(Into::into))
    {
        Ok(task) => Ok(Some(task.notes)),
        Err(crate::error::CasError::StoreErr(cas_store::StoreError::TaskNotFound(_))) => Ok(None),
        Err(_) => Err(()),
    };
    Ok(listing(task_id, store.list_for_task(task_id)?, notes))
}

pub fn list_task_metadata_with_conn(conn: &rusqlite::Connection, task_id: &str) -> anyhow::Result<ArtifactListing> {
    use rusqlite::OptionalExtension;
    let notes = conn.query_row("SELECT notes FROM tasks WHERE id = ?1", [task_id], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .map(Option::unwrap_or_default);
    Ok(listing(task_id, cas_store::list_task_artifacts_with_conn(conn, task_id)?, Ok(notes)))
}

fn listing(task_id: &str, local: Vec<PublishedArtifact>, notes: Result<Option<String>, ()>) -> ArtifactListing {
    let mut records = local.into_iter()
        .map(|record| (record.id.clone(), record))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut warnings = std::collections::BTreeSet::new();
    match notes {
        Ok(Some(notes)) => {
            for json in notes.lines().filter_map(|line| line.strip_prefix(MARKER)) {
                let Ok(record) = serde_json::from_str::<PublishedArtifact>(json) else {
                    warnings.insert("invalid_publication_reference");
                    continue;
                };
                // A local revocation remains authoritative over an older note.
                if records.get(&record.id).is_some_and(|local| local.revocation.is_some()) {
                    continue;
                }
                if validate(&record, task_id).is_err() {
                    warnings.insert("invalid_publication_reference");
                } else if let Some(local) = records.get(&record.id) {
                    let mut importing = local.clone();
                    importing.cloud_artifact_id = importing.cloud_artifact_id.or_else(|| record.cloud_artifact_id.clone());
                    if !same_artifact(&importing, &record) {
                        warnings.insert("conflicting_publication_reference");
                    } else if local.status != "committed" {
                        records.insert(record.id.clone(), record);
                    }
                } else {
                    records.insert(record.id.clone(), record);
                }
            }
        }
        Ok(None) => {}
        Err(()) => { warnings.insert("task_references_unavailable"); }
    }
    ArtifactListing {
        task_id: task_id.into(), state: "partial",
        artifacts: records.into_values().collect(), warnings: warnings.into_iter().collect(),
    }
}

impl ArtifactListing {
    pub fn committed(self) -> Vec<PublishedArtifact> {
        self.artifacts.into_iter()
            .filter(|artifact| artifact.access_status() == "committed" && artifact.cloud_artifact_id.is_some())
            .collect()
    }
}

pub fn committed_task_artifacts(cas_root: &Path, task_id: &str) -> anyhow::Result<Vec<PublishedArtifact>> {
    Ok(list_task_metadata(cas_root, task_id)?.committed())
}

/// Share every successful publication through the existing trusted task-note
/// transport, including publications that did not request a prose proof note.
pub fn record_published(
    cas_root: &Path,
    artifact: &PublishedArtifact,
) -> anyhow::Result<()> {
    validate(artifact, &artifact.task_id)?;
    let tasks = crate::store::open_task_store(cas_root)?;
    let note = format!(
        "[{}] Published artifact {}\nARTIFACT_PROOF: {}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        artifact.id,
        serde_json::to_string(artifact)?
    );
    tasks.append_trusted_note(&artifact.task_id, &note)?;
    Ok(())
}

/// Resolve metadata before attempting any byte transfer. Show and fetch share
/// this reader so a synced reference is inspectable before its first download.
pub fn lookup_metadata(
    cas_root: &Path,
    task_id: Option<&str>,
    id: &str,
) -> anyhow::Result<PublishedArtifact> {
    lookup_metadata_with_policy(&Application, cas_root, task_id, id)
}

pub fn lookup_metadata_with_policy(
    policy: &impl ArtifactPolicy,
    cas_root: &Path,
    task_id: Option<&str>,
    id: &str,
) -> anyhow::Result<PublishedArtifact> {
    let store = SqliteArtifactStore::open(cas_root)?;
    let local = store.get(id)?;
    if let Some(artifact) = local.as_ref().filter(|artifact| artifact.revocation.is_some()) {
        anyhow::ensure!(task_id.is_none_or(|task| task == artifact.task_id), "artifact belongs to another task");
        return Ok(artifact.clone());
    }
    if task_id.is_none() {
        if let Some(artifact) = local {
            return Ok(artifact);
        }
    }
    let tasks = crate::store::open_task_store_local(cas_root)?;
    let mut found = None;
    if let Some(task_id) = task_id {
        let task = tasks.get(task_id)?;
        found = from_notes(&task.notes, id, task_id)?;
        if let (Some(reference), Some(local)) = (&found, &local) {
            anyhow::ensure!(
                same_artifact(reference, local),
                IdentityConflict("artifact ledger conflicts with proof reference".into())
            );
        }
        found = found.or(local);
        if let Some(artifact) = &found {
            anyhow::ensure!(
                artifact.task_id == task_id,
                IdentityConflict("artifact belongs to another task".into())
            );
        }
    } else {
        // Match task-reader visibility, including accepted project proposals.
        let visible = policy.visible_tasks(cas_root);
        for task in tasks.list(None)?.into_iter().filter(visible) {
            if let Some(reference) = from_notes(&task.notes, id, &task.id)? {
                if let Some(previous) = &found {
                    anyhow::ensure!(
                        same_artifact(previous, &reference),
                        "conflicting proof artifact references for {id}"
                    );
                }
                found = Some(reference);
            }
        }
    }
    found.ok_or_else(|| {
        MetadataUnavailable {
            artifact_id: id.to_string(),
            task_id: task_id.map(str::to_string),
            reason: "publication_reference_missing: no local artifact record or synced task publication reference matches this ID. Sync this receiver and confirm that the publisher's publication note reached Cloud. If Cloud lacks that reference, the publisher must sync it before this receiver can recover it.",
        }
        .into()
    })
}

pub fn contains_proof_marker(note: &str) -> bool {
    note.lines().any(|line| line.starts_with("ARTIFACT_PROOF:"))
}

pub fn read_verified_text(
    root: &Path, artifact: &PublishedArtifact, max_bytes: u64,
) -> anyhow::Result<String> {
    super::require_available(artifact)?;
    anyhow::ensure!(artifact.size_bytes <= max_bytes, "artifact exceeds byte limit");
    ArtifactRef {
        artifact_id: artifact.id.clone(), name: artifact.name.clone(), mime: artifact.mime.clone(),
        size_bytes: artifact.size_bytes, sha256: artifact.sha256.clone(),
    }.validate()?;
    let config = crate::config::Config::load(root)?;
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let roots = PublishRoots::new(root, &base, &artifact.task_id);
    let fetched_name = format!("{}-{}", artifact.id, artifact.name);
    if let Some(text) =
        storage::read_local_verified_text(&base, &roots, artifact, &fetched_name, max_bytes)
    {
        return Ok(text);
    }
    let store = SqliteArtifactStore::open(root)?;
    let path = fetch(&store, super::cloud_client(root).as_ref(), &roots, artifact.clone(), &fetched_name)?;
    storage::read_verified_text(&path, artifact, max_bytes)
}

pub fn same_artifact(a: &PublishedArtifact, b: &PublishedArtifact) -> bool {
    a.id == b.id
        && a.task_id == b.task_id
        && a.name == b.name
        && a.mime == b.mime
        && a.size_bytes == b.size_bytes
        && a.sha256 == b.sha256
        && a.cloud_artifact_id == b.cloud_artifact_id
}

pub fn validate(artifact: &PublishedArtifact, task_id: &str) -> anyhow::Result<()> {
    validate_reference(artifact, task_id)?;
    anyhow::ensure!(
        artifact.status == "committed"
            && artifact
                .cloud_artifact_id
                .as_deref()
                .is_some_and(|id| !id.is_empty()),
        "artifact is not committed to Cloud; publish it while logged in before sharing proof"
    );
    Ok(())
}

pub fn validate_reference(artifact: &PublishedArtifact, task_id: &str) -> anyhow::Result<()> {
    super::require_available(artifact)?;
    ArtifactRef {
        artifact_id: artifact.id.clone(),
        name: artifact.name.clone(),
        mime: artifact.mime.clone(),
        size_bytes: artifact.size_bytes,
        sha256: artifact.sha256.clone(),
    }
    .validate()?;
    anyhow::ensure!(
        artifact.id.starts_with("art-")
            && artifact
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid artifact id"
    );
    anyhow::ensure!(
        !task_id.is_empty()
            && task_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid task id"
    );
    anyhow::ensure!(
        artifact.task_id == task_id,
        "artifact belongs to another task"
    );
    Ok(())
}

/// A pulled owner row can carry proof lines that were written by the source
/// machine's trusted publisher. Carry each validated record with its complete
/// note so the trusted sink can upgrade the raw copy without detaching proof.
pub fn take_published_proof_notes(notes: &mut String, task_id: &str) -> Vec<String> {
    let mut trusted = Vec::new();
    let mut ordinary = Vec::new();
    for block in cas_store::task_note_markers::note_blocks(notes) {
        let proofs = block
            .lines()
            .filter(|line| {
                line.strip_prefix(MARKER)
                    .and_then(|json| serde_json::from_str::<PublishedArtifact>(json).ok())
                    .is_some_and(|record| validate(&record, task_id).is_ok())
                    || super::qa::valid_proof(line, task_id)
            })
            .collect::<Vec<_>>();
        if !proofs.is_empty() {
            // Trust only the records validated above, never other marker lines
            // that happen to share the same incoming note.
            trusted.push(
                cas_store::task_note_markers::neutralize_new_markers(
                    block,
                    Some(&proofs.join("\n")),
                )
                .into_owned(),
            );
        }
        ordinary.push(
            block
                .lines()
                .filter(|line| !proofs.contains(line))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if !trusted.is_empty() {
        *notes = ordinary
            .into_iter()
            .filter(|block| !block.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    trusted
}

/// Add the committed ledger record beside a cited id. This also upgrades a
/// local path citation if its bytes already have a committed artifact record.
/// Missing peer paths still warn: existence on this host is not required.
pub fn prepare_note(
    store: &SqliteArtifactStore,
    task_id: &str,
    note: &str,
    artifacts_base: &Path,
    warn_local_paths: bool,
) -> anyhow::Result<(String, Vec<String>)> {
    let records = store.list_for_task(task_id)?;
    let mut attached = std::collections::BTreeMap::new();
    let mut warnings = Vec::new();
    for id in note.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if let Some(record) = records.iter().find(|a| a.id == id) {
            if validate(record, task_id).is_ok() {
                attached.insert(record.id.clone(), record.clone());
            } else {
                warnings.push(format!(
                    "{id} is machine-local; publish it to Cloud before sharing proof"
                ));
            }
        }
    }
    for (index, segment) in note.split('`').enumerate() {
        let tokens = if index % 2 == 1 {
            vec![segment]
        } else {
            segment.split_whitespace().collect()
        };
        for token in tokens {
            let token = token.trim_matches(|c: char| {
                matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\'' | '.')
            });
            let token = token.split_once('=').map_or(token, |(_, value)| value);
            let expanded = crate::qa_evidence::expand_home(token);
            let path = expanded.as_path();
            let machine_local = path.starts_with(artifacts_base)
                || token.starts_with("~/.cas/artifacts/")
                || token.contains("/.cas/artifacts/");
            if !machine_local {
                continue;
            }
            let published = std::fs::metadata(path)
                .ok()
                .filter(|m| m.is_file() && m.len() <= cas_types::ARTIFACT_MAX_BYTES)
                .and_then(|_| digest_file(path).ok())
                .and_then(|(sha, size)| {
                    records.iter().find(|a| {
                        a.sha256 == sha && a.size_bytes == size && validate(a, task_id).is_ok()
                    })
                });
            if let Some(record) = published {
                attached.insert(record.id.clone(), record.clone());
            } else if warn_local_paths {
                warnings.push(format!("{token} is machine-local and unpublished; use artifact action=publish task_id={task_id} path=<log> note_type=platform_proof notes=<receipt>"));
            }
        }
    }
    let mut body = note.to_string();
    for record in attached.values() {
        body.push('\n');
        body.push_str(MARKER);
        body.push_str(&serde_json::to_string(record)?);
    }
    Ok((body, warnings))
}

/// A receiving host needs only the synced note, never the publisher's path
/// or SQLite file. Reject conflicting records rather than choosing one.
pub fn from_notes(
    notes: &str,
    id: &str,
    task_id: &str,
) -> anyhow::Result<Option<PublishedArtifact>> {
    let mut found = None;
    for line in notes.lines().filter_map(|line| line.strip_prefix(MARKER)) {
        let record: PublishedArtifact = match serde_json::from_str(line) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(task_id, error = %error, "skipping malformed artifact proof note");
                continue;
            }
        };
        if record.id != id {
            continue;
        }
        validate(&record, task_id)?;
        if let Some(previous) = &found {
            anyhow::ensure!(
                same_artifact(previous, &record),
                "conflicting proof artifact references for {id}"
            );
        }
        found = Some(record);
    }
    Ok(found)
}

/// Download through the existing verified artifact path, save atomically,
/// and import into the existing ledger so show/list and close citations work.
fn fetch(
    store: &SqliteArtifactStore,
    cloud: Option<&ArtifactUploadClient>,
    roots: &PublishRoots,
    artifact: PublishedArtifact,
    file_name: &str,
) -> anyhow::Result<PathBuf> {
    validate(&artifact, &artifact.task_id)?;
    let existing = store.get(&artifact.id)?;
    if let Some(existing) = &existing {
        super::require_available(existing)?;
        anyhow::ensure!(
            same_artifact(existing, &artifact),
            IdentityConflict("artifact ledger conflicts with proof reference".into())
        );
    }
    let cloud_id = artifact
        .cloud_artifact_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("artifact is not committed to Cloud"))?;
    let client = cloud.ok_or_else(|| anyhow::anyhow!("not logged in to Cassy Cloud"))?;
    let view = match client.view_url(cloud_id) {
        Ok(view) => view,
        Err(super::ViewFailure::Revoked) => {
            if existing.is_none() {
                store.record_local(&NewArtifact {
                    id: artifact.id.clone(),
                    task_id: artifact.task_id.clone(),
                    name: artifact.name.clone(),
                    mime: artifact.mime.clone(),
                    size_bytes: artifact.size_bytes,
                    sha256: artifact.sha256.clone(),
                })?;
            }
            store.revoke(&artifact.id, "cloud", "Cloud reported artifact_revoked")?;
            return Err(super::ArtifactRevoked { artifact_id: artifact.id }.into());
        }
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        view.artifact_id == cloud_id,
        IdentityConflict("Cloud returned another artifact id".into())
    );
    let signed = SignedView {
        artifact: artifact.clone(),
        view,
    };
    let bytes = super::slack::download(&signed)?;
    if let Some(current) = store.get(&artifact.id)? {
        super::require_available(&current)?;
    }

    let destination = storage::persist_fetched_bytes(roots, file_name, &bytes)?;
    // GH #2317: a concurrent restore of the same id may have recorded it while
    // the bytes downloaded. Its row is this restore's outcome, not a conflict.
    if existing.is_none() && store.get(&artifact.id)?.is_none() {
        if let Err(error) = store.record_local(&NewArtifact {
            id: artifact.id.clone(),
            task_id: artifact.task_id.clone(),
            name: artifact.name.clone(),
            mime: artifact.mime.clone(),
            size_bytes: artifact.size_bytes,
            sha256: artifact.sha256.clone(),
        }) {
            anyhow::ensure!(store.get(&artifact.id)?.is_some_and(|row| same_artifact(&row, &artifact)), error);
            return Ok(destination);
        }
        store.mark_uploaded(&artifact.id, cloud_id)?;
        store.mark_committed(&artifact.id, None)?;
    }
    Ok(destination)
}

/// Shared CLI/MCP entry: prefer the synced task reference when a task is named.
pub fn fetch_task(
    cas_root: &Path,
    task_id: &str,
    id: &str,
) -> anyhow::Result<(PublishedArtifact, PathBuf)> {
    let store = SqliteArtifactStore::open(cas_root)?;
    let cloud = super::cloud_client(cas_root);
    let artifact = match lookup_metadata(cas_root, Some(task_id), id) {
        Ok(artifact) => artifact,
        Err(error)
            if error.downcast_ref::<MetadataUnavailable>().is_some()
                || matches!(
                    error.downcast_ref::<cas_store::StoreError>(),
                    Some(cas_store::StoreError::TaskNotFound(_))
                ) =>
        {
            let unavailable = || MetadataUnavailable {
                artifact_id: id.to_string(),
                task_id: Some(task_id.to_string()),
                reason: "The local task or proof is missing and the authenticated Cloud scope lookup is unavailable or incomplete.",
            };
            let client = cloud.as_ref().ok_or_else(unavailable)?;
            let deadline = std::time::Instant::now() + super::cloud::PROOF_LOOKUP_DEADLINE;
            let scoped_tasks = match client.configured_task_notes(task_id, deadline)
                .map_err(|_| unavailable())?
            {
                Some(scoped) if from_notes(&scoped.notes, id, task_id)?.is_some() => vec![scoped],
                _ => client.visible_task_notes(task_id, deadline).map_err(|_| unavailable())?,
            };
            let mut selected = None;
            for scoped in scoped_tasks {
                if let Some(proof) = from_notes(&scoped.notes, id, task_id)? {
                    anyhow::ensure!(
                        selected.is_none(),
                        IdentityConflict(format!("conflicting proof artifact references for {id} across visible Cloud scopes"))
                    );
                    // Retain the authenticated owner scope with the proof until
                    // every scope has been checked for conflicting matches.
                    selected = Some((scoped.team_id, scoped.project_id, proof));
                }
            }
            selected
                .map(|(_, _, proof)| proof)
                .ok_or_else(unavailable)?
        }
        Err(error) => return Err(error),
    };
    validate(&artifact, task_id)?;
    let config = crate::config::Config::load(cas_root).unwrap_or_default();
    let base =
        crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let roots = PublishRoots::new(cas_root, &base, task_id);
    let file_name = format!("{}-{}", artifact.id, artifact.name);
    let path = fetch(&store, cloud.as_ref(), &roots, artifact.clone(), &file_name)?;
    Ok((artifact, path))
}

pub const EVIDENCE_SYNC: &str = "EVIDENCE_SYNC: ";
const EVIDENCE_NOTE_BYTES: usize = 16 * 1024;

/// cas-8018 (GH #2268): park publication is bounded so a close never waits on
/// a slow Cloud. Each upload request gets at most [`PUBLISH_REQUEST_TIMEOUT`]
/// or the remaining shared budget, whichever is shorter. A failed
/// upload is retried once while the budget lasts, and past the budget the
/// remaining files count as failed. Files committed earlier are reused, so a
/// retried close resumes where the last one stopped.
pub const PUBLISH_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
const PUBLISH_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// cas-fd1c (GH #2155, #2203, #2212): the task-relative paths a LEDGER.md's
/// rows cite, plus the ledger itself; `None` without a ledger. Each evidence
/// cell is one path, resolved exactly as the ledger check does
/// ([`crate::qa_ledger::evidence_cell_path`]): relative, absolute inside the
/// directory, or another machine's artifacts path. A cited directory covers the
/// files beneath it.
fn ledger_citations(dir: &Path) -> Option<std::collections::BTreeSet<String>> {
    let body = std::fs::read_to_string(dir.join("LEDGER.md")).ok()?;
    let root = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut names: std::collections::BTreeSet<String> = crate::qa_ledger::parse(&body, 0).rows.into_iter()
        .filter_map(|row| crate::qa_ledger::evidence_cell_path(&root, &row.evidence_path))
        .filter_map(|cited| cited.strip_prefix(&root).ok()?.to_str().map(|name| name.replace(std::path::MAIN_SEPARATOR, "/")))
        .filter(|name| !name.is_empty())
        .collect();
    names.insert("LEDGER.md".into());
    Some(names)
}

/// Evidence trees Cassy's own gates read from the task evidence directory,
/// so a peer reviewer needs them whole: the QA bundle, whose files resolve
/// relative to `qa/` (`qa_evidence::resolve_bundle_file`), and terminal-qa
/// receipts, found by walking `terminal-qa/` (`validate_terminal_qa`).
const VERIFIER_TREES: [&str; 2] = ["qa/", "terminal-qa/"];

/// The path a close-reason token cites. Backtick-quoted text is the path
/// verbatim. Prose can wrap an unquoted one, "(target/x.log)." or
/// "…/LEDGER.md.", so trailing prose punctuation is dropped one character at a
/// time and the longest form that exists wins: a literal file `x.log!` is never
/// read as its sibling `x.log`. When no form exists the fully stripped path is
/// the one reported missing (cas-df37).
fn cited_token(token: &str, quoted: bool, exists: impl Fn(&str) -> bool) -> &str {
    fn value(text: &str) -> &str {
        text.split_once('=').map_or(text, |(_, value)| value)
    }
    if quoted {
        return value(token);
    }
    let wrapper = |c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\'');
    let mut cited = token.trim_start_matches(wrapper);
    let stripped = cited.trim_end_matches(|c: char| wrapper(c) || matches!(c, '.' | ':' | '!' | '?')).len();
    while cited.len() > stripped && !exists(value(cited)) {
        cited = &cited[..cited.len() - 1]; // only ASCII punctuation lies past `stripped`
    }
    value(cited)
}

/// The file a `path:LINE` or `path:LINE:COL` citation (grep, compiler and log
/// viewers) points into, and its line. A file literally named `x.log:12` wins
/// over its prefix, as for prose punctuation above (cas-dfc3).
fn split_line_citation(token: &str, exists: impl Fn(&str) -> bool) -> (&str, Option<usize>) {
    if exists(token) {
        return (token, None);
    }
    let (mut path, mut line) = (token, None);
    for _ in 0..2 {
        let Some((head, digits)) = path.rsplit_once(':') else { break };
        if head.is_empty() || digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        (path, line) = (head, Some(digits.parse().unwrap_or(usize::MAX)));
    }
    (path, line)
}

/// Whether the 1-based `line` exists in `path`.
fn has_line(path: &Path, line: usize) -> bool {
    use std::io::BufRead;
    line >= 1 && std::fs::File::open(path).is_ok_and(|file|
        std::io::BufReader::new(file).split(b'\n').nth(line - 1).is_some_and(|segment| segment.is_ok()))
}

/// Directory words prose uses after `target/`, `qa/` or an artifacts path.
const DIRECTORY_WORDS: [&str; 12] =
    ["target", "owner", "dist", "build", "out", "logs", "debug", "release", "qa", "terminal-qa", "cited", "artifacts"];

/// GH #2303, #2305, #2337, #2371, cas-4b90: whether a missing close-reason
/// token cites a concrete evidence file, which a peer then requires. Prose
/// ("merged target", "writes under target/ci-impact", "target/owner"),
/// directories and illustrative `{a,b}.log` or `<task>/x` forms never do.
/// It must lie strictly beneath an evidence root, without `..`, and either
/// have a file extension or, outside the build tree, be a multi-segment path
/// whose leaf is not a directory word.
fn cites_file(token: &str, path: &Path, build_tree: &Path, evidence_dir: &Path) -> bool {
    if token.ends_with('/') || token.contains(['*', '?', '{', '}', '<', '>', '|', '\u{2026}']) || token.contains("...")
        || Path::new(token).components().any(|part| part == std::path::Component::ParentDir)
        || path == build_tree || evidence_dir.starts_with(path)
    {
        return false;
    }
    let Some(leaf) = path.file_name().and_then(|leaf| leaf.to_str()) else { return false };
    Path::new(leaf).extension().is_some()
        || (token.contains('/') && !path.starts_with(build_tree) && !DIRECTORY_WORDS.contains(&leaf))
}

/// Publish close-reason citations for a reviewer on either machine. Routed
/// builds additionally require their ledger evidence and strict restoration;
/// uncited ordinary QA captures remain best effort (cas-dae1, cas-2de9).
#[cfg(any(test, feature = "test-support"))]
pub fn publish_routed_evidence(
    cas_root: &Path,
    task: &cas_types::Task,
    proof_repo: &Path,
) -> Result<Option<String>, String> {
    publish_park_evidence(cas_root, task, proof_repo, &[])
}

pub fn publish_park_evidence(
    cas_root: &Path,
    task: &cas_types::Task,
    proof_repo: &Path,
    visual_files: &[PathBuf],
) -> Result<Option<String>, String> {
    publish_park_evidence_with_policy(&Application, cas_root, task, proof_repo, visual_files)
}

// gate-audit[allow_local]: selector Cloud task_not_found can select evidence bound to the publishing machine. Routed review still requires publication.
pub fn publish_park_evidence_with_policy(
    policy: &impl ArtifactPolicy,
    cas_root: &Path,
    task: &cas_types::Task,
    proof_repo: &Path,
    visual_files: &[PathBuf],
) -> Result<Option<String>, String> {
    let host = crate::host::host();
    let source = host.routed_from(task);
    let machine_id = cas_types::Agent::get_or_generate_machine_id();
    let routed = source.as_deref().is_some_and(|source| source != machine_id)
        || host.has_train_park_host_worker(cas_root, task);
    let dir = policy.evidence_dir(cas_root, task).map_err(|error| error.to_string())?;
    let fail = |detail: String| format!(
        "EVIDENCE PUBLICATION INCOMPLETE: {detail}. Task {} has local evidence in {}; publish it before a peer reviews the delivery.",
        task.id, short_evidence_text(&dir.display().to_string(), 1024));
    let fail = |detail: String| fail(short_evidence_text(&detail, 8192));
    let (mut paths, excluded) = if dir.exists() {
        evidence_files(&dir).map_err(|error| fail(error.to_string()))?
    } else { (Vec::new(), Vec::new()) };
    let mut unpublished = Vec::new();
    let mut cited_names = std::collections::BTreeSet::new();
    if !visual_files.is_empty() {
        let root = dir.canonicalize().map_err(|error| fail(error.to_string()))?;
        for file in visual_files {
            let name = file.strip_prefix(&root).ok().and_then(Path::to_str)
                .ok_or_else(|| fail(format!("required visual evidence is outside the task directory: {}", file.display())))?;
            if !paths.iter().any(|(path, _)| path == name) {
                return Err(fail(format!("required visual evidence is missing from the park: {name}")));
            }
            cited_names.insert(name.to_owned());
        }
    }
    let config = crate::config::Config::load(cas_root).unwrap_or_default();
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    // A close can also cite a capped runner log in the worker checkout.
    // Publish only evidence locations, never arbitrary source mentions.
    for (index, segment) in task.deliverables.parked_close_reason.as_deref().unwrap_or_default().split('`').enumerate() {
        let tokens = if index % 2 == 1 { vec![segment] } else { segment.split_whitespace().collect() };
        for token in tokens {
            let resolve = |text: &str| {
                let expanded = crate::qa_evidence::expand_home(text);
                if expanded.is_absolute() { expanded } else { proof_repo.join(expanded) }
            };
            let in_evidence = |text: &str, path: &Path| path.starts_with(proof_repo.join("target"))
                || path.starts_with(&dir)
                || path.starts_with(&base)
                || text.contains("/.cas/artifacts/") || text.starts_with(".cas/artifacts/");
            let token = cited_token(token, index % 2 == 1, |text| {
                let path = resolve(text);
                in_evidence(text, &path) && path.exists()
            });
            let (token, line) = split_line_citation(token, |text| resolve(text).exists());
            let path = resolve(token);
            if !in_evidence(token, &path) { continue; }
            if let Some(line) = line.filter(|line| path.is_file() && !has_line(&path, *line)) {
                let beyond = format!("{}:{line}: the file has no such line", path.display());
                if !unpublished.contains(&beyond) { unpublished.push(beyond); }
            }
            // Directory mentions are context, but a missing cited file must
            // not silently disappear from the peer's proof (cas-dae1).
            if path.is_dir() { continue; }
            if !path.is_file() {
                let missing = format!("{}: missing or not a regular file", path.display());
                if cites_file(token, &path, &proof_repo.join("target"), &dir) && !unpublished.contains(&missing) {
                    unpublished.push(missing);
                }
            } else if let Some((name, _)) = paths.iter().find(|(_, existing)| *existing == path) {
                // A direct close citation makes an already scanned copy
                // required even when the ledger does not list it.
                cited_names.insert(name.clone());
            } else {
                let leaf = path.file_name().and_then(|name| name.to_str()).unwrap_or("proof.log");
                let name = format!("cited/{leaf}");
                cited_names.insert(name.clone());
                paths.push((name, path));
            }
        }
    }
    if paths.is_empty() && unpublished.is_empty() && excluded.is_empty() {
        return Ok(None);
    }
    let store = SqliteArtifactStore::open(cas_root).map_err(|error| fail(error.to_string()))?;
    // A park publishes declared evidence only: top-level files, close-reason
    // citations, ledger citations and the trees Cassy's verifier reads
    // (cas-e571). Any other nested file nothing cites (a copied
    // source checkout, raw captures already bundled) is listed, never uploaded.
    let ledger = ledger_citations(&dir);
    let ledger_cites = |name: &str| ledger.as_ref().is_some_and(|cited| cited.iter().any(|entry| {
        name.strip_prefix(entry.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }));
    let declared = |name: &str| !name.contains('/') || cited_names.contains(name) || ledger_cites(name)
        || VERIFIER_TREES.iter().any(|tree| name.starts_with(tree));
    // Routed builds require their ledger's citations, or without a ledger
    // every declared file.
    let required = |name: &str| cited_names.contains(name)
        || (routed && declared(name) && (ledger.is_none() || ledger_cites(name)));
    // A stalled uncited copy must not spend the budget needed by the ledger.
    paths.sort_by_key(|(name, _)| !required(name));
    let deadline = std::time::Instant::now() + PUBLISH_BUDGET;
    let context = super::PublishContext {
        store: &store,
        roots: PublishRoots::new(cas_root, &base, &task.id),
        task_id: task.id.clone(),
        cloud: super::cloud_client(cas_root).map(|client| client
            .with_timeout(PUBLISH_REQUEST_TIMEOUT).with_deadline(deadline)),
    };
    let mut published = store.list_for_task(&task.id).map_err(|error| fail(error.to_string()))?;
    // cas-1797 (GH #2267): proof another machine already committed for this
    // task reaches here as synced notes. Its exact bytes are already fetchable
    // by the peer, so a transient upload failure must not refuse the park. A
    // conflicting or locally revoked record is never reused.
    for json in task.notes.lines().filter_map(|line| line.strip_prefix(MARKER)) {
        let Ok(record) = serde_json::from_str::<PublishedArtifact>(json) else { continue };
        if published.iter().any(|known| known.id == record.id)
            || !from_notes(&task.notes, &record.id, &task.id).is_ok_and(|found| found.is_some())
            || store.get(&record.id).ok().flatten().is_some_and(|local| super::require_available(&local).is_err())
        { continue; }
        published.push(record);
    }
    let upload = |path: &Path, allow_local: bool| -> Result<(String, bool), String> {
        let outcome = super::publish(&context, path).map_err(|error| error.to_string())?;
        if outcome.disposition.storage_disposition() == super::StorageDisposition::Committed {
            return Ok((outcome.artifact.id, false));
        }
        if allow_local && outcome.cloud_task_missing {
            return Ok((outcome.artifact.id, true));
        }
        Err(outcome.disposition.summary())
    };
    let mut skipped = Vec::new();
    let mut files = Vec::new();
    let mut local_only = Vec::new();
    for (name, path) in paths {
        let leaf = path.file_name().and_then(|leaf| leaf.to_str()).unwrap_or_default();
        // An uncited, non-empty file nobody has published is listed, never read
        // or hashed. An empty file costs nothing and stays in the manifest
        // (cas-591f: every file is restorable, large trees stay bounded).
        let empty = std::fs::metadata(&path).is_ok_and(|meta| meta.len() == 0);
        if !empty && !declared(&name) && !published.iter().any(|record| record.name == leaf) {
            skipped.push(format!("{name} (uncited; not published)"));
            continue;
        }
        let (sha256, size) = digest_file(&path).map_err(|error| fail(error.to_string()))?;
        if size == 0 {
            files.push(SyncedFile { name, sha256, artifact_id: None });
            continue;
        }
        let reused = published.iter().find(|record| {
            record.name == leaf && record.sha256 == sha256 && validate(record, &task.id).is_ok()
        });
        let artifact_id = match reused {
            Some(record) => record.id.clone(),
            None if !declared(&name) => {
                skipped.push(format!("{name} (uncited; not published)"));
                continue;
            }
            None => {
                let within = || std::time::Instant::now() < deadline;
                let budget = || format!("not published within the {} s park budget; retry close", PUBLISH_BUDGET.as_secs());
                let allow_local = !routed && required(&name);
                let result = if within() {
                    upload(&path, allow_local).or_else(|first| if within() { upload(&path, allow_local) } else { Err(first) })
                } else {
                    Err(budget())
                };
                match result {
                    Ok((id, local)) => {
                        if local { local_only.push(format!("{name} ({id})")); }
                        id
                    }
                    Err(reason) if required(&name) => {
                        unpublished.push(format!("{}: {reason}", path.display()));
                        continue;
                    }
                    Err(reason) => {
                        skipped.push(format!("{name} ({reason})"));
                        continue;
                    }
                }
            }
        };
        files.push(SyncedFile { name, sha256, artifact_id: Some(artifact_id) });
    }
    // Every park records where each evidence file sits under the task evidence
    // directory, so the merge owner can restore nested captures at the paths
    // the ledger cites (GH #2079). Only a routed build makes it strict.
    let audience = if routed { source.unwrap_or_else(|| "the merge owner".into()) } else { "the merge owner".into() };
    let manifest = EvidenceSync {
        machine_id, root: dir.display().to_string(), files, strict: routed,
        local_only: !local_only.is_empty(), report: None,
    };
    let report = EvidenceReport { manifest, skipped, unpublished, excluded, local_only };
    std::fs::create_dir_all(&dir).map_err(|error| fail(error.to_string()))?;
    let report_path = dir.join(EVIDENCE_REPORT);
    std::fs::write(&report_path, serde_json::to_vec(&report).map_err(|error| fail(error.to_string()))?)
        .map_err(|error| fail(error.to_string()))?;
    let summary = evidence_summary(&report);
    if !report.unpublished.is_empty() { return Err(fail(summary)); }
    let inline = serde_json::to_string(&report.manifest).map_err(|error| fail(error.to_string()))?;
    let manifest_note = if inline.len() <= 4096 && report.manifest.files.len() <= EVIDENCE_SAMPLE {
        inline
    } else {
        let artifact_id = match upload(&report_path, false) {
            Ok((id, _)) => Some(id),
            Err(error) if routed || !visual_files.is_empty() => return Err(fail(format!("{summary}\nManifest publication: {error}"))),
            Err(_) => None, // Ordinary evidence remains best effort.
        };
        serde_json::to_string(&EvidenceSync {
            machine_id: short_evidence_text(&report.manifest.machine_id, 128),
            root: short_evidence_text(&report.manifest.root, 512), files: Vec::new(), strict: routed,
            local_only: report.manifest.local_only,
            report: Some(EvidenceReportRef { path: EVIDENCE_REPORT.into(), artifact_id }),
        }).map_err(|error| fail(error.to_string()))?
    };
    let note = format!(
        "[{}] Evidence synced for review on {audience}\n{EVIDENCE_SYNC}{}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        manifest_note,
        audience = short_evidence_text(&audience, 256),
    );
    let note = format!("{note}\n{summary}");
    if note.len() >= EVIDENCE_NOTE_BYTES { return Err(fail("Evidence summary exceeds its byte budget".into())); }
    let tasks = crate::store::open_task_store(cas_root).map_err(|error| fail(error.to_string()))?;
    // GH #2322: the newest manifest is the only one read, so a retried park
    // replaces its previous evidence-sync note rather than appending another.
    tasks.append_trusted_note(&task.id, &note).map_err(|error| fail(error.to_string()))?;
    Ok((!report.local_only.is_empty()).then(|| format!("\nWARNING: {summary} Review those files on the publishing machine.")))
}

/// Synced publication times order revisions. A receiver's artifact-store time
/// records its import, so it cannot establish which evidence revision is newer.
fn newer_local_publication(
    store: &SqliteArtifactStore,
    task: &cas_types::Task,
    file: &SyncedFile,
    local_sha: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let (Some(id), Some(local_sha)) = (&file.artifact_id, local_sha) else { return Ok(None) };
    let Some(manifest) = from_notes(&task.notes, id, &task.id)? else { return Ok(None) };
    anyhow::ensure!(manifest.sha256 == file.sha256, "artifact {id} has other bytes");
    let Ok(published) = chrono::DateTime::parse_from_rfc3339(&manifest.created_at) else { return Ok(None) };
    for json in task.notes.lines().filter_map(|line| line.strip_prefix(MARKER)) {
        let Ok(record) = serde_json::from_str::<PublishedArtifact>(json) else { continue };
        if record.name != manifest.name || record.sha256 != local_sha
            || validate(&record, &task.id).is_err()
            || !chrono::DateTime::parse_from_rfc3339(&record.created_at).is_ok_and(|time| time > published)
        { continue; }
        // Keep the same conflict/revocation checks as a fetch, even when no
        // download is needed for these already-present bytes.
        from_notes(&task.notes, &record.id, &task.id)?;
        if let Some(local) = store.get(&record.id)? {
            super::require_available(&local)?;
            anyhow::ensure!(same_artifact(&local, &record), "cached artifact {} has a different identity", record.id);
        }
        return Ok(Some(record.id));
    }
    Ok(None)
}

/// The newest routed-park manifest restored byte-identical where the verifier
/// reads, or a refusal naming both machines' evidence directories (cas-e571).
fn materialize_manifest(
    policy: &impl ArtifactPolicy,
    cas_root: &Path,
    task: &cas_types::Task,
    sync: &EvidenceSync,
) -> Result<(), String> {
    let dir = policy.evidence_dir(cas_root, task).map_err(|error| error.to_string())?;
    let mut missing = Vec::new();
    let store = SqliteArtifactStore::open(cas_root).map_err(|error| error.to_string())?;
    let config = crate::config::Config::load(cas_root).unwrap_or_default();
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let roots = PublishRoots::new(cas_root, &base, &task.id);
    let cloud = super::cloud_client(cas_root);
    let identical = |file: &SyncedFile| {
        digest_file(&dir.join(&file.name)).is_ok_and(|(sha256, _)| sha256 == file.sha256)
    };
    for file in &sync.files {
        if !safe_relative(&file.name) {
            missing.push(format!("{} (unsafe path)", file.name));
            continue;
        }
        if sync.strict && let Some(id) = &file.artifact_id {
            let committed = (|| -> anyhow::Result<()> {
                let artifact = from_notes(&task.notes, id, &task.id)?.ok_or_else(|| anyhow::anyhow!("no committed artifact record {id}"))?;
                anyhow::ensure!(artifact.sha256 == file.sha256, "artifact {id} has other bytes");
                if let Some(local) = store.get(id)? {
                    super::require_available(&local)?;
                    anyhow::ensure!(same_artifact(&local, &artifact), "cached artifact {id} has a different identity");
                }
                Ok(())
            })();
            if let Err(error) = committed { missing.push(format!("{} ({error})", file.name)); continue; }
        }
        let local_sha = digest_file(&dir.join(&file.name)).ok().map(|(sha256, _)| sha256);
        if local_sha.as_deref() == Some(file.sha256.as_str()) {
            continue;
        }
        match newer_local_publication(&store, task, file, local_sha.as_deref()) {
            Ok(Some(id)) => {
                if sync.strict {
                    missing.push(format!("{} (newer local artifact {id}; re-park with its updated manifest)", file.name));
                }
                continue;
            }
            Err(error) => { missing.push(format!("{} ({error})", file.name)); continue; }
            Ok(None) => {}
        }
        let fetched = (|| -> anyhow::Result<()> {
            let Some(id) = &file.artifact_id else {
                let path = dir.join(&file.name);
                std::fs::create_dir_all(path.parent().unwrap_or(&dir))?;
                std::fs::write(path, b"")?;
                return Ok(());
            };
            let artifact = from_notes(&task.notes, id, &task.id)?
                .ok_or_else(|| anyhow::anyhow!("no synced artifact record {id}"))?;
            anyhow::ensure!(artifact.sha256 == file.sha256, "artifact {id} has other bytes");
            fetch(&store, cloud.as_ref(), &roots, artifact, &file.name)?;
            Ok(())
        })();
        match fetched {
            Ok(()) if identical(file) => {}
            Ok(()) => missing.push(format!("{} (fetched outside {})", file.name, dir.display())),
            Err(error) => missing.push(format!("{} ({error})", file.name)),
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "EVIDENCE NOT SYNCED: {} was built on {} with evidence in {}, but this machine's evidence \
         directory {} lacks byte-identical {}. The pre-merge verifier was not dispatched; restore \
         the files there or have the worker re-run close, then retry the merge.",
        task.id, sync.machine_id, sync.root, dir.display(), missing.join(", "),
    ))
}

/// A large park keeps its manifest in a published report; the synced note
/// holds only a reference to it.
fn expand_report(
    policy: &impl ArtifactPolicy,
    cas_root: &Path,
    task: &cas_types::Task,
    sync: &EvidenceSync,
) -> Result<EvidenceSync, String> {
    let reference = sync.report.as_ref().ok_or("evidence manifest has no report")?;
    let mut loaded = (|| -> anyhow::Result<EvidenceSync> {
        anyhow::ensure!(reference.path == EVIDENCE_REPORT, "invalid evidence report path");
        let path = if let Some(id) = &reference.artifact_id {
            // Use the same authenticated task snapshot as the
            // manifest, rather than re-reading a stale local row.
            let artifact = from_notes(&task.notes, id, &task.id)?
                .ok_or_else(|| anyhow::anyhow!("no synced artifact record {id}"))?;
            let store = SqliteArtifactStore::open(cas_root)?;
            let config = crate::config::Config::load(cas_root)?;
            let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
            let roots = PublishRoots::new(cas_root, &base, &task.id);
            fetch(&store, super::cloud_client(cas_root).as_ref(), &roots, artifact,
                &format!("{id}-{EVIDENCE_REPORT}"))?
        } else {
            anyhow::ensure!(!sync.strict, "strict evidence report is not published");
            policy.evidence_dir(cas_root, task)?.join(&reference.path)
        };
        let report: EvidenceReport = serde_json::from_slice(&std::fs::read(path)?)?;
        anyhow::ensure!(report.manifest.report.is_none(), "nested evidence report");
        Ok(report.manifest)
    })().map_err(|error| format!("EVIDENCE NOT SYNCED: report {}: {error}", reference.path))?;
    loaded.strict |= sync.strict;
    Ok(loaded)
}

/// cas-e556: a ledger parked on another machine cites its captures by the
/// task-relative paths the park published (`EVIDENCE_SYNC`), but this machine
/// holds them flat as `art-<id>-<name>` (`fetch_task`) or not at all, so the
/// ledger check refuses "PASS capture is missing". Before the ledger is
/// judged, place the ledger itself and each capture it cites at its published
/// path. The manifest names every file by its own path and artifact id, so
/// same-named captures in different subdirectories stay apart. Best effort and
/// never overwriting; silent on the machine and directory that published, where
/// a missing capture is the ledger's own refusal and an older park's bytes
/// must not revive it.
pub fn restore_cited_evidence(cas_root: &Path, task: &cas_types::Task, ledger: &Path) {
    restore_cited_evidence_with_policy(&Application, cas_root, task, ledger)
}

pub fn restore_cited_evidence_with_policy(
    policy: &impl ArtifactPolicy,
    cas_root: &Path,
    task: &cas_types::Task,
    ledger: &Path,
) {
    let Some(mut sync) = task.notes.lines().rev().find_map(|line| {
        serde_json::from_str::<EvidenceSync>(line.strip_prefix(EVIDENCE_SYNC)?).ok()
    }) else { return };
    let dir = ledger.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Ok(task_dir) = policy.evidence_dir(cas_root, task) else { return };
    let task_dir = task_dir.as_path();
    let same = |a: &Path, b: &Path| a == b || a.canonicalize().ok().is_some_and(|a| b.canonicalize().ok() == Some(a));
    if !same(dir, task_dir)
        || (Path::new(&sync.root) == task_dir && sync.machine_id == cas_types::Agent::get_or_generate_machine_id())
    {
        return;
    }
    // The ledger comes first when absent; its cells are read on the next pass.
    for _ in 0..2 {
        let mut cited: Vec<String> = match std::fs::read_to_string(ledger) {
            Ok(body) => crate::qa_ledger::parse(&body, 0).rows.iter()
                .filter(|row| matches!(row.verdict, crate::qa_ledger::Verdict::Pass | crate::qa_ledger::Verdict::Fail))
                .filter_map(|row| crate::qa_ledger::evidence_cell_name(dir, &row.evidence_path))
                .collect(),
            Err(_) => ledger.file_name().and_then(|name| name.to_str()).map(str::to_owned).into_iter().collect(),
        };
        cited.retain(|name| !dir.join(name).is_file());
        if cited.is_empty() {
            return;
        }
        if sync.report.is_some() {
            match expand_report(policy, cas_root, task, &sync) {
                Ok(full) => sync = full,
                Err(error) => {
                    tracing::warn!(task_id = %task.id, %error, "cited ledger evidence manifest not loaded");
                    return;
                }
            }
        }
        let files: Vec<SyncedFile> = sync.files.iter().filter(|file| cited.contains(&file.name)).cloned().collect();
        if files.is_empty() {
            return;
        }
        let wanted = EvidenceSync {
            machine_id: sync.machine_id.clone(), root: sync.root.clone(), files,
            strict: false, local_only: false, report: None,
        };
        if let Err(error) = materialize_manifest(policy, cas_root, task, &wanted) {
            tracing::warn!(task_id = %task.id, %error, "cited ledger evidence not restored");
            return;
        }
    }
}

/// Before a pre-merge review, save each committed artifact another machine
/// published for this task (absent from this ledger) under its published name
/// in this machine's task evidence directory, which the verifier reads
/// (cas-5601). Local files win. A failure leaves the verifier's own
/// missing-evidence path; it never blocks the dispatch. A routed park's
/// manifest is the exception: it must arrive byte-identical (cas-e571).
pub fn materialize_peer_evidence(cas_root: &Path, task: &cas_types::Task) -> Result<(), String> {
    materialize_peer_evidence_with_policy(&Application, cas_root, task)
}

pub fn materialize_peer_evidence_with_policy(
    policy: &impl ArtifactPolicy,
    cas_root: &Path,
    task: &cas_types::Task,
) -> Result<(), String> {
    let manifest = task.notes.lines().rev().find_map(|line| {
        serde_json::from_str::<EvidenceSync>(line.strip_prefix(EVIDENCE_SYNC)?).ok()
    });
    let sealed = task.notes.lines().any(|line| line.starts_with(crate::host::host().train_park_note()));
    if sealed && manifest.is_none() { return Err("Remote park has no valid complete evidence manifest".into()); }
    if let Some(mut sync) = manifest {
        if sync.local_only && sync.machine_id != cas_types::Agent::get_or_generate_machine_id() {
            return Err(format!(
                "EVIDENCE NOT SYNCED: {} has required evidence on {}. Review it there or publish the evidence before remote review.",
                task.id, sync.machine_id,
            ));
        }
        sync.strict |= sealed;
        let restored = (|| {
            if sync.report.is_some() {
                sync = expand_report(policy, cas_root, task, &sync)?;
            }
            materialize_manifest(policy, cas_root, task, &sync)
        })();
        if sync.strict {
            return restored;
        }
        if let Err(error) = restored {
            tracing::warn!(task_id = %task.id, %error, "peer evidence manifest not fully restored");
        }
    }
    let result = (|| -> anyhow::Result<()> {
        let store = SqliteArtifactStore::open(cas_root)?;
        let mut ids: Vec<String> = task.notes.lines()
            .filter_map(|line| line.strip_prefix(MARKER))
            .filter_map(|line| serde_json::from_str::<PublishedArtifact>(line).ok())
            .map(|record| record.id)
            .collect();
        ids.sort();
        ids.dedup();
        let config = crate::config::Config::load(cas_root).unwrap_or_default();
        let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
        let roots = PublishRoots::new(cas_root, &base, &task.id);
        let cloud = super::cloud_client(cas_root);
        for id in ids {
            let Some(artifact) = from_notes(&task.notes, &id, &task.id)? else { continue };
            let name = artifact.name.clone();
            if store.get(&id)?.is_some() || Path::new(&name).file_name() != Some(name.as_ref())
                || roots.task_artifacts_dir.join(&name).exists()
            {
                continue;
            }
            if let Err(error) = fetch(&store, cloud.as_ref(), &roots, artifact, &name) {
                tracing::warn!(task_id = %task.id, artifact_id = %id, %error, "peer evidence not materialized");
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(task_id = %task.id, %error, "peer evidence not materialized");
    }
    Ok(())
}

/// A supervisor machine reviewing a peer's parked delivery: its own repo with
/// a one-commit delivery, its own `.cas`, and Cloud at `endpoint`. Tests set
/// `CAS_ROOT` to `root` and the supervisor role before an attempt.
#[cfg(any(test, feature = "test-support"))]
pub struct PeerReviewer {
    _dir: tempfile::TempDir,
    pub repo: PathBuf,
    pub root: PathBuf,
    pub task: cas_types::Task,
}

#[cfg(any(test, feature = "test-support"))]
impl PeerReviewer {
    pub fn new(endpoint: &str, mut task: cas_types::Task) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        let git = |args: &[&str]| {
            let out = crate::bounded_process::Command::new("git").current_dir(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        git(&["checkout", "-q", "-b", "factory/w"]);
        std::fs::write(repo.join("work.txt"), "delivery\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "delivery"]);
        let source = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        let root = crate::store::init_cas_dir(&repo).unwrap();
        std::fs::write(root.join("config.toml"), "[verification]\nenabled = true\nadvisory_only=false\n").unwrap();
        std::fs::write(root.join("cloud.json"),
            serde_json::json!({"endpoint": endpoint, "token": "test-token"}).to_string()).unwrap();
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source);
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        Self { _dir: dir, repo, root, task }
    }

    pub fn evidence_dir(&self) -> PathBuf {
        Application.evidence_dir(&self.root, &self.task).unwrap()
    }

    /// One merge attempt: the verification dispatch it held on, or its refusal.
    pub fn attempt(&self) -> Result<String, String> {
        crate::host::host().premerge_attempt(&self.root, &self.repo, &self.task)
    }
}
