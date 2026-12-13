//! Team-scoped Commander theme library in Cassy Cloud.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use url::Url;

use crate::cloud::{CloudConfig, auth::CloudRequestExt, mutation_request};

use super::{Refusal, RefusalCode, ThemeSpec};

const TIMEOUT: Duration = Duration::from_secs(10);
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
    pub spec: ThemeSpec,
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
        Ok(Self { url, token })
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
        require_portable(&spec)?;
        let url = self.entry_url(&spec.name);
        let response: ThemeResponse<LibraryTheme> = decode(
            self.request("PUT", &url)
                .cloud_send_json(json!({"spec": spec, "description": description.unwrap_or_default(), "machine": machine})),
        )?;
        Ok(response.theme)
    }

    pub(crate) fn list(&self) -> Result<Vec<LibraryTheme>, Refusal> {
        let response: ListResponse = self.read(&self.url)?;
        Ok(response.themes)
    }

    pub(crate) fn get(&self, name: &str) -> Result<LibraryThemeSpec, Refusal> {
        let response: ThemeResponse<LibraryThemeSpec> =
            self.read(&self.entry_url(library_name(name)?))?;
        require_scene_size(&response.theme.spec)?;
        Ok(response.theme)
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

pub(super) fn require_portable(spec: &ThemeSpec) -> Result<(), Refusal> {
    if spec.background_image.is_some() {
        return Err(local_background());
    }
    require_scene_size(spec)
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

pub(super) fn local_background() -> Refusal {
    Refusal::new(
        RefusalCode::ImageRefused,
        "a library theme cannot use a machine-local background_image path; use a data image in CSS",
    )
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
    use wiremock::matchers::{body_json, header, method, path};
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
            let loaded = second_machine.get(name).unwrap().spec;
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
