//! Only a local preview resolves paths. The store keeps source and descriptors,
//! and the opaque child alone receives the bytes, with no asset URL to fetch.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use super::{MAX_SCENE_BYTES, Refusal, RefusalCode, SceneAsset, SolvedTheme, ThemeSpec, css};
use crate::artifacts::paths::{open_beneath, open_project_file};

const MAX_ASSETS: usize = 32;
pub(super) const MAX_BYTES: usize = 16 * 1024 * 1024;
const GEOMETRY: &str = "application/octet-stream";
pub(super) type Bundle = BTreeMap<String, (SceneAsset, Vec<u8>)>;

fn refused(reason: impl Into<String>) -> Refusal {
    Refusal::new(RefusalCode::OutOfBounds, reason)
}

pub(super) fn require_resolved(spec: &ThemeSpec) -> Result<(), Refusal> {
    if spec.scene_file.is_some() || !spec.scene_assets.is_empty() {
        return Err(refused("Only a local theme preview can read scene_file and scene_assets."));
    }
    Ok(())
}

pub(super) fn check_names<T>(assets: &BTreeMap<String, T>) -> Result<(), Refusal> {
    if assets.len() > MAX_ASSETS {
        return Err(refused("A scene can have at most 32 assets."));
    }
    for name in assets.keys() {
        if !(1..=64).contains(&name.len()) || name == "." || name.contains("..")
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err(refused("Use flat asset names of 1 to 64 ASCII letters, digits, dots, underscores or dashes. Avoid . and .. paths."));
        }
    }
    Ok(())
}

fn bounded(file: File, limit: usize) -> Option<Vec<u8>> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(1..=limit as u64).contains(&meta.len()) {
        return None;
    }
    let mut data = Vec::with_capacity(meta.len() as usize + 1);
    file.take(meta.len() + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 == meta.len()).then_some(data)
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase()
}

const TYPES: &[(&str, &str)] = &[
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("ktx2", "image/ktx2"),
    ("glb", "model/gltf-binary"),
    ("woff2", "font/woff2"),
    ("json", "application/json"),
    ("bin", GEOMETRY),
];

fn mime(ext: &str) -> Option<&'static str> {
    TYPES.iter().find(|(suffix, _)| *suffix == ext).map(|(_, kind)| *kind)
}

pub(super) fn allowed_type(kind: &str) -> bool {
    TYPES.iter().any(|(_, mime)| *mime == kind)
}

fn still_webp(bytes: &[u8]) -> bool {
    if css::still_image(bytes) != Ok("image/webp") {
        return false;
    }
    let mut chunks = &bytes[12..];
    let mut still = false;
    while let Some(header) = chunks.get(..8) {
        match &header[..4] {
            b"ANIM" | b"ANMF" => return false,
            b"VP8 " | b"VP8L" => still = true,
            _ => {}
        }
        let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        let Some(rest) = chunks.get(len.saturating_add(8 + len % 2)..) else { return false };
        chunks = rest;
    }
    still && chunks.is_empty()
}

fn still_avif(bytes: &[u8]) -> bool {
    if bytes.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let Some(brands) = bytes.get(8..size).filter(|b| b.len() >= 8 && b.len() % 4 == 0) else {
        return false;
    };
    // Check the major brand AND compatible brands. A sequence may carry
    // both avif (its primary still) and avis or msf1 (its timed track).
    let mut still = false;
    for brand in std::iter::once(&brands[..4]).chain(brands[8..].chunks_exact(4)) {
        match brand {
            b"avis" | b"msf1" => return false,
            b"avif" => still = true,
            _ => {}
        }
    }
    // A timed track lives in a movie box even if the writer omitted avis.
    let mut boxes = &bytes[size..];
    while let Some(header) = boxes.get(..8) {
        if &header[4..] == b"moov" {
            return false;
        }
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        if len == 0 {
            return still; // This final box spans the remainder.
        }
        let Some(rest) = boxes.get(len..).filter(|_| len >= 8) else { return false };
        boxes = rest;
    }
    still && boxes.is_empty()
}

pub(super) fn valid(kind: &str, bytes: &[u8]) -> bool {
    match kind {
        "image/png" | "image/jpeg" | "image/webp" => {
            // A still header and a matching digest can both describe a file
            // with no pixel data. Use the same bounded decoder as the plates.
            let still = if kind == "image/webp" { still_webp(bytes) } else { css::still_image(bytes) == Ok(kind) };
            still && image::load_from_memory(bytes).is_ok()
        }
        "image/avif" => still_avif(bytes),
        "image/ktx2" => bytes.starts_with(b"\xabKTX 20\xbb\r\n\x1a\n"),
        "font/woff2" => bytes.starts_with(b"wOF2"),
        "model/gltf-binary" => bytes.starts_with(b"glTF\x02\0\0\0")
            && bytes.get(8..12) == Some(&(bytes.len() as u32).to_le_bytes())
            && bytes.get(16..20) == Some(b"JSON"),
        "application/json" => std::str::from_utf8(bytes).is_ok_and(|text| {
            serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
        }),
        GEOMETRY => bytes.len() > 8 && bytes.starts_with(b"\x89GEO")
            && u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize == bytes.len() - 8,
        _ => false,
    }
}

fn id(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..8])
}

pub(super) fn read(spec: &mut ThemeSpec, project: Option<&Path>) -> Result<Bundle, Refusal> {
    if spec.scene.is_some() && spec.scene_file.is_some() {
        return Err(refused("Give either scene or scene_file."));
    }
    if spec.scene.is_none() && spec.scene_file.is_none() && !spec.scene_assets.is_empty() {
        return Err(refused("scene_assets needs a scene or scene_file."));
    }
    check_names(&spec.scene_assets)?;
    let open = |path: &str| {
        let root = project.ok_or_else(|| refused("Preview local scene files from a project."))?;
        open_project_file(root, Path::new(path), None)
            .map_err(|_| refused("Give an absolute file path within this project's write roots."))
    };
    if let Some(path) = spec.scene_file.take() {
        let (target, file) = open(&path)?;
        if !matches!(extension(&target).as_str(), "htm" | "html") {
            return Err(refused("scene_file needs an HTML file."));
        }
        let bytes = bounded(file, MAX_SCENE_BYTES)
            .ok_or_else(|| refused(format!("scene_file must be a regular file of 1 to {MAX_SCENE_BYTES} bytes.")))?;
        spec.scene = Some(String::from_utf8(bytes).map_err(|_| refused("scene_file must contain UTF-8."))?);
    }
    let mut bundle = Bundle::new();
    let mut remaining = MAX_BYTES;
    for (name, path) in std::mem::take(&mut spec.scene_assets) {
        let (target, file) = open(&path)?;
        let unsupported = || refused(format!("Scene asset {name} has an unsupported or mismatched type. Use still images, KTX2, GLB, JSON, binary geometry or WOFF2."));
        let kind = mime(&extension(&target)).ok_or_else(unsupported)?;
        let bytes = bounded(file, remaining)
            .ok_or_else(|| refused("Scene assets must be nonempty regular files totaling at most 16 MiB."))?;
        // The name is a lookup key. The real target supplies the extension.
        if !valid(kind, &bytes) {
            if kind == GEOMETRY {
                return Err(refused(format!("For {name}, start the .bin file with hex 89 47 45 4F, then the nonzero payload length as a little-endian u32, then exactly that many bytes.")));
            }
            return Err(unsupported());
        }
        remaining -= bytes.len();
        let asset = SceneAsset { id: id(&bytes), media_type: kind.to_owned(), bytes: bytes.len() };
        bundle.insert(name, (asset, bytes));
    }
    Ok(bundle)
}

pub(super) fn keep(dir: &Path, bundle: Bundle) -> Result<BTreeMap<String, SceneAsset>, Refusal> {
    let folder = dir.join("assets");
    let mut kept = BTreeMap::new();
    if bundle.is_empty() {
        return Ok(kept);
    }
    let failed = |_| Refusal::new(RefusalCode::HubStateUnwritable, "Could not store scene assets.");
    std::fs::create_dir_all(&folder).map_err(failed)?;
    if !std::fs::symlink_metadata(&folder).map_err(failed)?.is_dir() {
        return Err(refused("The scene asset store must be a directory."));
    }
    for (name, (asset, bytes)) in bundle {
        let mut temp = tempfile::NamedTempFile::new_in(&folder).map_err(failed)?;
        temp.write_all(&bytes).map_err(failed)?;
        temp.persist(folder.join(&asset.id)).map_err(|e| failed(e.error))?;
        kept.insert(name, asset);
    }
    Ok(kept)
}

/// Recheck even saved descriptors and cap actual reads prior to every apply
/// and render. Never derive a path from an author-chosen asset name.
pub(super) fn verified(
    dir: &Path,
    theme: &SolvedTheme,
    mut visit: impl FnMut(&str, &str, &[u8]),
) -> Result<(), Refusal> {
    check_names(&theme.scene_assets)?;
    let mut remaining = MAX_BYTES;
    for (name, asset) in &theme.scene_assets {
        let changed = || refused(format!("Scene asset {name} is missing or changed. Preview the scene again."));
        if theme.scene.is_none() || asset.id.len() != 16 || !asset.id.bytes().all(|b| b.is_ascii_hexdigit())
            || asset.bytes > remaining
        {
            return Err(changed());
        }
        let file = open_beneath(dir, &Path::new("assets").join(&asset.id)).map_err(|_| changed())?;
        let bytes = bounded(file, asset.bytes).ok_or_else(changed)?;
        if bytes.len() != asset.bytes || id(&bytes) != asset.id || !valid(&asset.media_type, &bytes) {
            return Err(changed());
        }
        remaining -= bytes.len();
        visit(name, &asset.media_type, &bytes);
    }
    Ok(())
}

/// Where a script can go without changing how the browser parses the rest:
/// just before the first start tag other than html or head. Everything ahead
/// of that tag stays in the HTML tokenizer's data state, and a script there
/// joins the head or body the browser already had to open. Shared themes supply
/// this HTML, so each search ends where the scan resumes and none reads ahead.
pub(super) fn script_point(html: &[u8]) -> Option<usize> {
    let mut at = 0;
    loop {
        at += html[at..].iter().position(|&b| b == b'<')?;
        let rest = &html[at + 1..];
        let closing = rest.starts_with(b"/");
        let name = &rest[usize::from(closing)..];
        if name.first().is_some_and(u8::is_ascii_alphabetic) {
            let len = name.iter().position(|b| b.is_ascii_whitespace() || b"/>".contains(b))?;
            let name = &name[..len];
            if !closing && !name.eq_ignore_ascii_case(b"html") && !name.eq_ignore_ascii_case(b"head") {
                return Some(at);
            }
            at = tag_end(html, at + 1 + usize::from(closing) + len)?;
        } else if rest.starts_with(b"!-->") {
            at += 5;
        } else if rest.starts_with(b"!--->") {
            at += 6;
        } else if rest.starts_with(b"!--") {
            let text = &rest[3..];
            at += 4 + (0..text.len()).find_map(|i| {
                [&b"-->"[..], b"--!>"].into_iter().find(|end| text[i..].starts_with(end)).map(|end| i + end.len())
            })?;
        } else if closing || rest.starts_with(b"!") || rest.starts_with(b"?") {
            at += 2 + rest.iter().position(|&b| b == b'>')?;
        } else {
            at += 1;
        }
    }
}

/// The end of a tag whose name stops at `at`. Quotes hide a `>` only in an
/// attribute's value.
fn tag_end(html: &[u8], mut at: usize) -> Option<usize> {
    let mut named = false;
    loop {
        match *html.get(at)? {
            b'>' => return Some(at + 1),
            b'=' if named => {
                named = false;
                at += 1;
                at += html[at..].iter().position(|b| !b.is_ascii_whitespace())?;
                at += match html[at] {
                    quote @ (b'"' | b'\'') => html[at + 1..].iter().position(|&b| b == quote)? + 2,
                    _ => html[at..].iter().position(|&b| b == b'>' || b.is_ascii_whitespace())?,
                };
            }
            byte => {
                named = byte != b'/' && (named || !byte.is_ascii_whitespace());
                at += 1;
            }
        }
    }
}

/// Only the opaque document includes this inert table. Names and MIME types
/// have closed alphabets and base64 cannot contain a closing script tag. Both
/// scripts remove themselves, so the authored document is all that remains.
pub(super) fn document(dir: &Path, theme: &SolvedTheme) -> Result<Option<String>, Refusal> {
    if theme.scene_assets.is_empty() {
        return Ok(theme.scene.clone());
    }
    let mut table = String::from(r#"<script type="application/json">["#);
    verified(dir, theme, |name, media_type, bytes| {
        write!(table, r#"["{name}","{media_type}",""#).unwrap();
        STANDARD.encode_string(bytes, &mut table);
        table.push_str("\"],");
    })?;
    table.pop();
    table.push_str(r#"]</script><script>(() => {
const table = document.currentScript.previousElementSibling;
const assets = window.sceneAssets = Object.create(null);
for (const [name, mediaType, data] of JSON.parse(table.textContent)) {
    const raw = atob(data).slice(mediaType === "application/octet-stream" ? 8 : 0);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    assets[name] = { mediaType, bytes };
}
table.remove();
document.currentScript.remove();
})();</script>"#);
    let mut html = theme.scene.clone().expect("verified bundle has a scene");
    // Without such a tag the scene has no script to read the assets.
    if let Some(at) = script_point(html.as_bytes()) {
        html.insert_str(at, &table);
    }
    Ok(Some(html))
}
