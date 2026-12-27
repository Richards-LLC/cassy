//! Local drafts hold verified bytes. Library entries hold only references.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::transfer::{LibraryFile, SOURCE_MIME, ThemeFile, ThemeFiles};
use super::{MAX_LIBRARY_SCENE_BYTES, MAX_LIBRARY_SPEC_BYTES, ThemeLibrary, image_refused, thumbnail, unavailable};
use crate::artifacts::cloud::ThemeArtifact;
use crate::theme::{PerScheme, Refusal, RefusalCode, SchemePair, Solved, ThemeSpec, assets, solver};

pub struct LibraryDraft {
    pub spec: ThemeSpec,
    pub(in crate::theme) files: ThemeFiles,
}

impl From<ThemeSpec> for LibraryDraft {
    fn from(spec: ThemeSpec) -> Self {
        Self { spec, files: ThemeFiles::default() }
    }
}

impl LibraryDraft {
    pub(in crate::theme) fn prepare(&mut self, name: Option<&str>) -> Result<(), Refusal> {
        self.spec.name = super::library_name(name.unwrap_or(&self.spec.name))?.to_owned();
        let paths = self.spec.background_image.take();
        let send_source = require_scene_size(&self.spec)?;
        if let Some(paths) = paths {
            self.files.images = Some(paths.try_map(|path| ThemeFile::read_image(Path::new(path)))?);
        }
        for image in self.files.images.iter().flat_map(PerScheme::values) {
            image.check_decodes()?;
        }
        solver::solve_with_background(&self.spec, self.files.images.as_ref().map(ThemeFile::backgrounds))?;
        if send_source {
            self.separate_source();
        }
        Ok(())
    }

    fn separate_source(&mut self) {
        self.files.source = self.spec.scene.take().map(|text| ThemeFile::new(text.into_bytes(), SOURCE_MIME));
    }

    pub(in crate::theme) fn stage_as(&mut self, name: &str) -> Result<(), Refusal> {
        if self.spec.name == name {
            return Ok(());
        }
        name.clone_into(&mut self.spec.name);
        if require_scene_size(&self.spec)? {
            self.separate_source();
        }
        Ok(())
    }

    fn rich(&self) -> bool {
        self.files.source.is_some()
            || !self.files.assets.is_empty()
            || matches!(self.files.images, Some(PerScheme::Each(_)))
    }

    /// Adds the gallery pictures this machine photographed for the preview in `folder`.
    pub(in crate::theme) fn with_preview(mut self, folder: &Path) -> Self {
        self.files.thumbnails = thumbnail::from_preview(folder);
        self
    }

    pub(super) fn upload(&self, library: &ThemeLibrary, autosave: bool) -> Result<LibrarySpec, Refusal> {
        // Older servers silently discard additional top-level fields on PUT.
        let mut pictures = self.files.thumbnails.as_ref();
        if self.rich() || pictures.is_some() {
            match library.capabilities(autosave) {
                Ok(supports) => {
                    if self.rich() && supports["scene_assets"] != true {
                        return Err(unavailable("This Cloud library does not yet support scene files or paired backgrounds."));
                    }
                    pictures = pictures.filter(|_| supports["theme_thumbnails"] == true);
                }
                Err(error) if self.rich() => return Err(error),
                Err(_) => pictures = None,
            }
        }

        // An image may be both plates, or several scene names may alias one
        // texture. Never reuse a different purpose's artifact for the same bytes.
        let mut sent = BTreeMap::new();
        let mut upload = |kind: ThemeArtifact, file: &ThemeFile| -> Result<LibraryFile, Refusal> {
            let key = (kind.purpose(), file.sha256.clone(), file.mime.clone());
            if let Some(previous) = sent.get(&key) {
                return Ok(LibraryFile::clone(previous));
            }
            let uploaded = library.upload_file(kind, file, autosave)?;
            sent.insert(key, uploaded.clone());
            Ok(uploaded)
        };
        let background_image = self
            .files
            .images
            .as_ref()
            .map(|images| images.try_map(|image| upload(ThemeArtifact::Image, image)))
            .transpose()?;
        let scene_source = self.files.source.as_ref().map(|file| upload(ThemeArtifact::Asset, file)).transpose()?;
        let mut scene_assets = BTreeMap::new();
        for (name, file) in &self.files.assets {
            scene_assets.insert(name.clone(), upload(ThemeArtifact::Asset, file)?);
        }
        // A picture that does not upload is left out: the theme still saves.
        let thumbnails = pictures.and_then(|pair| {
            Some(SchemePair {
                light: upload(ThemeArtifact::Image, &pair.light).ok()?,
                dark: upload(ThemeArtifact::Image, &pair.dark).ok()?,
            })
        });
        let manifest = LibrarySpec { spec: self.spec.clone(), background_image, scene_assets, scene_source, thumbnails };
        manifest.validate(&library.team_id)?;
        Ok(manifest)
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct LibrarySpec {
    pub spec: ThemeSpec,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_image: Option<PerScheme<LibraryFile>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scene_assets: BTreeMap<String, LibraryFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_source: Option<LibraryFile>,
    /// Gallery pictures of the desktop page. Optional decoration: an entry
    /// without them, or with ones this machine cannot read, is still whole.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "thumbnail::lenient")]
    pub thumbnails: Option<SchemePair<LibraryFile>>,
}

impl LibrarySpec {
    /// What a save must see confirmed: the look and its files, not its pictures.
    pub(super) fn normalized(mut self) -> Self {
        super::normalize_settings(&mut self.spec.surface, &mut self.spec.parts);
        self.thumbnails = None;
        self
    }

    pub(super) fn rich(&self) -> bool {
        self.scene_source.is_some()
            || !self.scene_assets.is_empty()
            || matches!(self.background_image, Some(PerScheme::Each(_)))
    }

    /// Check the entire manifest, including the sum across aliases, before
    /// requesting even the first storage URL.
    fn validate(&self, team: &str) -> Result<(), Refusal> {
        assets::check_names(&self.scene_assets)?;
        let mut ids = BTreeMap::new();
        let mut check = |file: &LibraryFile, kind| {
            file.validate(team, kind, !self.rich())?;
            if ids.insert(file.artifact_id.clone(), file.clone()).is_some_and(|prev| prev != *file) {
                return Err(image_refused("conflicting metadata for a team theme file"));
            }
            Ok(())
        };
        if let Some(images) = &self.background_image {
            for image in images.values() {
                check(image, ThemeArtifact::Image)?;
                image.background()?;
            }
        }
        if let Some(source) = &self.scene_source {
            check(source, ThemeArtifact::Asset)?;
            if self.spec.scene.is_some()
                || source.mime != SOURCE_MIME
                || source.size_bytes > MAX_LIBRARY_SCENE_BYTES as u64
            {
                return Err(image_refused("invalid or duplicate team scene source"));
            }
        } else if self.spec.scene.as_ref().is_none_or(|s| s.trim().is_empty()) && !self.scene_assets.is_empty() {
            return Err(image_refused("team scene assets require a scene"));
        }
        let mut remaining = assets::MAX_BYTES as u64;
        for file in self.scene_assets.values() {
            check(file, ThemeArtifact::Asset)?;
            if !assets::allowed_type(&file.mime) || file.size_bytes > remaining {
                return Err(image_refused("invalid team scene asset type or size"));
            }
            remaining -= file.size_bytes;
        }
        Ok(())
    }

    pub(super) fn resolve(&mut self, library: &ThemeLibrary) -> Result<(), Refusal> {
        require_wire_size(&self.spec)?;
        self.validate(&library.team_id)?;
        if let Some(source) = self.scene_source.take() {
            let file = library.download(&source, ThemeArtifact::Asset, false)?;
            self.spec.scene = Some(String::from_utf8(file.bytes).map_err(|_| image_refused("invalid UTF-8 scene"))?);
        }
        Ok(())
    }

    pub(in crate::theme) fn solve(&self) -> Result<Solved, Refusal> {
        require_scene_size(&self.spec)?;
        if self.scene_source.is_some() {
            return Err(image_refused("download the team scene source before previewing it"));
        }
        let background =
            self.background_image.as_ref().map(|images| images.try_map(LibraryFile::background)).transpose()?;
        let mut solved = solver::solve_with_background(&self.spec, background)?;
        solved.theme.scene_assets = self.scene_assets.iter().map(|(name, file)| (name.clone(), file.asset())).collect();
        Ok(solved)
    }

    pub(in crate::theme) fn download(
        &self,
        library: &ThemeLibrary,
    ) -> Result<(Option<PerScheme<ThemeFile>>, assets::Bundle), Refusal> {
        self.validate(&library.team_id)?;
        let mut received = BTreeMap::new();
        let mut fetch = |file: &LibraryFile, kind| -> Result<ThemeFile, Refusal> {
            if let Some(previous) = received.get(&file.artifact_id) {
                return Ok(ThemeFile::clone(previous));
            }
            let downloaded = library.download(file, kind, !self.rich())?;
            received.insert(file.artifact_id.clone(), downloaded.clone());
            Ok(downloaded)
        };
        let images = self
            .background_image
            .as_ref()
            .map(|images| images.try_map(|image| fetch(image, ThemeArtifact::Image)))
            .transpose()?;
        let mut assets = assets::Bundle::new();
        for (name, file) in &self.scene_assets {
            let downloaded = fetch(file, ThemeArtifact::Asset)?;
            assets.insert(name.clone(), (file.asset(), downloaded.bytes));
        }
        Ok((images, assets))
    }
}

fn json_size(spec: &ThemeSpec) -> Result<usize, Refusal> {
    serde_json::to_vec(spec).map(|json| json.len()).map_err(|_| unavailable("could not encode theme spec"))
}

fn too_large(bytes: usize, cap: usize, what: &str) -> Refusal {
    Refusal::new(
        RefusalCode::LibrarySpecTooLarge,
        format!("{what} is {bytes} bytes. The team library cap is {cap} bytes."),
    )
}

/// A received entry or a PATCH cannot change how the HTML is stored.
pub(super) fn require_wire_size(spec: &ThemeSpec) -> Result<(), Refusal> {
    if require_scene_size(spec)? {
        return Err(too_large(json_size(spec)?, MAX_LIBRARY_SPEC_BYTES, "theme spec"));
    }
    Ok(())
}

/// True means the bounded HTML must travel separately so JSON escaping
/// and the rest of the spec cannot consume its source budget.
fn require_scene_size(spec: &ThemeSpec) -> Result<bool, Refusal> {
    assets::require_resolved(spec)?;
    if spec.background_image.is_some() {
        return Err(image_refused("the team theme contains a local background image path"));
    }
    if let Some(scene) = &spec.scene
        && scene.len() > MAX_LIBRARY_SCENE_BYTES
    {
        return Err(too_large(scene.len(), MAX_LIBRARY_SCENE_BYTES, "scene payload"));
    }
    if json_size(spec)? <= MAX_LIBRARY_SPEC_BYTES {
        return Ok(false);
    }
    let mut metadata = spec.clone();
    metadata.scene = None;
    let bytes = json_size(&metadata)?;
    if bytes > MAX_LIBRARY_SPEC_BYTES {
        return Err(too_large(bytes, MAX_LIBRARY_SPEC_BYTES, "theme spec"));
    }
    Ok(true)
}
