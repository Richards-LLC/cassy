use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, anyhow};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc};

pub(crate) use cas_types::fs_stamp::{Stamp, listed, settled};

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
pub(crate) fn eastern(instant: DateTime<Utc>) -> DateTime<FixedOffset> {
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
pub(crate) fn eastern_time(instant: DateTime<Utc>) -> String {
    eastern(instant).format("%-I:%M %p ET").to_string()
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
}
