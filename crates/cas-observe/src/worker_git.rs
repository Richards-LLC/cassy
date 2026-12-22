//! Git facts shown beside a worker.

/// Truncate a stored full-width SHA to a human-readable prefix for display.
///
/// cas-ea51: `WorkerGitStatus.head_sha` is stored full-width (40 chars) so it
/// is an exact join key, but a 40-char SHA in a status line is noise. This
/// keeps the pre-existing 8-char visual width. Length-safe by construction, so
/// the `"?"` error sentinel passes through unchanged rather than panicking on a
/// slice out of bounds.
pub fn head_sha_for_display(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

#[cfg(test)]
mod tests;
