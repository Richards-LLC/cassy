use crate::HookInput;
use chrono::DateTime;
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;

const TAIL_BYTES: u64 = 1024 * 1024;

static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(?:\b|T)(?:(?:[01]?\d|2[0-3]):[0-5]\d(?::[0-5]\d)?(?:z|\s*[ap]\.?m\.?)?|(?:0?[1-9]|1[0-2])\s*[ap]\.?m\.?)(?:\s*(?:[ecmp][ds]?t|utc|gmt|[+-]\d\d:[0-5]\d))?\b"
).unwrap()
});
static INCOMING_CLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[cas #\d+ [^\]\r\n]+\][ \t]+(\[[^\]\r\n]+\])").unwrap());
static STAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[((?:0?[1-9]|1[0-2]):[0-5]\d [AP]M (?:[A-Z]{2,5}|[+-]\d\d:[0-5]\d))\]$").unwrap()
});
static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b\d+(?:\.\d+)?(?:\s*[–-]\s*\d+(?:\.\d+)?)?\s*(?:minutes?|mins?|hours?|hrs?|seconds?|secs?)\b"
).unwrap()
});
static ETA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b(?:eta|estimated|expect(?:ed)?|should|will|likely|another|remaining|left|(?:finish(?:es)?|complet(?:e|es)|ready|lands?|done) (?:by|in|at))\b"
).unwrap()
});
static CI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)\b(?:ci|github actions|runner(?:s|-minutes?)?|validation suite|test suite|suite runs?|workflows?)\b"
).unwrap()
});
static COST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:twice|doubled|double[- ](?:run|suite|cost)|repeated|duplicate[ds]?|\d+\s*(?:runs?|times|jobs?))\b|\$\s*\d",
    )
    .unwrap()
});
static RUN_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:/actions/runs/|\brun(?:\s+id)?\s*[#:=]?\s*`?)(\d+)\b").unwrap()
});
static DATE_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:TZ=[A-Za-z0-9_/'"+-]+\s+)?(?:/bin/)?date(?:\s|$)"#).unwrap()
});
// cas-131a: a status the operator acts on, stated from memory, was stale.
static STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:live|deployed|merged|released|shipped|approved|on (?:main|staging|prod(?:uction)?))\b").unwrap()
});
/// Shell programs that read a status source: Git, GitHub, a URL, a database
/// or a deploy host.
const SOURCE_PROGRAMS: &[&str] = &[
    "git", "gh", "curl", "cas", "psql", "sqlite3", "neonctl", "vercel", "wrangler", "kubectl", "fly", "flyctl",
];
static FAILED_COMMAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"exited with code [1-9]\d*").unwrap());

#[derive(Default)]
struct Receipts {
    clock_read: bool,
    stamped_clocks: HashSet<String>,
    eta: bool,
    runs: HashSet<u64>,
    source_read: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Missing {
    Clock,
    Eta,
    CiRun,
    Status,
}

// gate[N-117 notice]: Operator reply lacks timing or status evidence
pub(super) fn notice(input: &HookInput) -> Option<String> {
    if !crate::harness_policy::is_supervisor(input) || input.stop_hook_is_reentrant() {
        return None;
    }
    let reply = input.message.as_deref()?;
    if missing(reply, &Receipts::default()).is_empty() {
        return None;
    }
    let evidence = input
        .transcript_path
        .as_deref()
        .and_then(|path| transcript_tail(Path::new(path)))
        .map(|tail| receipts(&tail))
        .unwrap_or_default();
    let gaps: Vec<_> = missing(reply, &evidence).iter().map(|gap| match gap {
        Missing::Clock => "Read the current clock with `system action=estimate query=clock` before reporting a time.",
        Missing::Eta => "Read the active run or walk estimate and use its observed start and measured finish. If either is missing, say the ETA is unknown.",
        Missing::CiRun => "Inspect the run's jobs with `system action=estimate query=run:<id>` and cite the matching run ID or link beside the CI claim.",
        Missing::Status => "Read the source this turn (main, the deploy run, the database or the verifier verdict) before stating a status such as merged, deployed or live.",
    }).collect();
    (!gaps.is_empty()).then(|| crate::gates::tag("N-117", gaps.join(" ")))
}

fn missing(reply: &str, evidence: &Receipts) -> Vec<Missing> {
    let mut clock = false;
    let mut eta = false;
    let mut ci_run = false;
    let mut status = false;
    let mut fenced = false;
    for line in reply.lines().map(str::trim) {
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced || line.starts_with('>') {
            continue;
        }
        let has_clock = CLOCK.is_match(line);
        let has_duration = DURATION.is_match(line);
        let ci = CI.is_match(line);
        let has_eta = (has_clock || has_duration) && ETA.is_match(line);
        let mut run_ids = RUN_ID
            .captures_iter(line)
            .filter_map(|capture| capture[1].parse::<u64>().ok());
        let run_verified = run_ids.next().is_some_and(|id| evidence.runs.contains(&id))
            && run_ids.all(|id| evidence.runs.contains(&id));
        if has_eta {
            eta |= !evidence.eta;
        } else if has_clock && !evidence.clock_read && !run_verified {
            clock |= CLOCK
                .find_iter(line)
                .any(|time| !evidence.stamped_clocks.contains(&clock_key(time.as_str())));
        }
        if ci && (COST.is_match(line) || (has_duration && !has_eta)) {
            ci_run |= !run_verified;
        }
        status |= !evidence.source_read && STATUS.is_match(line);
    }
    [
        (clock, Missing::Clock),
        (eta, Missing::Eta),
        (ci_run, Missing::CiRun),
        (status, Missing::Status),
    ]
    .into_iter()
    .filter_map(|(set, gap)| set.then_some(gap))
    .collect()
}

fn clock_key(time: &str) -> String {
    time.trim_start_matches('0')
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '.')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn record_stamp(evidence: &mut Receipts, stamp: &str) {
    if let Some(stamp) = STAMP.captures(stamp.trim()) {
        let time = &stamp[1];
        if let Some(eastern_time) = time.strip_suffix(" ET") {
            evidence.stamped_clocks.insert(clock_key(eastern_time));
        }
        evidence.stamped_clocks.insert(clock_key(time));
    }
}

fn record_injected_context(evidence: &mut Receipts, text: &str) {
    let mut lines = text.lines().map(str::trim);
    let mut inbox = false;
    while let Some(line) = lines.next() {
        match line {
            "[incoming messages]" => inbox = true,
            "<cas-state>" => {
                if let Some(stamp) = lines.next() {
                    record_stamp(evidence, stamp);
                }
            }
            _ if inbox => {
                if let Some(stamp) = INCOMING_CLOCK.captures(line) {
                    record_stamp(evidence, &stamp[1]);
                }
            }
            _ => {}
        }
    }
}

fn record_injected_prompt(evidence: &mut Receipts, prompt: &str) {
    let prompt = prompt.trim();
    let body = prompt
        .strip_prefix("Message from ")
        .and_then(|rest| rest.split_once(": "))
        .map_or(prompt, |(_, body)| body.trim_start());
    let body = if body.starts_with("<teammate-message ") {
        body.split_once('\n')
            .map_or(body, |(_, body)| body.trim_start())
    } else {
        body
    };
    if let Some(stamp) = INCOMING_CLOCK.captures(body) {
        record_stamp(evidence, &stamp[1]);
    } else if let Some(first_line) = body.lines().next() {
        if first_line.starts_with("CAS wake:") {
            if let Some((_, stamp)) = first_line.rsplit_once(" [") {
                record_stamp(evidence, &format!("[{stamp}"));
            }
        } else if crate::handlers::handlers_middle::factory_inbox::wake_line_id(first_line)
            .is_some()
        {
            record_injected_context(evidence, body);
        }
    }
}

fn transcript_tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(if start == 0 {
        text.into_owned()
    } else {
        text.split_once('\n')?.1.to_owned()
    })
}

#[derive(Clone, Copy)]
enum ReadKind {
    Clock,
    Estimate,
    Run(u64),
    Date,
    Source,
    /// A Cassy tool result; `source` unless it only carried messages.
    Context { source: bool },
}

fn read_kind(name: &str, input: &Value) -> Option<ReadKind> {
    if matches!(
        name,
        "mcp__cas__system" | "mcp__cs__system" | "cas__system" | "cas_system"
    ) && input["action"] == "estimate"
    {
        return match input["query"].as_str()? {
            "clock" => Some(ReadKind::Clock),
            query if query.starts_with("run:") => {
                Some(ReadKind::Run(query.strip_prefix("run:")?.parse().ok()?))
            }
            query if query.starts_with("pipeline:") || query.starts_with("walk:") => {
                Some(ReadKind::Estimate)
            }
            _ => None,
        };
    }
    if matches!(name, "Bash" | "exec_command" | "functions.exec_command") {
        let command = input["command"]
            .as_str()
            .or_else(|| input["cmd"].as_str())?;
        if !command.contains(['\n', ';', '|', '&', '`', '$', '<', '>'])
            && DATE_COMMAND.is_match(command)
        {
            return Some(ReadKind::Date);
        }
        let program = command.split_whitespace().find(|word| !word.contains('='))?;
        return SOURCE_PROGRAMS
            .contains(&program.rsplit('/').next().unwrap_or(program))
            .then_some(ReadKind::Source);
    }
    ["mcp__cas__", "mcp__cs__", "cas__", "cas_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        .then_some(ReadKind::Context { source: !name.ends_with("coordination") })
}

fn result_json(value: &Value) -> Option<Value> {
    if let Some(text) = value.as_str() {
        let decoded = serde_json::from_str::<Value>(text).ok()?;
        return (!decoded.is_string())
            .then(|| result_json(&decoded))
            .flatten();
    }
    if value["isError"] == true || value["is_error"] == true {
        return None;
    }
    if let Some(blocks) = value.as_array() {
        return blocks.iter().find_map(result_json);
    }
    if let Some(content) = value.get("content").or_else(|| value.get("text")) {
        return result_json(content);
    }
    value.is_object().then(|| value.clone())
}

fn result_text(value: &Value) -> Option<&str> {
    if let Some(blocks) = value.as_array() {
        return blocks.iter().find_map(result_text);
    }
    value.as_str().or_else(|| value["text"].as_str())
}

fn record_context_value(evidence: &mut Receipts, value: &Value) {
    if let Some(text) = value.as_str() {
        if let Ok(parsed @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text) {
            record_context_value(evidence, &parsed);
        } else {
            record_injected_context(evidence, text);
        }
    } else if let Some(blocks) = value.as_array() {
        for block in blocks {
            record_context_value(evidence, block);
        }
    } else if value["isError"] != true
        && value["is_error"] != true
        && let Some(content) = value.get("content").or_else(|| value.get("text"))
    {
        record_context_value(evidence, content);
    }
}

fn record(evidence: &mut Receipts, kind: ReadKind, output: &Value) {
    if matches!(kind, ReadKind::Date) {
        evidence.clock_read |= result_text(output).is_some_and(|text| {
            !FAILED_COMMAND.is_match(text) && CLOCK.is_match(text.lines().last().unwrap_or(""))
        });
        return;
    }
    if matches!(kind, ReadKind::Source) {
        evidence.source_read |= !result_text(output).is_some_and(|text| FAILED_COMMAND.is_match(text));
        return;
    }
    record_context_value(evidence, output);
    if let ReadKind::Context { source } = kind {
        evidence.source_read |= source;
        return;
    }
    let Some(output) = result_json(output) else {
        return;
    };
    let time = |item: &Value| DateTime::parse_from_rfc3339(item.as_str()?).ok();
    match kind {
        ReadKind::Clock => evidence.clock_read |= time(&output["observed_at"]).is_some(),
        ReadKind::Estimate => {
            let active = &output["active"];
            evidence.eta |= time(&active["typical_finish_at"])
                .zip(time(&active["observed_at"]))
                .is_some_and(|(finish, observed)| finish >= observed)
                && time(&active["start"]["started_at"]).is_some()
                && output["evidence_count"]
                    .as_u64()
                    .is_some_and(|count| count > 0);
        }
        ReadKind::Run(id)
            if output["run_id"].as_u64() == Some(id)
                && output["jobs"].is_array()
                && time(&output["observed_at"]).is_some() =>
        {
            evidence.runs.insert(id);
            evidence.source_read = true;
        }
        _ => {}
    }
}

fn receipts(tail: &str) -> Receipts {
    let mut found_turn = false;
    let mut claude_turn_closed = false;
    let mut calls = HashMap::new();
    let mut evidence = Receipts::default();
    for row in tail
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        if row["isSidechain"] == true {
            continue;
        }
        let kind = row["type"].as_str().unwrap_or("");
        let blocks = row["message"]["content"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let payload = &row["payload"];
        let claude_prompt = kind == "user"
            && row["isMeta"] != true
            && (row["message"]["content"].is_string()
                || (blocks.iter().any(|b| b["type"] == "text")
                    && blocks.iter().all(|b| b["type"] != "tool_result")));
        let queued_prompt = kind == "attachment" && row["attachment"]["type"] == "queued_command";
        let codex_start = kind == "event_msg"
            && matches!(
                payload["type"].as_str(),
                Some("task_started" | "turn_started")
            );
        if kind == "system" && row["subtype"] == "turn_duration" {
            claude_turn_closed = true;
        }
        if claude_prompt
            || queued_prompt
            || codex_start
            || (claude_turn_closed && kind == "assistant")
        {
            found_turn = true;
            claude_turn_closed = false;
            calls.clear();
            evidence = Receipts::default();
        }
        if !found_turn {
            continue;
        }
        let attachment = &row["attachment"];
        if claude_prompt || queued_prompt {
            let content = if queued_prompt {
                &attachment["prompt"]
            } else {
                &row["message"]["content"]
            };
            if let Some(prompt) = content.as_str() {
                record_injected_prompt(&mut evidence, prompt);
            } else {
                for prompt in blocks.iter().filter_map(|block| block["text"].as_str()) {
                    record_injected_prompt(&mut evidence, prompt);
                }
            }
        }
        if kind == "attachment"
            && attachment["type"] == "hook_additional_context"
            && matches!(
                attachment["hookEvent"].as_str(),
                Some("UserPromptSubmit" | "PreToolUse" | "PostToolUse")
            )
        {
            record_context_value(&mut evidence, &attachment["content"]);
        }
        if kind == "response_item" {
            match payload["type"].as_str() {
                Some("message") if payload["role"] == "user" => {
                    for prompt in payload["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|block| block["text"].as_str())
                    {
                        record_injected_prompt(&mut evidence, prompt);
                    }
                }
                Some("function_call") => {
                    if let (Some(id), Some(name), Some(args)) = (
                        payload["call_id"].as_str(),
                        payload["name"].as_str(),
                        payload["arguments"].as_str(),
                    ) && let Ok(input) = serde_json::from_str(args)
                        && let Some(kind) = read_kind(name, &input)
                    {
                        calls.insert(id.to_owned(), kind);
                    }
                }
                Some("function_call_output") => {
                    if let Some(kind) = payload["call_id"].as_str().and_then(|id| calls.remove(id))
                    {
                        record(&mut evidence, kind, &payload["output"]);
                    }
                }
                _ => {}
            }
            continue;
        }
        for block in blocks {
            if kind == "assistant"
                && block["type"] == "tool_use"
                && let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str())
                && let Some(kind) = read_kind(name, &block["input"])
            {
                calls.insert(id.to_owned(), kind);
            }
            if kind == "user"
                && block["type"] == "tool_result"
                && let Some(kind) = block["tool_use_id"]
                    .as_str()
                    .and_then(|id| calls.remove(id))
                && block["is_error"] != true
            {
                record(&mut evidence, kind, &block["content"]);
            }
        }
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stop_accepts_only_current_injected_clock_stamps() {
        let temp = tempfile::tempdir().unwrap();
        let transcript = temp.path().join("reply.jsonl");
        let mut input: HookInput = serde_json::from_value(json!({
            "session_id": "stamp-test", "hook_event_name": "Stop", "agent_role": "supervisor",
            "transcript_path": transcript,
        }))
        .unwrap();
        let codex_start = json!({"type":"event_msg", "payload":{"type":"task_started"}});
        let incoming = "[cas #42 supervisor-authored 0s first] [12:45 AM ET]";
        let snapshot = "<cas-state>\n[12:45 AM ET]\nworkers: 1 executing\n</cas-state>";
        let codex_prompt = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
        let claude_prompt = json!({"type":"user","message":{"content":"Give me the status"}});
        let claude_context = |text: &str| json!({"type":"attachment","attachment":{"type":"hook_additional_context","hookEvent":"UserPromptSubmit","content":[text]}});
        for rows in [
            [
                codex_start.clone(),
                codex_prompt(&format!(
                    "Message from supervisor: {incoming}\nUpdate the status."
                )),
            ],
            [
                codex_start.clone(),
                codex_prompt(&format!(
                    "wake: status from worker (msg 42) · state below\n{snapshot}"
                )),
            ],
            [
                claude_prompt.clone(),
                claude_context(&format!(
                    "[incoming messages]\n--- from supervisor (message 42) ---\n{incoming}\nUpdate the status."
                )),
            ],
            [claude_prompt, claude_context(snapshot)],
        ] {
            std::fs::write(&transcript, format!("{}\n{}\n", rows[0], rows[1])).unwrap();
            input.message = Some("The update was shown at [12:45 AM ET].".into());
            assert!(notice(&input).is_none());
            input.message = Some("The update was shown at 12:46 AM ET.".into());
            assert!(notice(&input).is_some());
            input.message = Some("I saw it at 12:45 AM ET and replied at 12:46 AM ET.".into());
            assert!(notice(&input).is_some());

            std::fs::write(
                &transcript,
                format!("{}\n{}\n{}\n", rows[0], rows[1], rows[0]),
            )
            .unwrap();
            input.message = Some("The update was shown at 12:45 AM ET.".into());
            assert!(notice(&input).is_some());
        }
    }

    /// cas-131a: a merged, live or deployed claim needs a read of its source
    /// in the same turn. A failed command or a sent message is not a read.
    #[test]
    fn stop_advises_on_status_claims_without_a_source_read_this_turn() {
        let reply = "Merged and live on main.";
        assert_eq!(missing(reply, &Receipts::default()), [Missing::Status]);
        for (name, input, output, read) in [
            ("Bash", json!({"command":"git log --oneline -1 origin/main"}), "94328f2 Merge", true),
            ("mcp__cas__task", json!({"action":"show","id":"cas-1"}), "Status: Closed", true),
            ("Bash", json!({"command":"gh run view 1"}), "exited with code 1", false),
            ("mcp__cas__coordination", json!({"action":"message"}), "sent", false),
        ] {
            let turn = [
                json!({"type":"user","message":{"content":"Is it live?"}}),
                json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":name,"id":"read","input":input}]}}),
                json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"read","content":output}]}}),
            ];
            let evidence = receipts(&turn.map(|row| row.to_string()).join("\n"));
            assert_eq!(missing(reply, &evidence).is_empty(), read, "{name} {input}");
        }
    }

    #[test]
    fn stop_advises_on_claims_without_current_matching_receipts() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let transcript = project.path().join("reply.jsonl");
        let reply = "It's 11:10 PM ET.\nETA is 11:18 PM ET.\nCI ran the suite twice in run 48001.";
        let input: HookInput = serde_json::from_value(json!({
            "session_id": "timing-test", "hook_event_name": "Stop", "agent_role": "supervisor",
            "transcript_path": transcript, "last_assistant_message": reply,
        }))
        .unwrap();
        let output = super::super::handle_stop(&input, Some(&root)).unwrap();
        assert!(output.decision.is_none());
        assert!(output.system_message.unwrap().contains("[N-117]"));

        let expected = [Missing::Clock, Missing::Eta, Missing::CiRun];
        assert_eq!(missing(reply, &Receipts::default()), expected);
        let receipt_data = [
            ("clock", json!({"observed_at":"2026-12-05T04:10:00Z"})),
            (
                "pipeline:lane_ci:1234567",
                json!({
                    "evidence_count":5,
                    "active":{
                        "observed_at":"2026-12-05T04:10:00Z", "start":{"started_at":"2026-12-05T04:08:00Z"},
                        "typical_finish_at":"2026-12-05T04:18:00Z",
                    },
                }),
            ),
            (
                "run:48001",
                json!({"observed_at":"2026-12-05T04:10:00Z", "run_id":48001, "jobs":[]}),
            ),
        ];
        for codex in [false, true] {
            let new_turn = if codex {
                json!({"type":"event_msg", "payload":{"type":"task_started"}})
            } else {
                json!({"type":"user", "message":{"content":"How long?"}})
            };
            let mut rows = vec![new_turn.clone()];
            for (query, result) in &receipt_data {
                let args = json!({"action":"estimate", "query":query});
                let content = json!([{"type":"text", "text":result.to_string()}]);
                if codex {
                    rows.push(json!({"type":"response_item","payload":{"type":"function_call","name":"mcp__cs__system","call_id":query,"arguments":args.to_string()}}));
                    rows.push(json!({"type":"response_item","payload":{"type":"function_call_output","call_id":query,"output":{"content":content}}}));
                } else {
                    rows.push(json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"mcp__cas__system","id":query,"input":args}]}}));
                    rows.push(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":query,"content":content}]}}));
                }
            }
            let write = |rows: &[Value]| {
                std::fs::write(
                    &transcript,
                    rows.iter()
                        .map(Value::to_string)
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .unwrap();
            };
            write(&rows);
            assert!(notice(&input).is_none());
            let wrong_run = reply.replace("48001", "48002");
            let evidence = receipts(&std::fs::read_to_string(&transcript).unwrap());
            assert_eq!(missing(&wrong_run, &evidence), [Missing::CiRun]);
            rows.push(new_turn);
            write(&rows);
            let evidence = receipts(&std::fs::read_to_string(&transcript).unwrap());
            assert_eq!(missing(reply, &evidence), expected);
        }
    }
}
