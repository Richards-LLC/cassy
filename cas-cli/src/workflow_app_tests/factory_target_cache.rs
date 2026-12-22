//! `factory_target_cache` through the `cas` application: worker retirement and
//! slot handoff, the MCP named-reclaim routes and deep reclaim. Each reaches the
//! application's process-group registry, shutdown safety or MCP service.
#![cfg(unix)]

use crate::factory_target_cache::*;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[cfg(unix)]
mod retirement;

