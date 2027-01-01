//! Antigravity (agy) hook wire adapter (EPIC cas-1314).
//!
//! agy speaks its own camelCase hook protocol; every Cassy guard speaks
//! Claude's. This module is the single translation point: [`to_claude_input`]
//! lifts an agy payload into the shape `HookInput` reads, and
//! [`project_output`] renders the guard's Claude-shaped answer in the shape agy
//! applies. agy only blocks a tool on exit 0 with `{"decision":"deny"}`; a
//! crash, timeout or unparseable reply lets the call run (upstream 1.5.25), so
//! the caller never leaves a PreToolUse failure to the harness.
use crate::hooks::{HookOutput, HookSpecificOutput};
use anyhow::{Context, bail};
use serde_json::{Map, Value, json};

/// True when the hook command was launched as `CAS_HOOK_HARNESS=agy cas hook ..`.
pub(super) fn is_agy() -> bool {
    std::env::var("CAS_HOOK_HARNESS").is_ok_and(|harness| harness.eq_ignore_ascii_case("agy"))
}

fn lift(fields: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(value) = fields.remove(from) {
        fields.entry(to.to_string()).or_insert(value);
    }
}

/// agy dispatches every MCP tool as `call_mcp_tool{ServerName, ToolName,
/// Arguments}`; the MCP gates (Slack transport, `factory`/`coordination`
/// actions, `mcp_execute` dispatch) match Claude's `mcp__<server>__<tool>` with
/// the tool's own arguments as its input. `Arguments` is an object in the hook
/// payload and a JSON string in the transcript, so a string is parsed.
fn mcp_call(args: &Value) -> Option<(String, Value)> {
    let server = args.get("ServerName")?.as_str()?;
    let tool = args.get("ToolName")?.as_str()?;
    let arguments = match args.get("Arguments") {
        Some(Value::String(text)) => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
        }
        Some(other) => other.clone(),
        None => json!({}),
    };
    Some((format!("mcp__{server}__{tool}"), arguments))
}

/// Remember which agy conversation this factory session is running, so
/// `peer_transcript` can read its transcript (agy mints its own conversation
/// id; the Cassy session id names no file). The payload's `conversationId` is
/// lifted into `session_id` by [`to_claude_input`] and then swapped for the
/// Cassy session, so the pairing has to be taken from the raw payload. Only a
/// harness verified as the owner of the exact, canonical session ID records
/// it, so a nested agy, a padded ID or an unreadable agent store leaves the
/// mapping alone. This never affects the guard: a failure is only logged.
pub(super) fn record_conversation(raw: &str, cas_root: Option<&std::path::Path>) {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    let conversation = ["rootConversationId", "conversationId"]
        .into_iter()
        .filter_map(|key| fields.get(key)?.as_str())
        .find(|id| !id.is_empty());
    let (Some(conversation), Some(state)) = (conversation, cas_pty::agy_state_dir()) else {
        return;
    };
    let Some(session) = super::owned_factory_session(cas_root) else {
        return;
    };
    if let Err(error) = cas_pty::record_agy_conversation_in(&state, &session, conversation) {
        tracing::debug!(%error, "could not record the agy conversation for this session");
    }
}

/// Whether to run the full hook handler. Every event but `UserPromptSubmit`
/// (agy's PreInvocation) always does. PreInvocation fires before every model
/// call, and only the first of a turn (`invocationNum` 0) may drain mail:
/// measured on agy 1.5.26 with gemini-3-flash, a system message injected there
/// was obeyed in 3 of 3 runs, while one injected after a tool result (a later
/// call) was shown to the model as data and ignored in 5 of 5, so draining the
/// inbox there would mark mail seen that no turn acted on. An unreadable
/// `invocationNum` leaves the mail unread for the next turn start.
pub(super) fn should_run_handler(event: &str, raw: &str, root: Option<&std::path::Path>) -> bool {
    use crate::hooks::handlers::handlers_middle::factory_inbox::record_turn_prompt_envelopes;
    use serde::Deserialize;

    if event != "UserPromptSubmit" {
        return true;
    }
    let Ok(payload) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(invocation) = payload["invocationNum"].as_u64() else {
        return false;
    };
    if invocation == 0 {
        return true;
    }

    // A steer is already in the model's input. Confirm only the transported
    // envelopes it carries, without draining the rest of the turn-start inbox.
    if let Some(root) = root
        && let Some(prompt) = payload["lastUserInput"].as_str()
        && prompt.contains("[cas #")
        && super::owned_factory_session(Some(root)).is_some()
        && let Ok(input) = crate::hooks::HookInput::deserialize(&payload)
    {
        record_turn_prompt_envelopes(root, &input, prompt);
    }
    false
}

/// Whether the model already answered `lastUserInput`, so a finished background
/// task, not a prompt, started this turn: agy reports `invocationNum` 0 and
/// repeats the old prompt for both. Says so only when the transcript holds the
/// newest step agy counted, since a prompt may not be written yet.
fn woken_by_background_task(fields: &Map<String, Value>) -> bool {
    let (Some(path), Some(steps)) = (
        fields.get("transcriptPath").and_then(Value::as_str),
        fields.get("initialNumSteps").and_then(Value::as_u64),
    ) else {
        return false;
    };
    let transcript = std::fs::read_to_string(path).unwrap_or_default();
    let mut newest = transcript
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .skip_while(|step| step["step_index"].as_u64() >= Some(steps))
        .peekable();
    newest
        .peek()
        .is_some_and(|step| step["step_index"].as_u64().map(|index| index + 1) == Some(steps))
        && newest.find_map(|step| match step["type"].as_str() {
            Some("USER_INPUT") => Some(false),
            Some("PLANNER_RESPONSE") => Some(true),
            _ => None,
        }) == Some(true)
}

/// An agy hook payload as the Claude-shaped JSON `HookInput` deserializes.
/// `toolCall.{name,args,id}` become `tool_name`/`tool_input`/`tool_use_id`
/// (`tool_alias` maps agy's `run_command`/`write_file` and their `CommandLine`/
/// `Path` keys onto the tools the guards judge, and a `call_mcp_tool` becomes
/// the `mcp__<server>__<tool>` call it dispatches), `conversationId` is the
/// session and a non-empty PostToolUse `error` is the tool response.
pub(super) fn to_claude_input(text: &str) -> anyhow::Result<String> {
    let Value::Object(mut fields) =
        serde_json::from_str::<Value>(text).context("agy hook input is not JSON")?
    else {
        bail!("agy hook input is not a JSON object");
    };
    lift(&mut fields, "conversationId", "session_id");
    lift(&mut fields, "modelName", "model");
    lift(&mut fields, "continuationActive", "stop_hook_active");
    // PreInvocation is installed as `cas hook UserPromptSubmit`; the prompt that
    // started the turn is `lastUserInput`. Other events carry it too, but only
    // a turn-start handler reads it as the submitted prompt.
    if fields.get("hookEventName").and_then(Value::as_str) == Some("PreInvocation") {
        fields.insert(
            "hookEventName".to_string(),
            Value::String("UserPromptSubmit".to_string()),
        );
        if !woken_by_background_task(&fields) {
            lift(&mut fields, "lastUserInput", "prompt");
        }
    }
    if let Some(Value::Object(mut call)) = fields.remove("toolCall") {
        if call.get("name").and_then(Value::as_str) == Some("call_mcp_tool")
            && let Some((name, arguments)) = call.get("args").and_then(mcp_call)
        {
            call.insert("name".to_string(), Value::String(name));
            call.insert("args".to_string(), arguments);
        }
        for (from, to) in [
            ("name", "tool_name"),
            ("args", "tool_input"),
            ("id", "tool_use_id"),
        ] {
            if let Some(value) = call.get(from) {
                fields
                    .entry(to.to_string())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    if let Some(Value::String(error)) = fields.remove("error")
        && !error.is_empty()
    {
        fields
            .entry("tool_response".to_string())
            .or_insert_with(|| json!({ "error": error }));
    }
    Ok(Value::Object(fields).to_string())
}

/// The reason a PreToolUse answer refuses the call, in any of the shapes a
/// guard emits: a `deny` permission decision, a gate-coded `block`, a bare
/// `block` or a halted session.
fn denial(output: &HookOutput) -> Option<String> {
    if let Some(reason) = crate::gates::facts::hook_denial(output) {
        return Some(reason.to_string());
    }
    if output.decision.as_deref() == Some("block") {
        return Some(output.reason.clone().unwrap_or_default());
    }
    (output.continue_session == Some(false)).then(|| output.stop_reason.clone().unwrap_or_default())
}

/// agy's reply that adds `context` to the conversation as a system message, or
/// an empty reply when there is nothing to add.
fn inject_steps(context: &str) -> Value {
    if context.trim().is_empty() {
        return json!({});
    }
    json!({ "injectSteps": [{ "systemMessage": { "systemMessage": context } }] })
}

/// `output` in the shape agy reads back for `event`.
pub(super) fn project_output(event: &str, output: &HookOutput) -> Value {
    match event {
        "PreToolUse" => {
            if let Some(reason) = denial(output) {
                return json!({ "decision": "deny", "reason": reason });
            }
            match output.hook_specific_output.as_ref() {
                Some(HookSpecificOutput::PreToolUse {
                    permission_decision: Some(decision),
                    permission_decision_reason,
                    ..
                }) if decision == "ask" => json!({
                    "decision": "ask",
                    "reason": permission_decision_reason.clone().unwrap_or_default(),
                }),
                _ => json!({ "decision": "allow" }),
            }
        }
        "SessionStart" => match output.hook_specific_output.as_ref() {
            Some(HookSpecificOutput::SessionStart {
                additional_context, ..
            }) => inject_steps(additional_context),
            _ => json!({}),
        },
        // PreInvocation's reply: a system message, shown to the model after the
        // prompt that started the turn.
        "UserPromptSubmit" => output.user_prompt_context().map_or(json!({}), inject_steps),
        // Claude's Stop `block` means "keep working"; agy's spelling is `continue`.
        "Stop" => match (output.decision.as_deref(), output.reason.as_deref()) {
            (Some("block"), reason) => {
                json!({ "decision": "continue", "reason": reason.unwrap_or_default() })
            }
            _ => json!({ "decision": "allow" }),
        },
        _ => json!({}),
    }
}

/// What `cas hook <event>` prints for agy: the JSON agy reads, except that a
/// PreToolUse run by the fail-closed wrapper (`sealed`) also carries its byte
/// count on a second line, so the wrapper can tell a whole reply from one cut
/// short.
pub(super) fn printable_output(event: &str, output: &HookOutput, sealed: bool) -> String {
    let json = project_output(event, output).to_string();
    if sealed && event == "PreToolUse" {
        cas_pty::seal_pre_tool_reply(&json)
    } else {
        json
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::HookInput;
    use crate::test_env_guard::TestEnvGuard;

    #[test]
    fn an_agy_payload_is_lifted_into_the_claude_shape_the_guards_read() {
        let text = to_claude_input(
            r#"{"hookEventName":"PostToolUse","conversationId":"c-1","cwd":"/ws","modelName":"m",
                "error":"exit status 1",
                "toolCall":{"id":"t-1","name":"run_command","args":{"CommandLine":"ls"}}}"#,
        )
        .unwrap();
        let input: HookInput = serde_json::from_str(&text).unwrap();
        assert_eq!(input.session_id, "c-1");
        assert_eq!(input.tool_name.as_deref(), Some("run_command"));
        assert_eq!(input.tool_use_id.as_deref(), Some("t-1"));
        assert_eq!(input.tool_input.unwrap()["CommandLine"], "ls");
        assert_eq!(input.tool_response.unwrap()["error"], "exit status 1");
        assert!(to_claude_input("not json").is_err());
    }

    /// The whole chain a worker's tool call takes: agy payload, adapter, the
    /// real PreToolUse guard, agy's exit-0 `deny` reply.
    #[cfg(unix)]
    #[test]
    fn an_agy_write_outside_the_worktree_leaves_as_exit_zero_deny_json() {
        let mut env = TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let cas_root = crate::store::init_cas_dir(&home.join("projects/agy")).unwrap();
        let worktree = cas_root.join("worktrees/lively-puma-3");
        std::fs::create_dir_all(&worktree).unwrap();
        for key in [
            "CAS_SCRATCHPAD",
            "CAS_SCRATCHPAD_PATH",
            "CLAUDE_SCRATCHPAD",
            "CAS_ROOT",
        ] {
            env.remove(key);
        }
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_FACTORY_SESSION", "cas-82ca");
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_AGENT_NAME", "lively-puma-3");
        env.set("CAS_CLONE_PATH", &worktree);
        let decide_call = |tool_call: Value| {
            let payload = json!({
                "hookEventName": "PreToolUse", "conversationId": "c-1", "cwd": worktree,
                "toolCall": tool_call,
            });
            let mut input: HookInput =
                serde_json::from_str(&to_claude_input(&payload.to_string()).unwrap()).unwrap();
            input.agent_role = Some("worker".into());
            let output = crate::hooks::handlers::handlers_events::handle_pre_tool_use(
                &input,
                Some(&cas_root),
            )
            .unwrap();
            project_output("PreToolUse", &output)
        };
        let decide = |target: &std::path::Path| {
            decide_call(json!({"id": "t", "name": "write_file", "args": {"Path": target, "Content": "x"}}))
        };
        let denied = decide(&home.join("agy-denied-probe.txt"));
        assert_eq!(denied["decision"], "deny", "{denied}");
        assert!(!denied["reason"].as_str().unwrap().is_empty(), "{denied}");
        assert_eq!(decide(&worktree.join("src/new.rs"))["decision"], "allow");

        // agy sends every MCP call as `call_mcp_tool`; a Slack write through a
        // non-Violet server is refused by the tool's real name (H-06 blocks for
        // every role), Cassy's own call passes.
        let mcp = |server: &str, tool: &str, arguments: Value| {
            decide_call(json!({"id": "t", "name": "call_mcp_tool",
                "args": {"ServerName": server, "ToolName": tool, "Arguments": arguments}}))
        };
        assert_eq!(mcp("slack", "send_message", json!({}))["decision"], "deny");
        assert_eq!(mcp("cas", "task", json!({"action": "mine"}))["decision"], "allow");
    }

    #[test]
    fn an_mcp_call_reaches_the_guards_as_its_server_tool_and_arguments() {
        for arguments in [json!({"action": "close"}), json!(r#"{"action":"close"}"#)] {
            let payload = json!({
                "hookEventName": "PreToolUse", "conversationId": "c-1",
                "toolCall": {"id": "t", "name": "call_mcp_tool",
                    "args": {"ServerName": "cas", "ToolName": "task", "Arguments": arguments}},
            });
            let input: HookInput =
                serde_json::from_str(&to_claude_input(&payload.to_string()).unwrap()).unwrap();
            assert_eq!(input.tool_name.as_deref(), Some("mcp__cas__task"));
            assert_eq!(input.tool_input.unwrap()["action"], "close");
        }
    }

    #[test]
    fn a_pre_tool_reply_under_the_wrapper_is_the_json_then_its_byte_count() {
        let deny = HookOutput {
            decision: Some("block".into()),
            reason: Some("no — café".into()),
            ..HookOutput::default()
        };
        let json = project_output("PreToolUse", &deny).to_string();
        assert!(json.starts_with(r#"{"decision":""#), "{json}");
        assert_eq!(
            printable_output("PreToolUse", &deny, true),
            format!("{json}\n{}", json.len())
        );
        assert!(
            json.len() > json.chars().count(),
            "the count is bytes, not characters"
        );
        // Without the wrapper, and for every other event, agy reads the bare JSON.
        assert_eq!(printable_output("PreToolUse", &deny, false), json);
        assert_eq!(
            printable_output("Stop", &deny, true),
            project_output("Stop", &deny).to_string()
        );
    }

    #[test]
    fn stop_block_becomes_continue_and_session_context_becomes_an_inject_step() {
        let block = HookOutput {
            decision: Some("block".into()),
            reason: Some("finish the task".into()),
            ..HookOutput::default()
        };
        assert_eq!(
            project_output("Stop", &block),
            json!({"decision": "continue", "reason": "finish the task"})
        );
        let start = HookOutput {
            hook_specific_output: Some(HookSpecificOutput::SessionStart {
                additional_context: "you are a worker".into(),
                reload_skills: None,
                session_title: None,
            }),
            ..HookOutput::default()
        };
        assert_eq!(
            project_output("SessionStart", &start),
            json!({"injectSteps": [{"systemMessage": {"systemMessage": "you are a worker"}}]})
        );
    }

    #[test]
    fn a_pre_invocation_hook_delivers_mail_only_at_the_first_model_call_of_a_turn() {
        let payload = |n: u64| {
            format!(
                r#"{{"hookEventName":"PreInvocation","conversationId":"c-1","invocationNum":{n},
                    "lastUserInput":"Message from supervisor: hi"}}"#
            )
        };
        // The turn's first call runs the turn-start handler; a call after a tool
        // result and a payload that cannot say which call it is leave mail unread.
        assert!(should_run_handler("UserPromptSubmit", &payload(0), None));
        assert!(!should_run_handler("UserPromptSubmit", &payload(1), None));
        assert!(!should_run_handler(
            "UserPromptSubmit",
            r#"{"conversationId":"c-1"}"#,
            None
        ));
        assert!(!should_run_handler("UserPromptSubmit", "not json", None));
        assert!(should_run_handler("PostToolUse", "not json", None));

        let input: HookInput =
            serde_json::from_str(&to_claude_input(&payload(0)).unwrap()).unwrap();
        assert_eq!(input.session_id, "c-1");
        assert_eq!(input.hook_event_name, "UserPromptSubmit");
        assert_eq!(
            input.submitted_prompt(),
            Some("Message from supervisor: hi")
        );

        // Measured on agy 1.6.7: a background wake repeats the answered prompt.
        let log = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            log.path(),
            r#"{"step_index":10,"type":"USER_INPUT"}
{"step_index":11,"type":"PLANNER_RESPONSE"}
{"step_index":12,"type":"SYSTEM_MESSAGE"}
"#,
        )
        .unwrap();
        for (steps, prompt) in [(11, Some("2+2?")), (12, None), (14, Some("2+2?"))] {
            let wake = json!({"hookEventName": "PreInvocation", "invocationNum": 0,
                "conversationId": "c-1", "lastUserInput": "2+2?", "initialNumSteps": steps,
                "transcriptPath": log.path()})
            .to_string();
            assert!(should_run_handler("UserPromptSubmit", &wake, None));
            let input: HookInput = serde_json::from_str(&to_claude_input(&wake).unwrap()).unwrap();
            assert_eq!(input.submitted_prompt(), prompt, "{steps} steps");
        }

        let mail = HookOutput::with_user_prompt_context("[incoming messages]\nping".into());
        assert_eq!(
            project_output("UserPromptSubmit", &mail),
            json!({"injectSteps": [{"systemMessage": {"systemMessage": "[incoming messages]\nping"}}]})
        );
        assert_eq!(
            project_output("UserPromptSubmit", &HookOutput::empty()),
            json!({})
        );
        assert_eq!(
            project_output(
                "UserPromptSubmit",
                &HookOutput::with_user_prompt_context("  ".into())
            ),
            json!({})
        );
    }

    #[test]
    fn mid_turn_steer_confirms_only_the_carried_message_without_draining_mail() {
        use cas_store::SurfacingSource::{HookSurfaced, TransportClaimed};

        let mut env = TestEnvGuard::temp_home();
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_HOOK_HARNESS", "agy");
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_SESSION_ID", "cas-sess");
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_AGENT_NAME", "worker");
        env.set("CAS_FACTORY_SESSION", "factory-agy");
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let enqueue = |body| {
            queue.enqueue_with_session("supervisor", "worker", body, "factory-agy").unwrap()
        };
        let steer = enqueue("status?");
        assert!(queue.claim_recipient_transport(steer, "worker").unwrap());
        let pending = enqueue("next assignment");
        let invoke = |prompt: &str| {
            let payload = json!({"hookEventName":"PreInvocation", "conversationId":"c-1",
                "invocationNum":3, "lastUserInput":prompt});
            let output = super::super::process_hook_input(
                "UserPromptSubmit", Ok(payload.to_string()), false,
            ).unwrap();
            assert_eq!(project_output("UserPromptSubmit", &output), json!({}));
            assert_eq!(queue.recipient_receipt(pending, "worker").unwrap(), None);
        };
        invoke("ordinary input");
        invoke(&format!("[cas #{steer} supervisor-authored 0s first]\nother body"));
        assert_eq!(queue.recipient_receipt(steer, "worker").unwrap(), Some(TransportClaimed));
        invoke(&format!("[cas #{steer} supervisor-authored 0s first]\nstatus?"));
        assert_eq!(queue.recipient_receipt(steer, "worker").unwrap(), Some(HookSurfaced));
    }

    #[cfg(unix)]
    #[test]
    fn a_factory_hook_records_the_conversation_its_session_runs() {
        let mut env = TestEnvGuard::temp_home();
        let state = cas_pty::agy_state_dir().unwrap();
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let unreadable = env.home().join("not-a-cas-dir");
        std::fs::write(&unreadable, "").unwrap();
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_SESSION_ID", "cas-sess");
        let both = r#"{"conversationId":"child","rootConversationId":"root"}"#;
        // A payload with no conversation, or not an object, records nothing.
        record_conversation(r#"{"hookEventName":"Stop"}"#, Some(root.as_path()));
        record_conversation("not json", Some(root.as_path()));
        record_conversation(both, None);
        record_conversation(both, Some(unreadable.as_path()));
        assert!(!state.join("cas-conversations").exists());

        record_conversation(both, Some(root.as_path()));
        let link = state.join("cas-conversations/cas-sess");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "root");

        env.set("CAS_ROOT", &root);
        env.set("CAS_HOOK_HARNESS", "agy");
        let hook = |event: &str, payload: &str| {
            super::super::process_hook_input(event, Ok(payload.into()), false).unwrap();
        };
        let mid_turn = |conversation: &str| {
            format!(r#"{{"hookEventName":"PreInvocation","conversationId":"{conversation}","invocationNum":1}}"#)
        };
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", "owner");
        env.set("CAS_FACTORY_SESSION", "factory-agy");
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "agy");
        hook("SessionStart", r#"{"hookEventName":"SessionStart","conversationId":"first"}"#);
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "first");
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut row = agents.get("cas-sess").unwrap();
        assert_eq!(row.role, cas_types::AgentRole::Supervisor);
        hook("UserPromptSubmit", r#"{"hookEventName":"PreInvocation","conversationId":"only","invocationNum":0,"lastUserInput":"hello"}"#);
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "only");
        let mut owner = crate::bounded_process::Command::new("sh")
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        row.pid = Some(owner.id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut row, owner.id());
        agents.register(&row).unwrap();
        hook("SessionStart", r#"{"hookEventName":"SessionStart","conversationId":"nested"}"#);
        hook("UserPromptSubmit", &mid_turn("nested"));
        hook("Stop", r#"{"hookEventName":"Stop","conversationId":"nested"}"#);
        env.set("CAS_SESSION_ID", " cas-sess ");
        hook("UserPromptSubmit", &mid_turn("padded"));
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "only");
        drop(owner.stdin.take());
        owner.wait().unwrap();

        // Outside a factory the Cassy session id names nothing to record.
        env.set("CAS_FACTORY_MODE", "0");
        record_conversation(r#"{"conversationId":"other"}"#, Some(root.as_path()));
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "only");
    }
}
