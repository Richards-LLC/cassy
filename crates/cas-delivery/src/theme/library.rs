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

use super::{Background, Refusal, RefusalCode, Solved, ThemeSpec, css, solver};
use super::store::autosave::is_staging_name;

const TIMEOUT: Duration = Duration::from_secs(10);
const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
// Twice the largest of the first scene, an SVG woodland and a raster-backed
// canvas pond, rounded up to 16 KiB. Inline assets count as part of the HTML.
pub(super) const MAX_LIBRARY_SCENE_BYTES: usize = 32 * 1024;
pub(super) const MAX_LIBRARY_SPEC_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct LibraryTheme {
    pub(crate) id: String,
    pub name: String,
    pub description: String,
    author: LibraryAuthor,
    machine: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct LibraryAuthor {
    user_id: String,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct LibraryThemeSpec {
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
pub(crate) struct LibrarySpec {
    pub spec: ThemeSpec,
    pub(super) background_image: Option<LibraryImage>,
}

impl LibrarySpec {
    pub(super) fn solve(&self) -> Result<Solved, Refusal> {
        let background = self
            .background_image
            .as_ref()
            .map(LibraryImage::background)
            .transpose()?;
        solver::solve_with_background(&self.spec, background)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct LibraryImage {
    artifact_id: String,
    mime: String,
    size_bytes: u64,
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

    fn size_bytes(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub(super) fn background(&self) -> Background {
        Background {
            id: self.sha256[..16].to_owned(),
            media_type: self.mime.to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct ThemeResponse<T> {
    theme: T,
}

#[derive(Deserialize)]
struct ListResponse {
    themes: Vec<LibraryTheme>,
}

pub(crate) struct ThemeLibrary {
    url: Url,
    token: String,
    team_id: String,
    artifacts: ArtifactUploadClient,
}

impl ThemeLibrary {
    pub(crate) fn for_project(cas_root: &Path) -> Result<Self, Refusal> {
        let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)
            .map_err(|error| unavailable(format!("could not read Cloud configuration: {error}")))?;
        let team = config.active_team_id();
        Self::from_config(config, team)
    }

    pub(crate) fn for_user() -> Result<Self, Refusal> {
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

    fn new(endpoint: &str, token: String, team: &str) -> Result<Self, Refusal> {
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

    pub(crate) fn save(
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

    pub(crate) fn list(&self) -> Result<Vec<LibraryTheme>, Refusal> {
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

    pub(crate) fn get(&self, name: &str) -> Result<LibraryThemeSpec, Refusal> {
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
    let background = spec.background_image.take();
    require_scene_size(&spec)?;
    let image = background.as_deref().map(Path::new).map(ThemeImage::read).transpose()?;
    Ok((spec, image))
}

pub(super) fn require_scene_size(spec: &ThemeSpec) -> Result<(), Refusal> {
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
    use crate::test_env_guard::TestEnvGuard;
    use crate::theme::ops::{Host, ThemeFixyTestHost, Themes};
    use crate::theme::{capture::Shots, store::Author};
    use base64::Engine;
    use rmcp::handler::server::wrapper::Parameters;
    use std::{collections::BTreeMap, sync::Mutex};
    use wiremock::matchers::{body_bytes, body_json, header, method, path, path_regex};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    type CasCore = <Host as ThemeFixyTestHost>::CasCore;
    type CasService = <Host as ThemeFixyTestHost>::CasService;
    type HubRuntimePaths = <Host as ThemeFixyTestHost>::HubRuntimePaths;

    #[tokio::test]
    async fn theme_library_round_trips_team_entries_and_reports_cloud_refusals() {
        let first = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../hub-web/scenes/claw-clip.html"
        ));
        let scene = first.replace(
            "</svg>",
            r#"<image href="data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiI+PHBhdGggZmlsbD0iI2Q4YjI2NCIgZD0iTTEgOFE4IDAgMTUgMVExNiAxMiAxIDhaIi8+PC9zdmc+" width="1" height="1"/></svg>"#,
        );
        let boundary = format!(
            "{scene}{}",
            " ".repeat(MAX_LIBRARY_SCENE_BYTES - scene.len())
        );
        for scene in [None, Some(scene), Some(boundary)] {
            round_trip(scene).await;
        }
        round_trip_photo().await;
    }

    #[tokio::test]
    async fn autosave_replays_offline_without_overwriting_a_competing_theme() {
        use crate::theme::ops::SetRequest;
        use crate::theme::store::{Intent, ThemeChoice, ThemeStore};
        use std::sync::{Arc, atomic::{AtomicBool, AtomicU16, Ordering}};

        const LIBRARY: &str = "/api/teams/team-a/themes";
        const CLEANUP: &str = "Cleanup";
        let server = MockServer::start().await;
        let offline = Arc::new(AtomicBool::new(true));
        let list_status = Arc::new(AtomicU16::new(200));
        let rows = Arc::new(Mutex::new(BTreeMap::<String, serde_json::Value>::new()));
        let name = "Rose";
        let incumbent = json!({
            "id": "competing-id", "name": name, "description": "Another writer's theme",
            "author": {"user_id": "other"}, "machine": "other",
            "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
            "spec": {"name": name, "seeds": {"canvas": "#101A15", "accent": "#6FCF97"}},
        });
        let fixture_rows = Arc::clone(&rows);
        let fixture_offline = Arc::clone(&offline);
        let fixture_list_status = Arc::clone(&list_status);
        let fixture_incumbent = Mutex::new(Some(incumbent.clone()));
        Mock::given(path_regex(format!("^{LIBRARY}(?:/[^/]+)?$")))
            .and(header("Authorization", "Bearer fixture-token"))
            .respond_with(move |request: &Request| {
                let reply = |status, body| ResponseTemplate::new(status).set_body_json(body);
                let missing = || reply(404, json!({"error": "not_found"}));
                if fixture_offline.load(Ordering::SeqCst) {
                    return reply(503, json!({"error": "unavailable"}));
                }
                let mut rows = fixture_rows.lock().unwrap();
                let entry_name = urlencoding::decode(request.url.path().strip_prefix(LIBRARY).unwrap().trim_start_matches('/')).unwrap();
                match request.method.as_str() {
                    "GET" if entry_name.is_empty() => {
                        match fixture_list_status.load(Ordering::SeqCst) {
                            401 => reply(401, json!({"error": "unauthorized"})),
                            403 => reply(403, json!({"error": "forbidden"})),
                            _ => reply(200, json!({"themes": rows.values().collect::<Vec<_>>()})),
                        }
                    }
                    "GET" => rows.get(entry_name.as_ref()).map_or_else(missing, |row| reply(200, json!({"theme": row}))),
                    "PUT" => {
                        let body: serde_json::Value = request.body_json().unwrap();
                        assert!(is_staging_name(&entry_name), "autosave PUT must never address a public name");
                        assert!(!rows.contains_key(entry_name.as_ref()), "autosave repeated the staging PUT");
                        let row = json!({
                            "id": if body["spec"]["name"] == name { "staged-id" } else { "cleanup-stage" },
                            "name": entry_name, "description": body["description"],
                            "author": {"user_id": "fixture"}, "machine": body["machine"],
                            "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
                            "spec": body["spec"],
                        });
                        rows.insert(entry_name.into_owned(), row.clone());
                        reply(201, json!({"theme": row}))
                    }
                    "PATCH" => {
                        let body: serde_json::Value = request.body_json().unwrap();
                        let new_name = body["name"].as_str().unwrap();
                        if new_name == name && let Some(other) = fixture_incumbent.lock().unwrap().take() {
                            rows.insert(name.to_owned(), other);
                        }
                        if new_name == CLEANUP {
                            let mut copy = rows[entry_name.as_ref()].clone();
                            copy["id"] = json!("cleanup-existing");
                            copy["name"] = json!(CLEANUP);
                            rows.insert(CLEANUP.to_owned(), copy);
                        }
                        if rows.contains_key(new_name) {
                            return reply(409, json!({"error": "name_taken"}));
                        }
                        let Some(mut row) = rows.remove(entry_name.as_ref()) else { return missing() };
                        row["name"] = json!(new_name);
                        row["spec"]["name"] = json!(new_name);
                        rows.insert(new_name.to_owned(), row);
                        // The rename committed and its response was lost.
                        reply(503, json!({"error": "unavailable"}))
                    }
                    "DELETE" if is_staging_name(&entry_name) => reply(403, json!({"error": "forbidden"})),
                    _ => ResponseTemplate::new(405),
                }
            })
            .mount(&server)
            .await;
        let endpoint = server.uri();
        tokio::task::spawn_blocking(move || {
            let fixture = tempfile::tempdir().unwrap();
            let hub = fixture.path().join("hub");
            let config_path = fixture.path().join("cloud.json");
            let mut config = CloudConfig {
                endpoint,
                default_team_id: Some("team-a".into()),
                ..Default::default()
            };
            config.save_to(&config_path).unwrap();
            let themes = Themes::new(&hub);
            let store = || ThemeStore::new(&hub);
            let now = chrono::Utc::now();
            let spec = json!({"name": name, "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"}});
            let without_capture = |_: &Path, _: &ThemeChoice| Ok(Shots { captures: vec![], unreadable: vec![] });
            let preview = themes.preview_with(spec.clone(), now, without_capture).unwrap();
            store().set(ThemeChoice::Colourway("moss".into()), Author::operator(), Intent::Manual, now).unwrap();
            store().retry_library_saves().unwrap();
            assert!(rows.lock().unwrap().is_empty());
            assert!(themes.read(now).unwrap()["current"].get("library_save").is_none());

            let applied = themes.set(
                Author { name: "fixture-agent".into(), role: "standard".into() },
                SetRequest { preview_id: Some(preview.preview_id.clone()), intent: Some("requested".into()), ..Default::default() },
                now,
            ).unwrap();
            assert_eq!(applied["library_save"]["status"], "pending");
            store().retry_library_saves().unwrap(); // Signed out.
            config.token = Some("fixture-token".into());
            config.save_to(&config_path).unwrap();
            store().retry_library_saves().unwrap(); // Cloud is down.
            let pending = store().set_from_history(&preview.preview_id, Author::operator(), Intent::Manual, now).unwrap();
            let pending = json!(pending.current.unwrap());
            assert_eq!(pending["library_save"]["status"], "pending");
            assert_eq!(pending["author"]["role"], "operator");
            assert_eq!(pending["id"], preview.preview_id);
            assert!(rows.lock().unwrap().is_empty());
            let ids = [preview.preview_id.clone()];
            assert_eq!(store().save_history(&ids, "team-other").unwrap_err().code, RefusalCode::OutOfBounds);
            assert_eq!(store().save_history(&ids, "team-a").unwrap(), ids.to_vec());
            assert_eq!(themes.read(now).unwrap()["current"], pending);

            offline.store(false, Ordering::SeqCst);
            store().retry_library_saves().unwrap();
            assert_eq!(themes.read(now).unwrap()["current"]["library_save"]["status"], "pending");
            list_status.store(401, Ordering::SeqCst);
            store().retry_library_saves().unwrap(); // New store, as after hub restart.
            let signed_out = themes.read(now).unwrap();
            assert_eq!(signed_out["current"], pending);
            assert_eq!(signed_out["history"][0]["library_save"]["status"], "pending");
            list_status.store(403, Ordering::SeqCst);
            store().retry_library_saves().unwrap();
            let refused = themes.read(now).unwrap();
            assert_eq!(refused["current"]["library_save"]["status"], "refused");
            assert_eq!(refused["current"]["library_save"]["code"], "out_of_bounds");
            assert_eq!(refused["current"]["choice"], pending["choice"]);
            assert_eq!(refused["current"]["set_at"], pending["set_at"]);
            assert_eq!(refused["history"][0]["library_save"], refused["current"]["library_save"]);
            list_status.store(200, Ordering::SeqCst);
            let saved_name = {
                let mut rows = rows.lock().unwrap();
                assert_eq!(rows.len(), 2);
                assert_eq!(rows.remove(name), Some(incumbent));
                let (saved_name, row) = rows.first_key_value().unwrap();
                assert_ne!(saved_name, name);
                assert_eq!(row["id"], "staged-id");
                assert_eq!(row["spec"]["seeds"], spec["seeds"]);
                saved_name.clone()
            };

            themes.set(
                Author { name: "fixture-agent".into(), role: "standard".into() },
                SetRequest { preview_id: Some(preview.preview_id.clone()), intent: Some("requested".into()), ..Default::default() },
                now,
            ).unwrap();
            store().retry_library_saves().unwrap();
            let saved = themes.read(now).unwrap()["current"].clone();
            assert_eq!(saved["library_id"], "staged-id");
            assert_eq!(saved["library_save"], json!({"status": "saved", "name": saved_name}));
            {
                let rows = rows.lock().unwrap();
                assert_eq!(rows.keys().collect::<Vec<_>>(), [&saved_name]);
            }

            let mut cleanup = spec.clone();
            cleanup["name"] = json!(CLEANUP);
            let cleanup = themes.preview_with(cleanup, now, without_capture).unwrap();
            store().set(ThemeChoice::Custom(cleanup.theme), Author::operator(), Intent::Manual, now).unwrap();
            store().retry_library_saves().unwrap();
            let cleanup = themes.read(now).unwrap();
            assert_eq!(cleanup["current"]["library_save"]["code"], "out_of_bounds");
            assert_eq!(cleanup["history"][0]["library_save"], cleanup["current"]["library_save"]);

            // A legacy history photo can remain applied after its cached file
            // is lost. Reapplying it must surface the save refusal.
            let mut photo = preview.theme;
            photo.background = Some(Background { id: "0123456789abcdef".into(), media_type: "image/png".into() });
            let history = store().set(ThemeChoice::Custom(photo), Author::operator(), Intent::Manual, now).unwrap();
            store().retry_library_saves().unwrap();
            let refusal = themes.read(now).unwrap()["current"].clone();
            assert_eq!(refusal["library_save"]["code"], "image_refused");
            assert_eq!(refusal["id"], history.current.unwrap().id);

            let mut oversized = spec.clone();
            oversized["css"] = json!(" ".repeat(MAX_LIBRARY_SPEC_BYTES));
            let preview = themes.preview_with(oversized, now, without_capture).unwrap();
            store().set(ThemeChoice::Custom(preview.theme), Author::operator(), Intent::Manual, now).unwrap();
            store().retry_library_saves().unwrap();
            let refusal = themes.read(now).unwrap()["current"].clone();
            assert_eq!(refusal["library_save"]["code"], "library_spec_too_large");
        })
        .await
        .unwrap();
        let requests = server.received_requests().await.unwrap();
        let saved_specs = requests.iter()
            .filter(|req| req.method.as_str() == "PUT" && req.url.path().starts_with(LIBRARY))
            .map(|req| req.body_json::<serde_json::Value>().unwrap()["spec"]["name"].clone())
            .collect::<Vec<_>>();
        assert_eq!(saved_specs, [json!(name), json!(CLEANUP)]);
        assert_eq!(requests.iter().filter(|req| req.method.as_str() == "PATCH").count(), 3);
    }

    async fn round_trip(scene: Option<String>) {
        let server = MockServer::start().await;
        let library_path = "/api/teams/team-a/themes";
        let entry_path = "/api/teams/team-a/themes/Rose%20%2F%20%E9%9B%AA";
        let name = "Rose / 雪";
        let description = "Quiet rose\nwith a hint of snow.";
        let mut entry = json!({
            "id": "theme-1", "name": name, "description": description,
            "author": {"user_id":"operator-a", "email":"operator@example.test"},
            "machine": "soundwave", "created_at": "2026-12-07T04:00:00Z", "updated_at": "2026-12-07T04:00:00Z",
        });
        let auth = || header("Authorization", "Bearer fixture-token");
        Mock::given(method("GET"))
            .and(path(library_path))
            .and(auth())
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"themes": [entry.clone()]})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let mut spec: ThemeSpec = serde_json::from_value(json!({
            "name": name, "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
        }))
        .unwrap();
        spec.scene = scene;
        entry["spec"] = json!(spec);
        for (status, description, machine) in
            [(201u16, description, "soundwave"), (200, "", "prowl")]
        {
            let mut saved = entry.clone();
            saved["machine"] = json!(machine);
            saved["description"] = json!(description);
            Mock::given(method("PUT"))
                .and(path(entry_path))
                .and(auth())
                .and(body_json(
                    json!({"spec": spec, "description": description, "machine": machine}),
                ))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({"theme": saved})))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(entry_path))
            .and(auth())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"theme": entry})))
            .expect(1)
            .mount(&server)
            .await;

        for (verb, path_value, status) in [
            ("GET", "/api/teams/team-a/themes/missing", 404u16),
            (
                "GET",
                "/api/teams/team-b/themes/Rose%20%2F%20%E9%9B%AA",
                403,
            ),
        ] {
            Mock::given(method(verb))
                .and(path(path_value))
                .and(auth())
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
        }

        let endpoint = server.uri();
        tokio::task::spawn_blocking(move || {
            let a = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
            let b = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-b").unwrap();
            let mut draft = spec.clone();
            draft.name = "Draft".into();
            let saved = a
                .save(draft, Some("  Rose / 雪  "), Some(description), "soundwave")
                .unwrap();
            assert_eq!(
                (
                    saved.name.as_str(),
                    saved.description.as_str(),
                    saved.machine.as_deref()
                ),
                (name, description, Some("soundwave"))
            );
            let listed = a.list().unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].id, saved.id);
            assert_eq!(listed[0].description, description);
            assert!(json!(listed[0]).get("spec").is_none());
            let second_machine =
                ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
            let loaded = second_machine.get(name).unwrap().content.spec;
            assert_eq!(loaded, spec);
            assert_eq!(
                super::super::solve(&loaded).unwrap().theme.scene,
                spec.scene
            );
            let updated = a.save(spec.clone(), None, None, "prowl").unwrap();
            assert_eq!(
                (updated.id, updated.description, updated.machine.as_deref()),
                (saved.id, String::new(), Some("prowl"))
            );

            if spec.scene.is_none() {
                let mut large = spec;
                large.css = Some(" ".repeat(65_536));
                assert_eq!(
                    a.save(large, Some("oversized"), None, "prowl")
                        .unwrap_err()
                        .code,
                    RefusalCode::LibrarySpecTooLarge
                );
            }
            assert_eq!(
                a.get("missing").unwrap_err().code,
                RefusalCode::LibraryNotFound
            );
            assert_eq!(
                b.get(name).unwrap_err().code,
                RefusalCode::LibraryUnavailable
            );
        })
        .await
        .unwrap();
    }

    async fn round_trip_photo() {
        use crate::theme::store::{Intent, ThemeChoice, ThemeStore};
        use std::sync::{Arc, atomic::{AtomicU8, Ordering}};

        const LOST_RENAME: &str = "Dusk after reconnect";
        const BEGIN_FORBIDDEN: u8 = 1;
        const SIGNED_URL_EXPIRED: u8 = 2;
        const COMPLETE_FORBIDDEN: u8 = 3;
        let server = MockServer::start().await;
        let endpoint = server.uri();
        let bytes = base64::engine::general_purpose::STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a0l8AAAAASUVORK5CYII=",
        ).unwrap();
        let digest =
            json!({"size_bytes": bytes.len(), "sha256": format!("{:x}", Sha256::digest(&bytes))});
        let attachment = json!({"artifact_id": "photo-1"});
        let spec = json!({
            "name": "Photo", "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
            "css": ".conversation-shell { background: var(--theme-background-image) center / cover no-repeat; }",
        });
        let portable = serde_json::from_value::<ThemeSpec>(spec.clone()).unwrap();
        let entry = json!({"theme": {
            "id": "theme-photo", "name": "Photo", "description": "A dusk photo", "machine": "first",
            "author": {"user_id": "fixture"}, "created_at": "2026-12-07T04:00:00Z",
            "updated_at": "2026-12-07T04:00:00Z", "spec": portable,
            "background_image": {"artifact_id": "photo-1", "mime": "image/png",
                "size_bytes": digest["size_bytes"], "sha256": digest["sha256"]},
        }});
        const THEMES: &str = "/api/teams/team-a/themes";
        let entry_path = "/api/teams/team-a/themes/Photo";
        let auth = || header("Authorization", "Bearer fixture-token");
        let upload_failure = Arc::new(AtomicU8::new(0));
        let reply = |step, success: ResponseTemplate| {
            let upload_failure = Arc::clone(&upload_failure);
            move |_: &Request| {
                if upload_failure.load(Ordering::SeqCst) == step {
                    ResponseTemplate::new(403)
                } else {
                    success.clone()
                }
            }
        };
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .and(auth())
            .and(body_json(json!({
                "purpose": "theme_image", "team_id": "team-a", "name": "Commander background",
                "mime": "image/png", "size_bytes": digest["size_bytes"], "sha256": digest["sha256"],
            })))
            .respond_with(reply(BEGIN_FORBIDDEN, ResponseTemplate::new(201).set_body_json(json!({
                "artifact_id": "photo-1", "upload_url": format!("{endpoint}/signed/upload?fixture=upload"),
                "required_headers": {"x-object-fixture": "private"},
            }))))
            .expect(4).mount(&server).await;
        Mock::given(method("PUT"))
            .and(path("/signed/upload"))
            .and(header("x-object-fixture", "private"))
            .and(header("Content-Type", "image/png"))
            .and(body_bytes(bytes.clone()))
            .respond_with(reply(SIGNED_URL_EXPIRED, ResponseTemplate::new(200)))
            .expect(3)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/photo-1/complete"))
            .and(auth())
            .and(body_json(digest.clone()))
            .respond_with(reply(COMPLETE_FORBIDDEN, ResponseTemplate::new(200).set_body_json(json!({}))))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("PUT")).and(path(entry_path)).and(auth())
            .and(body_json(json!({"spec": portable, "description": "A dusk photo", "machine": "first", "background_image": attachment})))
            .respond_with(ResponseTemplate::new(201).set_body_json(entry.clone()))
            .expect(1).mount(&server).await;
        let mut other = entry["theme"].clone();
        other["id"] = json!("theme-other");
        other["name"] = json!("Other");
        other["spec"]["name"] = json!("Other");
        let rows = Mutex::new(BTreeMap::from([("Photo".to_owned(), entry["theme"].clone()), ("Other".to_owned(), other)]));
        Mock::given(path_regex(format!("^{THEMES}(?:/[^/]+)?$")))
            .and(auth())
            .respond_with(move |request: &Request| {
                let reply = |status, body| ResponseTemplate::new(status).set_body_json(body);
                let missing = || reply(404, json!({"error": "not_found"}));
                let mut rows = rows.lock().unwrap();
                let suffix = request.url.path().strip_prefix(THEMES).unwrap();
                let name = urlencoding::decode(suffix.trim_start_matches('/')).unwrap();
                if suffix.is_empty() && request.method.as_str() == "GET" {
                    return reply(200, json!({"themes": rows.values().collect::<Vec<_>>()}));
                }
                match request.method.as_str() {
                    "GET" => rows.get(name.as_ref()).map_or_else(missing, |theme| reply(200, json!({"theme": theme}))),
                    "PATCH" => {
                        let body: serde_json::Value = request.body_json().unwrap();
                        let new_name = body["name"].as_str().unwrap();
                        assert_eq!(body, json!({"name": new_name}));
                        if !rows.contains_key(name.as_ref()) { return missing() }
                        if name != new_name && rows.contains_key(new_name) {
                            return reply(409, json!({"error": "name_taken"}));
                        }
                        let mut theme = rows.remove(name.as_ref()).unwrap();
                        theme["name"] = json!(new_name);
                        theme["spec"]["name"] = json!(new_name);
                        rows.insert(new_name.to_owned(), theme.clone());
                        if new_name == LOST_RENAME {
                            return reply(503, json!({"error": "unavailable"}));
                        }
                        reply(200, json!({"theme": theme}))
                    }
                    "PUT" if is_staging_name(&name) => {
                        let body: serde_json::Value = request.body_json().unwrap();
                        assert_ne!(body["spec"]["seeds"]["canvas"], "#EFE6EC", "the old photo must not be saved again");
                        reply(403, json!({"error": "forbidden"}))
                    }
                    "DELETE" if name == "Offline" => reply(503, json!({"error": "unavailable"})),
                    "DELETE" if rows.remove(name.as_ref()).is_some() => reply(200, json!({"deleted": true})),
                    "DELETE" => missing(),
                    _ => ResponseTemplate::new(405),
                }
            })
            .mount(&server).await;
        Mock::given(method("GET")).and(path("/api/artifacts/photo-1/url")).and(auth())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "artifact_id": "photo-1", "url": format!("{endpoint}/signed/download?fixture=download"),
                "mime": "image/png", "size_bytes": digest["size_bytes"],
            })))
            .expect(3).mount(&server).await;
        let mut tampered = bytes.clone();
        *tampered.last_mut().unwrap() ^= 1;
        let mut too_long = bytes.clone();
        too_long.push(0);
        for body in [tampered, too_long, bytes.clone()] {
            Mock::given(method("GET"))
                .and(path("/signed/download"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
        }

        let env = TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        CloudConfig {
            endpoint: endpoint.clone(),
            token: Some("fixture-token".into()),
            team_id: Some("team-a".into()),
            default_team_id: Some("team-a".into()),
            ..Default::default()
        }.save_to_cas_dir(&root).unwrap();
        let core = CasCore::with_daemon(root, None, None);
        core.register_agent("theme-fixture".into(), "theme-fixture".into(), None).unwrap();
        let agent_store = core.open_agent_store().unwrap();
        let mut agent = agent_store.get("theme-fixture").unwrap();
        agent.role = crate::types::AgentRole::Standard;
        agent_store.update(&agent).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let hub = HubRuntimePaths::for_home(env.home());
        let target_root = hub.root().to_owned();
        let store = ThemeStore::new(&target_root);
        let endpoint_for_preview = endpoint.clone();
        tokio::task::spawn_blocking(move || {
            let fixture = tempfile::tempdir().unwrap();
            let source = Themes::new(&fixture.path().join("source"));
            let target = Themes::new(&target_root);
            let first = ThemeLibrary::new(&endpoint_for_preview, "fixture-token".into(), "team-a").unwrap();
            let second = ThemeLibrary::new(&endpoint_for_preview, "fixture-token".into(), "team-a").unwrap();
            let now = chrono::Utc::now();
            let looked = |_: &Path, _: &_| {
                Ok(Shots {
                    captures: vec![],
                    unreadable: vec![],
                })
            };
            let file = fixture.path().join("fixture.png");
            let mut local = spec;
            local["background_image"] = json!(file);
            let local_spec: ThemeSpec = serde_json::from_value(local.clone()).unwrap();
            std::fs::write(&file, b"GIF89a").unwrap();
            assert_eq!(
                first
                    .save(local_spec.clone(), None, None, "first")
                    .unwrap_err()
                    .code,
                RefusalCode::ImageRefused
            );
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_len(css::MAX_IMAGE_BYTES + 1)
                .unwrap();
            assert_eq!(
                first
                    .save(local_spec, None, None, "first")
                    .unwrap_err()
                    .code,
                RefusalCode::ImageRefused
            );
            std::fs::write(&file, &bytes).unwrap();

            let preview = source.preview_with(local, now, looked).unwrap();
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(preview.report_path).unwrap()).unwrap();
            assert!(saved["spec"].get("background_image").is_none());
            std::fs::remove_file(file).unwrap();
            first
                .save(
                    source.library_spec(Some(&preview.preview_id)).unwrap(),
                    None,
                    Some("A dusk photo"),
                    "first",
                )
                .unwrap();

            let get = || second.get("Photo").unwrap().content;
            let target_preview = |theme| target.preview_library_with(&second, theme, now, looked);
            let mut oversized = get();
            oversized.background_image.as_mut().unwrap().size_bytes = css::MAX_IMAGE_BYTES + 1;
            assert_eq!(
                target_preview(oversized).unwrap_err().code,
                RefusalCode::ImageRefused
            );
            let mut invalid_css = get();
            invalid_css.spec.css =
                Some(".conversation-shell { background: url(https://example.test/file); }".into());
            assert_eq!(
                target_preview(invalid_css).unwrap_err().code,
                RefusalCode::CssLoadsFile
            );
            for _ in 0..2 {
                assert_eq!(
                    target_preview(get()).unwrap_err().code,
                    RefusalCode::ImageRefused
                );
            }
            assert!(!target_root.join("theme/images").exists());

            let restored = target_preview(get()).unwrap();
            assert_eq!(restored.preview_id, preview.preview_id);
            assert!(restored.report.pairs.iter().all(|pair| pair.pass));
            let id = restored.theme.background.unwrap().id;
            let kept = target_root.join("theme/images").join(id);
            assert_eq!(std::fs::read(&kept).unwrap(), bytes);
            let competing = target.preview_with(json!({
                "name": "Photo", "seeds": {"canvas": "#101A15", "accent": "#6FCF97"},
            }), now, looked).unwrap();
            ThemeStore::new(&target_root).set(
                ThemeChoice::Custom(competing.theme), Author::operator(), Intent::Manual, now,
            ).unwrap();
            let apply = || {
                target.set_from_library(
                    Author::operator(),
                    get(),
                    None, // An applied theme persisted by a version that did not track its library ID.
                    restored.preview_id.clone(),
                    Some("requested".into()),
                    now,
                )
            };
            assert_eq!(apply().unwrap()["id"], restored.preview_id);
            assert_eq!(std::fs::read(&kept).unwrap(), bytes);
            let mut corrupt = bytes.clone();
            *corrupt.last_mut().unwrap() ^= 1;
            std::fs::write(&kept, corrupt).unwrap();
            assert_eq!(apply().unwrap_err().code, RefusalCode::ImageRefused);
            assert_eq!(target.read(now).unwrap()["revision"], 2);
            std::fs::write(kept, bytes).unwrap();
        })
        .await
        .unwrap();

        let tool = async |args: serde_json::Value, error: Option<&str>| {
            let result = service.theme(Parameters(serde_json::from_value(args).unwrap())).await.unwrap();
            assert_eq!(result.is_error.unwrap_or(false), error.is_some());
            let body = result.structured_content.unwrap();
            assert_eq!(body["code"].as_str(), error, "{body}");
            body
        };
        let read = json!({"action": "read"});
        let list = json!({"action": "list"});
        let before = tool(read.clone(), None).await;
        assert_eq!(before["current"]["library_save"]["status"], "pending");
        assert_eq!(before["history"][1]["library_save"]["status"], "pending");
        let catalog = tool(list.clone(), None).await;
        for invalid in ["", "a\nb", "Photo\n", &"雪".repeat(41)] {
            tool(json!({"action": "rename", "name": "Photo", "new_name": invalid}), Some("out_of_bounds")).await;
        }
        tool(json!({"action": "rename", "name": "Photo", "new_name": "Other"}), Some("library_name_taken")).await;
        assert_eq!(tool(list.clone(), None).await, catalog);
        assert_eq!(tool(read.clone(), None).await["current"], before["current"]);

        let new_name = "Dusk / 雪";
        let renamed = tool(json!({"action": "rename", "name": "Photo", "new_name": new_name}), None).await;
        let mut metadata = catalog["themes"][1].clone();
        metadata["name"] = json!(new_name);
        assert_eq!(renamed["theme"], metadata);
        assert_eq!(renamed["warning"], serde_json::Value::Null);
        let after = tool(read.clone(), None).await;
        let mut current = before["current"].clone();
        current["choice"]["custom"]["name"] = json!(new_name);
        current["library_id"] = json!("theme-photo");
        current["library_save"] = json!({"status": "saved", "name": new_name});
        assert_eq!(after["current"], current);
        assert_eq!(after["history"][0]["name"], new_name);
        assert_eq!(after["history"][0]["library_save"], current["library_save"]);
        assert_eq!(after["history"][1], before["history"][1]);
        assert_eq!(after["set_at"], before["set_at"]);

        let drain = async || {
            let store = store.clone();
            tokio::task::spawn_blocking(move || store.retry_library_saves().unwrap()).await.unwrap();
        };
        drain().await;
        let replayed = tool(read.clone(), None).await;
        assert_eq!(replayed["current"], current);
        assert_eq!(replayed["history"][1]["library_save"]["code"], "out_of_bounds");

        let original_preview = json!({
            "action": "set", "preview_id": before["current"]["id"], "intent": "requested",
        });
        tool(original_preview.clone(), None).await;
        let replay_pending = tool(read.clone(), None).await;
        tool(json!({"action": "rename", "name": "Other", "new_name": "Photo"}), None).await;
        tool(json!({"action": "rename", "name": "Photo", "new_name": "Other"}), None).await;
        assert_eq!(tool(read.clone(), None).await["current"], replay_pending["current"]);
        drain().await;
        let reapplied = tool(read.clone(), None).await;
        assert_eq!(reapplied["current"]["id"], current["id"]);
        assert_eq!(reapplied["current"]["choice"], current["choice"]);
        assert_eq!(reapplied["current"]["library_id"], "theme-photo");
        assert_eq!(reapplied["current"]["library_save"], current["library_save"]);
        assert_eq!(tool(list.clone(), None).await["themes"], json!([metadata, catalog["themes"][0]]));

        tool(json!({"action": "delete", "name": "Missing"}), Some("library_not_found")).await;
        tool(json!({"action": "delete", "name": "Offline"}), Some("library_unavailable")).await;

        // Simulate Cloud committing the rename without the local caller seeing
        // its response. The queued apply can still resume by the original ID.
        let reapply = store.clone();
        tokio::task::spawn_blocking(move || {
            let choice = reapply.read().unwrap().current.unwrap().choice;
            reapply.set(choice, Author::operator(), Intent::Manual, chrono::Utc::now()).unwrap();
        }).await.unwrap();
        assert_eq!(tool(read.clone(), None).await["current"]["library_save"]["status"], "pending");
        tool(json!({"action": "rename", "name": new_name, "new_name": LOST_RENAME}), Some("library_unavailable")).await;
        drain().await;
        metadata["name"] = json!(LOST_RENAME);
        assert_eq!(tool(list.clone(), None).await["themes"], json!([metadata, catalog["themes"][0]]));
        let recovered = tool(read.clone(), None).await;
        assert_eq!(recovered["current"]["library_id"], "theme-photo");
        assert_eq!(recovered["current"]["choice"]["custom"]["name"], LOST_RENAME);
        assert_eq!(recovered["history"][0]["name"], LOST_RENAME);
        assert_eq!(recovered["history"][0]["library_save"], json!({"status": "saved", "name": LOST_RENAME}));

        // Delete while another apply of the original preview is queued. The
        // worker must not recreate the deleted row when it next drains.
        tool(original_preview, None).await;
        let queued = tool(read.clone(), None).await;
        assert_eq!(queued["current"]["library_save"]["status"], "pending");
        assert_eq!(tool(json!({"action": "delete", "name": LOST_RENAME}), None).await, json!({"deleted": true}));
        drain().await;
        let deleted = tool(read, None).await;
        assert_eq!(deleted["current"]["choice"], queued["current"]["choice"]);
        assert_eq!(deleted["current"]["set_at"], queued["current"]["set_at"]);
        assert!(deleted["current"].get("library_id").is_none());
        assert!(deleted["current"].get("library_save").is_none());
        assert!(deleted["history"][0].get("library_save").is_none());
        assert_eq!(deleted["history"][1]["name"], LOST_RENAME);
        assert!(deleted["history"][1].get("library_save").is_none());
        assert_eq!(tool(list, None).await["themes"], json!([catalog["themes"][0]]));

        tokio::task::spawn_blocking(move || {
            let ThemeChoice::Custom(mut photo) = store.read().unwrap().current.unwrap().choice else {
                panic!("the applied photo is missing");
            };
            photo.name = "New photo".into();
            let now = chrono::Utc::now();
            let apply = || store.set(ThemeChoice::Custom(photo.clone()), Author::operator(), Intent::Manual, now).unwrap();
            for (phase, status, reapply) in [
                (BEGIN_FORBIDDEN, "refused", true),
                (SIGNED_URL_EXPIRED, "pending", true),
                (COMPLETE_FORBIDDEN, "refused", false),
            ] {
                if reapply {
                    apply();
                }
                upload_failure.store(phase, Ordering::SeqCst);
                store.retry_library_saves().unwrap();
                let state = store.read().unwrap();
                let current = json!(state.current.unwrap());
                assert_eq!(current["library_save"]["status"], status);
                assert_eq!(current["choice"]["custom"]["name"], "New photo");
                assert_eq!(json!(state.history[0])["library_save"], current["library_save"]);
                if status == "refused" {
                    assert_eq!(current["library_save"]["code"], "image_refused");
                }
            }
        }).await.unwrap();

        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests[..4]
                .iter()
                .map(|req| req.url.path())
                .collect::<Vec<_>>(),
            [
                "/api/artifacts/begin",
                "/signed/upload",
                "/api/artifacts/photo-1/complete",
                entry_path
            ]
        );
        assert!(
            requests
                .iter()
                .filter(|req| req.url.path().starts_with("/signed/"))
                .all(|req| req.headers.get("authorization").is_none())
        );
    }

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
