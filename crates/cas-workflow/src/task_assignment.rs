//! Durable assignment dispatch shared by task mutations and the director.

use cas_types::{AgentRole, Task, TaskStatus, TaskType};
use std::path::Path;

pub fn ensure_worker_staffing(task: &Task) -> Result<(), String> {
    if task.labels.iter().any(|label| label == "host-operations") {
        return Err(format!(
            "Task {} is labeled host-operations and cannot be staffed to a factory worker. \
             Hand it off to an authorized operator on the intended host. Record the host, \
             approved scope and owner in the task notes before execution; attach the outcome \
             and evidence afterward. The label does not authorize execution.",
            task.id,
        ));
    }
    Ok(())
}

/// Task staffing never creates verifier authority. Sealed daemon verifiers
/// receive their dispatch directly, rather than accepting an ordinary task.
// gate[G-156 assign]: Review assignment requires verdict authority
pub fn ensure_review_assignment(
    dispatch_id: Option<&str>,
    role: Option<AgentRole>,
) -> Result<(), String> {
    let Some(dispatch_id) = dispatch_id else { return Ok(()) };
    if role == Some(AgentRole::Supervisor) { return Ok(()) }
    Err(crate::gates::tag("G-156", format!(
        "Review dispatch {dispatch_id} cannot be assigned to an ordinary worker or an unverified identity. \
         Use Cassy's daemon-owned verifier on this exact dispatch, or have a registered supervisor \
         record the verdict with verification action=add dispatch_id={dispatch_id}. \
         Staffing a task does not grant verifier authority."
    )))
}

/// The one-line form of cas-writing-tests's "Fewest tests" principle, carried once by
/// every task start (cas-5a52).
pub const TEST_PRINCIPLE: &str = "Elegant tests, not copious: write the fewest tests that fail without the change, one per behaviour, \
     through the real path, replaying the real incident; extend an existing test before adding one, and fix or delete a flaky test \
     instead of retrying it (cas-writing-tests, Fewest tests).";

/// cas-5bf1: what a supervisor's brief, request_changes reason or acceptance
/// criteria may not ask for under cas-writing-tests ("Fewest tests", "assert
/// outcomes, not wording"). The phrases live in that skill's
/// `references/brief-test-phrases.txt`, which the skill owns and ships; this reads
/// them. A hit warns and never refuses; a negation in the clause before the ask
/// ("no message text assertions") is the rule itself, never a violation.
// gate[N-106 notice]: A brief asks to assert message or output text
const TEXT_ASSERTION_CODE: &str = "N-106";
// gate[N-107 notice]: A brief asks for a test per item
const PER_ITEM_TEST_CODE: &str = "N-107";

const BRIEF_TEST_PHRASES: &str = include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/brief-test-phrases.txt");

/// The phrase file's `[section]` as one case-insensitive pattern.
fn phrase_section(section: &str) -> regex::Regex {
    let mut current = "";
    let patterns: Vec<&str> = BRIEF_TEST_PHRASES
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter(|line| match line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            Some(name) => { current = name; false }
            None => current == section,
        })
        .collect();
    regex::Regex::new(&format!("(?i){}", patterns.iter().map(|pattern| format!("(?:{pattern})")).collect::<Vec<_>>().join("|")))
        .expect("brief-test-phrases.txt holds valid patterns")
}

static PHRASES: std::sync::LazyLock<[(&'static str, regex::Regex); 2]> = std::sync::LazyLock::new(|| {
    [(TEXT_ASSERTION_CODE, phrase_section(TEXT_ASSERTION_CODE)), (PER_ITEM_TEST_CODE, phrase_section(PER_ITEM_TEST_CODE))]
});
static NEGATION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| phrase_section("negation"));
static CLAUSE_BOUNDARY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| phrase_section("clause-boundary"));

/// The warning codes `text` earns, each at most once, in the file's order. A
/// match is forgiven only by a negation in its own clause before it: from the
/// previous clause boundary to the match start.
pub fn test_policy_warnings(text: &str) -> Vec<&'static str> {
    let mut codes = Vec::new();
    for sentence in text.split(['.', ';', '\n']) {
        for (code, pattern) in PHRASES.iter() {
            let asks = pattern.find_iter(sentence).any(|found| {
                let before = &sentence[..found.start()];
                let clause = CLAUSE_BOUNDARY.find_iter(before).last().map_or(before, |boundary| &before[boundary.end()..]);
                !NEGATION.is_match(clause)
            });
            if asks && !codes.contains(code) {
                codes.push(*code);
            }
        }
    }
    codes
}

/// The warnings appended to a response, empty when `text` complies. Each names
/// its rule through its code; the request is never refused.
pub fn test_policy_note(text: &str) -> String {
    test_policy_warnings(text)
        .into_iter()
        .map(|code| match code {
            TEXT_ASSERTION_CODE => crate::gates::tag("N-106", "\nWarning: this asks to assert message or output text; cas-writing-tests rules out wording assertions. Nothing was refused."),
            _ => crate::gates::tag("N-107", "\nWarning: this asks for a test per item; cas-writing-tests (Fewest tests) extends one existing test. Nothing was refused."),
        })
        .collect()
}

// gate[N-118 notice]: Task asks a worker for privileged production actions
const PRIVILEGED_PRODUCTION_CODE: &str = "N-118";

/// Whether `text` asks for production work the worker guards keep with the supervisor: a
/// denied service's promotion, rollout, production deploy or credentials, a denied CLI or MCP
/// call, or a production database change. A prohibition ("no production migration") is not a request.
fn asks_for_privileged_production(text: &str, denied_clis: &[String], denied_tools: &[String]) -> bool {
    use std::sync::LazyLock;
    static PRODUCTION: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(
        r"(?i)\b(?:production|prod)\b|\bprimary\s+(?:database|db|branch|migrations?)\b|\bneon\s+primary\b").unwrap());
    static DATABASE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(
        r"(?i)\b(?:neon(?:ctl)?|database|db|postgres\w*|migrat\w*)\b").unwrap());
    static DATABASE_CHANGE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(
        r"(?i)\b(?:migrat\w*|appl(?:y|ied|ying)|reset|delete|drop|truncate|restore|backfill|writ(?:e|es|ing)\s+to)\b").unwrap());
    static RELEASE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(
        r"(?i)\b(?:promot\w*|roll(?:ing|ed)?[- ]?(?:out|back)|credentials?)\b").unwrap());
    static DEPLOY: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\b(?:re)?deploy\w*").unwrap());
    static MCP_CALL: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\bmcp__\w+").unwrap());
    static PROHIBITION: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(
        r"(?i)^\W*(?:no|never|do not|don't)\s|\b(?:no|not|never|without|don't|avoid|instead of|rather than)\s+(?:\w+\s+){0,3}`?$").unwrap());

    let services: Vec<String> = denied_clis.iter().map(String::as_str)
        .chain(denied_tools.iter().flat_map(|pattern| pattern.split('*')).flat_map(|part| part.split("__")))
        .map(|name| name.trim().trim_matches('_').to_ascii_lowercase())
        .filter(|name| !name.is_empty() && name != "mcp")
        .collect();
    let clis: Vec<String> = denied_clis.iter().map(|cli| cli.trim()).filter(|cli| !cli.is_empty()).map(regex::escape).collect();
    let cli_call = (!clis.is_empty()).then(|| regex::Regex::new(
        &format!(r"(?i)`(?:npx\s+(?:-y\s+)?)?(?:{})(?:@\S+)?\s", clis.join("|"))).expect("escaped CLI names"));

    text.split(['\n', ';']).flat_map(|line| line.split(". ")).any(|sentence| {
        let requested = |found: &regex::Match| !PROHIBITION.is_match(&sentence[..found.start()]);
        let asks = |pattern: &regex::Regex| pattern.find_iter(sentence).any(|found| requested(&found));
        // Whole words: `vercel.json` names a file, not the service.
        let names_service = sentence
            .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .any(|word| services.iter().any(|service| word.trim_matches('.').eq_ignore_ascii_case(service)));
        let production = PRODUCTION.is_match(sentence);
        (names_service && (asks(&RELEASE) || (production && asks(&DEPLOY))))
            || (production && DATABASE.is_match(sentence) && asks(&DATABASE_CHANGE))
            || cli_call.as_ref().is_some_and(asks)
            || MCP_CALL.find_iter(sentence).any(|call| {
                let name = call.as_str().to_ascii_lowercase();
                services.iter().any(|service| name.contains(service.as_str())) && requested(&call)
            })
    })
}

/// Advice for a supervisor staffing `task` to a worker; it never refuses, and the worker
/// guards decide on their own. Empty for ordinary work.
pub fn privileged_production_note(cas_dir: &Path, task: &Task, brief: Option<&str>) -> String {
    let factory = crate::config::Config::load(cas_dir).ok().and_then(|config| config.factory)
        .or_else(|| crate::config::load_global_config().factory)
        .unwrap_or_default();
    let asks = [task.title.as_str(), task.description.as_str(), brief.unwrap_or_default()].into_iter()
        .any(|text| asks_for_privileged_production(text, &factory.worker_denied_clis, &factory.worker_denied_mcp_tools));
    if !asks {
        return String::new();
    }
    crate::gates::tag(PRIVILEGED_PRODUCTION_CODE, format!(
        "\nWarning: {} asks for privileged production actions a factory worker cannot complete. Workers do not use \
         operator-authenticated CLIs or MCP tools, H-09 refuses operator credential stores, and H-17 refuses production \
         database changes. Keep those steps with the supervisor and staff the worker on the rest. Nothing was refused.",
        task.id,
    ))
}

/// [`privileged_production_note`] for a task already assigned; a supervisor's own task needs none.
pub fn privileged_assignment_note(cas_dir: &Path, task: &Task) -> String {
    let Some(assignee) = task.assignee.as_deref() else { return String::new() };
    let supervisor = crate::store::open_agent_store(cas_dir).ok()
        .and_then(|store| store.list(None).ok())
        .is_some_and(|agents| agents.iter()
            .filter(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name))
            .max_by_key(|agent| agent.registered_at)
            .is_some_and(|agent| agent.role == AgentRole::Supervisor));
    if supervisor { String::new() } else { privileged_production_note(cas_dir, task, None) }
}

// gate[N-108 notice]: Acceptance proof depends on a later delivery stage
const LATE_ACCEPTANCE_PROOF_CODE: &str = "N-108";

pub fn acceptance_proof_warning(criteria: &str) -> String {
    static LATER_STAGE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:post[- ](?:deploy(?:ment)?|merge)|after\s+(?:the\s+)?(?:production\s+)?(?:deploy(?:ment)?|merge)|after\s+deploying\s+to\s+production)\b",
        ).unwrap()
    });
    static PROOF: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:measur(?:e|ed|ements?)|collect(?:ed)?|captur(?:e|ed)|observ(?:e|ed|ations?)|(?:monitor|record)(?:ed)?|metrics?|evidence|proof)\b",
        ).unwrap()
    });
    static SEPARATE_PROOF: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:as\s+(?:a\s+)?follow[- ]up\b|follow[- ]up\s*:|deferred\s+to\b|(?:from|in|to|on)\s+(?:(?:a|the)\s+)?(?:fixtures?|preview|staging)\b)",
        ).unwrap()
    });

    let needs_later_proof = criteria
        .split(['\n', ';'])
        .flat_map(|line| line.split(". "))
        .any(|clause| {
            LATER_STAGE.is_match(clause) && PROOF.is_match(clause) && !SEPARATE_PROOF.is_match(clause)
        });
    if needs_later_proof {
        crate::gates::tag(LATE_ACCEPTANCE_PROOF_CODE,
            "\n\nWarning: acceptance criteria may depend on evidence available only after merge or production deployment. State the expected outcome and name one observable proof you can collect before merge. Record the later measurement as a follow-up.")
    } else {
        String::new()
    }
}

/// Carried by every assignment and spawn brief. It points at the principle
/// rather than repeating it, since the task start the worker runs next
/// carries it (cas-d9db).
pub const WORKER_ASSIGNMENT_TEST_POLICY: &str = concat!(
    "Fewest tests: cas-writing-tests (task start states the principle). ",
    "Docs-only and no-code tasks prove their acceptance check instead (e.g. ",
    "markdownlint, `cas codemap status`, a published artifact); don't add code tests to them. ",
    "Your close parks the delivery; the merge verdict closes it. Never re-close or ask anyone to close for you."
);

/// Queue the assignment once for the current worker in its factory session. This
/// does not depend on the task appearing in the director's focused snapshot.
pub fn enqueue(cas_dir: &Path, task: &Task) -> crate::Result<Option<i64>> {
    enqueue_with_queue_occurrence(cas_dir, task, None, false, "")
}

pub fn enqueue_queued(cas_dir: &Path, task: &Task, occurrence: u64, initial: bool, repair_brief: &str) -> crate::Result<Option<i64>> {
    enqueue_with_queue_occurrence(cas_dir, task, Some(occurrence), initial, repair_brief)
}

// gate-audit[initial]: selector Initial enqueue is not a repair round; this flag chooses prompt identity and reuse, and fresh task leases own G-172 admission.
fn enqueue_with_queue_occurrence(cas_dir: &Path, task: &Task, occurrence: Option<u64>, initial: bool, repair_brief: &str) -> crate::Result<Option<i64>> {
    if !matches!(task.status, TaskStatus::Open | TaskStatus::InProgress)
        || matches!(task.task_type, TaskType::Epic | TaskType::Gate)
    {
        return Ok(None);
    }
    let Some(assignee) = task.assignee.as_deref() else {
        return Ok(None);
    };
    let agents = crate::store::open_agent_store(cas_dir)?.list(None)?;
    let worker = agents
        .iter()
        .filter(|agent| {
            cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name)
        })
        .max_by_key(|agent| agent.registered_at)
        .filter(|agent| {
            agent.role == AgentRole::Worker
                && agent.is_alive()
                && chrono::Utc::now()
                    .signed_duration_since(agent.last_heartbeat)
                    .num_seconds()
                    <= cas_types::DEFAULT_HEARTBEAT_TIMEOUT_SECS
        });
    if let Some(worker) = worker {
        crate::worker_lifecycle::ensure_assignment(crate::store::open_task_store(cas_dir)?.as_ref(), worker, task)
            .map_err(crate::error::CasError::Other)?;
        ensure_review_assignment(task.review_dispatch_id.as_deref(), Some(worker.role))
            .map_err(crate::error::CasError::Other)?;
    }
    // Queue admission precedes registration and optional prompt policy. A tail
    // is delivered by the ordered handoff, never as an immediate start prompt.
    if occurrence.is_none()
        && crate::worker_task_queue::admit_assignment(cas_dir, task, worker)?
    {
        return Ok(None);
    }
    let prompts = crate::config::Config::load(cas_dir)?.orchestration().auto_prompt;
    if occurrence.is_none() && (!prompts.enabled || !prompts.on_task_assigned) {
        return Ok(None);
    }
    let Some(worker) = worker else {
        return Ok(None);
    };
    let Some(session) = worker.factory_session.as_deref() else {
        return Ok(None);
    };
    // Respect hard start gates and external blockers through the canonical
    // ready policy. Ordinary blocks edges allow parallel preparation.
    if task.status == TaskStatus::Open
        && !crate::store::open_task_store(cas_dir)?
            .list_ready()?
            .iter()
            .any(|ready| ready.id == task.id)
    {
        return Ok(None);
    }
    let prefix = cas_factory_ops::worker_cli::worker_cli_from_agent(worker)
        .backend()
        .capabilities()
        .tool_prefix;
    let mut text = format!(
        "You have been assigned a new task:\nTask ID: {}\nTitle: {}\n\n\
         View full details: {prefix}task action=show id={}\n\
         Start working: {prefix}task action=start id={} brief=true\n\
         Successful task action=start is authoritative assignment acceptance; no prose ACK is required.\n\
         {}\n\
         While working, post progress notes with {prefix}task action=notes.\n\
         If blocked, add a blocker note, set status=blocked, then send {prefix}coordination action=message target=supervisor blocker=true summary=\"...\" message=\"...\".",
        task.id,
        task.title,
        task.id,
        task.id,
        WORKER_ASSIGNMENT_TEST_POLICY,
    );
    if occurrence.is_some() && task.status == TaskStatus::InProgress {
        let branch = task.deliverables.factory_branch_start.as_ref()
            .map(|start| start.branch.as_str()).unwrap_or("see task details");
        text = format!("You have been assigned a new task:\nTask ID: {}\nTitle: {}\n\nCassy started this task automatically from your queue. Branch: {branch}. No assignment ACK is needed.\n\nView full details: {prefix}task action=show id={}\n\n{}\n\nWhile working, post progress notes with {prefix}task action=notes id={}.", task.id, task.title, task.id, WORKER_ASSIGNMENT_TEST_POLICY, task.id);
    }
    text.push_str(&crate::finding_triage::focus_brief(cas_dir));
    text.push_str(repair_brief);
    if occurrence.is_some() && task.status == TaskStatus::InProgress {
        text = crate::prompt_revalidation::attach_queue_continuation(&text, &task.id);
    }
    let key = match occurrence {
        Some(occurrence) if !initial => format!("task-queue-assignment:{}:{}:{occurrence}", task.id, worker.id),
        _ => assignment_key(session, &worker.name, &task.id),
    };
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let mut result = queue.enqueue_idempotent(
        "task-assignment",
        &worker.name,
        &text,
        Some(session),
        Some(&format!("Assigned task: {}", task.id)),
        Some(cas_store::NotificationPriority::High),
        &key,
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    let mut upgraded = false;
    if initial && task.status == TaskStatus::InProgress
        && let cas_store::EnqueueIdempotentResult::AlreadyExists(id) = result
        && !queue.recipient_handed_off(id, &worker.name)?
        && let Some(row) = queue.queued_prompt(id)?
        && crate::prompt_revalidation::assignment_stale_task(
            &row.prompt, task.status, task.assignee.as_deref(), &worker.name,
        ).is_some()
    {
        // An Open assignment may still be waiting when its queue head starts.
        // Preserve the brief, but make that same pending row a continuation.
        let branch = task.deliverables.factory_branch_start.as_ref()
            .map(|start| start.branch.as_str()).unwrap_or("see task details");
        let continued = crate::prompt_revalidation::attach_queue_continuation(
            &format!("{}\n\nCassy started this task automatically from your queue. Branch: {branch}. No assignment ACK is needed.{repair_brief}",
                crate::prompt_revalidation::strip_assignment_envelopes(&row.prompt)), &task.id,
        );
        upgraded = queue.rewrite_pending(id, &continued, Some(&format!("Assigned task: {}", task.id)))?;
        if !upgraded {
            // A stale row can already be terminal at recovery. A fresh queue
            // occurrence remains actionable without rewriting delivery history.
            result = queue.enqueue_idempotent(
                "task-assignment", &worker.name, &text, Some(session),
                Some(&format!("Assigned task: {}", task.id)), Some(cas_store::NotificationPriority::High),
                &format!("task-queue-assignment:{}:{}:{}", task.id, worker.id, occurrence.unwrap_or_default()),
                Some(&cas_store::QueueOrigin::Daemon),
            )?;
        }
    }
    if upgraded || matches!(result, cas_store::EnqueueIdempotentResult::Created(_)) {
        if let Err(error) = cas_factory::notify_daemon(cas_dir) {
            tracing::debug!(%error, "assignment queued; daemon wake datagram unavailable");
        }
    }
    Ok(Some(match result {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    }))
}

/// Startup, registration repair and ordinary assignment share one durable row.
/// A queue successor uses its own occurrence key, so a later continuation is
/// never mistaken for the original launch instruction.
pub fn assignment_key(session: &str, worker: &str, task: &str) -> String {
    format!("task-assignment:{session}:{worker}:{task}")
}

/// A launched process is a new recipient even under a reused name. Rows its
/// predecessor received must not swallow this process's assignment, so the
/// shared key is scoped to one launch. Call once per launch, after it starts.
pub fn release_received_assignment_keys(
    cas_dir: &Path, session: &str, worker: &str,
) -> crate::Result<usize> {
    Ok(crate::store::open_prompt_queue_store(cas_dir)?.release_received_dedupe_keys(
        worker, session, &format!("task-assignment:{session}:{worker}:"),
    )?)
}

pub fn enqueue_spawn_message(
    cas_dir: &Path, session: &str, worker: &str, task: &str, message: &str,
) -> crate::Result<i64> {
    let result = crate::store::open_prompt_queue_store(cas_dir)?.enqueue_idempotent(
        "task-assignment", worker, message, Some(session),
        Some(&format!("Assigned task: {task}")), Some(cas_store::NotificationPriority::High),
        &assignment_key(session, worker, task), Some(&cas_store::QueueOrigin::Daemon),
    )?;
    Ok(match result {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    })
}
