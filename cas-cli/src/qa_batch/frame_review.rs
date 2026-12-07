use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

const CHECK: &str = "qa_frame_review_advisory";

#[derive(Serialize)]
struct Evidence {
    counts: Counts,
    frames: Vec<Frame>,
    reviews: Vec<Value>,
}

#[derive(Default, Serialize)]
struct Counts {
    expected: usize,
    reviewed: usize,
    missing: usize,
    substituted: usize,
    failed: usize,
    missing_states: usize,
    invalid: usize,
}

#[derive(Serialize)]
struct Frame {
    path: String,
    sha256: Option<String>,
    sweep_sha256: Option<String>,
    issues: BTreeSet<&'static str>,
}

fn capture(dir: &Path, name: &str) -> Option<String> {
    let path = crate::qa_ledger::evidence_cell_path(dir, name)?;
    crate::artifacts::digest_file(&path)
        .ok()
        .map(|(digest, _)| digest)
}

fn collect(ledger: &Path, body: &str, report: &crate::qa_ledger::Report) -> Evidence {
    let dir = ledger.parent().unwrap_or_else(|| Path::new("."));
    let name = |path: &str| {
        crate::qa_ledger::evidence_cell_name(dir, path).unwrap_or_else(|| path.to_owned())
    };
    let mut expected = BTreeMap::<String, Option<String>>::new();
    for row in &report.rows {
        let path = row.evidence_path.as_str();
        if [".png", ".jpg", ".jpeg", ".webp"]
            .iter()
            .any(|suffix| path.to_ascii_lowercase().ends_with(suffix))
        {
            expected.insert(name(path), None);
        }
    }
    let mut index = false;
    for line in body.lines() {
        if line.starts_with("## ") {
            index = line.trim() == "## Frame index";
        }
        if index
            && let Some((_, path)) = line
                .strip_prefix("- ")
                .and_then(|line| line.split_once(": "))
        {
            expected.insert(name(path.trim()), None);
        }
    }
    if let Some(run) = crate::qa_evidence::resolve_bundle_file(
        dir,
        "batch sweep",
        crate::qa_evidence::BATCH_VISUAL_REPORT,
    )
    .ok()
    .and_then(|path| std::fs::read(path).ok())
    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        && let Some(shots) = run["screenshots"].as_array()
    {
        for shot in shots {
            if let Some(path) = shot["path"].as_str() {
                expected.insert(
                    name(&format!("visual-qa/{path}")),
                    shot["sha256"].as_str().map(str::to_owned),
                );
            }
        }
    }
    let mut counts = Counts {
        expected: expected.len(),
        ..Counts::default()
    };
    let reviews: Vec<Value> = body
        .lines()
        .filter_map(|line| line.strip_prefix("design-ux-review: "))
        .filter_map(|line| match serde_json::from_str::<Value>(line) {
            Ok(value) if value.is_object() => Some(value),
            _ => {
                counts.invalid += 1;
                None
            }
        })
        .collect();
    for review in &reviews {
        if review["frame"]
            .as_str()
            .is_none_or(|frame| !expected.contains_key(&name(frame)))
        {
            counts.substituted += 1;
        }
    }
    let frames = expected
        .into_iter()
        .map(|(path, sweep_sha256)| {
            let sha256 = capture(dir, &path);
            let mut issues = BTreeSet::new();
            let bound: Vec<_> = reviews
                .iter()
                .filter(|review| {
                    review["frame"]
                        .as_str()
                        .is_some_and(|frame| name(frame) == path)
                })
                .collect();
            if bound.is_empty() {
                issues.insert("missing");
            }
            if bound.len() > 1 {
                issues.insert("invalid");
            }
            counts.reviewed += usize::from(!bound.is_empty());
            if sha256.is_none()
                || sweep_sha256
                    .as_ref()
                    .is_some_and(|seal| Some(seal) != sha256.as_ref())
            {
                issues.insert("substituted");
            }
            for review in bound {
                if review["verdict"] == "FAIL" {
                    issues.insert("failed");
                }
                if !matches!(review["verdict"].as_str(), Some("PASS" | "FAIL"))
                    || ["reviewer", "design", "ux"].iter().any(|field| {
                        review[*field]
                            .as_str()
                            .is_none_or(|value| value.trim().is_empty())
                    })
                {
                    issues.insert("invalid");
                }
                if sha256
                    .as_deref()
                    .is_none_or(|sha| review["sha256"].as_str() != Some(sha))
                {
                    issues.insert("substituted");
                }
                if let Some(states) = review["applicable_states"].as_array() {
                    for state in states {
                        let present = state
                            .as_str()
                            .and_then(|state| review["state_evidence"][state].as_str())
                            .and_then(|path| capture(dir, path))
                            .is_some();
                        if !present {
                            counts.missing_states += 1;
                            issues.insert("missing_states");
                        }
                    }
                }
            }
            counts.missing += usize::from(issues.contains("missing"));
            counts.substituted += usize::from(issues.contains("substituted"));
            counts.failed += usize::from(issues.contains("failed"));
            counts.invalid += usize::from(issues.contains("invalid"));
            Frame {
                path,
                sha256,
                sweep_sha256,
                issues,
            }
        })
        .collect();
    Evidence {
        counts,
        frames,
        reviews,
    }
}

pub(crate) fn record(
    root: &Path,
    receipt: &cas_store::QaBatchReceipt,
    body: &str,
    report: &crate::qa_ledger::Report,
) {
    let evidence = collect(Path::new(&receipt.ledger_path), body, report);
    let counts = serde_json::to_string(&evidence.counts).unwrap_or_default();
    tracing::info!(receipt_id = %receipt.id, %counts, "batch frame review advisory; PASS receipt proceeds");
    for task in receipt.task_heads.keys() {
        let note = format!(
            "FRAME_REVIEW_ADVISORY ledger={} counts={counts}; evidence feeds the existing independent review; PASS receipt proceeds",
            receipt.ledger_artifact_id
        );
        let noted = crate::store::open_task_store(root)
            .map_err(|error| error.to_string())
            .and_then(|store| {
                store
                    .append_note(task, &note)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = noted {
            tracing::warn!(%task, %error, "frame review advisory note unavailable");
        }
        for frame in &evidence.frames {
            crate::quality_ledger::check_run(
                root,
                crate::quality_ledger::Check {
                    natural_key: format!(
                        "{CHECK}|{}|{task}|{:x}",
                        receipt.ledger_artifact_id,
                        Sha256::digest(frame.path.as_bytes())
                    ),
                    check_id: CHECK,
                    stage: cas_store::CheckStage::Qa,
                    outcome: if frame.issues.contains("failed") {
                        cas_store::CheckOutcome::Fail
                    } else if frame.issues.is_empty() {
                        cas_store::CheckOutcome::Pass
                    } else {
                        cas_store::CheckOutcome::Error
                    },
                    task_id: Some(task),
                    sha: Some(&receipt.staging_sha),
                    minutes: None,
                    link: None,
                    actor: None,
                },
            );
        }
    }
}

pub(crate) fn for_task(root: &Path, task: &str) -> Vec<Value> {
    let Some(project) = crate::cloud::resolve_canonical_id(root) else {
        return vec![];
    };
    cas_store::qa_batch_receipts_for_task(root, &project, task).unwrap_or_default().into_iter().map(|receipt| {
        let evidence = super::validate_ledger(root, &receipt.ledger_artifact_id, Path::new(&receipt.ledger_path))
            .map(|(_, path)| for_ledger(&path));
        match evidence {
            Ok(evidence) => serde_json::json!({"ledger_artifact_id":receipt.ledger_artifact_id, "staging_sha":receipt.staging_sha,
                "delivery_head":receipt.task_heads.get(task), "ledger_path":receipt.ledger_path, "evidence":evidence}),
            Err(error) => serde_json::json!({"ledger_artifact_id":receipt.ledger_artifact_id, "unavailable":error}),
        }
    }).collect()
}

pub(crate) fn for_ledger(ledger: &Path) -> Value {
    match std::fs::read_to_string(ledger) {
        Ok(body) => {
            serde_json::to_value(collect(ledger, &body, &crate::qa_ledger::check(ledger, 1)))
                .unwrap_or_else(|error| serde_json::json!({"unavailable":error.to_string()}))
        }
        Err(error) => serde_json::json!({"unavailable":error.to_string()}),
    }
}
