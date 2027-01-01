//! Reply media, resolved only on the owning machine through session media tickets.
//! Legacy image references retain their artifacts-only policy. File cards admit
//! files of a known type beneath project write roots after canonicalization, then
//! open the canonical relative path with O_NOFOLLOW to prevent symlink races.
//! A local page's sibling files pass the same checks. Files stream at any size.
use crate::artifacts::paths::{open_beneath, open_project_file};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cas_store::PublishedArtifact;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Component, Path, PathBuf};

/// Artifact references starting with this name a local image path.
pub(crate) const LOCAL_IMAGE_PREFIX: &str = "local-";
pub(crate) const LOCAL_FILE_PREFIX: &str = "file-";
/// Commander parses a Markdown file whole, in its own origin.
const MARKDOWN_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// The format the leading bytes prove, and the extensions that may name it.
fn sniff(head: &[u8]) -> Option<(&'static str, &'static [&'static str])> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", &["png"]))
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", &["jpg", "jpeg"]))
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(("image/gif", &["gif"]))
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some(("image/webp", &["webp"]))
    } else {
        None
    }
}

/// The type an extension alone names: clips, sound, vector and AVIF images,
/// and what a page loads from beside itself. Every response says `nosniff`, so
/// the browser holds the file to this type. An extension outside the list,
/// such as `.env`, `.pem` or `.log`, has no type and is never served.
fn named_type(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "html" | "htm" => "text/html",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "vtt" => "text/vtt",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        _ => return None,
    })
}

#[cfg(unix)]
fn below_same_directory(written: &Path, project: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if !written.components().all(|part| matches!(part, Component::RootDir | Component::Normal(_))) {
        return None;
    }
    let target = std::fs::metadata(project).ok()?;
    written
        .ancestors()
        .skip(1)
        .find(|ancestor| {
            std::fs::symlink_metadata(ancestor).is_ok_and(|found| (found.dev(), found.ino()) == (target.dev(), target.ino()))
        })
        .and_then(|ancestor| written.strip_prefix(ancestor).ok())
        .map(Path::to_path_buf)
}

#[cfg(not(unix))]
fn below_same_directory(_written: &Path, _project: &Path) -> Option<PathBuf> {
    None
}

/// Resolve a `local-…` image or `file-…` card reference for the project whose `.cas` is `cas_root`.
/// A `file-…` path outside the write roots, or private below them, fails with
/// [`LocalFileRefusal`](crate::artifacts::paths::LocalFileRefusal); every other
/// refusal is the same opaque error.
pub(crate) fn open_local_image(cas_root: &Path, reference: &str) -> anyhow::Result<(PublishedArtifact, File)> {
    if let Some(encoded) = reference.strip_prefix(LOCAL_FILE_PREFIX) {
        anyhow::ensure!(!encoded.is_empty() && encoded.len() <= 4_096, "file unavailable");
        let written = String::from_utf8(URL_SAFE_NO_PAD.decode(encoded)?)?;
        return open_reply_file(cas_root, Path::new(&written), reference, None);
    }
    let encoded = reference.strip_prefix(LOCAL_IMAGE_PREFIX).filter(|value| !value.is_empty() && value.len() <= 4_096);
    let encoded = encoded.ok_or_else(|| anyhow::anyhow!("image unavailable"))?;
    let written = String::from_utf8(URL_SAFE_NO_PAD.decode(encoded)?)?;
    let config = crate::config::Config::load(cas_root)?;
    let configured = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let base = configured.canonicalize()?;
    let project = crate::config::project_factory_artifacts_root(cas_root, &base);
    let written = Path::new(written.trim());
    let relative: PathBuf = if written.is_absolute() {
        written
            .strip_prefix(&project)
            .or_else(|_| written.strip_prefix(crate::config::project_factory_artifacts_root(cas_root, &configured)))
            .map(Path::to_path_buf)
            .ok()
            .or_else(|| below_same_directory(written, &project))
            .ok_or_else(|| anyhow::anyhow!("image unavailable"))?
    } else {
        written.to_path_buf()
    };
    anyhow::ensure!(
        relative.components().count() > 0 && relative.components().all(|part| matches!(part, Component::Normal(_))),
        "image unavailable"
    );
    let mut file = open_beneath(&base, &project.strip_prefix(&base)?.join(&relative))?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file() && metadata.len() > 0, "image unavailable");
    let mut head = [0u8; 12];
    let read = file.read(&mut head)?;
    let (mime, extensions) = sniff(&head[..read]).ok_or_else(|| anyhow::anyhow!("image unavailable"))?;
    let extension = relative.extension().and_then(|value| value.to_str()).map(str::to_ascii_lowercase);
    anyhow::ensure!(extension.is_some_and(|value| extensions.contains(&value.as_str())), "image unavailable");
    file.rewind()?;
    let name = relative.file_name().and_then(|value| value.to_str()).unwrap_or("image").to_owned();
    Ok((
        PublishedArtifact {
            id: reference.to_owned(),
            task_id: String::new(),
            name,
            mime: mime.to_owned(),
            size_bytes: metadata.len(),
            sha256: String::new(),
            cloud_artifact_id: None,
            status: "local".to_owned(),
            cloud_url: None,
            slack_permalink: None,
            created_at: String::new(),
            revocation: None,
        },
        file,
    ))
}

/// A file beside the local page `page` (a `file-…` reference): `path` names it
/// from the page's own directory, its real target is still inside that
/// directory, and it passes every check a file card does.
pub(crate) fn open_page_sibling(cas_root: &Path, page: &str, path: &str) -> anyhow::Result<(PublishedArtifact, File)> {
    let encoded = page.strip_prefix(LOCAL_FILE_PREFIX).ok_or_else(|| anyhow::anyhow!("file unavailable"))?;
    let page = String::from_utf8(URL_SAFE_NO_PAD.decode(encoded)?)?;
    let relative = Path::new(path);
    anyhow::ensure!(relative.components().all(|part| matches!(part, Component::Normal(_))), "file unavailable");
    let directory = Path::new(&page).parent().ok_or_else(|| anyhow::anyhow!("file unavailable"))?;
    open_reply_file(cas_root, &directory.join(relative), path, Some(&directory.canonicalize()?))
}

fn open_reply_file(cas_root: &Path, written: &Path, reference: &str, within: Option<&Path>) -> anyhow::Result<(PublishedArtifact, File)> {
    let (resolved, mut file) = open_project_file(cas_root, written, within)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file() && metadata.len() > 0, "file unavailable");
    // Gate on the real target's extension and bytes, never the symlink's name.
    let extension = resolved.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut head = [0u8; 512];
    let read = file.read(&mut head)?;
    let mime = if let Some((mime, extensions)) = sniff(&head[..read]) {
        anyhow::ensure!(extensions.contains(&extension.as_str()), "file unavailable");
        mime
    } else if extension == "pdf" && head[..read].starts_with(b"%PDF-") {
        "application/pdf"
    } else if matches!(extension.as_str(), "md" | "markdown") {
        file.rewind()?;
        let mut text = String::new();
        (&mut file).take(MARKDOWN_MAX_BYTES + 1).read_to_string(&mut text)?;
        anyhow::ensure!(text.len() as u64 <= MARKDOWN_MAX_BYTES, "file unavailable");
        anyhow::ensure!(!text.chars().any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')), "file unavailable");
        "text/markdown"
    } else {
        // Office documents are ZIP archives; the second form is an empty one.
        anyhow::ensure!(
            !matches!(extension.as_str(), "xlsx" | "docx" | "pptx" | "zip")
                || head[..read].starts_with(b"PK\x03\x04")
                || head[..read].starts_with(b"PK\x05\x06"),
            "file unavailable"
        );
        named_type(&extension).ok_or_else(|| anyhow::anyhow!("file unavailable"))?
    };
    file.rewind()?;
    Ok((PublishedArtifact {
        id: reference.to_owned(), task_id: String::new(),
        name: resolved.file_name().and_then(|name| name.to_str()).unwrap_or("File").to_owned(),
        mime: mime.to_owned(), size_bytes: metadata.len(), sha256: String::new(),
        cloud_artifact_id: None, status: "local".to_owned(), cloud_url: None,
        slack_permalink: None, created_at: String::new(), revocation: None,
    }, file))
}

pub(super) fn read_published_image(
    cas_root: &Path,
    record: &PublishedArtifact,
    relative: &Path,
) -> Option<Vec<u8>> {
    if !relative.is_relative() || relative.file_name()? != record.name.as_str() {
        return None;
    }
    let config = crate::config::Config::load(cas_root).ok()?;
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref())
        .canonicalize().ok()?;
    let roots = crate::artifacts::paths::PublishRoots::new(cas_root, &base, &record.task_id);
    let task_dir = roots.scoped_task_artifacts_dir()?;
    let file = open_beneath(&base, &task_dir.strip_prefix(&base).ok()?.join(relative)).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() != record.size_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(record.size_bytes + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == record.size_bytes
        && sniff(&bytes).is_some_and(|(mime, _)| mime == record.mime)
        && format!("{:x}", Sha256::digest(&bytes)) == record.sha256)
        .then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_real_images_inside_the_project_artifacts_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project/.cas");
        std::fs::create_dir_all(&root).unwrap();
        let artifacts = temp.path().join("artifacts");
        std::fs::write(root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts.to_str().unwrap())).unwrap();
        std::fs::create_dir_all(&artifacts).unwrap();
        let project = crate::config::project_factory_artifacts_root(&root, &artifacts.canonicalize().unwrap());
        let png = b"\x89PNG\r\n\x1a\n0000";
        std::fs::create_dir_all(project.join("cas-1/after")).unwrap();
        std::fs::write(project.join("cas-1/after/shot.png"), png).unwrap();
        std::fs::write(project.join("cas-1/page.png"), b"<svg onload=alert(1)>").unwrap();
        std::fs::write(project.join("cas-1/notes.txt"), png).unwrap();
        let outside = temp.path().join("secret.png");
        std::fs::write(&outside, png).unwrap();
        std::os::unix::fs::symlink(&outside, project.join("cas-1/link.png")).unwrap();
        std::fs::create_dir_all(artifacts.join("other-project")).unwrap();
        std::fs::write(artifacts.join("other-project/shot.png"), png).unwrap();
        let reference = |path: &str| format!("{LOCAL_IMAGE_PREFIX}{}", URL_SAFE_NO_PAD.encode(path));
        let absolute = project.join("cas-1/after/shot.png");
        for served in ["cas-1/after/shot.png", absolute.to_str().unwrap()] {
            let (record, _) = open_local_image(&root, &reference(served)).unwrap();
            assert_eq!((record.mime.as_str(), record.name.as_str(), record.size_bytes), ("image/png", "shot.png", png.len() as u64));
        }
        for refused in [
            "cas-1/../../other-project/shot.png",
            "../other-project/shot.png",
            outside.to_str().unwrap(),
            "/etc/passwd",
            "cas-1/link.png",
            "cas-1/page.png",
            "cas-1/notes.txt",
            "cas-1/missing.png",
            "cas-1",
        ] {
            assert!(open_local_image(&root, &reference(refused)).is_err(), "{refused} must be refused");
        }
        assert!(open_local_image(&root, "local-%2e%2e").is_err());
        assert!(open_local_image(&root, "art-shot").is_err());
    }

    #[test]
    fn file_cards_gate_real_targets_by_write_root_type_and_registered_checkout() {
        // A host write grant can cover the worker's entire temporary directory.
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        // Keep the configured Downloads grant distinct from ~/Downloads.
        let base = env.home().join("fixture");
        let project = base.join("project");
        let root = project.join(".cas");
        let downloads = base.join("Downloads");
        let artifacts = base.join(".cas/artifacts");
        for dir in [&root, &downloads, &artifacts] { std::fs::create_dir_all(dir).unwrap(); }
        std::fs::write(root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\nwrite_roots = [{:?}]\n", artifacts, downloads)).unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").arg("-C").arg(&project)
                .args(["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.test"])
                .args(args).env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_COMMON_DIR").env_remove("GIT_INDEX_FILE").output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        };
        git(&["init"]);
        git(&["commit", "--allow-empty", "-m", "fixture"]);
        let checkout = project.join(".cas/worktrees/worker");
        git(&["worktree", "add", "--detach", checkout.to_str().unwrap(), "HEAD"]);
        let project_artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts);
        std::fs::create_dir_all(&project_artifacts).unwrap();
        let png = b"\x89PNG\r\n\x1a\n0000";
        let allowed: Vec<(PathBuf, &[u8], &str)> = vec![
            (checkout.join("shot.png"), png, "image/png"),
            (downloads.join("report.pdf"), b"%PDF-1.7\n", "application/pdf"),
            (project.join("report.html"), b"<h1>Report</h1><script>bad()</script>", "text/html"),
            (project_artifacts.join("notes.md"), b"# Report", "text/markdown"),
            (checkout.join("walk.mp4"), b"\0\0\0\x18ftypmp42", "video/mp4"),
            (checkout.join("walk.webm"), b"\x1a\x45\xdf\xa3", "video/webm"),
            (checkout.join("voice.mp3"), b"ID3\x04", "audio/mpeg"),
            (checkout.join("voice.wav"), b"RIFF\0\0\0\0WAVE", "audio/wav"),
            (checkout.join("voice.m4a"), b"\0\0\0\x18ftypM4A ", "audio/mp4"),
            (checkout.join("voice.ogg"), b"OggS", "audio/ogg"),
            (checkout.join("voice.opus"), b"OggS", "audio/ogg"),
            (checkout.join("diagram.svg"), b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", "image/svg+xml"),
            (checkout.join("shot.avif"), b"\0\0\0\x1cftypavif", "image/avif"),
            (checkout.join("list.xlsx"), b"PK\x03\x04", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            (checkout.join("brief.docx"), b"PK\x03\x04", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            (checkout.join("deck.pptx"), b"PK\x03\x04", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
            (checkout.join("bundle.zip"), b"PK\x05\x06", "application/zip"),
            (checkout.join("rows.csv"), b"a,b\n", "text/csv"),
            (checkout.join("readme.txt"), b"Read me", "text/plain"),
            (checkout.join("data.json"), b"{}", "application/json"),
        ];
        let reference = |path: &Path| format!("{LOCAL_FILE_PREFIX}{}", URL_SAFE_NO_PAD.encode(path.to_str().unwrap()));
        for (path, bytes, mime) in &allowed {
            std::fs::write(path, bytes).unwrap();
            let (record, _) = open_local_image(&root, &reference(path)).unwrap();
            assert_eq!(record.mime, *mime, "{}", path.display());
        }
        let outside = base.join("outside.png");
        std::fs::write(&outside, png).unwrap();
        let private = root.join("transcript.md");
        std::fs::write(&private, "private session").unwrap();
        let mut refused = vec![outside.clone(), private, checkout.join("missing.png")];
        // Broad write roots must not expose sibling stores or Git metadata;
        // artifacts admit only this project's slice, even under a .cas base.
        for path in [
            downloads.join("sibling/.cas/knowledge/current-state.md"),
            downloads.join("sibling/.git/config.md"),
            downloads.join("sibling/.CAS/knowledge/current-state.md"),
            downloads.join("sibling/.Git/config.md"),
            checkout.join(".cas/private.md"),
            checkout.join("nested/.git/private.md"),
            project_artifacts.join(".cas/private.md"),
            project_artifacts.join(".git/private.md"),
            artifacts.join("other-project/notes.md"),
            artifacts.join("notes.md"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "# Private").unwrap();
            refused.push(path);
        }
        for name in [".env", "key.pem", "session.log", "fake.pdf"] {
            let path = checkout.join(name);
            std::fs::write(&path, png).unwrap();
            refused.push(path);
        }
        let renamed = checkout.join("renamed.xlsx");
        std::fs::write(&renamed, "not a workbook").unwrap();
        refused.push(renamed);
        #[cfg(unix)]
        {
            let escape = checkout.join("escape.png");
            std::os::unix::fs::symlink(&outside, &escape).unwrap();
            refused.push(escape);
            let private_alias = checkout.join("private-alias.md");
            std::os::unix::fs::symlink(downloads.join("sibling/.cas/knowledge/current-state.md"), &private_alias).unwrap();
            refused.push(private_alias);
            let foreign_alias = checkout.join("foreign-artifacts.md");
            std::os::unix::fs::symlink(artifacts.join("other-project/notes.md"), &foreign_alias).unwrap();
            refused.push(foreign_alias);
            let disguised = checkout.join("disguised.md");
            std::os::unix::fs::symlink(checkout.join(".env"), &disguised).unwrap();
            refused.push(disguised);
        }
        for path in refused {
            assert!(open_local_image(&root, &reference(&path)).is_err(), "{} must be refused", path.display());
        }

        // The reason names the rule and never tells whether the file exists.
        use crate::artifacts::paths::LocalFileRefusal::{OutsideWriteRoots, PrivatePath};
        let dangling = checkout.join("dangling.png");
        std::os::unix::fs::symlink(base.join("absent.png"), &dangling).unwrap();
        for (path, reason) in [
            (outside, Some(OutsideWriteRoots)),
            (base.join("absent/absent.png"), Some(OutsideWriteRoots)),
            (checkout.join("escape.png"), Some(OutsideWriteRoots)),
            (dangling, Some(OutsideWriteRoots)),
            (artifacts.join("other-project/absent.md"), Some(OutsideWriteRoots)),
            (checkout.join(".cas/private.md"), Some(PrivatePath)),
            (checkout.join(".cas/absent.md"), Some(PrivatePath)),
            (downloads.join("sessions/absent.json"), Some(PrivatePath)),
            (checkout.join("absent/absent.png"), None),
            (checkout.join(".env"), None),
        ] {
            let error = open_local_image(&root, &reference(&path)).unwrap_err();
            assert_eq!(error.downcast_ref().copied(), reason, "{}", path.display());
        }
    }

    #[test]
    fn file_artifact_namespace_overrides_user_and_project_write_grants() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().canonicalize().unwrap();
        let root = home.join("project/.cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.join(".cas")).unwrap();
        let reference = |path: &Path| format!("{LOCAL_FILE_PREFIX}{}", URL_SAFE_NO_PAD.encode(path.to_str().unwrap()));
        for configured in ["~/.cas/artifacts", "~"] {
            let base = crate::config::resolved_factory_artifacts_root(Some(configured));
            std::fs::create_dir_all(&base).unwrap();
            let own = crate::config::project_factory_artifacts_root(&root, &base);
            let collision = base.join(format!("{}-other", own.file_name().unwrap().to_str().unwrap()));
            let foreign = base.join("other-project");
            let knowledge = home.join("sibling/.cas/knowledge");
            for dir in [&own, &collision, &foreign, &knowledge] {
                std::fs::create_dir_all(dir).unwrap();
                std::fs::write(dir.join("notes.md"), "# Private report").unwrap();
            }
            // Use the real user-config reader, not a fake merged-root list.
            // The explicit foreign roots also prove a more-specific matched
            // root cannot override the artifacts boundary (including '~').
            std::fs::write(home.join(".cas/config.toml"), format!(
                "[factory]\nwrite_roots = [{:?}, {:?}, {:?}, {:?}]\n", base, foreign, collision, knowledge
            )).unwrap();
            std::fs::write(root.join("config.toml"), format!(
                "[factory]\nartifacts_root = {configured:?}\nwrite_roots = [{base:?}]\n"
            )).unwrap();
            let user_roots = crate::config::operator_policy::user_write_roots();
            let effective = crate::config::operator_policy::effective_write_roots(&[], &user_roots, &root);
            if configured != "~" { assert!(effective.contains(&base.canonicalize().unwrap())); }
            assert!(effective.contains(&foreign.canonicalize().unwrap()));
            assert!(effective.contains(&collision.canonicalize().unwrap()));
            assert!(effective.contains(&knowledge.canonicalize().unwrap()));
            assert_eq!(open_local_image(&root, &reference(&own.join("notes.md"))).unwrap().0.mime, "text/markdown");
            for refused in [foreign.join("notes.md"), collision.join("notes.md")] {
                assert!(open_local_image(&root, &reference(&refused)).is_err(), "{} under {configured} must be refused", refused.display());
            }
            #[cfg(unix)]
            {
                std::fs::remove_dir_all(&own).unwrap();
                std::os::unix::fs::symlink(&knowledge, &own).unwrap();
                assert!(open_local_image(&root, &reference(&own.join("notes.md"))).is_err(), "an aliased artifacts slice must not borrow another grant");
                std::fs::remove_file(&own).unwrap();
            }
        }
    }

    fn aliased_project() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project/.cas");
        std::fs::create_dir_all(&root).unwrap();
        let artifacts = temp.path().join("artifacts");
        std::fs::write(root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts.to_str().unwrap())).unwrap();
        std::fs::create_dir_all(&artifacts).unwrap();
        let project = crate::config::project_factory_artifacts_root(&root, &artifacts.canonicalize().unwrap());
        std::fs::create_dir_all(project.join("cas-1")).unwrap();
        std::fs::write(project.join("cas-1/shot.png"), b"\x89PNG\r\n\x1a\n0000").unwrap();
        std::fs::create_dir_all(artifacts.join("other-project")).unwrap();
        std::fs::write(artifacts.join("other-project/shot.png"), b"\x89PNG\r\n\x1a\n0000").unwrap();
        (temp, root, artifacts, project)
    }

    #[test]
    fn serves_an_image_named_through_another_path_to_the_artifacts_directory() {
        let (temp, root, artifacts, project) = aliased_project();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&artifacts, &alias).unwrap();
        let aliased = alias.join(project.file_name().unwrap()).join("cas-1/shot.png");
        let reference = format!("{LOCAL_IMAGE_PREFIX}{}", URL_SAFE_NO_PAD.encode(aliased.to_str().unwrap()));
        let (record, _) = open_local_image(&root, &reference).unwrap();
        assert_eq!((record.mime.as_str(), record.name.as_str()), ("image/png", "shot.png"));
    }

    #[test]
    fn refuses_a_path_that_only_looks_like_the_artifacts_directory() {
        let (temp, root, artifacts, project) = aliased_project();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&artifacts, &alias).unwrap();
        let direct = temp.path().join("direct");
        std::os::unix::fs::symlink(&project, &direct).unwrap();
        let key = project.file_name().unwrap().to_str().unwrap();
        for refused in [
            alias.join("other-project/shot.png").display().to_string(),
            direct.join("cas-1/shot.png").display().to_string(),
            format!("{}/../artifacts/{key}/cas-1/shot.png", alias.display()),
            temp.path().join("project/shot.png").display().to_string(),
        ] {
            let reference = format!("{LOCAL_IMAGE_PREFIX}{}", URL_SAFE_NO_PAD.encode(&refused));
            assert!(open_local_image(&root, &reference).is_err(), "{refused} must be refused");
        }
    }
}
