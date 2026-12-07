use crate::qa_impact::{Change, JourneyImpact};
use cas_store::{CheckOutcome, CheckStage, NewQualityEvent, QualityPayload};
use cas_types::Task;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

#[cfg(test)]
#[path = "templates_tests.rs"]
mod tests;

pub(super) fn selected(
    repo: &Path,
    qa: &crate::config::QaConfig,
    paths: &[String],
    head: &str,
) -> Result<Vec<JourneyImpact>, String> {
    let changes = paths.iter().map(Change::modified).collect::<Vec<_>>();
    let impact = crate::qa_impact::analyze(repo, qa, &changes, None, Some(head))
        .map_err(|error| error.to_string())?;
    Ok(impact
        .journeys
        .into_iter()
        .filter(|journey| {
            journey.status == "live"
                && matches!(journey.kind.as_deref(), Some("email" | "notification"))
        })
        .collect())
}

fn route(url: &str) -> String {
    url::Url::parse(url)
        .map(|url| url.path().to_owned())
        .unwrap_or_else(|_| url.split(['?', '#']).next().unwrap_or(url).to_owned())
}

fn digest(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn observations(journeys: &[JourneyImpact], run: &Value, head: &str) -> Vec<String> {
    let mut findings = Vec::new();
    let shots = run["screenshots"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for journey in journeys {
        let Some(entry) = &journey.entry else {
            continue;
        };
        let path = route(&entry.url);
        let widths = run["viewports"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let schemes = run["schemes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if widths.is_empty() || schemes.is_empty() {
            findings.push(format!("{} missing_matrix {path}", journey.id));
        }
        for viewport in widths {
            for scheme in schemes {
                let matching = shots
                    .iter()
                    .filter(|shot| {
                        shot["url"].as_str().is_some_and(|url| route(url) == path)
                            && shot["viewport"]["width"] == viewport["width"]
                            && shot["scheme"] == *scheme
                    })
                    .collect::<Vec<_>>();
                let cell = format!("{} {path} {}px {}", journey.id, viewport["width"], scheme);
                if matching.is_empty() {
                    findings.push(format!("missing_combination {cell}"));
                }
                for shot in matching {
                    let binding = &shot["templateBuild"];
                    if binding["revision"].as_str() != Some(head)
                        || binding["path"].as_str() != Some(path.as_str())
                        || !digest(binding["expected"].as_str())
                        || binding["expected"] != binding["observed"]
                    {
                        findings.push(format!("stale_render {cell}"));
                    }
                }
            }
        }
    }
    findings.sort();
    findings.dedup();
    findings
}

pub(super) fn observe(
    root: &Path,
    repo: &Path,
    task: &Task,
    anchor: &str,
    target: &str,
    head: &str,
    ledger: &Path,
) {
    let check = || -> Result<Vec<String>, String> {
        let qa = crate::config::Config::load(root)
            .map_err(|error| error.to_string())?
            .qa();
        let paths = super::production::delivery_paths(root, repo, task, anchor, target)?;
        let journeys = selected(repo, &qa, &paths, head)?;
        if journeys.is_empty() {
            return Ok(Vec::new());
        }
        let run = ledger
            .parent()
            .and_then(|dir| std::fs::read(dir.join(crate::qa_evidence::BATCH_VISUAL_REPORT)).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        Ok(observations(&journeys, &run, head))
    };
    let findings =
        check().unwrap_or_else(|error| vec![format!("template_scope_unavailable {error}")]);
    for finding in findings {
        tracing::warn!(task_id = %task.id, %finding, "nonblocking batch template advisory");
        let mut event = NewQualityEvent::new(
            format!(
                "batch_template_render|{}|{head}|{:x}",
                task.id,
                Sha256::digest(finding.as_bytes())
            ),
            QualityPayload::CheckRun {
                review: None,
                check_id: "batch_template_render".into(),
                stage: CheckStage::Qa,
                outcome: CheckOutcome::Fail,
                sha: Some(head.into()),
                minutes: None,
            },
        );
        event.task_id = Some(task.id.clone());
        event.local_note = Some(format!("allowed: {finding}"));
        crate::quality_ledger::emit(root, &event);
    }
}
