//! Team-scoped Commander theme library in Cassy Cloud.

mod manifest;
mod transfer;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::Url;

use crate::artifacts::cloud::{ArtifactUploadClient, UploadFailure, UploadStep};
use cas_cloud::{CloudConfig, auth::CloudRequestExt, mutation_request};

use super::{Refusal, RefusalCode};
use super::store::autosave::is_staging_name;
pub use manifest::{LibraryDraft, LibrarySpec};
pub use transfer::kept_image;
pub(super) use transfer::{ThemeFile, ThemeFiles};

const TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_LIBRARY_SCENE_BYTES: usize = 64 * 1024;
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
struct WireEntry {
    #[serde(flatten)]
    metadata: LibraryTheme,
    #[serde(flatten)]
    content: serde_json::Value,
}

pub(super) struct SaveCandidate {
    pub metadata: LibraryTheme,
    pub content: Option<LibrarySpec>,
    pub inline_scene: bool,
}

/// Cloud serializes 1.0 as 1, including inside skin keyframes. Only normalize
/// bounded settings for comparison. Keep file metadata and stored IDs exact.
pub(super) fn normalize_settings(surface: &mut BTreeMap<String, Value>, parts: &mut BTreeMap<String, BTreeMap<String, Value>>) {
    fn normalize(value: &mut Value) {
        match value {
            Value::Array(array) => array.iter_mut().for_each(normalize),
            Value::Object(map) => map.values_mut().for_each(normalize),
            Value::Number(n) if n.is_f64() => {
                if let Some(number) = n.as_f64().filter(|&v| f64::from(v as i32) == v) {
                    *n = (number as i32).into();
                }
            }
            _ => {}
        }
    }
    surface.values_mut().chain(parts.values_mut().flat_map(BTreeMap::values_mut)).for_each(normalize);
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
        draft: impl Into<LibraryDraft>,
        name: Option<&str>,
        description: Option<&str>,
        machine: &str,
    ) -> Result<LibraryTheme, Refusal> {
        let mut draft = draft.into();
        draft.prepare(name)?;
        self.put_spec(&draft.spec.name, &draft, description, machine, false)
    }

    fn require_asset_support(&self, autosave: bool) -> Result<(), Refusal> {
        // Older servers silently discard additional top-level fields on PUT.
        let result = self.request("GET", &self.url).cloud_call();
        let list: serde_json::Value = if autosave { decode_autosave(result) } else { decode(result) }?;
        if list["capabilities"]["scene_assets"] != true {
            return Err(unavailable("This Cloud library does not yet support scene files or paired backgrounds."));
        }
        Ok(())
    }

    pub(super) fn put_spec(
        &self,
        name: &str,
        draft: &LibraryDraft,
        description: Option<&str>,
        machine: &str,
        autosave: bool,
    ) -> Result<LibraryTheme, Refusal> {
        let manifest = draft.upload(self, autosave)?;
        let mut body = json!(manifest);
        body["description"] = json!(description.unwrap_or_default());
        body["machine"] = json!(machine);
        let result = self.request("PUT", &self.entry_url(name)).cloud_send_json(body);
        let response: ThemeResponse<WireEntry> = if autosave { decode_autosave(result) } else { decode(result) }?;
        if manifest.rich()
            && serde_json::from_value::<LibrarySpec>(response.theme.content).map(LibrarySpec::normalized).ok()
                != Some(manifest.normalized())
        {
            return Err(unavailable("Cloud did not confirm the complete team theme and its files"));
        }
        Ok(response.theme.metadata)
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
        let result = decode_autosave::<ThemeResponse<WireEntry>>(
            self.request("GET", &self.entry_url(name)).cloud_call(),
        );
        match result {
            Ok(response) => self.candidate(response.theme).map(Some),
            Err(error) if error.code == RefusalCode::LibraryNotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn candidate(&self, entry: WireEntry) -> Result<SaveCandidate, Refusal> {
        // An unreadable entry still occupies its name and can be deleted.
        // A transient failure must retry instead of creating a duplicate.
        let mut content = serde_json::from_value::<LibrarySpec>(entry.content).ok();
        let inline_scene = content.as_ref().is_some_and(|spec| spec.spec.scene.is_some());
        if let Some(spec) = content.as_mut()
            && let Err(error) = spec.resolve(self)
        {
            match error.code {
                RefusalCode::LibrarySpecTooLarge | RefusalCode::ImageRefused | RefusalCode::OutOfBounds => content = None,
                _ => return Err(error),
            }
        }
        Ok(SaveCandidate { metadata: entry.metadata, content, inline_scene })
    }

    pub fn get(&self, name: &str) -> Result<LibraryThemeSpec, Refusal> {
        self.read_entry(name, None)
    }

    pub(super) fn read_entry(&self, name: &str, rename: Option<&str>) -> Result<LibraryThemeSpec, Refusal> {
        let mut response: ThemeResponse<LibraryThemeSpec> =
            self.read(&self.entry_url(library_name(name)?))?;
        if let Some(new_name) = rename {
            // Size the wire spec before resolving a separately stored scene.
            let mut proposed = response.theme.content.spec.clone();
            new_name.clone_into(&mut proposed.name);
            manifest::require_wire_size(&proposed)?;
        }
        response.theme.content.resolve(self)?;
        Ok(response.theme)
    }

    pub(super) fn rename(&self, name: &str, new_name: &str) -> Result<LibraryThemeSpec, Refusal> {
        let request = self.request("PATCH", &self.entry_url(library_name(name)?));
        let mut response: ThemeResponse<LibraryThemeSpec> =
            decode(request.cloud_send_json(json!({"name": library_name(new_name)?})))?;
        response.theme.content.resolve(self)?;
        Ok(response.theme)
    }

    pub(super) fn publish_save(&self, stage: &str, name: &str) -> Result<SaveCandidate, Refusal> {
        let response: ThemeResponse<WireEntry> = decode_autosave(
            self.request("PATCH", &self.entry_url(stage)).cloud_send_json(json!({"name": name})),
        )?;
        self.candidate(response.theme)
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
        Err(ureq::Error::Status(422, _)) => Err(image_refused("Cloud refused a team theme file.")),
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
        ureq::Error::Status(409, response) => {
            if response.into_json::<Value>().is_ok_and(|body| body["error"] == "concurrent_update") {
                unavailable(format!("the saved {resource} changed during the rename. Try again."))
            } else {
                Refusal::new(RefusalCode::LibraryNameTaken, format!("a saved {resource} already uses that name"))
            }
        }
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
    use crate::theme::ThemeSpec;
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
                    serde_json::to_vec(&ThemeSpec { scene: None, ..spec.clone() }).unwrap().len()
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
