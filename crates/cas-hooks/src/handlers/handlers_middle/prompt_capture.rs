use crate::handlers::*;
use cas_store::PromptQueueStore;


/// Combine the factory turn-start context with whatever the normal capture
/// path produced (cas-7a01).
///
/// The factory block goes first: it is the only part of the output that can
/// carry an instruction the agent has not seen yet.
fn merge_prompt_context(factory_context: String, base: HookOutput) -> HookOutput {
    match base.user_prompt_context() {
        Some(existing) if !existing.trim().is_empty() => {
            HookOutput::with_user_prompt_context(format!("{factory_context}\n\n{existing}"))
        }
        _ => HookOutput::with_user_prompt_context(factory_context),
    }
}

/// Claude also submits its own notifications through UserPromptSubmit. The
/// hook wire has no keyboard-origin bit, so require absent factory provenance
/// and reject the harness envelopes observed at this boundary. Check every
/// line: Claude can wrap a Commander relay in a teammate message before its
/// `[cas #…]` line.
pub(crate) fn is_operator_terminal_prompt(input: &HookInput, prompt: &str) -> bool {
    if !matches!(
        input.submitted_prompt_origin(),
        cas_core::hooks::types::SubmittedPromptOrigin::Operator
    ) {
        return false;
    }
    !is_harness_prompt(prompt)
}

/// cas-8737: a prompt carrying a harness envelope (relayed messages, wakes,
/// reminders, lifecycle relays) on any line. Shared with the Commander reply
/// mirror (cas-5c89), so the two agree on what an operator question is.
pub fn is_harness_prompt(prompt: &str) -> bool {
    const MACHINE_PREFIXES: &[&str] = &[
        "Another Claude session sent a message:",
        "CAS wake:",
        "CAS provenance:",
        "[cas #",
        "[supervisor reminder]",
        "[lifecycle",
        "[system-reminder]",
        "<task-notification",
        "<teammate-message",
        "<system-reminder",
    ];
    prompt.lines().any(|line| {
        let line = line.trim_start();
        // cas-7aca: a typed supervisor wake line starts its line, after any
        // paste wrapper (the shared anchored parse).
        MACHINE_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
            || super::factory_inbox::wake_line_id(line).is_some()
    }) || is_harness_whole_message(prompt.trim())
}

/// cas-7cd1: Codex records its launch context as user turns of their own
/// (`# AGENTS.md instructions for …`, or a whole `<environment_context>`
/// block), and the factory daemon types agent mail into a pane as
/// `Message from <sender>: [cas #…]` (`delivery::attribute_for_pty`) and its
/// wakes as `Message from lifecycle-…: …`. These shapes are classified on the
/// whole trimmed message, never per line, so an operator who pastes one of
/// them inside their own text still reaches Commander.
fn is_harness_whole_message(message: &str) -> bool {
    if message.starts_with("# AGENTS.md instructions for ")
        || (message.starts_with("<environment_context>")
            && message.ends_with("</environment_context>"))
    {
        return true;
    }
    message
        .strip_prefix("Message from ")
        .and_then(|rest| rest.split_once(": "))
        .is_some_and(|(sender, body)| {
            !sender.is_empty()
                && !sender.contains(char::is_whitespace)
                && (body.starts_with("[cas #")
                    || sender.starts_with("lifecycle-")
                    || sender.starts_with("lifecycle:"))
        })
}

/// cas-131a: an hour of work was due at a meeting the supervisor treated as
/// passing context. A scheduled event the operator names is a deadline to
/// look up, whether typed in the pane or sent from Commander.
pub(crate) fn meeting_lookup(text: &str) -> Option<&'static str> {
    const EVENTS: &[&str] = &[
        "meeting", "meetings", "demo", "demos", "presentation", "standup",
        "appointment", "interview", "webinar", "conference",
    ];
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mentioned = words.iter().any(|word| EVENTS.contains(&word.as_str()))
        || words.windows(2).any(|pair| pair[0] == "call" && pair[1] == "with");
    mentioned.then_some(
        "Meeting mentioned: look up its start on the operator's calendar now (a calendar tool or \
         the invite; ask once if neither is available). That start is the latest time for anything \
         they want to show there: work backwards from it and say plainly what will and won't be ready.",
    )
}

pub fn handle_user_prompt_submit(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    crate::timings::supervisor_launch_mark("first_prompt");
    // === FACTORY TURN-START INBOX CONTEXT (cas-7a01) ===
    //
    // cas-7a01 (GH #155): this is the *only* place in Cassy that reads the
    // prompt queue back and puts it in front of a recipient. Before it existed
    // the daemon's delivery had no counterpart, so a non-urgent message to an
    // idle Claude worker was written to an inbox file and never surfaced —
    // across turns the worker took.
    //
    // cas-78d3 (GH #165): this block now runs BEFORE the empty-prompt early
    // return, which used to sit at the top of this function. That ordering was
    // the third and worst instance of the same mistake: an unrelated capture
    // precondition ("is this prompt worth recording?") silently decided
    // whether a factory agent's mail got delivered at all. Combined with the
    // `prompt` vs `user_prompt` field-name mismatch it made the answer "no" on
    // every real Claude turn, which is why `acked_via = 'hook_surfaced'` had
    // never once been written by a live session. Surfacing must not depend on
    // the prompt: a blank or absent prompt is still a turn the recipient is
    // taking, and mail withheld from it is mail withheld indefinitely.
    let is_factory = crate::harness_policy::is_factory_agent(input);
    let is_supervisor = is_factory && crate::harness_policy::is_supervisor(input);
    // gate[N-82 notice]: Inbox turn-start block
    let factory_context = if is_factory {
        super::factory_inbox::surface_factory_inbox(cas_root, input).unwrap_or_default()
    } else {
        String::new()
    };
    // cas-a1ed: a turn whose prompt is a Teams copy Claude Code rendered
    // delivered that row. Record it after the "already shown" read above, so
    // no later tool boundary shows it again (cas-7bfa does the same for a
    // turn that fires no UserPromptSubmit).
    if is_factory && let Some(root) = cas_root {
        super::factory_inbox::record_turn_prompt_envelopes(
            root,
            input,
            input.submitted_prompt().unwrap_or_default(),
        );
    }
    let mut standby_resumed = String::new();
    if is_supervisor {
        if let (Some(root), Some(prompt), Ok(session)) = (
            cas_root,
            input.submitted_prompt(),
            std::env::var("CAS_FACTORY_SESSION"),
        ) {
            let prompt = prompt.trim();
            if !session.is_empty()
                && !prompt.is_empty()
                && is_operator_terminal_prompt(input, prompt)
            {
                // cas-94a0: the operator's first message brings a standby session back.
                if let Some(report) = crate::factory_standby::resume_for_operator_message(root, &session) {
                    standby_resumed = format!("\n{report}\n");
                }
                if let Ok(queue) = crate::store::open_prompt_queue_store(root) {
                    if let Some(id) = input.prompt_id.as_deref() {
                        let _ = queue.record_terminal_transcript_turn(
                            &session, &input.session_id, id, prompt, chrono::Utc::now(),
                        );
                    } else {
                        let _ = queue.record_terminal_operator_turn(&session, prompt);
                    }
                }
            }
        }
        // Pane input and a Commander relay typed into the pane are the
        // operator's words; surfaced Commander rows get theirs in the frame.
        let meeting = input
            .submitted_prompt()
            .filter(|prompt| {
                is_operator_terminal_prompt(input, prompt.trim())
                    || prompt.lines().any(|line| {
                        line.split_once("[cas #")
                            .and_then(|(_, rest)| rest.split_once(']'))
                            .is_some_and(|(header, _)| header.contains(" operator ") && header.contains(" verified "))
                    })
            })
            .and_then(meeting_lookup)
            .map(|lookup| format!("\n{lookup}\n"))
            .unwrap_or_default();
        // Supervisors still skip attribution capture — they don't write code.
        return Ok(HookOutput::with_user_prompt_context(format!("{factory_context}{standby_resumed}{meeting}")));
    }

    // Attribution capture genuinely needs prompt text; surfacing did not.
    // Now that the two are ordered correctly, an absent prompt only skips the
    // half that cannot work without one.
    let base = match input.submitted_prompt() {
        Some(prompt_text) => handle_user_prompt_submit_capture(
            input,
            cas_root,
            prompt_text,
            extract_preference_from_prompt,
        )?,
        None => HookOutput::empty(),
    };
    if factory_context.is_empty() {
        return Ok(base);
    }
    Ok(merge_prompt_context(factory_context, base))
}

/// Attribution capture + context/preference extraction: the historical body of
/// [`handle_user_prompt_submit`], unchanged. Split out (cas-7a01) so the
/// factory turn-start context can be merged into whatever it returns instead
/// of every early `HookOutput::empty()` silently discarding surfaced mail.
fn handle_user_prompt_submit_capture(
    input: &HookInput,
    cas_root: Option<&Path>,
    prompt_text: &str,
    extract_preference: impl FnOnce(&str) -> Option<ExtractedPreference>,
) -> Result<HookOutput, MemError> {
    // Check if Cassy is initialized (needed for all operations)
    let cas_root = match cas_root {
        Some(root) => root,
        None => return Ok(HookOutput::empty()),
    };

    // === ATTRIBUTION: Capture ALL prompts (even short ones) ===
    // This enables git blame-style attribution: tracing code back to prompts.
    // We capture all prompts because any prompt could trigger code changes.
    capture_prompt_for_attribution(cas_root, input, prompt_text);

    // cas-6249: a relayed supervisor message is attributed above, but only the
    // operator's own words can state a preference worth a draft rule.
    if !is_operator_terminal_prompt(input, prompt_text) {
        return Ok(HookOutput::empty());
    }

    // Skip very short prompts for context/preference extraction
    // (acknowledgments like "yes", "ok" don't need context entries)
    if prompt_text.len() < 20 {
        return Ok(HookOutput::empty());
    }

    // Check if this prompt seems important enough to capture as context.
    let is_important = is_important_prompt(prompt_text);

    if !is_important {
        return Ok(HookOutput::empty());
    }

    // Check if this prompt expresses a preference/rule that should be remembered
    if is_preference_prompt(prompt_text) {
        // Try to extract and create a rule from the preference
        if let Some(preference) = extract_preference(prompt_text) {
            // Create a rule from the extracted preference
            if let Ok(rule_store) = crate::store::open_rule_store(cas_root) {
                let rule_id = rule_store
                    .generate_id()
                    .unwrap_or_else(|_| "rule-auto".to_string());
                let scope = if preference.scope == "global" {
                    crate::types::Scope::Global
                } else {
                    crate::types::Scope::Project
                };

                let rule = crate::types::Rule {
                    origin_project: None,
                    id: rule_id.clone(),
                    content: preference.content.clone(),
                    scope,
                    status: crate::types::RuleStatus::Draft,
                    paths: preference.path_pattern.unwrap_or_default(),
                    tags: vec!["auto-extracted".to_string()],
                    helpful_count: 0,
                    harmful_count: 0,
                    created: chrono::Utc::now(),
                    source_ids: vec![],
                    last_accessed: None,
                    review_after: None,
                    category: crate::types::RuleCategory::General,
                    priority: 2, // Normal priority
                    surface_count: 0,
                    auto_approve_tools: None,
                    auto_approve_paths: None,
                    team_id: None,
                    share: None,
                    operator_authority: None,
                    stakeholder: None,
                };

                // gate[N-89 notice]: Auto-detected preference
                if rule_store.add(&rule).is_ok() {
                    // Return context to inform the user about the created rule.
                    // EPIC cas-8888 (cas-fd9f): own_tool_prefix() — was
                    // hardcoded to mcp__cas__.
                    let prefix = crate::harness_policy::own_tool_prefix();
                    let msg = format!(
                        "\n<system-reminder>\n📝 Auto-detected preference from your message: \"{}\"\n   Created rule {} (scope: {}). Use `{prefix}rule action=helpful id={}` to confirm and promote to active.\n</system-reminder>",
                        preference.content, rule_id, preference.scope, rule_id
                    );
                    return Ok(HookOutput::with_user_prompt_context(msg));
                }
            }
        }
    }

    // Silent success
    Ok(HookOutput::empty())
}

/// Capture a prompt for code attribution (git blame for AI sessions)
///
/// This function stores every user prompt in the prompts table, enabling
/// later attribution: "which prompt created this code?"
///
/// Unlike the context entry logic, this captures ALL prompts (even short ones)
/// because any prompt could trigger code changes.
pub fn capture_prompt_for_attribution(
    cas_root: &std::path::Path,
    input: &HookInput,
    prompt_text: &str,
) {
    // Try to open the prompt store
    let store = match open_prompt_store(cas_root) {
        Ok(s) => s,
        Err(_) => return, // Silent failure - don't break the hook
    };

    // Use session_id-based agent ID for attribution
    let agent_id = current_agent_id(input);

    // Get current task ID from the task store (if any task is in_progress)
    let task_id = get_current_task_id(cas_root);

    // Create the prompt entry
    let prompt = Prompt::with_task(
        generate_prompt_id(),
        input.session_id.clone(),
        agent_id,
        prompt_text.to_string(),
        task_id,
    );

    // Store silently - attribution is best-effort
    let _ = store.add(&prompt);
}

/// Generate a unique prompt ID using ULID
pub fn generate_prompt_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    // Simple ULID-like format: prompt-{timestamp_hex}-{random_hex}
    let random: u32 = rand::random();
    format!("prompt-{:x}-{:04x}", timestamp, random & 0xFFFF)
}

/// Get the ID of the currently in-progress task (if any)
pub fn get_current_task_id(cas_root: &std::path::Path) -> Option<String> {
    let store = open_task_store(cas_root).ok()?;

    // Get tasks that are in_progress
    let tasks = store.list(Some(TaskStatus::InProgress)).ok()?;

    // Return the first in-progress task (most likely the one being worked on)
    tasks.into_iter().next().map(|t| t.id)
}

/// Capture the conversation transcript and update prompts with messages (blame v2)
///
/// Called at session end to store the full conversation for each prompt,
/// enabling rich context display in `cas blame --verbose`.
pub fn capture_transcript_for_prompts(cas_root: &std::path::Path, input: &HookInput) {
    // Skip if no transcript path available
    let transcript_path = match &input.transcript_path {
        Some(path) => std::path::Path::new(path),
        None => return,
    };

    // Parse transcript into messages
    let messages = match crate::transcript::parse_transcript_to_messages(transcript_path) {
        Ok(msgs) if !msgs.is_empty() => msgs,
        _ => return, // No messages or parse error - silent failure
    };

    // Extract model and tool version from transcript
    let metadata =
        crate::transcript::extract_transcript_metadata(transcript_path).unwrap_or_default();

    // Open prompt store
    let prompt_store = match open_prompt_store(cas_root) {
        Ok(store) => store,
        Err(_) => return,
    };

    // Get all prompts for this session
    let prompts = match prompt_store.list_by_session(&input.session_id, 100) {
        Ok(p) => p,
        Err(_) => return,
    };

    if prompts.is_empty() {
        return;
    }

    // Group messages by their corresponding prompts based on user message content matching
    // We'll associate all messages with the last prompt (simplest approach)
    if let Some(last_prompt) = prompts.first() {
        // Update the prompt with messages and metadata
        if prompt_store
            .update_blame_fields(
                &last_prompt.id,
                &messages,
                metadata.model.as_deref(),
                metadata.tool_version.as_deref(),
            )
            .is_ok()
        {
            let model_info = metadata
                .model
                .as_ref()
                .map(|m| format!(", model: {m}"))
                .unwrap_or_default();
            eprintln!(
                "cas: Captured {} conversation messages for prompt {}{}",
                messages.len(),
                &last_prompt.id[..16.min(last_prompt.id.len())],
                model_info
            );
        }
    }
}

/// Determine if a user prompt is important enough to capture
pub fn is_important_prompt(prompt: &str) -> bool {
    let prompt_lower = prompt.to_lowercase();

    // Task indicators - starting a new task
    let task_indicators = [
        "implement",
        "create",
        "add",
        "fix",
        "update",
        "refactor",
        "build",
        "write",
        "design",
        "help me",
        "i need",
        "please",
        "could you",
        "can you",
    ];

    // Question indicators
    let question_indicators = [
        "how",
        "what",
        "why",
        "where",
        "when",
        "which",
        "should",
        "would",
        "is there",
        "are there",
        "?",
    ];

    // Check for task indicators
    for indicator in task_indicators.iter() {
        if prompt_lower.contains(indicator) {
            return true;
        }
    }

    // Check for question indicators
    for indicator in question_indicators.iter() {
        if prompt_lower.contains(indicator) {
            return true;
        }
    }

    // Capture longer prompts (likely detailed instructions)
    if prompt.len() > 100 {
        return true;
    }

    false
}

/// Detect if a user prompt expresses a preference or rule
///
/// Looks for patterns like:
/// - "never add TODOs" / "don't add TODOs"
/// - "always implement full functionality"
/// - "prefer X over Y" / "use X instead of Y"
pub fn is_preference_prompt(prompt: &str) -> bool {
    let prompt_lower = prompt.to_lowercase();

    // Too short to be a meaningful preference
    if prompt.len() < 15 {
        return false;
    }

    // Preference indicators - patterns that suggest a rule/preference
    let preference_patterns = [
        // Negative patterns
        "never ",
        "don't ",
        "dont ",
        "do not ",
        "don't ever",
        "avoid ",
        "stop ",
        // Positive patterns
        "always ",
        "prefer ",
        "i prefer ",
        "use ",
        // Comparative patterns
        " instead of ",
        " over ",
        " rather than ",
    ];

    // Check for preference indicators
    for pattern in preference_patterns.iter() {
        if prompt_lower.contains(pattern) {
            // Ensure there's meaningful content after the keyword
            // (not just "never" or "always" alone)
            if let Some(pos) = prompt_lower.find(pattern) {
                let after = &prompt_lower[pos + pattern.len()..];
                if after.trim().len() >= 5 {
                    return true;
                }
            }
        }
    }

    false
}

/// Extract a preference/rule from a user prompt using AI
///
/// Returns None if no clear preference is detected or extraction fails
pub fn extract_preference_from_prompt(prompt: &str) -> Option<ExtractedPreference> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt = Runtime::new().ok()?;

    // 3 second timeout - we don't want to delay the user too much
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(3),
            extract_preference_from_prompt_async(prompt),
        )
        .await
        .ok()? // Timeout -> Option
        .ok() // Result -> Option
    })
    .flatten() // Option<Option<T>> -> Option<T>
}

/// Async implementation of preference extraction: one low-effort model turn
async fn extract_preference_from_prompt_async(
    prompt: &str,
) -> Result<Option<ExtractedPreference>, MemError> {
    use cas_runtime::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    let prompt_text = format!(
        r#"Analyze this user prompt and determine if it expresses a coding preference or rule that should be remembered.

## User Prompt
{prompt}

## What Counts as a Preference
- Explicit rules: "never add TODOs", "always implement fully"
- Style preferences: "use async/await instead of .then()"
- Workflow rules: "run tests before committing"
- Code patterns: "prefer functional components"

## What to IGNORE
- Task requests: "fix the bug", "add a button"
- Questions: "how does this work?"
- Acknowledgments: "yes", "ok", "thanks"
- One-time instructions for current task only

## Task
If this is a preference that should be remembered for future sessions, extract it as JSON:
- content: The rule in imperative form ("Never X", "Always Y", "Use X instead of Y")
- scope: "global" if it's a personal preference, "project" if it seems project-specific
- confidence: 0.7-1.0 based on how clear and intentional the preference is

Respond with JSON only, no markdown:
{{"content": "...", "scope": "global", "confidence": 0.9}}

If this is NOT a preference to remember, respond with: null"#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "preference_extraction",
    )
    .await
    .map_err(|e| MemError::Other(format!("Preference extraction failed: {e}")))?;

    let response_text = result.text().trim();

    // Check for null response
    if response_text == "null" || response_text.is_empty() {
        return Ok(None);
    }

    // Parse JSON response
    let json_str = response_text
        .find('{')
        .and_then(|start| {
            response_text
                .rfind('}')
                .map(|end| &response_text[start..=end])
        })
        .unwrap_or(response_text);

    match serde_json::from_str::<ExtractedPreference>(json_str) {
        Ok(pref) if pref.confidence >= 0.7 => Ok(Some(pref)),
        Ok(_) => Ok(None),  // Low confidence, ignore
        Err(_) => Ok(None), // Parse failed, ignore
    }
}

#[cfg(test)]
mod local_prompt_tests {
    use super::*;
    use crate::cloud::{CloudConfig, SyncQueue};
    use crate::store::{SqliteStore, Store, open_store_local};
    use tempfile::TempDir;

    #[test]
    fn prompts_stay_in_attribution_without_memory_or_queue_rows() {
        let temp = TempDir::new().unwrap();
        let local = SqliteStore::open(temp.path()).unwrap();
        local.init().unwrap();
        let queue = SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        CloudConfig {
            token: Some("test-token".to_string()),
            ..Default::default()
        }
        .save_to_cas_dir(temp.path())
        .unwrap();

        let deliberate = Entry::new(
            "deliberate".to_string(),
            "Retain a chosen lesson".to_string(),
        );
        local.add(&deliberate).unwrap();
        let prompts = [
            "Please implement a durable local context capture for this project",
            "Read the complete worker startup brief and implement the assigned task before returning.",
            "<task-notification>completed</task-notification> Please read the output file.",
            "Please fix the build.\n<teammate-message teammate_id=\"director\">implement the fix</teammate-message>",
            "CAS wake: message 4184645 from director is in your inbox; please implement it",
            // cas-6249: a supervisor relay typed into a Codex worker's pane.
            "Message from daring-badger-18: [cas #599456 agent-authored 0s first] Please always rebase onto main before you push",
            "Please always run the full test suite before committing in this project",
        ];
        for prompt in prompts {
            let input: HookInput = serde_json::from_value(serde_json::json!({
                "session_id": "session-prompt-local",
                "cwd": "/tmp",
                "hook_event_name": "UserPromptSubmit",
                "prompt": prompt,
            }))
            .unwrap();
            handle_user_prompt_submit_capture(&input, Some(temp.path()), prompt, |text| {
                Some(ExtractedPreference {
                    content: text.to_string(),
                    scope: "project".to_string(),
                    confidence: 0.9,
                    path_pattern: None,
                })
            })
            .unwrap();
        }

        // cas-6249: the relay is attributed but only the operator's preference
        // becomes a draft rule, which is the queue's sole row.
        let drafts = crate::store::open_rule_store(temp.path()).unwrap().list().unwrap();
        let contents: Vec<_> = drafts.iter().map(|rule| rule.content.as_str()).collect();
        assert_eq!(
            contents,
            ["Please always run the full test suite before committing in this project"]
        );
        let queued: Vec<_> = queue.list_all(10).unwrap().into_iter().map(|row| row.entity_id).collect();
        assert_eq!(queued, [drafts[0].id.clone()]);

        let entries = open_store_local(temp.path()).unwrap().list().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, deliberate.id);
        let attributed = open_prompt_store(temp.path())
            .unwrap()
            .list_by_session("session-prompt-local", 100)
            .unwrap();
        assert_eq!(attributed.len(), prompts.len());
        for prompt in prompts {
            assert!(attributed.iter().any(|row| row.content == prompt));
        }
    }
}
