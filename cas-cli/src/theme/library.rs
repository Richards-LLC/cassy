//! Team-scoped Commander theme library in Cassy Cloud.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use crate::artifacts::{
    cloud::{ArtifactDigest, ArtifactUploadClient},
    slack::safe_url,
};
use crate::cloud::{CloudConfig, auth::CloudRequestExt, mutation_request};

use super::{Background, Refusal, RefusalCode, Solved, ThemeSpec, css, solver};

const TIMEOUT: Duration = Duration::from_secs(10);
const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
// Twice the largest of the first scene, an SVG woodland and a raster-backed
// canvas pond, rounded up to 16 KiB. Inline assets count as part of the HTML.
pub(super) const MAX_LIBRARY_SCENE_BYTES: usize = 32 * 1024;
pub(super) const MAX_LIBRARY_SPEC_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct LibraryTheme {
    id: String,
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
        let team = config.default_team_id.clone().or_else(|| match config.teams.as_slice() {
            [team] => Some(team.id.clone()),
            _ => None,
        });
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

    fn from_config(config: CloudConfig, team: Option<String>) -> Result<Self, Refusal> {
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
        let mut url = Url::parse(endpoint).map_err(|_| unavailable("invalid Cloud endpoint"))?;
        url.path_segments_mut()
            .map_err(|_| unavailable("invalid Cloud endpoint"))?
            .pop_if_empty()
            .extend(["api", "teams", team, "themes"]);
        Ok(Self {
            url,
            artifacts: ArtifactUploadClient::new(endpoint, &token),
            token,
            team_id: team.to_owned(),
        })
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
        let background = spec.background_image.take();
        require_scene_size(&spec)?;
        let url = self.entry_url(&spec.name);
        let mut body = json!({"spec": spec, "description": description.unwrap_or_default(), "machine": machine});
        if let Some(path) = background {
            let artifact_id = self.upload_image(ThemeImage::read(Path::new(&path))?)?;
            body["background_image"] = json!({"artifact_id": artifact_id});
        }
        let response: ThemeResponse<LibraryTheme> =
            decode(self.request("PUT", &url).cloud_send_json(body))?;
        Ok(response.theme)
    }

    pub(crate) fn list(&self) -> Result<Vec<LibraryTheme>, Refusal> {
        let response: ListResponse = self.read(&self.url)?;
        Ok(response.themes)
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

    fn upload_image(&self, image: ThemeImage) -> Result<String, Refusal> {
        let size_bytes = image.size_bytes();
        let begun = self
            .artifacts
            .begin_theme_image(&self.team_id, image.mime, size_bytes, &image.sha256)
            .map_err(|_| unavailable("Cloud could not reserve a team theme background upload"))?;
        if !safe_url(&begun.upload_url) {
            return Err(unavailable(
                "Cloud returned an invalid background image upload location",
            ));
        }
        self.artifacts
            .upload(&begun, image.mime, size_bytes, image.bytes.as_slice())
            .map_err(|_| unavailable("could not upload the team theme background image"))?;
        self.artifacts
            .complete(
                &begun.artifact_id,
                &ArtifactDigest {
                    sha256: Some(image.sha256),
                    size_bytes: Some(size_bytes),
                },
            )
            .map_err(|_| {
                unavailable("Cloud could not complete the team theme background upload")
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

fn library_name(name: &str) -> Result<&str, Refusal> {
    checked_name(name, "theme")
}

pub(super) fn checked_name<'a>(name: &'a str, resource: &str) -> Result<&'a str, Refusal> {
    let name = name.trim();
    if matches!(name, "." | "..")
        || !(1..=40).contains(&name.chars().count())
        || name.chars().any(char::is_control)
    {
        return Err(Refusal::new(
            RefusalCode::OutOfBounds,
            format!("give a {resource} name of 1 to 40 characters on one line, other than `.` or `..`"),
        ));
    }
    Ok(name)
}

fn require_scene_size(spec: &ThemeSpec) -> Result<(), Refusal> {
    let Some(scene) = &spec.scene else {
        return Ok(());
    };
    let bytes = scene.len();
    if bytes > MAX_LIBRARY_SCENE_BYTES {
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
                "theme spec with its scene is {bytes} bytes of JSON; the team library cap is {MAX_LIBRARY_SPEC_BYTES} bytes"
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

fn decode<T: DeserializeOwned>(result: Result<ureq::Response, ureq::Error>) -> Result<T, Refusal> {
    decode_for(result, "theme")
}

pub(super) fn decode_for<T: DeserializeOwned>(
    result: Result<ureq::Response, ureq::Error>,
    resource: &str,
) -> Result<T, Refusal> {
    let response = result.map_err(|error| match error {
        ureq::Error::Status(400, _) => Refusal::new(RefusalCode::OutOfBounds, format!("Cloud rejected the {resource} library request; check the name, description, spec and machine label")),
        ureq::Error::Status(401, _) => unavailable(crate::cloud::auth::EXPIRED_MESSAGE),
        ureq::Error::Status(403, _) => unavailable(format!("this Cloud account cannot access the team's {resource} library (HTTP 403)")),
        ureq::Error::Status(404, _) => Refusal::new(RefusalCode::LibraryNotFound, format!("Cloud could not find this entry in the team's {resource} library")),
        ureq::Error::Status(409, _) if resource == "show" => Refusal::new(RefusalCode::LibraryNameTaken, "a saved show already uses that name"),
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
    use crate::theme::{capture::Shots, ops::Themes, store::Author};
    use base64::Engine;
    use wiremock::matchers::{body_bytes, body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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

        if spec.scene.is_none() {
            Mock::given(method("PUT"))
                .and(path("/api/teams/team-a/themes/oversized"))
                .and(auth())
                .respond_with(ResponseTemplate::new(413))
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
            "id": "theme-photo", "name": "Photo", "description": "", "machine": "first",
            "author": {"user_id": "fixture"}, "created_at": "2026-12-07T04:00:00Z",
            "updated_at": "2026-12-07T04:00:00Z", "spec": portable,
            "background_image": {"artifact_id": "photo-1", "mime": "image/png",
                "size_bytes": digest["size_bytes"], "sha256": digest["sha256"]},
        }});
        let entry_path = "/api/teams/team-a/themes/Photo";
        let auth = || header("Authorization", "Bearer fixture-token");
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .and(auth())
            .and(body_json(json!({
                "purpose": "theme_image", "team_id": "team-a", "name": "Commander background",
                "mime": "image/png", "size_bytes": digest["size_bytes"], "sha256": digest["sha256"],
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "artifact_id": "photo-1", "upload_url": format!("{endpoint}/signed/upload?fixture=upload"),
                "required_headers": {"x-object-fixture": "private"},
            })))
            .expect(1).mount(&server).await;
        Mock::given(method("PUT"))
            .and(path("/signed/upload"))
            .and(header("x-object-fixture", "private"))
            .and(header("Content-Type", "image/png"))
            .and(body_bytes(bytes.clone()))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/photo-1/complete"))
            .and(auth())
            .and(body_json(digest.clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT")).and(path(entry_path)).and(auth())
            .and(body_json(json!({"spec": portable, "description": "", "machine": "first", "background_image": attachment})))
            .respond_with(ResponseTemplate::new(201).set_body_json(entry.clone()))
            .expect(1).mount(&server).await;
        Mock::given(method("GET"))
            .and(path(entry_path))
            .and(auth())
            .respond_with(ResponseTemplate::new(200).set_body_json(entry))
            .mount(&server)
            .await;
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

        tokio::task::spawn_blocking(move || {
            let fixture = tempfile::tempdir().unwrap();
            let source = Themes::new(&fixture.path().join("source"));
            let target_root = fixture.path().join("target");
            let target = Themes::new(&target_root);
            let first = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
            let second = ThemeLibrary::new(&endpoint, "fixture-token".into(), "team-a").unwrap();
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
                    None,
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
            let apply = || {
                target.set_from_library(
                    Author::operator(),
                    get(),
                    restored.preview_id.clone(),
                    Some("requested".into()),
                    now,
                )
            };
            assert_eq!(apply().unwrap()["id"], restored.preview_id);
            assert_eq!(std::fs::read(&kept).unwrap(), bytes);
            let mut corrupt = bytes;
            *corrupt.last_mut().unwrap() ^= 1;
            std::fs::write(&kept, corrupt).unwrap();
            assert_eq!(apply().unwrap_err().code, RefusalCode::ImageRefused);
            assert_eq!(target.read(now).unwrap()["revision"], 1);
        })
        .await
        .unwrap();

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
