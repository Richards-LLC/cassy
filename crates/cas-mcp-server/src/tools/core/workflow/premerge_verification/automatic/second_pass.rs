//! A fresh reviewer argues against the blockers of a rejection before it is
//! recorded. Only a clear answer drops one (cas-0628aca5, measured in cas-0a24).

use super::*;
use super::super::super::verification_tools::{NO_CLEAR_ANSWER, review_content};
use cas_types::{SecondPass, SecondPassOutcome, review_issue_blocks_today};
use chrono::{DateTime, Duration, Utc};

const PROMPT: &str = include_str!("second_pass.md");
/// The slowest of the 47 measured passes took five minutes.
const LIMIT: Duration = Duration::minutes(8);
/// A pass with less time than this left would only be cut off.
const SHORTEST: Duration = Duration::minutes(2);
/// Kept between the pass's limit and the dispatch deadline, so the finished
/// review is still recorded, also by the minute sweep after a restart.
const RECORDING: Duration = Duration::minutes(3);

/// The review whose second pass writes `output`: a pass runs in its own
/// attempt folder inside the review's.
pub(super) fn reviewed(output: &Path) -> Option<PathBuf> {
    let review = output.parent()?.with_file_name("verdict.json");
    review.exists().then_some(review)
}

/// When a pass that outlived its server must stop.
#[cfg(unix)]
pub(super) fn stops_at(output: &Path, dispatch: &VerificationDispatch) -> DateTime<Utc> {
    (started(output) + LIMIT).min(dispatch.deadline_at - RECORDING)
}

fn started(output: &Path) -> DateTime<Utc> {
    std::fs::metadata(output.with_file_name("prompt.txt")).and_then(|prompt| prompt.modified())
        .map_or_else(|_| Utc::now(), DateTime::from)
}

/// Put the second pass's answer on each blocker of a rejection. `running` is
/// the output of a pass a lost server had already started. Every failure
/// leaves its blockers standing and says why.
pub(super) fn judge(
    core: &CasCore, task: &Task, dispatch: &VerificationDispatch, request: &mut crate::tools::VerificationAddRequest,
    review: &Path, running: Option<&Path>, run: &mut Runner,
) -> Result<(), String> {
    if !core.load_config().verification().second_pass { return Ok(()); }
    let Some(candidate) = candidate_for_dispatch(&core.cas_root, dispatch)? else { return Ok(()) };
    // A verdict that recording refuses goes back to its reviewer first.
    let Ok(verdict) = review_content(core, request, Some(dispatch)) else { return Ok(()) };
    let blockers: Vec<_> = verdict.issues.iter().enumerate().filter(|(_, issue)| review_issue_blocks_today(issue)).collect();
    if verdict.status != VerificationStatus::Rejected || blockers.is_empty() { return Ok(()); }

    let (since, mut harness) = (running.map_or_else(Utc::now, started), None);
    let answers = match running {
        Some(output) => std::fs::read(output).or_else(|_| std::fs::read(output.with_file_name("harness.stdout"))).map_err(|e| e.to_string()),
        None => argue(core, task, dispatch, &candidate, &blockers, review, run, &mut harness),
    }.and_then(|bytes| final_json_object(&bytes).ok_or_else(|| "its answer holds no JSON object".into()));
    let seconds = (Utc::now() - since).num_seconds().max(0) as u64;
    let harness = harness.map(|cli| cli.backend().name().to_string());

    let mut issues: serde_json::Value = serde_json::from_str(request.issues.as_deref().unwrap_or("[]")).map_err(|e| e.to_string())?;
    for (index, _) in &blockers {
        let (outcome, why) = answers.as_ref().map_err(Clone::clone).and_then(|answers| answer(answers, index + 1))
            .unwrap_or_else(|error| (SecondPassOutcome::Stands, format!(
                "{NO_CLEAR_ANSWER}: {}", crate::tools::service::agent_search_system::system::redact_known_credentials(&error))));
        issues[index]["triage"]["second_pass"] = serde_json::json!(SecondPass { outcome, why, harness: harness.clone(), seconds });
    }
    request.issues = Some(issues.to_string());
    Ok(())
}

/// What an approval overrode, for the supervisor.
pub(super) fn dropped(verdict: &Verification) -> Option<String> {
    let dropped: Vec<_> = verdict.issues.iter().filter_map(|issue| {
        let pass = issue.triage.argued_away()?;
        Some(format!("- {} {}: {} Dropped as {}: {}", issue.location(), issue.category, issue.problem,
            serde_json::json!(pass.outcome).as_str().unwrap_or_default(), pass.why))
    }).collect();
    (!dropped.is_empty()).then(|| format!("approved after the second pass dropped every blocker.\n{}\n{}", dropped.join("\n"), verdict.summary))
}

#[allow(clippy::too_many_arguments)]
fn argue(
    core: &CasCore, task: &Task, dispatch: &VerificationDispatch, candidate: &Candidate,
    blockers: &[(usize, &cas_types::VerificationIssue)], review: &Path, run: &mut Runner,
    harness: &mut Option<cas_mux::SupervisorCli>,
) -> Result<Vec<u8>, String> {
    let now = Utc::now();
    let ceiling = crate::host::host().dispatch_timing().ceiling;
    cas_store::extend_verification_dispatch_deadline(&core.cas_root, &dispatch.id, now, now + LIMIT + RECORDING, ceiling)
        .map_err(|e| store_refusal(&e))?;
    let live = cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id).map_err(|e| store_refusal(&e))?;
    let stop = (now + LIMIT).min(live.deadline_at - RECORDING);
    if stop - now < SHORTEST { return Err("the review left too little time for a second pass".into()); }

    let about = serde_json::json!({
        "title": task.title, "description": task.description, "acceptance_criteria": task.acceptance_criteria,
        "design": task.design, "close_reason": task.close_reason.as_ref().or(task.deliverables.parked_close_reason.as_ref()),
    });
    let findings: Vec<_> = blockers.iter().map(|(index, issue)| serde_json::json!({
        "id": (index + 1).to_string(), "file": issue.file, "line": issue.line, "problem": issue.problem, "steps": issue.triage.repro,
    })).collect();
    let json = |value: serde_json::Value| serde_json::to_string_pretty(&value).map_err(|e| e.to_string());
    let text = format!("{}\n## The task\n\n```json\n{}\n```\n\n## The findings\n\n```json\n{}\n```\n",
        PROMPT.replace("{base}", &candidate.target_sha), json(about)?, json(findings.into())?);

    let mut prompt = ReviewPrompt::second_pass(core, task, dispatch, text, stop);
    let mut output = attempt_output(review.parent().ok_or("review folder missing")?)?;
    let result = run(&live, &mut prompt, &mut output);
    *harness = prompt.harness();
    match result?.0 {
        HarnessRun::AccountsExhausted(detail) => Err(detail),
        HarnessRun::Exited(result) if !result.status.success() => Err(format!("harness exited {}", result.status)),
        HarnessRun::Exited(result) => Ok(std::fs::read(&output).unwrap_or(result.stdout)),
    }
}

/// The one answer to finding `id`, with its reason and the line that decides it.
fn answer(answers: &serde_json::Map<String, serde_json::Value>, id: usize) -> Result<(SecondPassOutcome, String), String> {
    let id = id.to_string();
    let checks: Vec<_> = answers.get("checks").and_then(|checks| checks.as_array()).into_iter().flatten()
        .filter(|check| check["id"].as_str() == Some(&id) || check["id"].to_string() == id).collect();
    let [check] = checks[..] else { return Err(format!("{} answers for this finding", checks.len())) };
    let outcome = serde_json::from_value(check["outcome"].clone()).map_err(|_| format!("unknown outcome {}", check["outcome"]))?;
    let why = check["why"].as_str().map(str::trim).filter(|why| !why.is_empty()).ok_or("no reason given")?;
    let at = check["file"].as_str().filter(|file| !file.is_empty()).map(|file| match check["line"].as_u64() {
        Some(line) => format!(" ({file}:{line})"),
        None => format!(" ({file})"),
    }).unwrap_or_default();
    Ok((outcome, format!("{why}{at}")))
}
