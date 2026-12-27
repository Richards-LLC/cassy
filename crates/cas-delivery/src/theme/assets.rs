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
const MAX_BYTES: usize = 16 * 1024 * 1024;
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

fn check_names<T>(assets: &BTreeMap<String, T>) -> Result<(), Refusal> {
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

fn mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ktx2" => "image/ktx2",
        "glb" => "model/gltf-binary",
        "woff2" => "font/woff2",
        "json" => "application/json",
        "bin" => "application/octet-stream",
        _ => return None,
    })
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

// Geometry has no magic. A whole triangle of byte coordinates can be
// printable. Reject recognizable containers and source signatures.
fn geometry(bytes: &[u8]) -> bool {
    use std::sync::LazyLock;
    if [b"\x89PNG".as_slice(), b"\xff\xd8\xff", b"RIFF", b"GIF8", b"glTF", b"wOF2", b"\xabKTX"]
        .iter().any(|magic| bytes.starts_with(magic)) || bytes.get(4..8) == Some(b"ftyp")
    {
        return false;
    }

    // Markup, stylesheet and script signatures use ASCII punctuation. Ignore
    // zero padding in either byte order, including BOM-less UTF-16 and UTF-32.
    let body = match bytes {
        [0xef, 0xbb, 0xbf, rest @ ..] | [0xff, 0xfe, rest @ ..] | [0xfe, 0xff, rest @ ..]
        | [0, 0, 0xfe, 0xff, rest @ ..] => rest,
        _ => bytes,
    };
    let prefix: Vec<u8> = body.iter().copied().filter(|&b| b != 0)
        .skip_while(u8::is_ascii_whitespace)
        .take_while(|c| !c.is_ascii_control() || c.is_ascii_whitespace())
        .take(4096).collect();
    static SOURCE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(r#"(?ix-u)^(
            <[a-z!?/][^>]*> | @[a-z]+[\s(;] | [^{;]+\{[^}]*[:}]
          | // | /\* | ["']use\s+strict["'] | (?:async|class|const|export|function|import|let|new|throw|var|void)\s
          | [a-z_$][\w.$]*\s*[=(\[] | [!(]\s*(?:function|\() | \([^)]*\)\s*=>
        )"#).expect("source signatures")
    });
    !SOURCE.is_match(&prefix)
}

fn valid(kind: &str, bytes: &[u8]) -> bool {
    match kind {
        "image/png" | "image/jpeg" => css::still_image(bytes) == Ok(kind),
        "image/webp" => still_webp(bytes),
        "image/avif" => still_avif(bytes),
        "image/ktx2" => bytes.starts_with(b"\xabKTX 20\xbb\r\n\x1a\n"),
        "font/woff2" => bytes.starts_with(b"wOF2"),
        "model/gltf-binary" => bytes.starts_with(b"glTF\x02\0\0\0")
            && bytes.get(8..12) == Some(&(bytes.len() as u32).to_le_bytes())
            && bytes.get(16..20) == Some(b"JSON"),
        "application/json" => std::str::from_utf8(bytes).is_ok_and(|text| {
            serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
        }),
        "application/octet-stream" => geometry(bytes),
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

/// Only the opaque document includes this inert table. Names and MIME types
/// have closed alphabets and base64 cannot contain a closing script tag.
pub(super) fn document(dir: &Path, theme: &SolvedTheme) -> Result<Option<String>, Refusal> {
    if theme.scene_assets.is_empty() {
        return Ok(theme.scene.clone());
    }
    let mut html = String::from(r#"<!doctype html><script type="application/json">["#);
    verified(dir, theme, |name, media_type, bytes| {
        write!(html, r#"["{name}","{media_type}",""#).unwrap();
        STANDARD.encode_string(bytes, &mut html);
        html.push_str("\"],");
    })?;
    html.pop();
    html.push_str(r#"]</script><script>(() => {
const table = document.currentScript.previousElementSibling;
const assets = window.sceneAssets = Object.create(null);
for (const [name, mediaType, data] of JSON.parse(table.textContent)) {
    const raw = atob(data), bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    assets[name] = { mediaType, bytes };
}
table.remove();
})();</script>"#);
    html.push_str(theme.scene.as_deref().expect("verified bundle has a scene"));
    Ok(Some(html))
}
