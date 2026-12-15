//! A published producer manifest travels with the files it references. Restore
//! only into this host's task namespace; the ordinary QA validator still owns
//! freshness, role, head, trace, visual and journey validation.
mod archive;

use std::path::{Path, PathBuf};

use cas_store::PublishedArtifact;
use cas_types::Task;
use serde::{Deserialize, Serialize};

use super::{PublishContext, PublishOutcome};

const MARKER: &str = "QA_EVIDENCE_PROOF: ";

#[derive(Deserialize, Serialize)]
struct EvidenceProof {
    source_path: String,
    manifest: PublishedArtifact,
    closure: PublishedArtifact,
    // Old archives placed the manifest at the archive root.
    #[serde(default = "default_manifest_path")]
    manifest_path: PathBuf,
}

fn default_manifest_path() -> PathBuf {
    "bundle.json".into()
}

pub(crate) fn valid_proof(line: &str, task: &str) -> bool {
    parse(line).is_some_and(|proof| validate(&proof, task).is_ok())
}

fn parse(line: &str) -> Option<EvidenceProof> {
    serde_json::from_str(line.strip_prefix(MARKER)?).ok()
}

fn validate(proof: &EvidenceProof, task: &str) -> anyhow::Result<()> {
    super::proof::validate(&proof.manifest, task)?;
    super::proof::validate(&proof.closure, task)?;
    archive::relative(&proof.manifest_path)?;
    anyhow::ensure!(
        Path::new(&proof.source_path).is_absolute(),
        "QA source path must be absolute"
    );
    anyhow::ensure!(
        proof.closure.name == "qa-evidence.tar.gz",
        "invalid QA closure name"
    );
    Ok(())
}

pub(crate) fn prepare(
    context: &PublishContext<'_>,
    source: &Path,
) -> anyhow::Result<Option<(tempfile::TempDir, PathBuf)>> {
    archive::prepare(&context.roots, &context.task_id, source)
}

pub(crate) fn record(
    context: &PublishContext<'_>,
    manifest: &PublishOutcome,
    archive: &Path,
) -> anyhow::Result<()> {
    let closure = super::publish(context, archive)?;
    anyhow::ensure!(
        matches!(
            closure.disposition,
            super::PublishDisposition::Committed { .. }
        ),
        "QA closure publication failed: {}",
        closure.disposition.summary()
    );
    let proof = EvidenceProof {
        source_path: manifest.source.display().to_string(),
        manifest: manifest.artifact.clone(),
        closure: closure.artifact,
        manifest_path: manifest
            .source
            .strip_prefix(archive::archive_root(&context.roots, &manifest.source)?)?
            .into(),
    };
    validate(&proof, &context.task_id)?;
    crate::store::open_task_store(&context.roots.project_root.join(".cas"))?.append_trusted_note(
        &context.task_id,
        &format!("{MARKER}{}", serde_json::to_string(&proof)?),
    )?;
    Ok(())
}

// The producer's missing leaf cannot be canonicalized on a peer. Resolve its
// nearest existing ancestor (notably macOS /var -> /private/var), keeping the
// absent suffix and the original citation/proof unchanged.
fn source_identity(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let canonical = ancestor.canonicalize().ok()?;
            Some(canonical.join(path.strip_prefix(ancestor).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Return a local producer citation only when the original host path is
/// absent. Existing files retain their original validation and diagnostics.
pub(crate) fn restore(
    cas_root: &Path,
    task: &Task,
    notes: &str,
    destination: &Path,
) -> anyhow::Result<Option<PathBuf>> {
    let Some(cited) = crate::qa_evidence::cited_bundle_path(notes) else {
        return Ok(None);
    };
    let source = crate::qa_evidence::expand_home(&cited);
    if !std::fs::symlink_metadata(&source).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let source = source_identity(&source);
    let proof = task
        .notes
        .lines()
        .filter_map(parse)
        .rev()
        .find(|proof| source_identity(Path::new(&proof.source_path)) == source);
    let Some(proof) = proof else {
        return Ok(None);
    };
    validate(&proof, &task.id)?;
    let (record, archive) = super::proof::fetch_task(cas_root, &task.id, &proof.closure.id)?;
    anyhow::ensure!(
        super::proof::same_artifact(&record, &proof.closure),
        "QA closure conflicts with published proof"
    );
    archive::restore(
        &proof.manifest_path,
        &proof.manifest,
        &proof.closure.sha256,
        &archive,
        destination,
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::archive::BEFORE_INSTALL;
    use super::*;

    #[test]
    fn concurrent_first_restores_verify_the_winning_directory() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let source = base.join("source");
        std::fs::create_dir(&source).unwrap();
        let cas_root = base.join("project/.cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let manifest = source.join("bundle.json");
        std::fs::write(&manifest, r#"{"schema":1,"producer":"journey","task_id":"cas-race","files":{"trace":"trace.zip"}}"#).unwrap();
        std::fs::write(source.join("trace.zip"), "published evidence").unwrap();
        let store = cas_store::SqliteArtifactStore::open(&cas_root).unwrap();
        let context = PublishContext {
            store: &store,
            roots: super::super::paths::PublishRoots::new(
                &cas_root,
                &dir.path().join("artifacts"),
                "cas-race",
            ),
            task_id: "cas-race".into(),
            cloud: None,
        };
        let (_export, archive) = prepare(&context, &manifest).unwrap().unwrap();
        let record = |id: &str, name: &str, file: &Path| {
            let (sha256, size_bytes) = super::super::digest_file(file).unwrap();
            PublishedArtifact {
                id: id.into(),
                task_id: "cas-race".into(),
                name: name.into(),
                mime: super::super::mime_for(file),
                sha256,
                size_bytes,
                cloud_artifact_id: Some(id.into()),
                status: "committed".into(),
                cloud_url: None,
                slack_permalink: None,
                created_at: "2026-10-29T12:00:00Z".into(),
                revocation: None,
            }
        };
        let proof = EvidenceProof {
            source_path: manifest.display().to_string(),
            manifest: record("art-manifest", "bundle.json", &manifest),
            closure: record("art-closure", "qa-evidence.tar.gz", &archive),
            manifest_path: "bundle.json".into(),
        };
        validate(&proof, "cas-race").unwrap();
        let destination = dir.path().join("restored");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let restored = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        BEFORE_INSTALL.with(|slot| *slot.borrow_mut() = Some(barrier.clone()));
                        archive::restore(
                            &proof.manifest_path,
                            &proof.manifest,
                            &proof.closure.sha256,
                            &archive,
                            &destination,
                        )
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap()
                        .expect("both first restores must succeed")
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(restored[0], restored[1]);
        assert_eq!(
            std::fs::read(restored[0].parent().unwrap().join("trace.zip")).unwrap(),
            b"published evidence"
        );
        std::fs::write(restored[0].parent().unwrap().join("trace.zip"), "tampered").unwrap();
        archive::restore(
            &proof.manifest_path,
            &proof.manifest,
            &proof.closure.sha256,
            &archive,
            &destination,
        )
        .unwrap_err();
    }
}
