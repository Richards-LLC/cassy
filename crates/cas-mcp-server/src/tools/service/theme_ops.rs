//! The `theme` tool's handlers. The work is in [`crate::theme::ops`]; this
//! file names the caller, runs it off the async runtime and shapes the result:
//! a text block, structured content, and the four captures as image blocks.

use base64::Engine as _;
use chrono::Utc;
use serde_json::{Value, json};

use crate::cloud::peers::machine_label_for;
use crate::tools::service::imports::*;
use crate::theme::library::{LibraryTheme, ThemeLibrary};
use crate::theme::ops::{Preview, SetRequest, Themes, require_role};
use crate::theme::store::Author;
use crate::theme::{Refusal, RefusalCode, show};

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<Result<T, Refusal>, McpError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| CasService::error(ErrorCode::INTERNAL_ERROR, format!("the theme task failed: {error}")))
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|error| format!("{{\"error\":\"{error}\"}}"))
}

/// A refusal is a tool error whose structured content carries its `code`.
fn refused(refusal: &Refusal) -> CallToolResult {
    let body = serde_json::to_value(refusal).unwrap_or_else(|_| json!({"message": refusal.message}));
    let mut result = CallToolResult::error(vec![ContentBlock::text(pretty(&body))]);
    result.structured_content = Some(body);
    result
}

fn answered(outcome: Result<Value, Refusal>) -> CallToolResult {
    match outcome {
        Ok(value) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(pretty(&value))]);
            result.structured_content = Some(value);
            result
        }
        Err(refusal) => refused(&refusal),
    }
}

/// The preview as the agent sees it: the summary, then each capture as an image.
fn previewed(preview: Preview, library: Option<LibraryTheme>) -> CallToolResult {
    let mut summary = preview.summary();
    let mut images = Vec::new();
    if let Ok(captures) = &preview.captures {
        for capture in captures {
            match std::fs::read(&capture.path) {
                Ok(png) => images.push(ContentBlock::image(base64::engine::general_purpose::STANDARD.encode(png), "image/png".to_string())),
                Err(error) => {
                    images.clear();
                    if let Some(object) = summary.as_object_mut() {
                        object.remove("captures");
                    }
                    summary["captures_unavailable"] = json!({
                        "why": format!("could not read {}: {error}", capture.path.display()),
                        "fix": "preview again",
                    });
                    break;
                }
            }
        }
    }
    if !images.is_empty() {
        summary["images"] = json!("the captures follow as images, in the order of `captures`");
    }
    let mut structured = json!({"preview_id": preview.preview_id, "theme": preview.theme, "report": preview.report});
    if let Some(entry) = library {
        structured["library"] = json!(entry);
        summary["library"] = structured["library"].clone();
    }
    let mut content = vec![ContentBlock::text(pretty(&summary))];
    content.extend(images);
    let mut result = CallToolResult::success(content);
    result.structured_content = Some(structured);
    result
}

/// A spec sent as JSON text is read as the object it spells.
fn spec_object(spec: Value) -> Result<Value, Refusal> {
    match spec {
        Value::String(text) => serde_json::from_str(&text)
            .map_err(|error| Refusal::new(RefusalCode::OutOfBounds, format!("the theme spec is not valid JSON: {error}"))),
        other => Ok(other),
    }
}

impl CasService {
    /// The session's agent name and role. Never taken from the request.
    fn theme_caller(&self) -> Result<Author, McpError> {
        let id = self.inner.get_agent_id()?;
        let agent = self
            .inner
            .open_agent_store()?
            .get(&id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("could not read this session's agent record: {error}")))?;
        Ok(Author { name: agent.name, role: agent.role.to_string() })
    }

    pub(super) async fn theme_read(&self) -> Result<CallToolResult, McpError> {
        Ok(answered(blocking(|| Themes::for_user()?.read(Utc::now())).await?))
    }

    pub(super) async fn theme_preview(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        let spec = match req.spec.map(spec_object) {
            Some(Ok(spec)) => spec,
            Some(Err(refusal)) => return Ok(refused(&refusal)),
            None => {
                let missing = Refusal::new(RefusalCode::OutOfBounds, "preview needs a `spec`; read lists the bounds and an example");
                return Ok(refused(&missing));
            }
        };
        let root = self.inner.cas_root.clone();
        Ok(match blocking(move || Themes::for_project(&root)?.preview(spec, Utc::now())).await? {
            Ok(preview) => previewed(preview, None),
            Err(refusal) => refused(&refusal),
        })
    }

    pub(super) async fn theme_set(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        let author = self.theme_caller()?;
        let request = SetRequest {
            spec: req.spec.is_some(),
            preview_id: req.preview_id,
            history_id: req.history_id,
            colourway: req.colourway,
            intent: req.intent,
        };
        let root = self.inner.cas_root.clone();
        Ok(answered(blocking(move || Themes::for_project(&root)?.set(author, request, Utc::now())).await?))
    }

    pub(super) async fn theme_revert(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        let author = self.theme_caller()?;
        let root = self.inner.cas_root.clone();
        Ok(answered(blocking(move || Themes::for_project(&root)?.revert(author, req.to.as_deref(), Utc::now())).await?))
    }

    pub(super) async fn theme_celebrate(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        let author = self.theme_caller()?;
        let Some(show) = req.show else {
            let missing = Refusal::new(RefusalCode::OutOfBounds, "celebrate needs a `show`; read lists the bounds, the shapes and an example");
            return Ok(refused(&missing));
        };
        Ok(answered(blocking(move || Themes::for_user()?.celebrate(author, show, Utc::now())).await?))
    }

    pub(super) async fn theme_saved_shows(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        let root = self.inner.cas_root.clone();
        if req.action == "list_shows" {
            return Ok(answered(blocking(move || Ok(show::list_saved(Some(&root)))).await?));
        }
        let Some(name) = req.name else {
            return Ok(refused(&Refusal::new(RefusalCode::OutOfBounds, "give the library show's name")));
        };
        if req.action == "play_show" {
            let author = self.theme_caller()?;
            return Ok(answered(blocking(move || {
                show::play_saved(&Themes::for_user()?, Some(&root), author, &name)
            }).await?));
        }
        Ok(answered(blocking(move || match req.action.as_str() {
            "save_show" => show::save(
                &Themes::for_user()?, &root, &name, req.description.as_deref(), req.show,
                req.show_seq, &machine_label_for(&root),
            ),
            "rename_show" => {
                let new_name = req.new_name.as_deref().ok_or_else(|| {
                    Refusal::new(RefusalCode::OutOfBounds, "rename_show needs a new_name")
                })?;
                show::rename_saved(&root, &name, new_name)
            }
            "delete_show" => show::delete_saved(&root, &name),
            _ => unreachable!("theme_saved_shows handles only saved show actions"),
        }).await?))
    }

    pub(super) async fn theme_save(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        if req.spec.is_some() {
            return Ok(refused(&Refusal::new(RefusalCode::PreviewRequired, "preview the spec, then save its preview_id")));
        }
        let root = self.inner.cas_root.clone();
        Ok(answered(blocking(move || {
            let library = ThemeLibrary::for_project(&root)?;
            let spec = Themes::for_user()?.library_spec(req.preview_id.as_deref())?;
            let entry = library.save(spec, req.name.as_deref(), req.description.as_deref(), &machine_label_for(&root))?;
            Ok(json!({"theme": entry}))
        }).await?))
    }

    pub(super) async fn theme_list(&self) -> Result<CallToolResult, McpError> {
        let root = self.inner.cas_root.clone();
        Ok(answered(blocking(move || {
            Ok(json!({"themes": ThemeLibrary::for_project(&root)?.list()?}))
        }).await?))
    }

    pub(super) async fn theme_edit_library(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        let author = self.theme_caller()?;
        let root = self.inner.cas_root.clone();
        Ok(answered(blocking(move || {
            require_role(&author)?;
            let name = req.name.as_deref().ok_or_else(|| {
                Refusal::new(RefusalCode::OutOfBounds, "give the library theme's name")
            })?;
            if req.action == "delete" {
                let mut deleted = Themes::for_user()?.delete_library(&ThemeLibrary::for_project(&root)?, name)?;
                deleted.state = None;
                return Ok(json!(deleted));
            }
            let new_name = req.new_name.as_deref().ok_or_else(|| {
                Refusal::new(RefusalCode::OutOfBounds, "rename needs a new_name")
            })?;
            let renamed = Themes::for_user()?.rename_library(&ThemeLibrary::for_project(&root)?, name, new_name)?;
            Ok(json!({"theme": renamed.theme, "warning": renamed.warning}))
        }).await?))
    }

    pub(super) async fn theme_apply_from_library(&self, req: ThemeRequest) -> Result<CallToolResult, McpError> {
        if req.spec.is_some() {
            return Ok(refused(&Refusal::new(RefusalCode::PreviewRequired, "preview the library theme by name, then apply using its local preview_id")));
        }
        let Some(name) = req.name else {
            return Ok(refused(&Refusal::new(RefusalCode::OutOfBounds, "give the library theme's name")));
        };
        let root = self.inner.cas_root.clone();
        if let Some(preview_id) = req.preview_id {
            let author = self.theme_caller()?;
            return Ok(answered(blocking(move || {
                let entry = ThemeLibrary::for_project(&root)?.get(&name)?;
                Themes::for_user()?.set_from_library(author, entry.content, Some(entry.metadata.id), preview_id, req.intent, Utc::now())
            }).await?));
        }
        Ok(match blocking(move || {
            let library = ThemeLibrary::for_project(&root)?;
            let entry = library.get(&name)?;
            let preview = Themes::for_user()?.preview_library(&library, entry.content, Utc::now())?;
            Ok((preview, entry.metadata))
        }).await? {
            Ok((preview, entry)) => previewed(preview, Some(entry)),
            Err(refusal) => refused(&refusal),
        })
    }
}
