use serde::{Deserialize, Serialize};

/// `[fast_lane]` project configuration. Check and status names are exact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastLaneConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Every changed path must match one of these globs.
    #[serde(default)]
    pub paths: Vec<String>,
    /// No changed path may match one of these globs.
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default = "default_max_files")]
    pub max_files: usize,
    #[serde(default = "default_max_lines")]
    pub max_lines: usize,
    /// Check-run names that alone admit the merge.
    #[serde(default)]
    pub merge_checks: Vec<String>,
    /// Check-run names that must pass on the merge commit before close.
    #[serde(default)]
    pub receipt_checks: Vec<String>,
    /// Commit-status contexts (e.g. `Vercel`) that must succeed on the merge commit.
    #[serde(default)]
    pub receipt_statuses: Vec<String>,
    #[serde(default = "default_window")]
    pub receipt_window_mins: u32,
}

fn default_max_files() -> usize {
    10
}
fn default_max_lines() -> usize {
    300
}
fn default_window() -> u32 {
    30
}

impl Default for FastLaneConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            paths: Vec::new(),
            deny: Vec::new(),
            max_files: default_max_files(),
            max_lines: default_max_lines(),
            merge_checks: Vec::new(),
            receipt_checks: Vec::new(),
            receipt_statuses: Vec::new(),
            receipt_window_mins: default_window(),
        }
    }
}
