//! Application services the MCP server reaches across its crate boundary.
//!
//! The `cas` application owns the hook handlers, the factory UI daemon and the
//! Commander fleet operations. It installs one [`McpAppHost`] when its library
//! loads, before `main` runs. The host answers for focus changes, hook context
//! and factory process ownership, so a second, different host is refused.
//!
//! A unit test here has no `cas` application. A path that reaches the host
//! panics; test it from `cas-cli/src/mcp_app_tests` instead.

use std::any::Any;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;

use cas_core::hooks::{HookInput, HookOutput};
use cas_types::{DeliveryMode, Scope, Task};

use crate::error::MemError;
use crate::fleet::OperationError;
use crate::tools::core::task::lifecycle::close_ops::gate_preflight::ReturnedDeliveryHistory;
#[cfg(unix)]
use crate::tools::core::workflow::premerge_verification::LaunchError;
use crate::tools::core::workflow::premerge_verification::DispatchTiming;
use crate::tools::service::factory_remind::ReminderHooks;
use crate::worktree::GitOperations;
use crate::worktree::git::PorcelainEntry;

/// A boxed future the host returns for asynchronous application work.
pub type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the MCP server needs from the `cas` application.
pub trait McpAppHost: Any + Send + Sync {
    /// Session-start context for the given hook input.
    fn build_context(&self, input: &HookInput, limit: usize, cas_root: &Path)
    -> Result<String, MemError>;

    /// Session-start context limited to a token budget and memory scope.
    fn build_context_with_scope(
        &self,
        input: &HookInput,
        limit: usize,
        cas_root: &Path,
        token_budget: Option<usize>,
        memory_scope: Option<Scope>,
    ) -> Result<String, MemError>;

    /// The `SessionStart` hook.
    fn handle_session_start(
        &self,
        input: &HookInput,
        cas_root: Option<&Path>,
    ) -> Result<HookOutput, MemError>;

    /// The `SessionEnd` hook.
    fn handle_session_end(
        &self,
        input: &HookInput,
        cas_root: Option<&Path>,
    ) -> Result<HookOutput, MemError>;

    /// The per-turn context a harness without a prompt hook receives.
    fn turn_fallback_context(&self, root: &Path, input: &HookInput) -> Option<String>;

    /// Claim one session-context item; `false` when the session already saw it.
    fn claim_session_item(&self, cas_root: &Path, session: &str, id: &str) -> bool;

    /// The main worktree and its uncommitted entries (likely prior-factory WIP).
    fn wip_candidates(&self, cas_root: &Path) -> Option<(PathBuf, Vec<PorcelainEntry>)>;

    /// Pin or clear the factory session's focused epic.
    fn focus_epic(
        &self,
        root: &Path,
        session: &str,
        epic_id: Option<&str>,
        delivery_mode: Option<DeliveryMode>,
    ) -> Result<String, OperationError>;

    /// Focus the epic a supervisor's merge target names; a note for the caller.
    fn auto_focus_target(&self, root: &Path, actor: &str, target: &str) -> String;

    /// Why an epic's branch is not ready to staff, if it is not.
    fn epic_branch_readiness(&self, root: &Path, epic: &Task) -> Option<String>;

    /// Delivery tips a task returned before `tip`.
    fn returned_delivery_tips(&self, git: &GitOperations, task: &Task, tip: &str) -> Vec<String>;

    /// The factory daemon's reminder filters and CI workflow resolution.
    fn reminder_hooks(&self) -> &'static ReminderHooks;

    /// The factory daemon's verifier dispatch deadlines.
    fn dispatch_timing(&self) -> DispatchTiming;

    /// Ask the session's factory daemon to launch the dispatch's verifier.
    #[cfg(unix)]
    fn request_verifier(&self, session: &str, dispatch: &str) -> Result<(), LaunchError>;

    /// Reap a worker's tracked process groups before its worktree goes.
    fn reap_worker_groups<'a>(
        &'a self,
        cas_root: &'a Path,
        worker_name: &'a str,
        owner_session: Option<&'a str>,
    ) -> HostFuture<'a, Result<(), String>>;

    /// The interactive knowledge builder's symbol sources; `true` when capped.
    fn load_knowledge_symbols(
        &self,
        cas_root: &Path,
    ) -> (Vec<crate::knowledge::sources::SymbolLite>, bool);

    /// Delete the secrets an operator reply to `answered` confirms were used.
    fn confirm_secret_use(
        &self,
        cas_dir: &Path,
        factory_session: &str,
        answered: i64,
    ) -> anyhow::Result<Vec<String>>;
}

static HOST: OnceLock<&'static dyn McpAppHost> = OnceLock::new();

/// Install the application's host. Installing the same host again is a no-op.
///
/// # Panics
///
/// When a different host is already installed.
pub fn install(host: &'static dyn McpAppHost) {
    let installed = *HOST.get_or_init(|| host);
    refuse_a_different_host(installed, host, "cas-mcp-server");
}

/// Refuse `host` unless it is the `installed` one.
///
/// Zero-sized hosts of different types can share an address, so the
/// concrete type is compared too.
pub(crate) fn refuse_a_different_host(installed: &dyn Any, host: &dyn Any, what: &str) {
    assert!(
        std::ptr::addr_eq(installed, host) && installed.type_id() == host.type_id(),
        "{what} host already installed; a second, different host is refused"
    );
}

/// The installed host.
///
/// # Panics
///
/// When no host is installed: a `cas_mcp_server` unit test reached an
/// application service.
pub fn host() -> &'static dyn McpAppHost {
    match HOST.get() {
        Some(host) => *host,
        None => panic!(
            "cas-mcp-server host not installed; call cas_mcp_server::host::install first \
             (a unit test that reaches it belongs in cas-cli/src/mcp_app_tests)"
        ),
    }
}

/// The installed host's delivery history.
pub(crate) struct HostHistory;

impl ReturnedDeliveryHistory for HostHistory {
    fn returned_delivery_tips(&self, git: &GitOperations, task: &Task, tip: &str) -> Vec<String> {
        host().returned_delivery_tips(git, task, tip)
    }
}

impl crate::CasCore {
    /// The close checks a task must satisfy, with the application's history.
    pub fn close_requirements(&self, task: &Task) -> String {
        self.close_requirements_with_history(task, &HostHistory)
    }
}

#[cfg(test)]
mod tests {
    use super::refuse_a_different_host;

    #[test]
    #[should_panic(expected = "a second, different host is refused")]
    fn a_second_different_host_is_refused() {
        static FIRST: u8 = 1;
        static SECOND: u8 = 2;
        refuse_a_different_host(&FIRST, &FIRST, "test");
        refuse_a_different_host(&FIRST, &SECOND, "test");
    }

    #[test]
    #[should_panic(expected = "a second, different host is refused")]
    fn a_zero_sized_host_of_another_type_at_the_same_address_is_refused() {
        struct First;
        #[repr(transparent)]
        struct Second(First);
        static SECOND: Second = Second(First);
        refuse_a_different_host(&SECOND.0, &SECOND.0, "test");
        refuse_a_different_host(&SECOND.0, &SECOND, "test");
    }
}

/// The hook entry points the server calls, answered by the installed host.
pub(crate) mod hooks {
    use std::path::Path;

    use cas_core::hooks::{HookInput, HookOutput};
    use cas_types::Scope;

    use super::host;
    use crate::error::MemError;

    pub(crate) fn build_context(
        input: &HookInput,
        limit: usize,
        cas_root: &Path,
    ) -> Result<String, MemError> {
        host().build_context(input, limit, cas_root)
    }

    pub(crate) fn build_context_with_scope(
        input: &HookInput,
        limit: usize,
        cas_root: &Path,
        token_budget: Option<usize>,
        memory_scope: Option<Scope>,
    ) -> Result<String, MemError> {
        host().build_context_with_scope(input, limit, cas_root, token_budget, memory_scope)
    }

    pub(crate) fn handle_session_start(
        input: &HookInput,
        cas_root: Option<&Path>,
    ) -> Result<HookOutput, MemError> {
        host().handle_session_start(input, cas_root)
    }

    pub(crate) fn handle_session_end(
        input: &HookInput,
        cas_root: Option<&Path>,
    ) -> Result<HookOutput, MemError> {
        host().handle_session_end(input, cas_root)
    }

    pub(crate) fn fallback_context(root: &Path, input: &HookInput) -> Option<String> {
        host().turn_fallback_context(root, input)
    }

    pub(crate) fn claim_session_item(cas_root: &Path, session: &str, id: &str) -> bool {
        host().claim_session_item(cas_root, session, id)
    }
}
