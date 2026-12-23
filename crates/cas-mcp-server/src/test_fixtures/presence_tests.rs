//! Fixtures shared by `mcp_tests::presence_tests` and `cas-cli/src/mcp_app_tests/presence_tests.rs`.

use std::path::Path;
use crate::cloud::CloudConfig;
use crate::daemon::{EmbeddedDaemon, EmbeddedDaemonConfig};
use serde_json::json;

pub const REPO: &str = "github.com/acme/widgets";

/// cas-66c7: rewrite the project's cloud.json token as `cas login` (or a
/// rotation) would, leaving the endpoint as it is.
pub fn write_token(cas_root: &Path, token: Option<&str>) {
    let mut config = CloudConfig::load_from_cas_dir(cas_root).unwrap();
    config.token = token.map(str::to_string);
    config.save_to_cas_dir(cas_root).unwrap();
}

pub fn daemon_for(cas_root: &Path) -> EmbeddedDaemon {
    EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: cas_root.to_path_buf(),
        index_code: false,
        ..Default::default()
    })
}
