//! Handles belong to one MCP service and the registered caller's scope.
//! Proxy responses never go to disk under the factory's shared Unix account.
use super::{CallToolResult, CasService, ContentBlock, McpError};
use base64::{Engine, engine::general_purpose::STANDARD};
use cas_runtime::tool_preview::{head_tail, text_budget};
use cmcp_core::{ExecuteResult, ImageResult, ProxyCaller};
use image::{ImageReader, Limits, codecs::jpeg::JpegEncoder};
use std::{collections::VecDeque, io::Cursor, sync::Mutex};

const IMAGE_BASE64_BUDGET: usize = 128 * 1024;
const RETAINED_BYTES: usize = 64 * 1024 * 1024;
type Response = Result<CallToolResult, McpError>;

struct Original {
    handle: String,
    owner: ProxyCaller,
    response: Response,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Originals(Mutex<VecDeque<Original>>);

impl Originals {
    fn save(&self, owner: ProxyCaller, response: Response, bytes: usize) -> String {
        let handle = format!("cas-output:{}", uuid::Uuid::new_v4());
        let mut entries = self.0.lock().unwrap();
        let mut total = entries.iter().map(|entry| entry.bytes).sum::<usize>() + bytes;
        // Keep the latest result even when it alone exceeds the retention budget.
        while entries.len() >= 64 || total > RETAINED_BYTES {
            let Some(old) = entries.pop_front() else {
                break;
            };
            total -= old.bytes;
        }
        entries.push_back(Original {
            handle: handle.clone(),
            owner,
            response,
            bytes,
        });
        handle
    }

    pub(super) fn read(&self, caller: &ProxyCaller, handle: &str) -> Response {
        let entries = self.0.lock().unwrap();
        let Some(entry) = entries
            .iter()
            .find(|e| e.handle == handle && e.owner == *caller)
        else {
            return Err(McpError::invalid_params(
                "Output unavailable for this session and task scope",
                None,
            ));
        };
        entry.response.clone()
    }
}

pub(super) struct Preview<'a> {
    service: &'a CasService,
    caller: Option<ProxyCaller>,
    budget: Option<usize>,
    requested: Option<usize>,
}

impl<'a> Preview<'a> {
    pub(super) fn new(
        service: &'a CasService,
        caller: Option<ProxyCaller>,
        requested: Option<usize>,
    ) -> Self {
        Self {
            service,
            caller,
            budget: text_budget().map(|b| b.min(requested.unwrap_or(b))),
            requested,
        }
    }

    pub(super) fn upstream_limit(&self) -> Option<usize> {
        if self.budget.is_some() {
            None
        } else {
            self.requested
        }
    }

    fn save(self, response: Response, bytes: usize) -> Result<String, McpError> {
        // Execute captures authority before dispatch. Search needs registration
        // only when its catalog requires a retrieval handle.
        let caller = match self.caller {
            Some(caller) => caller,
            None => self.service.proxy_caller()?,
        };
        Ok(self.service.proxy_originals.save(caller, response, bytes))
    }

    pub(super) fn result(self, result: ExecuteResult) -> Response {
        let ExecuteResult {
            text,
            images,
            is_error,
            first_failed_call,
        } = result;
        let response = |text: String, images: Vec<ImageResult>| {
            let mut content = vec![ContentBlock::text(text)];
            content.extend(
                images
                    .into_iter()
                    .map(|i| ContentBlock::image(i.data, i.mime_type)),
            );
            if is_error {
                CallToolResult::error(content)
            } else {
                CallToolResult::success(content)
            }
        };
        let total: usize = images.iter().map(|img| img.data.len()).sum();
        let Some(budget) = self
            .budget
            .filter(|&b| text.len() > b || total > IMAGE_BASE64_BUDGET)
        else {
            return Ok(response(text, images));
        };
        let previews = preview_images(&images);
        let kept: usize = previews.iter().map(|i| i.data.len()).sum();
        let mut notice = format!("\n… {} text bytes", text.len());
        if let Some(index) = first_failed_call {
            notice.push_str(&format!(", batch call {index} failed"));
        }
        if total > 0 {
            notice.push_str(&format!(
                ", {} of {} images shown, {kept} of {total} base64 bytes",
                previews.len(),
                images.len()
            ));
        }
        let bytes = text.len() + total;
        let handle = self.save(Ok(response(text.clone(), images)), bytes)?;
        notice.push_str(&format!(". Full result: mcp_execute code={handle}\n"));
        Ok(response(head_tail(&text, budget, &notice), previews))
    }

    pub(super) fn error(self, error: McpError) -> Response {
        let Some(budget) = self.budget else {
            return Err(error);
        };
        // Count the wire envelope: message and data can duplicate diagnostics,
        // and JSON escaping can expand both.
        let bytes = serde_json::to_vec(&error).unwrap().len();
        if bytes <= budget {
            return Err(error);
        }
        let mut short = McpError {
            code: error.code,
            message: "".into(),
            data: error.data.as_ref().and_then(|data| {
                let code = data.get("code")?.as_i64()?;
                let mut summary = serde_json::json!({"code": code});
                if let Some(reason) = data
                    .pointer("/data/code")
                    .filter(|v| v.to_string().len() <= 96)
                {
                    summary["data"] = serde_json::json!({"code": reason});
                }
                Some(summary)
            }),
        };
        let message = error.message.clone();
        let handle = self.save(Err(error), bytes)?;
        let notice = format!("\n… {bytes} error bytes. Full error: mcp_execute code={handle}\n");
        let mut limit = budget.saturating_sub(serde_json::to_vec(&short).unwrap().len() + 4);
        loop {
            short.message = head_tail(&message, limit, &notice).into();
            let size = serde_json::to_vec(&short).unwrap().len();
            if size <= budget || limit <= notice.len() {
                return Err(short);
            }
            limit = (limit / 2).max(notice.len());
        }
    }
}

fn preview_images(images: &[ImageResult]) -> Vec<ImageResult> {
    let mut remaining = IMAGE_BASE64_BUDGET;
    let mut previews = Vec::new();
    for img in images {
        let preview = if img.data.len() <= remaining {
            ImageResult {
                data: img.data.clone(),
                mime_type: img.mime_type.clone(),
            }
        } else if let Some(data) = STANDARD
            .decode(&img.data)
            .ok()
            .and_then(|bytes| thumbnail(&bytes, remaining))
        {
            ImageResult {
                data,
                mime_type: "image/jpeg".into(),
            }
        } else {
            continue;
        };
        remaining -= preview.data.len();
        previews.push(preview);
    }
    previews
}

fn thumbnail(bytes: &[u8], budget: usize) -> Option<String> {
    if budget < 4096 {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let mut edge = image.width().max(image.height()).min(1280);
    loop {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 82)
            .encode_image(&image.thumbnail(edge, edge).to_rgb8())
            .ok()?;
        if jpeg.len().div_ceil(3) * 4 <= budget {
            return Some(STANDARD.encode(jpeg));
        }
        if edge <= 320 {
            return None;
        }
        edge = edge * 3 / 4;
    }
}
