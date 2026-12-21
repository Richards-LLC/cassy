//! Local previews for factory tool results. Never publish the contents or
//! derive a filename from the command, upstream, or caller-supplied fields.
use std::io;
use tempfile::TempDir;

pub fn text_budget() -> Option<usize> {
    cas_pty::tool_output_tokens().map(|tokens| (tokens as usize).saturating_mul(4))
}

/// One private directory per spill. Only keep it after every write succeeds.
fn private_directory() -> io::Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("cas-output-").rand_bytes(16);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// Keep both ends, including the diagnostic tail. A very small requested
/// budget still gets the retrieval pointer. On storage failure keep the input.
pub fn preview_text(text: &str, budget: usize) -> Option<String> {
    if text.len() <= budget {
        return None;
    }
    let save = || -> io::Result<_> {
        let dir = private_directory()?;
        std::fs::write(dir.path().join("output.txt"), text)?;
        Ok(dir.keep().join("output.txt"))
    };
    let path = match save() {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!(%error, "could not save tool output, keeping full text");
            return None;
        }
    };
    let marker = format!(
        "\n… {} bytes total, full output at {}\n",
        text.len(),
        path.display()
    );
    Some(head_tail(text, budget, &marker))
}

/// Fit a retrieval notice and both UTF-8 ends into one payload budget.
pub fn head_tail(text: &str, budget: usize, marker: &str) -> String {
    if text.len() + marker.len() <= budget {
        return format!("{text}{marker}");
    }
    let half = budget.saturating_sub(marker.len()) / 2;
    let mut head = half;
    let mut tail = text.len() - half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    tracing::info!(
        original_bytes = text.len(),
        inline_bytes = head + marker.len() + text.len() - tail,
        "tool text preview"
    );
    format!("{}{marker}{}", &text[..head], &text[tail..])
}
