//! The native PTY process seam. Embedders supply process-wide accounting;
//! construction and failed launches never notify the observer.
#![allow(clippy::disallowed_methods, reason = "the counted PTY process construction seam")]

use crate::error::{Error, Result};
use portable_pty::{Child, CommandBuilder, SlavePty};
use std::ffi::OsStr;
use std::sync::OnceLock;

static SPAWN_OBSERVER: OnceLock<fn()> = OnceLock::new();

/// Register accounting before launching PTYs. The first registration is retained
/// for the process lifetime; repeated startup initialization is harmless.
pub fn register_spawn_observer(observer: fn()) {
    SPAWN_OBSERVER.get_or_init(|| observer);
}

pub(crate) fn command(program: impl AsRef<OsStr>) -> CommandBuilder {
    CommandBuilder::new(program)
}

pub(crate) fn spawn(
    slave: &dyn SlavePty,
    command: CommandBuilder,
) -> Result<Box<dyn Child + Send + Sync>> {
    let child = slave
        .spawn_command(command)
        .map_err(|e| Error::pty(format!("Failed to spawn command: {e}")))?;
    if let Some(observer) = SPAWN_OBSERVER.get() {
        observer();
    }
    Ok(child)
}
