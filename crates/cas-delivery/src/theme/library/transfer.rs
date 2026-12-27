//! Files stay outside the JSON spec. Cloud expands the submitted IDs to
//! committed metadata, which we verify again against each signed download.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{LibrarySpec, Refusal, ThemeLibrary, image_refused, unavailable, upload_refused};
use crate::artifacts::{
    cloud::{ArtifactDigest, ThemeArtifact, ThemeUpload, ViewFailure},
    slack::safe_url,
};
use crate::theme::{Background, PerScheme, SceneAsset, SchemePair, SolvedTheme, assets, css};

pub(super) const SOURCE_MIME: &str = "text/plain";

fn valid_id(id: &str) -> bool {
    (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryFile {
    pub(super) artifact_id: String,
    #[serde(skip_serializing)]
    pub(super) mime: String,
    #[serde(skip_serializing)]
    pub size_bytes: u64,
    #[serde(skip_serializing, deserialize_with = "digest")]
    pub(super) sha256: String,
    #[serde(skip_serializing)]
    team_id: Option<String>,
    #[serde(skip_serializing)]
    purpose: Option<String>,
}

fn digest<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let value = String::deserialize(input)?;
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(serde::de::Error::custom("invalid theme file SHA-256"));
    }
    Ok(value.to_ascii_lowercase())
}

impl LibraryFile {
    pub(super) fn validate(&self, team: &str, kind: ThemeArtifact, legacy: bool) -> Result<(), Refusal> {
        if !valid_id(&self.artifact_id)
            || self.size_bytes == 0
            || !in_scope(team, kind, legacy, &self.team_id, &self.purpose)
        {
            return Err(image_refused("invalid team or metadata for a theme file"));
        }
        Ok(())
    }

    pub(super) fn background(&self) -> Result<Background, Refusal> {
        if !matches!(self.mime.as_str(), "image/png" | "image/jpeg" | "image/webp")
            || !(1..=css::MAX_IMAGE_BYTES).contains(&self.size_bytes)
        {
            return Err(image_refused("invalid team theme background image metadata"));
        }
        Ok(Background { id: self.id(), media_type: self.mime.clone() })
    }

    fn id(&self) -> String {
        self.sha256[..16].to_owned()
    }

    pub(super) fn asset(&self) -> SceneAsset {
        SceneAsset { id: self.id(), media_type: self.mime.clone(), bytes: self.size_bytes as usize }
    }

    fn matches(&self, file: &ThemeFile) -> bool {
        self.size_bytes == file.bytes.len() as u64 && self.sha256 == file.sha256 && self.mime == file.mime
    }
}

fn in_scope(team: &str, kind: ThemeArtifact, legacy: bool, team_id: &Option<String>, purpose: &Option<String>) -> bool {
    (legacy && team_id.is_none() && purpose.is_none())
        || (team_id.as_deref() == Some(team) && purpose.as_deref() == Some(kind.purpose()))
}

#[derive(Clone)]
pub(in crate::theme) struct ThemeFile {
    pub(in crate::theme) bytes: Vec<u8>,
    pub(super) mime: String,
    pub(super) sha256: String,
}

impl ThemeFile {
    pub(super) fn new(bytes: Vec<u8>, mime: &str) -> Self {
        let sha256 = hex::encode(Sha256::digest(&bytes));
        Self { bytes, mime: mime.to_owned(), sha256 }
    }

    pub(in crate::theme) fn read_image(path: &Path) -> Result<Self, Refusal> {
        if !path.is_absolute() {
            return Err(image_refused("give the background image's absolute path on this machine"));
        }
        let unreadable = |_| image_refused("could not read the background image");
        let metadata = std::fs::metadata(path).map_err(unreadable)?;
        if !metadata.is_file() {
            return Err(image_refused("the background image must be a regular file"));
        }
        if metadata.len() > css::MAX_IMAGE_BYTES {
            return Err(image_refused("the background image exceeds the 16 MiB limit"));
        }
        let bytes = read_bounded(std::fs::File::open(path).map_err(unreadable)?, css::MAX_IMAGE_BYTES, unreadable)?;
        let mime = css::still_image(&bytes)
            .map_err(|why| image_refused(format!("the background image is {why}. Use a still PNG, JPEG or WebP")))?;
        Ok(Self::new(bytes, mime))
    }

    fn kept(dir: &Path, id: &str) -> Result<Self, Refusal> {
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(image_refused("invalid saved background image id"));
        }
        let image = Self::read_image(&dir.join("images").join(id))?;
        if image.background().id != id {
            return Err(image_refused("The saved photo no longer matches this theme."));
        }
        Ok(image)
    }

    pub(in crate::theme) fn check_decodes(&self) -> Result<(), Refusal> {
        image::load_from_memory(&self.bytes)
            .map(|_| ())
            .map_err(|error| image_refused(format!("the background image does not decode: {error}")))
    }

    pub(in crate::theme) fn background(&self) -> Background {
        Background { id: self.sha256[..16].to_owned(), media_type: self.mime.clone() }
    }

    pub(in crate::theme) fn backgrounds(images: &PerScheme<Self>) -> PerScheme<Background> {
        let Ok(backgrounds) = images.try_map(|image| Ok::<_, std::convert::Infallible>(image.background()));
        backgrounds
    }
}

/// Read only the still image whose bytes match the requested content id.
pub fn kept_image(theme_dir: &Path, id: &str) -> Option<(Vec<u8>, &'static str)> {
    let image = ThemeFile::kept(theme_dir, id).ok()?;
    let mime = css::still_image(&image.bytes).ok()?;
    Some((image.bytes, mime))
}

fn read_bounded(reader: impl Read, limit: u64, unreadable: impl FnOnce(std::io::Error) -> Refusal) -> Result<Vec<u8>, Refusal> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() as u64 > limit {
        return Err(image_refused("the theme file exceeds its size limit"));
    }
    Ok(bytes)
}

#[derive(Default)]
pub(in crate::theme) struct ThemeFiles {
    pub(super) images: Option<PerScheme<ThemeFile>>,
    pub(super) source: Option<ThemeFile>,
    pub(super) assets: BTreeMap<String, ThemeFile>,
    pub(super) thumbnails: Option<SchemePair<ThemeFile>>,
}

impl ThemeFiles {
    pub(in crate::theme) fn cached(dir: &Path, theme: &SolvedTheme) -> Result<Self, Refusal> {
        let images = theme
            .background
            .as_ref()
            .map(|images| {
                images.try_map(|background| {
                    let image = ThemeFile::kept(dir, &background.id)?;
                    if image.mime != background.media_type {
                        return Err(image_refused("The saved photo no longer matches this theme."));
                    }
                    Ok(image)
                })
            })
            .transpose()?;
        let mut assets = BTreeMap::new();
        assets::verified(dir, theme, |name, mime, bytes| {
            assets.insert(name.to_owned(), ThemeFile::new(bytes.to_vec(), mime));
        })?;
        Ok(Self { images, assets, source: None, thumbnails: None })
    }

    pub(in crate::theme) fn verify(&self, remote: &LibrarySpec) -> Result<(), Refusal> {
        let images = match (&remote.background_image, &self.images) {
            (Some(expected), Some(actual)) => {
                expected.values().count() == actual.values().count()
                    && expected.values().zip(actual.values()).all(|(a, b)| a.matches(b))
            }
            (None, None) => true,
            _ => false,
        };
        if !images
            || self.assets.len() != remote.scene_assets.len()
            || !self
                .assets
                .iter()
                .all(|(name, file)| remote.scene_assets.get(name).is_some_and(|asset| asset.matches(file)))
        {
            return Err(image_refused("a local file does not match the team's declared size, SHA-256 or type"));
        }
        Ok(())
    }
}

impl ThemeLibrary {
    pub(super) fn upload_file(
        &self,
        kind: ThemeArtifact,
        file: &ThemeFile,
        autosave: bool,
    ) -> Result<LibraryFile, Refusal> {
        let size_bytes = file.bytes.len() as u64;
        let upload = self
            .artifacts
            .begin_theme_artifact(&self.team_id, kind, &file.mime, size_bytes, &file.sha256)
            .map_err(|e| upload_refused(e, "Cloud could not reserve a team theme file", autosave))?;
        let artifact_id = match upload {
            ThemeUpload::Reused(id) if valid_id(&id) => id,
            ThemeUpload::Pending(mut slot) if valid_id(&slot.artifact_id) && safe_url(&slot.upload_url) => {
                // The scene types include meshes and fonts outside the task artifact allowlist.
                // Use the MIME checked from local bytes and enforce any signed type.
                for (key, value) in &slot.required_headers {
                    if (key.eq_ignore_ascii_case("content-type") || key.eq_ignore_ascii_case("x-content-type"))
                        && value != &file.mime
                    {
                        return Err(image_refused("Cloud requested the wrong media type for this file"));
                    }
                }
                if !slot.required_headers.keys().any(|key| key.eq_ignore_ascii_case("content-type")) {
                    slot.required_headers.insert("Content-Type".into(), file.mime.clone());
                }
                self.artifacts
                    .upload(&slot, &file.mime, size_bytes, file.bytes.as_slice())
                    .map_err(|e| upload_refused(e, "could not upload the team theme file", autosave))?;
                let digest = ArtifactDigest { sha256: Some(file.sha256.clone()), size_bytes: Some(size_bytes) };
                self.artifacts
                    .complete(&slot.artifact_id, &digest)
                    .map_err(|e| upload_refused(e, "Cloud could not complete the team theme upload", autosave))?;
                slot.artifact_id
            }
            _ => return Err(unavailable("Cloud returned an invalid team theme upload location or id")),
        };
        Ok(LibraryFile {
            artifact_id,
            size_bytes,
            mime: file.mime.clone(),
            sha256: file.sha256.clone(),
            team_id: Some(self.team_id.clone()),
            purpose: Some(kind.purpose().to_owned()),
        })
    }

    pub(super) fn download(&self, file: &LibraryFile, kind: ThemeArtifact, legacy: bool) -> Result<ThemeFile, Refusal> {
        let view = self
            .artifacts
            .view_url(&file.artifact_id)
            .map_err(|error| match error {
                ViewFailure::NotFound { .. } | ViewFailure::Revoked => image_refused("the team theme file is missing or revoked"),
                _ => unavailable("Cloud could not locate the team theme file"),
            })?;
        // Older single-image servers omitted scope and sometimes size/type
        // on the signed view. The row and the actual bytes must still agree.
        let legacy = legacy && file.team_id.is_none() && view.team_id.is_none();
        if view.artifact_id != file.artifact_id
            || !in_scope(&self.team_id, kind, legacy, &view.team_id, &view.purpose)
            || view.size_bytes.map_or(!legacy, |size| size != file.size_bytes)
            || view.mime.as_ref().map_or(!legacy, |mime| mime != &file.mime)
            || !safe_url(&view.url)
        {
            return Err(image_refused("Cloud returned a file location that does not match the team theme"));
        }
        // Never send the Cloud token to storage, follow a redirect or expose the URL in errors.
        let response = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs(60))
            .build()
            .get(&view.url)
            .call()
            .ok()
            .filter(|response| response.status() == 200)
            .ok_or_else(|| unavailable("could not download the team theme file"))?;
        let bytes = read_bounded(response.into_reader(), file.size_bytes, |_| unavailable("could not read the team theme download"))?;
        let valid = match kind {
            ThemeArtifact::Image => css::still_image(&bytes) == Ok(file.mime.as_str()),
            ThemeArtifact::Asset if file.mime == SOURCE_MIME => std::str::from_utf8(&bytes).is_ok(),
            ThemeArtifact::Asset => assets::valid(&file.mime, &bytes),
        };
        let downloaded = ThemeFile::new(bytes, &file.mime);
        if !valid || !file.matches(&downloaded) {
            return Err(image_refused("the download does not match the team's declared size, SHA-256 or type"));
        }
        Ok(downloaded)
    }
}
