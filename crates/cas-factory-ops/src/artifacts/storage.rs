//! Local artifact inspection, recording and verified file access.
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

use cas_store::{ArtifactSessionPublisher, NewArtifact, PublishedArtifact, SqliteArtifactStore};
use cas_types::ARTIFACT_MAX_BYTES;
use sha2::{Digest, Sha256};

use super::paths::{PathRefusal, PublishRoots, resolve_publishable_path};

#[derive(Debug, thiserror::Error)]
#[error("artifact {artifact_id} is revoked; byte retrieval and sharing are disabled")]
pub struct ArtifactRevoked {
    pub artifact_id: String,
}

pub fn require_available(artifact: &PublishedArtifact) -> Result<(), ArtifactRevoked> {
    if artifact.revocation.is_some() {
        return Err(ArtifactRevoked {
            artifact_id: artifact.id.clone(),
        });
    }
    Ok(())
}

/// 64 KiB: large enough that hashing a 25 MiB file is a handful of syscalls,
/// small enough not to matter on a constrained host.
pub(super) const HASH_CHUNK: usize = 64 * 1024;

/// Why a publish could not happen at all. Distinct from a storage outcome:
/// these leave no record.
#[derive(Debug)]
pub enum PublishError {
    Path(PathRefusal),
    TooLarge { size_bytes: u64, path: String },
    Read(String),
    Store(String),
}

impl std::fmt::Display for PublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PublishError::Path(refusal) => write!(f, "{refusal}"),
            PublishError::TooLarge { size_bytes, path } => write!(
                f,
                "{path} is {size_bytes} bytes; the publishable ceiling is {ARTIFACT_MAX_BYTES} \
                 ({} MiB). Nothing was uploaded.",
                ARTIFACT_MAX_BYTES / (1024 * 1024)
            ),
            PublishError::Read(detail) => write!(f, "{detail}"),
            PublishError::Store(detail) => write!(f, "could not record the artifact: {detail}"),
        }
    }
}

impl std::error::Error for PublishError {}

/// Hash and measure a file without holding it in memory.
///
/// Returns `(sha256_hex, size_bytes)`. The ceiling is checked by the caller so
/// the refusal can name the path; this function reports what it measured.
pub fn digest_file(path: &Path) -> Result<(String, u64), PublishError> {
    let file = File::open(path)
        .map_err(|error| PublishError::Read(format!("cannot read {}: {error}", path.display())))?;
    let mut reader = BufReader::with_capacity(HASH_CHUNK, file);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_CHUNK];
    let mut size_bytes: u64 = 0;
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            PublishError::Read(format!("cannot read {}: {error}", path.display()))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size_bytes += read as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), size_bytes))
}

/// Media type from the file extension. Ambiguous TypeScript extensions use
/// text unless their bytes have MPEG-TS framing. Unknown extensions get the
/// honest `application/octet-stream` rather than a guess.
pub fn mime_for(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "ts" | "tsx" => {
            // A lone 0x47 is also ASCII G in valid TypeScript. Require two
            // complete 188-byte transport packets with repeated sync bytes.
            const PACKET_BYTES: usize = 188;
            let mut prefix = [0u8; PACKET_BYTES * 2];
            let framed = File::open(path)
                .and_then(|mut file| file.read_exact(&mut prefix))
                .is_ok()
                && prefix[0] == 0x47
                && prefix[PACKET_BYTES] == 0x47;
            if framed { "video/mp2t" } else { "text/plain" }
        }
        "json" => "application/json",
        "jsonl" | "ndjson" => "application/x-ndjson",
        "csv" => "text/csv",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "webm" => "video/webm",
        // cas-6adaa: MP4 is uploadable, so an .mp4 screencast must say so.
        "mp4" | "m4v" => "video/mp4",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "xz" => "application/x-xz",
        "yaml" | "yml" => "application/yaml",
        "toml" => "text/plain",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub fn is_preview_image(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

/// Mint a local record id. Random rather than content-derived, so publishing
/// the same bytes twice produces two citable records instead of a collision.
fn mint_artifact_id() -> String {
    let uuid = uuid::Uuid::new_v4();
    format!("art-{}", &uuid.simple().to_string()[..8])
}

pub(super) struct PublishSource {
    pub(super) path: PathBuf,
    sha256: String,
    size_bytes: u64,
}

impl PublishSource {
    pub(super) fn inspect(candidate: &Path, roots: &PublishRoots) -> Result<Self, PublishError> {
        let source = resolve_publishable_path(candidate, roots).map_err(PublishError::Path)?;

        let (sha256, size_bytes) = digest_file(&source)?;
        if size_bytes == 0 {
            return Err(PublishError::Read(format!(
                "{} is empty; there is nothing to publish",
                source.display()
            )));
        }
        // The ceiling is enforced here, before the client is even consulted, so a
        // too-large file never opens a connection.
        if size_bytes > ARTIFACT_MAX_BYTES {
            return Err(PublishError::TooLarge {
                size_bytes,
                path: source.display().to_string(),
            });
        }

        Ok(Self {
            path: source,
            sha256,
            size_bytes,
        })
    }

    pub(super) fn record_local(
        &self,
        store: &SqliteArtifactStore,
        roots: &PublishRoots,
        task_id: &str,
        publisher: Option<&ArtifactSessionPublisher>,
    ) -> Result<(PublishedArtifact, bool), PublishError> {
        let source = &self.path;
        let name = source
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("artifact")
            .to_string();
        let record = NewArtifact {
            id: mint_artifact_id(),
            task_id: task_id.to_owned(),
            name,
            mime: mime_for(source),
            size_bytes: self.size_bytes,
            sha256: self.sha256.clone(),
        };
        let task_dir = is_preview_image(&record.mime)
            .then(|| roots.scoped_task_artifacts_dir())
            .flatten();
        let preview_source = task_dir
            .as_ref()
            .and_then(|dir| source.strip_prefix(dir).ok()?.to_str());
        let commander_preview_source_recorded = preview_source.is_some();
        let artifact = store
            .record_local_with_publication(&record, preview_source, publisher)
            .map_err(|error| PublishError::Store(error.to_string()))?;

        Ok((artifact, commander_preview_source_recorded))
    }
}

pub(super) fn read_verified_text(
    path: &Path,
    artifact: &PublishedArtifact,
    max_bytes: u64,
) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 == artifact.size_bytes
            && hex::encode(Sha256::digest(&bytes)) == artifact.sha256,
        "bytes do not match published artifact"
    );
    Ok(String::from_utf8(bytes)?)
}

pub(super) fn read_local_verified_text(
    base: &Path,
    roots: &PublishRoots,
    artifact: &PublishedArtifact,
    fetched_name: &str,
    max_bytes: u64,
) -> Option<String> {
    for dir in [&roots.task_artifacts_dir, &roots.legacy_task_artifacts_dir] {
        if let Some(dir) = crate::config::canonical_factory_task_artifact_dir(base, dir) {
            for name in [artifact.name.as_str(), fetched_name] {
                if let Ok(path) = dir.join(name).canonicalize()
                    && path.starts_with(&dir)
                    && path.is_file()
                    && let Ok(text) = read_verified_text(&path, artifact, max_bytes)
                {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// Write one file atomically into the task's own artifact directory.
pub fn persist_task_bytes(
    roots: &PublishRoots,
    file_name: &str,
    bytes: &[u8],
) -> anyhow::Result<PathBuf> {
    let task_dir = &roots.task_artifacts_dir;
    std::fs::create_dir_all(task_dir)?;
    let base = roots
        .legacy_task_artifacts_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing artifacts root"))?;
    anyhow::ensure!(
        crate::config::canonical_factory_task_artifact_dir(base, task_dir).is_some(),
        "task artifact directory escapes its configured namespace"
    );
    let destination = task_dir.join(file_name);
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut staging = tempfile::NamedTempFile::new_in(task_dir)?;
    staging.write_all(bytes)?;
    staging.persist(&destination)?;
    Ok(destination)
}
