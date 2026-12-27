//! Home-gateway client key handling. The key lives only in its private file
//! and the child process environment; configs, argv and logs carry the path.

/// Launch metadata naming the key file. `Pty::spawn` consumes it and never
/// passes it to the child.
pub const GATEWAY_KEY_FILE_ENV: &str = "CAS_FACTORY_GATEWAY_KEY_FILE";
/// Variable a gateway Codex worker reads through its provider `env_key`.
pub const CODEX_GATEWAY_KEY_ENV: &str = "CAS_GATEWAY_API_KEY";
/// Variable a gateway agy worker reads for its enterprise-gateway key.
pub const AGY_GATEWAY_KEY_ENV: &str = "AGY_LLM_GATEWAY_API_KEY";

/// Read the client key. Refuses a file readable by group or others, and a
/// key that could not travel as one header value. Errors never echo the key.
pub fn read_gateway_key(path: &std::path::Path) -> Result<String, String> {
    let shown = path.display();
    let metadata = std::fs::metadata(path).map_err(|error| format!("key file {shown}: {error}"))?;
    if !metadata.is_file() {
        return Err(format!("key file {shown} is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!("key file {shown} has mode {mode:o}; it must be 0600"));
        }
    }
    let raw = std::fs::read_to_string(path).map_err(|error| format!("key file {shown}: {error}"))?;
    let key = raw.trim();
    if key.is_empty() || key.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("key file {shown} must hold one key on one line"));
    }
    Ok(key.to_string())
}

/// Hold the returned directory until the Grok pane closes.
pub(crate) fn set_grok_gateway_key(
    cmd: &mut portable_pty::CommandBuilder,
    key: String,
) -> crate::Result<tempfile::TempDir> {
    // Grok 1.0.116 uses XAI_API_KEY for the catalog but prefers
    // a cached login for inference. Isolate just the login,
    // leaving GROK_HOME (sessions, hooks and MCP) intact.
    let home = dirs::home_dir()
        .ok_or_else(|| crate::Error::pty("Grok gateway needs a home directory"))?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder
        .prefix(".cas-grok-")
        .tempdir_in(home)
        .map_err(|e| crate::Error::pty(format!("Cannot isolate Grok gateway login: {e}")))?;
    for name in [
        "GROK_AUTH",
        "GROK_AUTH_PROVIDER_COMMAND",
        "GROK_CODE_XAI_API_KEY",
        "GROK_DEPLOYMENT_KEY",
        "CURSOR_AUTH_TOKEN",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("GROK_AUTH_PATH", dir.path().join("auth.json"));
    cmd.env("XAI_API_KEY", key);
    Ok(dir)
}
