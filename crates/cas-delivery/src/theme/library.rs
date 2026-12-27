//! Team-scoped Commander theme library in Cassy Cloud.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use crate::artifacts::{
        cloud::{ArtifactDigest, ArtifactUploadClient, UploadFailure, UploadStep},
    slack::safe_url,
};
use cas_cloud::{CloudConfig, auth::CloudRequestExt, mutation_request};

use super::{Background, PerScheme, Refusal, RefusalCode, Solved, ThemeSpec, css, solver};
use super::store::autosave::is_staging_name;

const TIMEOUT: Duration = Duration::from_secs(10);
const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
// Twice the largest of the first scene, an SVG woodland and a raster-backed
// canvas pond, rounded up to 16 KiB. Inline assets count as part of the HTML.
pub const MAX_LIBRARY_SCENE_BYTES: usize = 32 * 1024;
pub const MAX_LIBRARY_SPEC_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Serialize)]
pub struct LibraryTheme {
    pub id: String,
    pub name: String,
    pub description: String,
    author: LibraryAuthor,
    machine: Option<String>,
    created_at: String,
    updated_at: String,
}

impl LibraryTheme {
    #[cfg(any(test, feature = "test-support"))]
    pub fn machine(&self) -> Option<&str> {
        self.machine.as_deref()
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct LibraryAuthor {
    user_id: String,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LibraryThemeSpec {
    #[serde(flatten)]
    pub metadata: LibraryTheme,
    #[serde(flatten)]
    pub content: LibrarySpec,
}

#[derive(Deserialize)]
pub(super) struct SaveCandidate {
    #[serde(flatten)]
    pub metadata: LibraryTheme,
    #[serde(flatten)]
    pub content: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub struct LibrarySpec {
    pub spec: ThemeSpec,
    pub background_image: Option<LibraryImage>,
}

impl LibrarySpec {
    pub(super) fn solve(&self) -> Result<Solved, Refusal> {
        let background = self
            .background_image
            .as_ref()
            .map(|image| image.background().map(PerScheme::Both))
            .transpose()?;
        solver::solve_with_background(&self.spec, background)
    }
}

#[derive(Debug, Deserialize)]
pub struct LibraryImage {
    artifact_id: String,
    mime: String,
    pub size_bytes: u64,
    sha256: String,
}

impl LibraryImage {
    fn background(&self) -> Result<Background, Refusal> {
        if !matches!(
            self.mime.as_str(),
            "image/png" | "image/jpeg" | "image/webp"
        ) || !(1..=css::MAX_IMAGE_BYTES).contains(&self.size_bytes)
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(image_refused(
                "invalid team theme background image metadata",
            ));
        }
        Ok(Background {
            id: self.sha256[..16].to_ascii_lowercase(),
            media_type: self.mime.clone(),
        })
    }

    pub(super) fn verify(&self, image: &ThemeImage) -> Result<(), Refusal> {
        if image.size_bytes() != self.size_bytes
            || !image.sha256.eq_ignore_ascii_case(&self.sha256)
            || image.mime != self.mime
        {
            return Err(image_refused(
                "the background image does not match the team's declared size, SHA-256 or type",
            ));
        }
        Ok(())
    }
}

pub(super) struct ThemeImage {
    pub(super) bytes: Vec<u8>,
    mime: &'static str,
    sha256: String,
}

impl ThemeImage {
    pub(super) fn read(path: &Path) -> Result<Self, Refusal> {
        if !path.is_absolute() {
            return Err(image_refused(
                "give the background image's absolute path on this machine",
            ));
        }
        let unreadable = |_| image_refused("could not read the background image");
        let metadata = std::fs::metadata(path).map_err(unreadable)?;
        if !metadata.is_file() {
            return Err(image_refused("the background image must be a regular file"));
        }
        if metadata.len() > css::MAX_IMAGE_BYTES {
            return Err(image_refused(
                "the background image exceeds the 16 MiB limit",
            ));
        }
        Self::read_bounded(
            std::fs::File::open(path).map_err(unreadable)?,
            css::MAX_IMAGE_BYTES,
        )
    }

    fn read_bounded(reader: impl Read, limit: u64) -> Result<Self, Refusal> {
        let mut bytes = Vec::new();
        reader
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| image_refused("could not read the background image bytes"))?;
        if bytes.len() as u64 > limit {
            return Err(image_refused("the background image exceeds its size limit"));
        }
        let mime = css::still_image(&bytes).map_err(|why| {
            image_refused(format!(
                "the background image is {why}; use a still PNG, JPEG or WebP"
            ))
        })?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        Ok(Self {
            bytes,
            mime,
            sha256,
        })
    }

    /// Whether a browser could show it: the signature `read` checks says
    /// nothing of the pixels, and CSS falls back without a word.
    pub(super) fn check_decodes(&self) -> Result<(), Refusal> {
        image::load_from_memory(&self.bytes)
            .map(|_| ())
            .map_err(|error| image_refused(format!("the background image does not decode: {error}")))
    }

    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub(super) fn background(&self) -> Background {
        Background {
            id: self.sha256[..16].to_owned(),
            media_type: self.mime.to_owned(),
        }
    }

    pub(super) fn backgrounds(images: &PerScheme<Self>) -> PerScheme<Background> {
        let Ok(backgrounds) = images.try_map(|image| Ok::<_, std::convert::Infallible>(image.background()));
        backgrounds
    }
}

/// The image kept under `images/<id>` of the hub's theme folder and its media
/// type, or `None` if it is missing or no longer the bytes `id` names.
pub fn kept_image(theme_dir: &Path, id: &str) -> Option<(Vec<u8>, &'static str)> {
    if id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let image = ThemeImage::read(&theme_dir.join("images").join(id)).ok()?;
    (image.background().id == id).then_some((image.bytes, image.mime))
}

#[derive(Deserialize)]
struct ThemeResponse<T> {
    theme: T,
}

#[derive(Deserialize)]
struct ListResponse {
    themes: Vec<LibraryTheme>,
}

pub struct ThemeLibrary {
    url: Url,
    token: String,
    team_id: String,
    artifacts: ArtifactUploadClient,
}

impl ThemeLibrary {
    pub fn for_project(cas_root: &Path) -> Result<Self, Refusal> {
        let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)
            .map_err(|error| unavailable(format!("could not read Cloud configuration: {error}")))?;
        let team = config.active_team_id();
        Self::from_config(config, team)
    }

    pub fn for_user() -> Result<Self, Refusal> {
        let config = CloudConfig::load_user()
            .map_err(|error| unavailable(format!("could not read Cloud configuration: {error}")))?;
        let team = user_team(&config);
        Self::from_config(config, team)
    }

    pub(super) fn for_shows(cas_root: Option<&Path>) -> Result<Self, Refusal> {
        let mut library = match cas_root {
            Some(root) => Self::for_project(root),
            None => Self::for_user(),
        }?;
        library.url.path_segments_mut().expect("team library URL has path segments")
            .pop().push("shows");
        Ok(library)
    }

    pub(super) fn from_config(config: CloudConfig, team: Option<String>) -> Result<Self, Refusal> {
        let token = config
            .token
            .filter(|token| !token.is_empty())
            .ok_or_else(|| unavailable("run `cas login` to use the team theme library"))?;
        let team = team.ok_or_else(|| {
            unavailable("choose a Cloud team to use its theme library")
        })?;
        Self::new(&config.endpoint, token, &team)
    }

    pub fn new(endpoint: &str, token: String, team: &str) -> Result<Self, Refusal> {
        Ok(Self {
            url: Self::library_url(endpoint, team)?,
            artifacts: ArtifactUploadClient::new(endpoint, &token),
            token,
            team_id: team.to_owned(),
        })
    }

    fn library_url(endpoint: &str, team: &str) -> Result<Url, Refusal> {
        let mut url = Url::parse(endpoint).map_err(|_| unavailable("invalid Cloud endpoint"))?;
        url.path_segments_mut()
            .map_err(|_| unavailable("invalid Cloud endpoint"))?
            .pop_if_empty()
            .extend(["api", "teams", team, "themes"]);
        Ok(url)
    }

    pub(super) fn matches_destination(&self, endpoint: &str, team: &str) -> bool {
        Self::library_url(endpoint, team).is_ok_and(|url| url == self.url)
    }

    pub(super) fn collection_url(&self) -> &Url {
        &self.url
    }

    pub(super) fn entry_url(&self, name: &str) -> Url {
        let mut url = self.url.clone();
        url.path_segments_mut()
            .expect("team library URL has path segments")
            .push(name);
        url
    }

    pub fn save(
        &self,
        mut spec: ThemeSpec,
        name: Option<&str>,
        description: Option<&str>,
        machine: &str,
    ) -> Result<LibraryTheme, Refusal> {
        spec.name = library_name(name.unwrap_or(&spec.name))?.to_owned();
        let (spec, image) = portable_spec(spec)?;
        self.put_spec(&spec.name, &spec, image.as_ref(), description, machine, false)
    }

    pub(super) fn put_spec(
        &self,
        name: &str,
        spec: &ThemeSpec,
        image: Option<&ThemeImage>,
        description: Option<&str>,
        machine: &str,
        autosave: bool,
    ) -> Result<LibraryTheme, Refusal> {
        let url = self.entry_url(name);
        let mut body = json!({"spec": spec, "description": description.unwrap_or_default(), "machine": machine});
        if let Some(image) = image {
            let artifact_id = self.upload_image(image, autosave)?;
            body["background_image"] = json!({"artifact_id": artifact_id});
        }
        let result = self.request("PUT", &url).cloud_send_json(body);
        let response: ThemeResponse<LibraryTheme> = if autosave { decode_autosave(result) } else { decode(result) }?;
        Ok(response.theme)
    }

    pub fn list(&self) -> Result<Vec<LibraryTheme>, Refusal> {
        self.list_entries(false)
    }

    pub(super) fn list_for_save(&self) -> Result<Vec<LibraryTheme>, Refusal> {
        self.list_entries(true)
    }

    fn list_entries(&self, autosave: bool) -> Result<Vec<LibraryTheme>, Refusal> {
        let result = self.request("GET", &self.url).cloud_call();
        let response: ListResponse = if autosave { decode_autosave(result) } else { decode(result) }?;
        Ok(response.themes.into_iter().filter(|entry| !is_staging_name(&entry.name)).collect())
    }

    pub(super) fn inspect_save(&self, name: &str) -> Result<Option<SaveCandidate>, Refusal> {
        let result = decode_autosave::<ThemeResponse<SaveCandidate>>(
            self.request("GET", &self.entry_url(name)).cloud_call(),
        );
        match result {
            Ok(response) => Ok(Some(response.theme)),
            Err(error) if error.code == RefusalCode::LibraryNotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn get(&self, name: &str) -> Result<LibraryThemeSpec, Refusal> {
        let response: ThemeResponse<LibraryThemeSpec> =
            self.read(&self.entry_url(library_name(name)?))?;
        let spec = &response.theme.content.spec;
        if spec.background_image.is_some() {
            return Err(image_refused(
                "the team theme contains a local background image path",
            ));
        }
        require_scene_size(spec)?;
        Ok(response.theme)
    }

    pub(super) fn rename(&self, name: &str, new_name: &str) -> Result<LibraryThemeSpec, Refusal> {
        let request = self.request("PATCH", &self.entry_url(library_name(name)?));
        let response: ThemeResponse<LibraryThemeSpec> =
            decode(request.cloud_send_json(json!({"name": library_name(new_name)?})))?;
        Ok(response.theme)
    }

    pub(super) fn publish_save(&self, stage: &str, name: &str) -> Result<LibraryTheme, Refusal> {
        let response: ThemeResponse<LibraryTheme> = decode_autosave(
            self.request("PATCH", &self.entry_url(stage)).cloud_send_json(json!({"name": name})),
        )?;
        Ok(response.theme)
    }

    pub(super) fn delete(&self, name: &str) -> Result<(), Refusal> {
        self.delete_entry(name, false)
    }

    pub(super) fn delete_save_stage(&self, name: &str) -> Result<(), Refusal> {
        self.delete_entry(name, true)
    }

    fn delete_entry(&self, name: &str, autosave: bool) -> Result<(), Refusal> {
        let response = self.request("DELETE", &self.entry_url(library_name(name)?)).cloud_call();
        let result: serde_json::Value = if autosave { decode_autosave(response) } else { decode(response) }?;
        if result["deleted"] != true {
            return Err(unavailable("Cloud did not confirm deletion of the saved theme"));
        }
        Ok(())
    }

    fn upload_image(&self, image: &ThemeImage, autosave: bool) -> Result<String, Refusal> {
        let size_bytes = image.size_bytes();
        let begun = self
            .artifacts
            .begin_theme_image(&self.team_id, image.mime, size_bytes, &image.sha256)
            .map_err(|error| upload_refused(error, "Cloud could not reserve a team theme background upload", autosave))?;
        if !safe_url(&begun.upload_url) {
            return Err(unavailable(
                "Cloud returned an invalid background image upload location",
            ));
        }
        self.artifacts
            .upload(&begun, image.mime, size_bytes, image.bytes.as_slice())
            .map_err(|error| upload_refused(error, "could not upload the team theme background image", autosave))?;
        self.artifacts
            .complete(
                &begun.artifact_id,
                &ArtifactDigest {
                    sha256: Some(image.sha256.clone()),
                    size_bytes: Some(size_bytes),
                },
            )
            .map_err(|error| {
                upload_refused(error, "Cloud could not complete the team theme background upload", autosave)
            })?;
        Ok(begun.artifact_id)
    }

    pub(super) fn download_image(&self, image: &LibraryImage) -> Result<ThemeImage, Refusal> {
        image.background()?;
        let view = self
            .artifacts
            .view_url(&image.artifact_id)
            .map_err(|_| unavailable("Cloud could not locate the team theme background image"))?;
        if view.artifact_id != image.artifact_id
            || view.size_bytes.is_some_and(|size| size != image.size_bytes)
            || view.mime.as_ref().is_some_and(|mime| mime != &image.mime)
            || !safe_url(&view.url)
        {
            return Err(image_refused(
                "Cloud returned a background image location that does not match the team theme",
            ));
        }
        // The storage URL carries its own authorization. Keep it out of errors.
        let response = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(IMAGE_DOWNLOAD_TIMEOUT)
            .build()
            .get(&view.url)
            .call()
            .map_err(|_| unavailable("could not download the team theme background image"))?;
        if response.status() != 200 {
            return Err(unavailable(
                "could not download the team theme background image",
            ));
        }
        let downloaded = ThemeImage::read_bounded(response.into_reader(), image.size_bytes)?;
        image.verify(&downloaded)?;
        Ok(downloaded)
    }

    fn read<T: DeserializeOwned>(&self, url: &Url) -> Result<T, Refusal> {
        decode(self.request("GET", url).cloud_call())
    }

    pub(super) fn request(&self, method: &str, url: &Url) -> ureq::Request {
        let request = if method == "GET" {
            ureq::get(url.as_str())
        } else {
            mutation_request(method, url.as_str())
        };
        request.timeout(TIMEOUT).set("Authorization", &format!("Bearer {}", self.token))
    }
}

pub(super) fn user_team(config: &CloudConfig) -> Option<String> {
    config.default_team_id.clone().or_else(|| match config.teams.as_slice() {
        [team] => Some(team.id.clone()),
        _ => None,
    })
}

pub(super) fn library_name(name: &str) -> Result<&str, Refusal> {
    check_name(name, "theme", name.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')))
}

pub(super) fn checked_name<'a>(name: &'a str, resource: &str) -> Result<&'a str, Refusal> {
    let name = name.trim();
    check_name(name, resource, name.chars().any(char::is_control))
}

fn check_name<'a>(name: &'a str, resource: &str, has_line_break_or_control: bool) -> Result<&'a str, Refusal> {
    let name = name.trim();
    if matches!(name, "." | "..")
        || !(1..=40).contains(&name.chars().count())
        || has_line_break_or_control
    {
        return Err(Refusal::new(
            RefusalCode::OutOfBounds,
            format!("give a {resource} name of 1 to 40 characters on one line, other than `.` or `..`"),
        ));
    }
    Ok(name)
}

pub(super) fn portable_spec(mut spec: ThemeSpec) -> Result<(ThemeSpec, Option<ThemeImage>), Refusal> {
    let background = match spec.background_image.take() {
        // The library holds one image a theme; saving one half would change the look.
        Some(PerScheme::Each(_)) => return Err(image_refused("the team library cannot save separate light and dark background images yet; the theme stays on this machine")),
        Some(PerScheme::Both(path)) => Some(path),
        None => None,
    };
    require_scene_size(&spec)?;
    let image = background.as_deref().map(Path::new).map(ThemeImage::read).transpose()?;
    Ok((spec, image))
}

pub(super) fn require_scene_size(spec: &ThemeSpec) -> Result<(), Refusal> {
    super::assets::require_resolved(spec)?;
    if let Some(bytes) = spec.scene.as_ref().map(String::len).filter(|bytes| *bytes > MAX_LIBRARY_SCENE_BYTES) {
        return Err(Refusal::new(
            RefusalCode::LibrarySpecTooLarge,
            format!(
                "scene payload is {bytes} bytes including inline assets; the team library cap is {MAX_LIBRARY_SCENE_BYTES} bytes"
            ),
        ));
    }
    let bytes = serde_json::to_vec(spec)
        .map_err(|error| unavailable(format!("could not encode the library theme: {error}")))?
        .len();
    if bytes > MAX_LIBRARY_SPEC_BYTES {
        return Err(Refusal::new(
            RefusalCode::LibrarySpecTooLarge,
            format!(
                "theme spec is {bytes} bytes of JSON; the team library cap is {MAX_LIBRARY_SPEC_BYTES} bytes"
            ),
        ));
    }
    Ok(())
}

fn image_refused(message: impl Into<String>) -> Refusal {
    Refusal::new(RefusalCode::ImageRefused, message)
}

fn unavailable(message: impl Into<String>) -> Refusal {
    Refusal::new(RefusalCode::LibraryUnavailable, message)
}

fn upload_refused(error: UploadFailure, message: &str, autosave: bool) -> Refusal {
    match error {
        UploadFailure::NotLive { .. } | UploadFailure::Mismatch { .. } | UploadFailure::UnsupportedContentType { .. } => image_refused(message),
        UploadFailure::TaskNotFound { .. } if autosave => image_refused(message),
        UploadFailure::Failed {
            step: UploadStep::Begin | UploadStep::Complete,
            http_status: Some(status @ 400..=499),
            ..
        } if autosave && !retryable_client_status(status) => {
            image_refused(format!("{message} (HTTP {status})."))
        }
        _ => unavailable(message),
    }
}

fn retryable_client_status(status: u16) -> bool {
    matches!(status, 401 | 408 | 425 | 429)
}

fn decode_autosave<T: DeserializeOwned>(result: Result<ureq::Response, ureq::Error>) -> Result<T, Refusal> {
    match result {
        Err(ureq::Error::Status(403, _)) => Err(Refusal::new(RefusalCode::OutOfBounds, "This Cloud account cannot save to the selected team library (HTTP 403).")),
        Err(ureq::Error::Status(422, _)) => Err(image_refused("Cloud refused the team theme background image.")),
        Err(ureq::Error::Status(status @ 400..=499, _)) if !retryable_client_status(status) && !matches!(status, 400 | 404 | 409 | 413) => {
            Err(Refusal::new(RefusalCode::OutOfBounds, format!("Cloud refused the theme save (HTTP {status}).")))
        }
        result => decode(result),
    }
}

fn decode<T: DeserializeOwned>(result: Result<ureq::Response, ureq::Error>) -> Result<T, Refusal> {
    decode_for(result, "theme")
}

pub(super) fn decode_for<T: DeserializeOwned>(
    result: Result<ureq::Response, ureq::Error>,
    resource: &str,
) -> Result<T, Refusal> {
    let response = result.map_err(|error| match error {
        ureq::Error::Status(400, _) => Refusal::new(RefusalCode::OutOfBounds, format!("Cloud rejected the {resource} library request; check the name, description, spec and machine label")),
        ureq::Error::Status(401, _) => unavailable(cas_cloud::auth::EXPIRED_MESSAGE),
        ureq::Error::Status(403, _) => unavailable(format!("this Cloud account cannot access the team's {resource} library (HTTP 403)")),
        ureq::Error::Status(404, _) => Refusal::new(RefusalCode::LibraryNotFound, format!("Cloud could not find this entry in the team's {resource} library")),
        ureq::Error::Status(409, _) => Refusal::new(RefusalCode::LibraryNameTaken, format!("a saved {resource} already uses that name")),
        ureq::Error::Status(413, _) => Refusal::new(RefusalCode::LibrarySpecTooLarge, format!("Cloud limits library {resource} specs to 64 KiB of JSON")),
        ureq::Error::Status(status, _) => unavailable(format!("Cloud returned HTTP {status} for the {resource} library")),
        ureq::Error::Transport(error) => unavailable(format!("could not reach the {resource} library: {error}")),
    })?;
    response
        .into_json()
        .map_err(|error| unavailable(format!("invalid {resource} library response: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn oversized_scenes_are_refused_without_sending_or_storing_anything() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let endpoint = server.uri();
        tokio::task::spawn_blocking(move || {
            let library = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
            let base: ThemeSpec = serde_json::from_value(json!({
                "name": "Too large", "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
            }))
            .unwrap();
            let raw = "雪".repeat(MAX_LIBRARY_SCENE_BYTES / 3 + 1);
            let escaped = "\u{0001}".repeat(MAX_LIBRARY_SCENE_BYTES);
            let cases = [
                (
                    ThemeSpec {
                        scene: Some(raw.clone()),
                        ..base.clone()
                    },
                    raw.len(),
                    MAX_LIBRARY_SCENE_BYTES,
                ),
                (
                    ThemeSpec {
                        scene: Some(escaped),
                        ..base.clone()
                    },
                    0,
                    MAX_LIBRARY_SPEC_BYTES,
                ),
                (
                    ThemeSpec {
                        scene: Some("<svg/>".into()),
                        css: Some(" ".repeat(MAX_LIBRARY_SPEC_BYTES)),
                        ..base
                    },
                    0,
                    MAX_LIBRARY_SPEC_BYTES,
                ),
            ];
            for (spec, raw_bytes, cap) in cases {
                let bytes = if raw_bytes == 0 {
                    serde_json::to_vec(&spec).unwrap().len()
                } else {
                    raw_bytes
                };
                let refusal = library.save(spec, None, None, "soundwave").unwrap_err();
                assert_eq!(refusal.code, RefusalCode::LibrarySpecTooLarge);
                let numbers: Vec<usize> = refusal
                    .message
                    .split(|c: char| !c.is_ascii_digit())
                    .filter_map(|part| part.parse().ok())
                    .collect();
                assert_eq!(numbers, [bytes, cap]);
            }
        })
        .await
        .unwrap();
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
