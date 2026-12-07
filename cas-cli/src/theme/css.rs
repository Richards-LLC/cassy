use base64::Engine as _;

use super::{Refusal, RefusalCode};

pub(super) const MAX_CSS_CHARS: usize = 100_000;
pub(super) const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

const SVG_MOVES_OR_LOADS: [&str; 7] = ["animat", "<set", "keyframes", "transition", "<image", "<feimage", "<foreignobject"];

fn loads(css: &str, at: usize, what: &str) -> Refusal {
    let near: String = css[at..].chars().take(40).collect();
    Refusal::new(RefusalCode::CssLoadsFile, format!("css {what}, near `{near}`; a theme's CSS cannot load a file: no @import, image-set() or src(), and url() only for #id or a data: image"))
}

fn image(why: impl std::fmt::Display) -> Refusal {
    Refusal::new(RefusalCode::ImageRefused, format!("{why}; an image is a still PNG, JPEG or WebP"))
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
}

fn is_newline(byte: u8) -> bool {
    matches!(byte, b'\n' | b'\x0c' | b'\r')
}

pub(super) fn check(css: &str) -> Result<(), Refusal> {
    if css.chars().count() > MAX_CSS_CHARS {
        return Err(Refusal::new(RefusalCode::OutOfBounds, format!("css holds at most {MAX_CSS_CHARS} characters")));
    }
    let bytes = css.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = css[at + 2..].find("*/").map_or(bytes.len(), |end| at + 2 + end + 2);
                continue;
            }
            b'"' | b'\'' => {
                at = string_end(bytes, at).0;
                continue;
            }
            b'\\' => return Err(loads(css, at, "has a backslash escape outside a string")),
            b'@' if bytes.get(at + 1..at + 7).is_some_and(|name| name.eq_ignore_ascii_case(b"import")) => {
                return Err(loads(css, at, "has an @import"));
            }
            b'(' => {
                let start = bytes[..at].iter().rposition(|byte| !(byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_'))).map_or(0, |before| before + 1);
                let name = css[start..at].to_ascii_lowercase();
                if name == "src" || name.ends_with("image-set") {
                    return Err(loads(css, start, "calls a function that loads a file"));
                }
                if name == "url" {
                    at = url_end(css, start, at + 1)?;
                    continue;
                }
            }
            _ => {}
        }
        at += 1;
    }
    Ok(())
}

/// Where the string opening at `open` stops, and whether a closing quote
/// stopped it. A newline ends a string too, as it does in a browser, so
/// nothing after it is hidden from [`check`].
fn string_end(bytes: &[u8], open: usize) -> (usize, bool) {
    let quote = bytes[open];
    let mut at = open + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            byte if byte == quote => return (at + 1, true),
            byte if is_newline(byte) => return (at, false),
            _ => at += 1,
        }
    }
    (bytes.len(), false)
}

fn url_end(css: &str, name: usize, body: usize) -> Result<usize, Refusal> {
    let bytes = css.as_bytes();
    let start = body + bytes[body..].iter().take_while(|byte| is_space(**byte)).count();
    let (address, end) = match bytes.get(start) {
        Some(b'"' | b'\'') => {
            let (end, closed) = string_end(bytes, start);
            if !closed {
                return Err(loads(css, name, "has a url() whose quote never closes"));
            }
            (&css[start + 1..end - 1], end)
        }
        _ => {
            let Some(close) = css[start..].find(')') else {
                return Err(loads(css, name, "has a url() that never closes"));
            };
            (css[start..start + close].trim_end_matches(|c: char| c.is_ascii() && is_space(c as u8)), start + close + 1)
        }
    };
    if address.contains('\\') {
        return Err(loads(css, name, "has a backslash escape in a url()"));
    }
    if address.starts_with('#') {
        return Ok(end);
    }
    if !address.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:")) {
        return Err(loads(css, name, "has a url() that is not #id or a data: image"));
    }
    data_image(&address[5..], "in the css")?;
    Ok(end)
}

/// Checks the still image behind a `data:` address (what follows `data:`) and
/// returns its size in bytes. `whom` says where the address is, for the refusal.
pub(super) fn data_image(address: &str, whom: &str) -> Result<usize, Refusal> {
    let Some((head, payload)) = address.split_once(',') else {
        return Err(image(format!("a data: address {whom} has no payload")));
    };
    let head = head.trim().to_ascii_lowercase();
    let media_type = head.split(';').next().unwrap_or_default().trim();
    let mut bytes = urlencoding::decode_binary(payload.as_bytes()).into_owned();
    if head.ends_with(";base64") {
        bytes.retain(|byte| !is_space(*byte));
        while bytes.last() == Some(&b'=') {
            bytes.pop();
        }
        bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(&bytes)
            .map_err(|error| image(format!("a data: image {whom} is not valid base64 ({error})")))?;
    }
    match media_type {
        "image/png" | "image/jpeg" | "image/webp" => {
            still_image(&bytes).map(|_| bytes.len()).map_err(|why| image(format!("a data: image {whom} is {why}")))
        }
        "image/svg+xml" => {
            let svg = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
            match SVG_MOVES_OR_LOADS.iter().find(|word| svg.contains(**word)) {
                Some(word) => Err(image(format!("a data: SVG {whom} holds `{word}`, which can move or load a file"))),
                None => Ok(bytes.len()),
            }
        }
        other => Err(image(format!("a data: address {whom} is `{other}`, not an image"))),
    }
}

pub(crate) fn still_image(bytes: &[u8]) -> Result<&'static str, &'static str> {
    if let Some(mut chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") {
        // Each chunk is a length, a four-letter type, the data and a CRC. An
        // animated PNG declares itself in `acTL`, before the first image data.
        while let (Some(length), Some(kind)) = (chunks.get(..4), chunks.get(4..8)) {
            match kind {
                b"acTL" => return Err("an animated PNG"),
                b"IDAT" => return Ok("image/png"),
                _ => {}
            }
            let length = u32::from_be_bytes(length.try_into().expect("four bytes")) as usize;
            chunks = chunks.get(length.saturating_add(12)..).unwrap_or_default();
        }
        return Err("a PNG with no image data");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Ok("image/jpeg");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        // The extended header's flags byte carries the animation bit.
        let animated = bytes.get(12..16) == Some(b"VP8X".as_slice()) && bytes.get(20).is_some_and(|flags| flags & 0x02 != 0);
        return if animated { Err("an animated WebP") } else { Ok("image/webp") };
    }
    Err("not a PNG, JPEG or WebP")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0\x90wS\xde\0\0\0\x0cIDAT";

    fn code(css: &str) -> Option<RefusalCode> {
        check(css).err().map(|refusal| refusal.code)
    }

    #[test]
    fn css_that_could_load_a_file_is_refused() {
        let png = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(PNG));
        let free = format!(
            ".conversation-shell::before {{ content: \"@import url(https://x.test/a.css)\"; background: url({png}), url('#wave'); mask: url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E%3Cpath d='M0 0h9v9z'/%3E%3C/svg%3E\"); }}\n\
             /* url(https://x.test/a.png) */ @keyframes drift {{ to {{ transform: translateX(-50%); }} }}"
        );
        assert_eq!(code(&free), None);

        for loads in [
            "@import 'https://x.test/a.css';",
            "@IMPORT url(a.css);",
            "a { background: url(https://x.test/a.png) }",
            "a { background: URL( 'a.png' ) }",
            "a { background: url(//x.test/a.png) }",
            "a { background: image-set('a.png' 1x) }",
            "a { background: -webkit-image-set(url(a.png) 1x) }",
            "@font-face { font-family: x; src: src('a.woff2') }",
            "a { background: \\75rl(a.png) }",
            "a { content: 'unclosed\n; background: url(a.png) }",
            "a { background: url('data:image/png;base64,AAAA\\') }",
        ] {
            assert_eq!(code(loads), Some(RefusalCode::CssLoadsFile), "{loads}");
        }
        assert_eq!(code(&"a".repeat(MAX_CSS_CHARS + 1)), Some(RefusalCode::OutOfBounds));
    }

    #[test]
    fn images_that_move_are_refused() {
        let animated_png = [&PNG[..33], b"\0\0\0\x08acTL".as_slice(), &PNG[33..]].concat();
        let mut animated_webp = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\x02".to_vec();
        assert_eq!(still_image(PNG), Ok("image/png"));
        assert_eq!(still_image(b"\xff\xd8\xff\xe0"), Ok("image/jpeg"));
        assert!(still_image(&animated_png).is_err());
        assert!(still_image(&animated_webp).is_err());
        animated_webp[20] = 0;
        assert_eq!(still_image(&animated_webp), Ok("image/webp"));
        assert!(still_image(b"GIF89a").is_err());

        let data = |media_type: &str, bytes: &[u8]| format!("a {{ background: url(data:{media_type};base64,{}) }}", base64::engine::general_purpose::STANDARD.encode(bytes));
        assert_eq!(code(&data("image/png", &animated_png)), Some(RefusalCode::ImageRefused));
        assert_eq!(code(&data("image/gif", b"GIF89a")), Some(RefusalCode::ImageRefused));
        assert_eq!(code(&data("font/woff2", b"wOF2")), Some(RefusalCode::ImageRefused));
        assert_eq!(code("a { mask: url(\"data:image/svg+xml,<svg><animate attributeName='x'/></svg>\") }"), Some(RefusalCode::ImageRefused));
    }
}
