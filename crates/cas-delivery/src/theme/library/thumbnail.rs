//! A saved theme's gallery pictures: one compact still of the desktop page
//! for each scheme. They decorate an entry and never decide whether it saves,
//! reads or applies.

use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::transfer::{LibraryFile, ThemeFile};
use super::{LibrarySpec, LibraryTheme, ThemeLibrary};
use crate::artifacts::cloud::ThemeArtifact;
use crate::theme::{Scheme, SchemePair, capture};

/// Half the desktop capture: sharp on a gallery card at twice its density.
const SIZE: (u32, u32) = (640, 400);
const QUALITY: u8 = 82;
/// Far above any picture [`compact`] makes, and far below a background.
const MAX_BYTES: u64 = 1024 * 1024;

/// The picture's bytes and media type.
pub type Thumbnail = (Vec<u8>, String);

/// A capture as a gallery picture, or nothing when it does not decode.
pub(in crate::theme) fn compact(capture: &[u8]) -> Option<ThemeFile> {
    let small = image::load_from_memory(capture).ok()?.thumbnail(SIZE.0, SIZE.1).into_rgb8();
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, QUALITY).encode_image(&small).ok()?;
    Some(ThemeFile::new(bytes, "image/jpeg"))
}

/// Both pictures from a preview folder's desktop captures, or nothing when
/// the preview was pruned or never photographed.
pub(super) fn from_preview(folder: &Path) -> Option<SchemePair<ThemeFile>> {
    let picture = |scheme| compact(&std::fs::read(capture::desktop_still(folder, scheme)).ok()?);
    Some(SchemePair { light: picture(Scheme::Light)?, dark: picture(Scheme::Dark)? })
}

/// An entry written before thumbnails, or by a Cloud that describes them some
/// other way, reads as having none.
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
