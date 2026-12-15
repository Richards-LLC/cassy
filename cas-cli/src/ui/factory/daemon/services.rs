//! The factory supplies the same callbacks to daemon startup, the event loop
//! and detached jobs that run without a FactoryDaemon instance.

use cas_store::{QueuedPrompt, Reminder};
use cas_types::Agent;
use chrono::{DateTime, Local};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(crate) trait Host {
    #[cfg(feature = "mcp-proxy")]
    type VioletError;
    const HOOKS: DaemonRuntimeHooks;
}

pub(crate) struct DaemonRuntimeHooks {
    pub supervise_spawned_daemon: fn(&str, std::process::Child),
    pub hub_root: fn() -> anyhow::Result<PathBuf>,
    pub released_requests: fn(&Path, &str) -> HashSet<i64>,

    pub preferred_worker_registration: for<'a> fn(&'a [Agent], &str) -> Option<&'a Agent>,
    pub transcript_has_in_flight_tool_call: fn(&Path, cas_mux::SupervisorCli) -> bool,
    pub promotion_from_reminder: fn(&Path, &Reminder) -> anyhow::Result<()>,
    pub record_grok_usage: fn(&Path, &str, DateTime<Local>) -> Option<String>,
    #[cfg(feature = "mcp-proxy")]
    pub violet_credentials: fn() -> std::collections::BTreeMap<String, String>,
    #[cfg(feature = "mcp-proxy")]
    pub violet_error: fn(&str, &str, bool) -> super::VioletError,

    pub redact_secrets: fn(String) -> String,
    pub is_harness_prompt: fn(&str) -> bool,
    pub envelope_ids: fn(&str) -> Vec<i64>,
    pub wake_named_ids: fn(&str) -> Vec<i64>,
    pub inbox_label: fn(&QueuedPrompt, &HashMap<String, String>, &[String]) -> &'static str,
    pub register_provenance: fn(&Path, &str, &str, &str, Option<i64>) -> std::io::Result<()>,
}
