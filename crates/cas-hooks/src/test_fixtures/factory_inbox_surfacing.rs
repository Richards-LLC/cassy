//! Fixtures shared by `hooks_tests::factory_inbox_surfacing` and `cas-cli/src/hooks_app_tests/factory_inbox_surfacing.rs`.

use cas_core::hooks::types::{HookInput, HookSpecificOutput};
use cas_store::{PromptQueueStore, SqlitePromptQueueStore};
use tempfile::TempDir;
use crate::handlers::handle_user_prompt_submit;
use crate::test_env_guard::TestEnvGuard;

pub const SESSION: &str = "cas-src-happy-jay-91";

pub const WORKER: &str = "ready-cheetah-71";

pub fn worker_env(env: &mut TestEnvGuard) {
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_AGENT_NAME", WORKER);
    env.set("CAS_FACTORY_SESSION", SESSION);
}

pub fn input(role: &str) -> HookInput {
    HookInput {
        session_id: "hook-test-session".to_string(),
        cwd: "/test".to_string(),
        hook_event_name: "UserPromptSubmit".to_string(),
        user_prompt: Some("continuing my work".to_string()),
        agent_role: Some(role.to_string()),
        ..HookInput::default()
    }
}

pub fn store_at(dir: &TempDir) -> SqlitePromptQueueStore {
    let store = SqlitePromptQueueStore::open(dir.path()).unwrap();
    store.init().unwrap();
    store
}

pub fn store_at_root(cas_root: &std::path::Path) -> SqlitePromptQueueStore {
    let store = SqlitePromptQueueStore::open(cas_root).unwrap();
    store.init().unwrap();
    store
}

/// cas-ad92: a Claude-harness worker double. The daemon's Claude+teams
/// delivery writes a copy to the teams inbox file and types a pointer wake
/// into the idle pane; Claude Code queues the teams copy and shows it only at
/// the next turn boundary, so the wake turn comes first. Each method returns
/// everything the model sees in that turn: the submitted prompt plus the
/// hooks' additional context.
///
/// cas-1f0c (review item 4): the double drives the real hooks the way a
/// Claude Agent Teams member fires them. Every payload carries the member's
/// own `<name>@<team>` agent_id (cas-7bfa). A typed turn fires
/// UserPromptSubmit and then one tool call; a teammate-message turn fires no
/// UserPromptSubmit, only PostToolUse at its tool call, read against the
/// transcript's newest user entry.
pub struct ClaudeTeamsWorkerDouble<'a> {
    pub cas_root: &'a std::path::Path,
    pub teams_inbox: std::collections::VecDeque<String>,
    pub turns: usize,
    /// How far ahead of the wall clock turns start; see `start_later_turns`.
    pub turn_clock_ahead: chrono::Duration,
}

impl<'a> ClaudeTeamsWorkerDouble<'a> {
    pub fn new(cas_root: &'a std::path::Path) -> Self {
        Self {
            cas_root,
            teams_inbox: Default::default(),
            turns: 0,
            turn_clock_ahead: chrono::Duration::zero(),
        }
    }

    /// Later turns start a second further ahead, so the next turn begins
    /// after every row stamped so far (the store compares milliseconds).
    pub fn start_later_turns(&mut self) {
        self.turn_clock_ahead += chrono::Duration::seconds(1);
    }

    pub fn transcript(&self) -> std::path::PathBuf {
        self.cas_root.join("teams-member-session.jsonl")
    }

    pub fn hook_input(&self, event: &str) -> HookInput {
        let mut hook = input("worker");
        hook.hook_event_name = event.to_string();
        hook.cwd = self.cas_root.parent().unwrap_or(self.cas_root).to_string_lossy().into_owned();
        hook.transcript_path = Some(self.transcript().to_string_lossy().into_owned());
        hook.agent_id = Some(format!("{WORKER}@{SESSION}"));
        hook.agent_type = Some("general-purpose".into());
        hook
    }

    /// Append the turn's user entry to the transcript; returns its key.
    pub fn begin_turn(&mut self, prompt: &str) -> String {
        use std::io::Write as _;
        self.turns += 1;
        let key = format!("turn-{}", self.turns);
        let line = serde_json::json!({
            "type": "user",
            "sessionId": "hook-test-session",
            "promptId": key,
            "timestamp": (chrono::Utc::now() + self.turn_clock_ahead).to_rfc3339(),
            "message": {"content": prompt},
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.transcript())
            .unwrap();
        writeln!(file, "{line}").unwrap();
        key
    }

    /// A turn typed into the pane (a pointer wake or the operator):
    /// UserPromptSubmit, then one tool call.
    pub fn take_turn(&mut self, prompt: &str) -> String {
        let mut seen = self.start_turn(prompt);
        seen.push_str(&self.tool_call());
        seen
    }

    /// Only the start of a typed turn: the prompt and UserPromptSubmit.
    pub fn start_turn(&mut self, prompt: &str) -> String {
        let turn = self.prompt_hook_input(prompt);
        let output = handle_user_prompt_submit(&turn, Some(self.cas_root)).unwrap();
        // What `hooks::dispatch` does after a successful prompt hook.
        crate::turn_context::record_prompt_hook(self.cas_root, &turn);
        format!("{prompt}\n{}", output.user_prompt_context().unwrap_or_default())
    }

    /// A typed turn whose prompt hook ran but surfaced nothing (its drain
    /// failed): the turn counts as served.
    pub fn start_turn_with_failed_surfacing(&mut self, prompt: &str) -> String {
        let turn = self.prompt_hook_input(prompt);
        crate::turn_context::record_prompt_hook(self.cas_root, &turn);
        format!("{prompt}\n")
    }

    pub fn prompt_hook_input(&mut self, prompt: &str) -> HookInput {
        let key = self.begin_turn(prompt);
        let mut turn = self.hook_input("UserPromptSubmit");
        turn.user_prompt = Some(prompt.to_string());
        turn.prompt_id = Some(key);
        turn
    }

    /// A turn whose UserPromptSubmit hook never ran: a teammate-message turn,
    /// or a typed turn whose hook failed or is not installed.
    pub fn take_turn_without_prompt_hook(&mut self, prompt: &str) -> String {
        self.begin_turn(prompt);
        format!("{prompt}\n{}", self.tool_call())
    }

    /// A teammate-message turn that ends without a tool call: no hook runs.
    pub fn next_teammate_turn_without_tool_call(&mut self) -> Option<String> {
        let copy = self.teams_inbox.pop_front()?;
        let prompt =
            format!("<teammate-message teammate_id=\"supervisor\">\n{copy}\n</teammate-message>");
        self.begin_turn(&prompt);
        Some(format!("{prompt}\n"))
    }

    /// The turn boundary after the wake: Claude renders the queued copy.
    pub fn next_teammate_turn(&mut self) -> Option<String> {
        let copy = self.teams_inbox.pop_front()?;
        Some(self.take_turn_without_prompt_hook(&format!(
            "<teammate-message teammate_id=\"supervisor\">\n{copy}\n</teammate-message>"
        )))
    }

    /// One more tool call in the current turn: the PostToolUse context.
    pub fn tool_call(&mut self) -> String {
        let mut hook = self.hook_input("PostToolUse");
        hook.tool_name = Some("Read".into());
        match crate::handle_post_tool_use(&hook, Some(self.cas_root))
            .unwrap()
            .hook_specific_output
        {
            Some(HookSpecificOutput::PostToolUse { additional_context: Some(context), .. }) => {
                format!("{context}\n")
            }
            _ => String::new(),
        }
    }
}

/// Fresh Claude Teams member fixture: an initialised CAS root, its queue and
/// the double.
pub fn teams_member_root() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
    (temp, cas_root)
}

/// cas-a1ed: one Claude transcript line that starts a turn.
pub fn transcript_turn(session: &str, prompt_id: &str, at: chrono::DateTime<chrono::Utc>, prompt: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "type": "user",
            "sessionId": session,
            "promptId": prompt_id,
            "uuid": format!("uuid-{prompt_id}"),
            "timestamp": at.to_rfc3339(),
            "message": {"content": prompt},
        })
    )
}

/// cas-a1ed: `bytes` of tool results, the bulk of a long working turn.
pub fn transcript_tool_results(session: &str, bytes: usize) -> String {
    let line = format!(
        "{}\n",
        serde_json::json!({
            "type": "user",
            "sessionId": session,
            "uuid": "tool",
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": "x".repeat(8 * 1024)}]},
        })
    );
    line.repeat(bytes.div_ceil(line.len()))
}

pub fn append(path: &std::path::Path, text: &str) {
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

pub fn post_tool_context(hook: &HookInput, cas_root: &std::path::Path) -> Option<String> {
    match crate::handle_post_tool_use(hook, Some(cas_root)).unwrap().hook_specific_output {
        Some(HookSpecificOutput::PostToolUse { additional_context, .. }) => additional_context,
        _ => None,
    }
}

/// A busy Claude worker, in its real store and transcript layout.
pub struct BusyClaudeWorker {
    pub _project: TempDir,
    pub cas_root: std::path::PathBuf,
    pub transcript: std::path::PathBuf,
    pub hook: HookInput,
    pub store: SqlitePromptQueueStore,
}

impl BusyClaudeWorker {
    pub fn new() -> Self {
        let project = TempDir::new().unwrap();
        let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
        let store = store_at_root(&cas_root);
        let transcript = project.path().join("session.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let mut hook = input("worker");
        hook.cwd = project.path().to_string_lossy().into_owned();
        hook.transcript_path = Some(transcript.to_string_lossy().into_owned());
        Self { _project: project, cas_root, transcript, hook, store }
    }

    /// A turn starts, served by UserPromptSubmit.
    pub fn start_turn(&mut self, prompt_id: &str, at: chrono::DateTime<chrono::Utc>, prompt: &str) {
        append(&self.transcript, &transcript_turn(&self.hook.session_id, prompt_id, at, prompt));
        self.hook.prompt_id = Some(prompt_id.to_string());
        self.hook.hook_event_name = "UserPromptSubmit".into();
        crate::turn_context::record_prompt_hook(&self.cas_root, &self.hook);
        self.hook.hook_event_name = "PostToolUse".into();
        self.hook.tool_name = Some("Bash".into());
    }

    /// The worker keeps working: `bytes` more tool output, then a tool boundary.
    pub fn call_tool(&self, bytes: usize) -> Option<String> {
        append(&self.transcript, &transcript_tool_results(&self.hook.session_id, bytes));
        post_tool_context(&self.hook, &self.cas_root)
    }

    /// The daemon's busy-recipient pass: claim the row for the Teams
    /// transport, write the copy, and decline the wake on pane silence.
    pub fn supervisor_decides(&self, body: &str) -> i64 {
        let id = self.store.enqueue_with_session("supervisor", WORKER, body, SESSION).unwrap();
        assert!(self.store.claim_recipient_transport(id, WORKER).unwrap());
        self.store.record_wake_gate_decline(id, "pane has not been silent long enough").unwrap();
        self.store.record_deferred_inbox(id, 0).unwrap();
        id
    }

    pub fn receipt(&self, id: i64) -> Option<cas_store::SurfacingSource> {
        self.store.message_delivery_report(id).unwrap().unwrap().recipient_receipt
    }
}
