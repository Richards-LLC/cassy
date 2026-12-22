use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, anyhow};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc};

pub use cas_types::fs_stamp::{Stamp, listed, settled};

/// Atomically replace `path`'s contents with `contents`.
///
/// Writes to a sibling tempfile (same directory, so the rename stays on the
/// same filesystem) then `fs::rename`'s into place. POSIX guarantees the
/// rename is atomic, so concurrent readers never see a half-written file
/// and a process crash mid-write either leaves the old version intact or
/// the new version intact — never a torn intermediate.
///
/// Refuses to write through a symlink at `path`: we `symlink_metadata` the
/// target first and bail if the existing entry is a symlink. (A non-existent
/// target is fine — the rename will create it.)
///
/// Implemented with `std::fs` only to avoid pulling `tempfile` into the
/// runtime dependency tree (it is dev-only here). The temp name is salted
/// with the process id + a process-local sequence so concurrent invocations
/// pick distinct names without depending on wall-clock resolution.
pub fn atomic_write(path: &Path, contents: &str) -> anyhow::Result<()> {
    atomic_write_guarded(path, contents, None).map(|_| ())
}

/// Optimistic protection against a harness rewriting its config concurrently.
/// The comparison runs after the replacement is flushed, just before rename.
/// A non-cooperating writer can still race the final comparison and rename.
pub fn atomic_write_if_unchanged(
    path: &Path,
    original: &str,
    modified: Option<std::time::SystemTime>,
    contents: &str,
) -> anyhow::Result<bool> {
    atomic_write_guarded(path, contents, Some((original, modified)))
}

fn atomic_write_guarded(
    path: &Path,
    contents: &str,
    expected: Option<(&str, Option<std::time::SystemTime>)>,
) -> anyhow::Result<bool> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("refusing to write to a root-less path: {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("non-UTF8 target file name: {}", path.display()))?;

    // Refuse a symlink at the target. Callers resolve any parent directories
    // appropriate to their path before writing.
    if let Ok(md) = fs::symlink_metadata(path) {
        if md.file_type().is_symlink() {
            anyhow::bail!(
                "{} is a symlink; refusing to write through it",
                path.display()
            );
        }
    }

    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.cas-integrate.{}.{sequence}.tmp",
        file_name,
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);

    atomic_write_via_temp_path_guarded(path, contents, &tmp_path, expected)
}

fn atomic_write_via_temp_path_guarded(
    path: &Path,
    contents: &str,
    tmp_path: &Path,
    expected: Option<(&str, Option<std::time::SystemTime>)>,
) -> anyhow::Result<bool> {
    // Do not arm cleanup until create_new succeeds: an AlreadyExists path is
    // owned by another writer and must never be removed by this invocation.
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(tmp_path)
        .with_context(|| format!("failed to atomically write {}", path.display()))?;

    // Once creation succeeds, this invocation owns tmp_path and may clean it
    // up on a write, flush, or rename failure.
    let result = (|| -> std::io::Result<bool> {
        // Config files may contain credentials. Retain an existing file's
        // permissions before putting any contents in its replacement.
        if let Ok(metadata) = fs::symlink_metadata(path) {
            if metadata.is_file() {
                f.set_permissions(metadata.permissions())?;
            }
        }
        f.write_all(contents.as_bytes())?;
        f.flush()?;
        drop(f);
        if let Some((original, modified)) = expected {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_file()
                || metadata.modified().ok() != modified
                || fs::read_to_string(path)? != original
            {
                fs::remove_file(tmp_path)?;
                return Ok(false);
            }
        }
        fs::rename(tmp_path, path)?;
        Ok(true)
    })();
    match result {
        Ok(written) => Ok(written),
        Err(e) => {
            let _ = fs::remove_file(tmp_path);
            Err(anyhow!(
                "failed to atomically write {}: {e}",
                path.display()
            ))
        }
    }
}

/// The operator reads clock times in US Eastern, 12-hour form ("1:04 AM ET").
/// Eastern daylight time (UTC-4) runs from the second Sunday in March at
/// 2:00 AM EST (07:00 UTC) to the first Sunday in November at 2:00 AM EDT
/// (06:00 UTC); standard time (UTC-5) covers the rest of the year. Machine
/// fields (front matter, JSON, receipts) stay in UTC ISO-8601.
pub fn eastern(instant: DateTime<Utc>) -> DateTime<FixedOffset> {
    let year = instant.year();
    let nth_sunday = |month: u32, nth: i64| {
        let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month start");
        let to_sunday = (7 - first.weekday().num_days_from_sunday() as i64) % 7;
        first + chrono::Duration::days(to_sunday + 7 * (nth - 1))
    };
    let daylight_from = nth_sunday(3, 2)
        .and_hms_opt(7, 0, 0)
        .expect("valid time")
        .and_utc();
    let daylight_until = nth_sunday(11, 1)
        .and_hms_opt(6, 0, 0)
        .expect("valid time")
        .and_utc();
    let hours = if instant >= daylight_from && instant < daylight_until {
        -4
    } else {
        -5
    };
    instant.with_timezone(&FixedOffset::east_opt(hours * 3600).expect("valid offset"))
}

/// `1:04 AM ET`
pub fn eastern_time(instant: DateTime<Utc>) -> String {
    eastern(instant).format("%-I:%M %p ET").to_string()
}

/// Why a file could not be turned into source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// Not valid UTF-8 and carrying no BOM that names another encoding.
    NotUtf8,
    /// BOM says UTF-16, but the byte count is odd — the file is truncated or
    /// is not really UTF-16.
    TruncatedUtf16,
    /// BOM says UTF-16 and the units are well-formed individually, but they do
    /// not form valid text (an unpaired surrogate).
    MalformedUtf16,
}

impl SkipReason {
    /// Operator-facing text. Named rather than numeric because this ends up in
    /// a doctor line that must explain itself without a lookup table.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotUtf8 => "not valid UTF-8 and no BOM identifies its encoding",
            Self::TruncatedUtf16 => "UTF-16 BOM but an odd byte count (truncated?)",
            Self::MalformedUtf16 => "UTF-16 BOM but malformed (unpaired surrogate)",
        }
    }
}

const BOM_UTF8: [u8; 3] = [0xEF, 0xBB, 0xBF];
const BOM_UTF16_LE: [u8; 2] = [0xFF, 0xFE];
const BOM_UTF16_BE: [u8; 2] = [0xFE, 0xFF];

/// Decode `bytes` to source text, honouring a leading byte-order mark.
///
/// The UTF-8 BOM is STRIPPED rather than passed through. `read_to_string`
/// accepted it (a BOM is valid UTF-8), so it reached the parser glued to the
/// first token — indexing a file whose first symbol is subtly wrong. That is a
/// quieter bug than the UTF-16 failure and was never reported, which is
/// precisely why it is worth removing here.
pub fn decode_source(bytes: &[u8]) -> Result<String, SkipReason> {
    if bytes.starts_with(&BOM_UTF8) {
        return String::from_utf8(bytes[BOM_UTF8.len()..].to_vec()).map_err(|_| SkipReason::NotUtf8);
    }
    if bytes.starts_with(&BOM_UTF16_LE) {
        return decode_utf16(&bytes[BOM_UTF16_LE.len()..], u16::from_le_bytes);
    }
    if bytes.starts_with(&BOM_UTF16_BE) {
        return decode_utf16(&bytes[BOM_UTF16_BE.len()..], u16::from_be_bytes);
    }
    // No BOM: plain UTF-8 or nothing we are willing to guess at. A source tree
    // in a legacy 8-bit encoding is a real thing, but inventing an encoding for
    // it would silently corrupt the index.
    String::from_utf8(bytes.to_vec()).map_err(|_| SkipReason::NotUtf8)
}

fn decode_utf16(body: &[u8], to_unit: fn([u8; 2]) -> u16) -> Result<String, SkipReason> {
    if !body.len().is_multiple_of(2) {
        return Err(SkipReason::TruncatedUtf16);
    }
    let units: Vec<u16> = body
        .chunks_exact(2)
        .map(|pair| to_unit([pair[0], pair[1]]))
        .collect();
    // Strict, never lossy: an unpaired surrogate is reported, not replaced with
    // U+FFFD and indexed as if it were the author's code.
    String::from_utf16(&units).map_err(|_| SkipReason::MalformedUtf16)
}

#[cfg(test)]
mod source_text_tests {
    use super::*;

    fn utf16_le(text: &str) -> Vec<u8> {
        let mut bytes = BOM_UTF16_LE.to_vec();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    fn utf16_be(text: &str) -> Vec<u8> {
        let mut bytes = BOM_UTF16_BE.to_vec();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        bytes
    }

    #[test]
    fn utf16_le_with_crlf_decodes() {
        // The reporter's exact shape: UTF-16 LE with CRLF line endings.
        let source = "export class AdminController {\r\n  ok() {}\r\n}\r\n";
        assert_eq!(decode_source(&utf16_le(source)).unwrap(), source);
    }

    #[test]
    fn utf16_be_decodes() {
        let source = "const answer = 42;\n";
        assert_eq!(decode_source(&utf16_be(source)).unwrap(), source);
    }

    #[test]
    fn a_utf8_bom_is_stripped_rather_than_left_on_the_first_token() {
        // The quiet half of GH #698: read_to_string accepted this, so the BOM
        // reached the parser attached to the first identifier. The decoded text
        // must start with the code, not with U+FEFF.
        let mut bytes = BOM_UTF8.to_vec();
        bytes.extend_from_slice(b"import fs from 'fs';\n");
        let decoded = decode_source(&bytes).unwrap();
        assert_eq!(decoded, "import fs from 'fs';\n");
        assert!(
            !decoded.starts_with('\u{feff}'),
            "a surviving BOM corrupts the first symbol the parser sees"
        );
    }

    #[test]
    fn plain_utf8_is_unchanged() {
        let source = "fn main() {}\n";
        assert_eq!(decode_source(source.as_bytes()).unwrap(), source);
    }

    #[test]
    fn a_binary_file_is_skipped_with_a_named_reason() {
        // A PNG header: no BOM, not UTF-8. Must be named, not guessed at.
        let bytes = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0x00];
        assert_eq!(decode_source(&bytes), Err(SkipReason::NotUtf8));
        assert!(SkipReason::NotUtf8.as_str().contains("not valid UTF-8"));
    }

    #[test]
    fn an_odd_byte_count_after_a_utf16_bom_is_truncated_not_lossy() {
        let mut bytes = utf16_le("ok");
        bytes.push(0x41); // one trailing byte: no longer whole UTF-16 units
        assert_eq!(decode_source(&bytes), Err(SkipReason::TruncatedUtf16));
    }

    #[test]
    fn an_unpaired_surrogate_is_reported_rather_than_replaced() {
        let mut bytes = BOM_UTF16_LE.to_vec();
        // A high surrogate with no low surrogate following it.
        bytes.extend_from_slice(&0xD800u16.to_le_bytes());
        bytes.extend_from_slice(&0x0041u16.to_le_bytes());
        assert_eq!(decode_source(&bytes), Err(SkipReason::MalformedUtf16));
    }

    #[test]
    fn an_empty_file_decodes_to_empty_text() {
        assert_eq!(decode_source(&[]).unwrap(), "");
        assert_eq!(decode_source(&BOM_UTF8).unwrap(), "");
        assert_eq!(decode_source(&BOM_UTF16_LE).unwrap(), "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::read_cached_text;

    #[test]
    fn rereads_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();
        assert_eq!(&*read_cached_text(&path).unwrap(), "a = 1\n");
        std::fs::write(&path, "a = 2\n").unwrap();
        assert_eq!(
            &*read_cached_text(&path).unwrap(),
            "a = 2\n",
            "same size, same clock tick"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(read_cached_text(&path).is_err());
    }

    #[test]
    fn atomic_write_collision_never_removes_unowned_tempfile() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("out.txt");
        let occupied = tmp.path().join(".out.txt.cas-integrate.forced.tmp");
        fs::write(&occupied, "peer-owned").unwrap();

        let error =
            atomic_write_via_temp_path_guarded(&target, "mine", &occupied, None).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::AlreadyExists)
        );
        assert_eq!(
            fs::read_to_string(&occupied).unwrap(),
            "peer-owned",
            "a writer that loses create_new must not delete the winner's tempfile"
        );
    }

    // --- atomic_write --------------------------------------------------------

    #[test]
    fn atomic_write_creates_new_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let p = tmp.path().join("out.txt");
        atomic_write(&p, "hi").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "hi");
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let p = tmp.path().join("out.txt");
        fs::write(&p, "old").unwrap();
        atomic_write(&p, "new").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_private_config_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn atomic_write_does_not_leave_tempfile_on_success() {
        let tmp = tempfile::TempDir::new().unwrap();
        let p = tmp.path().join("out.txt");
        atomic_write(&p, "x").unwrap();
        let stragglers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".cas-integrate."))
            .collect();
        assert!(stragglers.is_empty(), "leftover tempfiles: {stragglers:?}");
    }

    #[test]
    fn atomic_write_refuses_to_follow_symlink_target() {
        #[cfg(not(unix))]
        return;
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("real.txt");
        fs::write(&real, "original").unwrap();
        let link = tmp.path().join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = atomic_write(&link, "evil").unwrap_err().to_string();

        // Critical: real target must be untouched.
        assert_eq!(fs::read_to_string(&real).unwrap(), "original");
    }

    #[test]
    fn atomic_write_under_concurrent_writers_never_tears() {
        // Spawn N threads each writing a distinct, deterministic content.
        // After the join, the file must equal exactly one of the candidates
        // (last-rename-wins) and never be partial / mixed.
        use std::thread;
        let tmp = tempfile::TempDir::new().unwrap();
        let p = tmp.path().join("concurrent.txt");
        let candidates: Vec<String> = (0..16).map(|i| format!("payload-{i:03}")).collect();
        let handles: Vec<_> = candidates
            .iter()
            .map(|c| {
                let p = p.clone();
                let c = c.clone();
                thread::spawn(move || {
                    for _ in 0..8 {
                        atomic_write(&p, &c).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let final_contents = fs::read_to_string(&p).unwrap();
        assert!(
            candidates.contains(&final_contents),
            "post-race contents must be one of the candidates verbatim; got {final_contents:?}"
        );
        // No straggler tempfiles.
        let stragglers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".cas-integrate."))
            .collect();
        assert!(stragglers.is_empty(), "leftover: {stragglers:?}");
    }
}
