//! Presentation only. The registered caller's upstream policy, tool status
//! and raw proxy API all run before previews are made.
use base64::{Engine, engine::general_purpose::STANDARD};
use cas_runtime::tool_preview::{preview_text, private_directory, text_budget};
use cmcp_core::ImageResult;
use image::{ImageReader, Limits, codecs::jpeg::JpegEncoder};
use std::io::{self, Cursor};

/// Separate from text so an error log can't crowd out a screenshot or vice versa.
const IMAGE_BASE64_BUDGET: usize = 128 * 1024;

pub(super) struct Preview {
    budget: Option<usize>,
    requested: Option<usize>,
}

impl Preview {
    pub(super) fn new(requested: Option<usize>) -> Self {
        Self {
            budget: text_budget(),
            requested,
        }
    }

    // A factory preview needs the whole result before applying max_length.
    pub(super) fn upstream_limit(&self) -> Option<usize> {
        if self.budget.is_some() {
            None
        } else {
            self.requested
        }
    }

    pub(super) fn apply(&self, text: &mut String, images: &mut Vec<ImageResult>) {
        let Some(budget) = self.budget else { return };
        let total: usize = images.iter().map(|img| img.data.len()).sum();
        let mut notice = String::new();
        if total > IMAGE_BASE64_BUDGET {
            match preview_images(images) {
                Ok((previews, path)) => {
                    let kept: usize = previews.iter().map(|img| img.data.len()).sum();
                    tracing::info!(
                        original_bytes = total,
                        inline_bytes = kept,
                        "tool image preview (base64)"
                    );
                    notice = format!(
                        "\n{} of {} images shown, {kept} of {total} base64 bytes. Originals at {}",
                        previews.len(),
                        images.len(),
                        path.display()
                    );
                    *images = previews;
                }
                Err(error) => {
                    tracing::warn!(%error, "could not save tool images, keeping originals")
                }
            }
        }
        let limit = budget
            .min(self.requested.unwrap_or(budget))
            .saturating_sub(notice.len());
        if let Some(preview) = preview_text(text, limit) {
            *text = preview;
        }
        text.push_str(&notice);
    }
}

fn preview_images(images: &[ImageResult]) -> io::Result<(Vec<ImageResult>, std::path::PathBuf)> {
    let dir = private_directory()?;
    let mut remaining = IMAGE_BASE64_BUDGET;
    let mut previews = Vec::new();
    let mut original = dir.path().to_path_buf();
    for (index, img) in images.iter().enumerate() {
        let ext = match img.mime_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            _ => "bin",
        };
        let name = format!("image-{}", index + 1);
        let Ok(bytes) = STANDARD.decode(&img.data) else {
            std::fs::write(dir.path().join(format!("{name}.base64")), &img.data)?;
            continue;
        };
        let path = dir.path().join(format!("{name}.{ext}"));
        std::fs::write(&path, &bytes)?;
        if images.len() == 1 {
            original = path;
        }
        let preview = if img.data.len() <= remaining {
            ImageResult {
                data: img.data.clone(),
                mime_type: img.mime_type.clone(),
            }
        } else if let Some(data) = thumbnail(&bytes, remaining) {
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
    let _ = dir.keep();
    Ok((previews, original))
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
