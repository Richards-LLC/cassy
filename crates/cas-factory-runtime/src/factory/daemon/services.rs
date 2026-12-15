//! The factory supplies the same callbacks to daemon startup, the event loop
//! and detached jobs that run without a FactoryDaemon instance.

use cas_store::{QueuedPrompt, Reminder};
use cas_types::Agent;
use chrono::{DateTime, Local};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static HOST: crate::host_slot::Slot<dyn Host> = OnceLock::new();

pub fn install<H: Host + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn Host, std::any::TypeId::of::<H>());
}

pub fn hooks() -> &'static dyn Host {
    crate::host_slot::get(&HOST).expect("Cassy daemon runtime host is not installed")
}

/// A Violet source-status failure; the host converts it to its own error.
#[cfg(feature = "mcp-proxy")]
pub struct VioletFailure {
    pub code: &'static str,
    pub message: &'static str,
    pub retryable: bool,
}

pub trait Host: Send + Sync {
    fn supervise_spawned_daemon(&self, session: &str, child: std::process::Child);
    fn hub_root(&self) -> anyhow::Result<PathBuf>;
    fn released_requests(&self, root: &Path, session: &str) -> HashSet<i64>;

    fn preferred_worker_registration<'a>(&self, agents: &'a [Agent], name: &str)
    -> Option<&'a Agent>;
    fn transcript_has_in_flight_tool_call(&self, path: &Path, cli: cas_mux::SupervisorCli) -> bool;
    fn promotion_from_reminder(&self, root: &Path, reminder: &Reminder) -> anyhow::Result<()>;
    fn record_grok_usage(&self, home: &Path, screen: &str, now: DateTime<Local>) -> Option<String>;
    #[cfg(feature = "mcp-proxy")]
    fn violet_credentials(&self) -> std::collections::BTreeMap<String, String>;
    #[cfg(feature = "mcp-proxy")]
    fn source_reactions_pass_budget(&self) -> std::time::Duration;
    /// Reconcile receipted source posts through `call`, converting its
    /// failures to the host's Violet error.
    #[cfg(feature = "mcp-proxy")]
    fn reconcile_source_reactions(
        &self,
        root: &Path,
        registration: &str,
        session: &str,
        deadline: crate::bounded_process::Deadline,
        call: &mut dyn FnMut(&str, serde_json::Value) -> Result<serde_json::Value, VioletFailure>,
    ) -> anyhow::Result<()>;

    fn redact_secrets(&self, text: String) -> String;
    fn is_harness_prompt(&self, prompt: &str) -> bool;
    fn envelope_ids(&self, prompt: &str) -> Vec<i64>;
    fn wake_named_ids(&self, prompt: &str) -> Vec<i64>;
    fn inbox_label(
        &self,
        row: &QueuedPrompt,
        senders: &HashMap<String, String>,
        aliases: &[String],
    ) -> &'static str;
    fn register_provenance(
        &self,
        root: &Path,
        recipient: &str,
        payload: &str,
        source: &str,
        id: Option<i64>,
    ) -> std::io::Result<()>;
}
