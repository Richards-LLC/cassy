use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::transfer::{LibraryFile, ThemeFile};
use super::{LibrarySpec, LibraryTheme, ThemeLibrary};
use crate::artifacts::cloud::ThemeArtifact;
use crate::theme::{Scheme, SchemePair, capture};

const SIZE: (u32, u32) = (640, 400);
const QUALITY: u8 = 82;
const MAX_BYTES: u64 = 1024 * 1024;

/// The picture's bytes and media type.
pub type Thumbnail = (Vec<u8>, String);

pub(in crate::theme) fn compact(capture: &[u8]) -> Option<ThemeFile> {
    let small = image::load_from_memory(capture).ok()?.thumbnail(SIZE.0, SIZE.1).into_rgb8();
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, QUALITY).encode_image(&small).ok()?;
    Some(ThemeFile::new(bytes, "image/jpeg"))
}

pub(super) fn from_preview(folder: &Path) -> Option<SchemePair<ThemeFile>> {
    let picture = |scheme| compact(&std::fs::read(capture::desktop_still(folder, scheme)).ok()?);
    Some(SchemePair { light: picture(Scheme::Light)?, dark: picture(Scheme::Dark)? })
}

pub(super) fn lenient<'de, D: Deserializer<'de>>(input: D) -> Result<Option<SchemePair<LibraryFile>>, D::Error> {
    Ok(serde_json::Value::deserialize(input).ok().and_then(|value| serde_json::from_value(value).ok()))
}

impl LibraryTheme {
    /// Names this version of the entry's pictures: a save or a rename makes a new one.
    pub fn thumbnail_key(&self) -> String {
        let digest = Sha256::new().chain_update(&self.id).chain_update([0]).chain_update(&self.updated_at).finalize();
        hex::encode(&digest[..8])
    }
}

impl LibrarySpec {
    /// The picture saved with this entry for `scheme`, checked against the
    /// team's record of it. Nothing when the entry has none or it fails a check.
    pub fn saved_thumbnail(&self, library: &ThemeLibrary, scheme: Scheme) -> Option<Thumbnail> {
        let pair = self.thumbnails.as_ref()?;
        let file = match scheme {
            Scheme::Light => &pair.light,
            Scheme::Dark => &pair.dark,
        };
        if file.size_bytes > MAX_BYTES || file.validate(&library.team_id, ThemeArtifact::Image, false).is_err() {
            return None;
        }
        let picture = library.download(file, ThemeArtifact::Image, false).ok()?;
        Some((picture.bytes, picture.mime))
    }
}
