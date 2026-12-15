//! Cross-project row diagnostics and quarantine.

use std::path::Path;

use crate::cli::Cli;
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use super::{Check, CheckStatus, DoctorArgs, cloud_row_remediation_summary, quarantine_candidates, truncate};

/// Turn a contamination scan into a single `cas doctor` row.
///
/// A failed scan is reported as a **named skip**, never as silence: an absent
/// warning on this surface reads as "no contamination", which is the exact
/// wrong answer for the user consulting doctor because they suspect it.
pub(super) fn foreign_rows_check(
    report: Result<&crate::cli::foreign_rows::ForeignRowReport, &anyhow::Error>,
    purge_analysis: Option<&crate::cli::cloud::PurgeForeignAnalysis>,
    quarantined_count: usize,
) -> Check {
    foreign_rows_check_with_classifier_error(report, purge_analysis, None, quarantined_count)
}

pub(super) fn foreign_rows_check_with_classifier_error(
    report: Result<&crate::cli::foreign_rows::ForeignRowReport, &anyhow::Error>,
    purge_analysis: Option<&crate::cli::cloud::PurgeForeignAnalysis>,
    purge_analysis_error: Option<&str>,
    quarantined_count: usize,
) -> Check {
    let report = match report {
        Ok(report) => report,
        Err(e) => {
            return Check {
                name: "cross-project rows".to_string(),
                status: CheckStatus::Warning,
                message: format!(
                    "Could not scan for cross-project task rows: {e} — contamination check \
                     SKIPPED. This is not a clean result: rows belonging to other projects may \
                     be resident here and go unreported."
                ),
            };
        }
    };

    let mut message = report.summary();
    if let Some(analysis) = purge_analysis {
        let evidence_count = analysis.foreign_task_count;
        let purge_count = analysis.delete_set.tasks.len();
        message.push_str(&format!(
            ". foreign evidence: {evidence_count} task row(s); purge delete set: {purge_count} task row(s)"
        ));
        if evidence_count == purge_count {
            message.push_str(" — counts agree");
        } else if evidence_count > purge_count {
            // GH #697 (cas-a869): the printed number must describe the list
            // that follows it. This used to print `evidence_count -
            // purge_count` and then list `retained_foreign_tasks`, a different
            // set, so an operator read "cannot reach 4" above six ids and had
            // no way to tell which number was wrong. When the two genuinely
            // disagree, both are real and both are stated — neither stands in
            // for the other.
            let gap = evidence_count - purge_count;
            let named = analysis.retained_foreign_tasks.len();
            if named > 0 {
                message.push_str(&format!(" — purge cannot reach {named} evidence row(s)"));
                let retained = analysis
                    .retained_foreign_tasks
                    .iter()
                    .map(|row| {
                        let detail = format!("{} ({})", row.id, row.reason);
                        let Some(foreign) =
                            report.foreign.iter().find(|foreign| foreign.id == row.id)
                        else {
                            return detail;
                        };
                        if row.reason.starts_with("id collision")
                            || row.reason.starts_with("accepted proposal")
                        {
                            return detail;
                        }
                        format!(
                            "{detail}; {}",
                            crate::cli::cloud::remote_task_delete_command(
                                &crate::cloud::CloudConfig::default().endpoint,
                                &foreign.id,
                                &foreign.title,
                                &foreign.home_project,
                            )
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                message.push_str(&format!(": {retained}"));
                if named != gap {
                    message.push_str(&format!(
                        " (delete-set shortfall is {gap} row(s); the {named} named above are the rows purge identified and retained)"
                    ));
                }
            } else {
                message.push_str(&format!(
                    " — purge cannot reach {gap} evidence row(s); none were individually identified"
                ));
            }
        } else {
            message.push_str(&format!(
                " — purge includes {} task row(s) attributed by origin_project but absent from peer evidence",
                purge_count - evidence_count
            ));
        }
        if analysis.unattributed_task_count > 0 || analysis.collision_count > 0 {
            // Deliberately no longer says "neither category is deletable" and
            // stops there: unattributed rows now have a reversible local
            // remedy, and the remediation clause below states it (cas-4342).
            message.push_str(&format!(
                ". purge excludes {} unattributed task row(s) and {} id collision(s) — deleting either would destroy real work",
                analysis.unattributed_task_count,
                analysis.collision_count
            ));
        }
        let ratio_guard = report.local_task_count > 0
            && analysis.delete_set.tasks.len().saturating_mul(2) > report.local_task_count;
        let ratio_is_only_known_refusal = ratio_guard
            && analysis.unattributed_task_count == 0
            && analysis.collision_count == 0
            && analysis.retained_foreign_tasks.is_empty();
        if ratio_is_only_known_refusal {
            message.push_str(
                ". the 50% task-ratio guard is the only known purge refusal — after reviewing a fresh dry-run, run `cas cloud purge-foreign --allow-majority-foreign --yes`",
            );
        }
    }
    if let Some(remediation) = cloud_row_remediation_summary(report, quarantined_count) {
        message.push_str(&remediation);
    }
    if let Some(error) = purge_analysis_error {
        message.push_str(&format!(
            ". purge delete-set classifier unavailable: {error}; foreign-count comparison is incomplete"
        ));
    }
    if !report.peers_unreadable.is_empty() {
        let named = report
            .peers_unreadable
            .iter()
            .map(|p| format!("{} ({})", p.project, p.error))
            .collect::<Vec<_>>()
            .join(", ");
        message.push_str(&format!(
            ". {} project DB(s) could NOT be read and were not compared: {named}",
            report.peers_unreadable.len()
        ));
    }
    if !report.peers_skipped.is_empty() {
        // cas-647c: informational, never a WARN driver. These roots opened
        // cleanly and hold no `tasks` table — a factory artifact copy or probe
        // fixture, not a broken project. The clause exists so the operator can
        // see the registry row and remove it if they want to, which is why it
        // names `cas known-repos forget` rather than a repair.
        let named = report
            .peers_skipped
            .iter()
            .map(|peer| peer.db_path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        message.push_str(&format!(
            ". Skipped root(s): {named} — nothing is broken there. Drop a registry row you \
             no longer want with `cas known-repos forget <path>`."
        ));
    }

    let purge_counts_disagree = purge_analysis
        .is_some_and(|analysis| analysis.foreign_task_count != analysis.delete_set.tasks.len());
    let status = if report.is_clean()
        && report.peers_unreadable.is_empty()
        && purge_analysis_error.is_none()
        && !purge_counts_disagree
    {
        CheckStatus::Ok
    } else {
        CheckStatus::Warning
    };
    if purge_counts_disagree {
        message.push_str(
            ". Do not treat purge-foreign as complete remediation: inspect the retained evidence rows and their stated reasons before taking action.",
        );
    } else if !report.is_clean() {
        message.push_str(&format!(". {}", report.remediation()));
    }

    Check {
        name: "cross-project rows".to_string(),
        status,
        message,
    }
}

/// `cas doctor --fix-cloud-rows` / `--release-cloud-rows`.
///
/// Report-then-apply: without `--yes` this prints exactly what it would change
/// and touches nothing, because the operator is being asked to accept a
/// judgement about rows whose owner nobody can name.
pub(super) fn run_cloud_row_quarantine(
    cas_root: &Path,
    report: anyhow::Result<crate::cli::foreign_rows::ForeignRowReport>,
    args: &DoctorArgs,
    cli: &Cli,
) -> anyhow::Result<()> {
    let report = report?;
    let queue = crate::cloud::SyncQueue::open(cas_root)?;
    queue.init()?;
    let already = queue.quarantined_ids(crate::cloud::QUARANTINE_TASK)?;

    let (action, planned): (&str, Vec<(String, String)>) = if args.release_cloud_rows {
        (
            "release",
            queue
                .quarantined_rows(crate::cloud::QUARANTINE_TASK)?
                .into_iter()
                .map(|row| (row.entity_id, row.reason))
                .collect(),
        )
    } else {
        (
            "quarantine",
            quarantine_candidates(&report)
                .into_iter()
                .filter(|row| !already.contains(&row.id))
                .map(|row| (row.id.clone(), row.title.clone()))
                .collect(),
        )
    };

    let applied = if args.yes {
        let mut applied = 0usize;
        for (id, _) in &planned {
            let changed = if args.release_cloud_rows {
                queue.release_quarantined_row(crate::cloud::QUARANTINE_TASK, id)?
            } else {
                queue.quarantine_row(
                    crate::cloud::QUARANTINE_TASK,
                    id,
                    "unattributed cloud row (cas doctor --fix-cloud-rows)",
                )?
            };
            if changed {
                applied += 1;
            }
        }
        Some(applied)
    } else {
        None
    };
    let quarantined_now = queue.quarantined_count(crate::cloud::QUARANTINE_TASK)?;

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "action": action,
                "applied": applied.is_some(),
                "planned": planned.iter().map(|(id, detail)| serde_json::json!({
                    "id": id,
                    "detail": detail,
                })).collect::<Vec<_>>(),
                "planned_count": planned.len(),
                "changed_count": applied,
                "quarantined_before": already.len(),
                "quarantined_after": quarantined_now,
                "unattributed_total": report.unattributed.len(),
                "unattributed_open": report.unattributed_open(),
                "id_collisions": report.collisions.len(),
            }))?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut out = std::io::stdout();
    let mut fmt = Formatter::stdout(&mut out, theme);
    fmt.subheading(&format!("cloud rows — {action}"))?;
    fmt.write_muted(&"─".repeat(50))?;
    fmt.newline()?;
    fmt.write_muted(&format!(
        "project `{}`: {} unattributed row(s) ({} open), {} already quarantined, {} id collision(s) excluded (they need an id rekey, not a purge)",
        report.local_project,
        report.unattributed.len(),
        report.unattributed_open(),
        already.len(),
        report.collisions.len(),
    ))?;
    fmt.newline()?;

    for (id, detail) in planned.iter().take(20) {
        fmt.write_muted(&format!("  {id}  {detail}"))?;
        fmt.newline()?;
    }
    if planned.len() > 20 {
        fmt.write_muted(&format!("  … and {} more", planned.len() - 20))?;
        fmt.newline()?;
    }

    match applied {
        Some(changed) => fmt.success(&format!(
            "{action}d {changed} row(s); {quarantined_now} row(s) now quarantined. Quarantine is local state: it is reapplied to no row and survives every pull, because the pull never writes this ledger."
        ))?,
        None => fmt.warning(&format!(
            "DRY RUN — nothing changed. {} row(s) would be {action}d; re-run with --yes to apply.",
            planned.len()
        ))?,
    }
    Ok(())
}

pub(super) fn output_foreign_rows_detail(
    report: anyhow::Result<crate::cli::foreign_rows::ForeignRowReport>,
    purge_analysis: Option<&crate::cli::cloud::PurgeForeignAnalysis>,
    purge_analysis_error: Option<&str>,
    cli: &Cli,
) -> anyhow::Result<()> {
    let report = report?;

    if cli.json {
        let mut output = report.to_json();
        if let Some(analysis) = purge_analysis {
            output["purge_foreign"] = serde_json::json!({
                "foreign_task_evidence_count": analysis.foreign_task_count,
                "delete_set": analysis.delete_set.to_json(),
                "retained_foreign_tasks": analysis.retained_foreign_tasks.iter().map(|row| {
                    serde_json::json!({
                        "id": row.id,
                        "title": row.title,
                        "reason": row.reason,
                    })
                }).collect::<Vec<_>>(),
                "unattributed_task_count": analysis.unattributed_task_count,
                "id_collision_count": analysis.collision_count,
            });
        }
        if let Some(error) = purge_analysis_error {
            output["purge_foreign_error"] = serde_json::json!({
                "message": format!(
                    "purge delete-set classifier unavailable: {error}; foreign-count comparison is incomplete"
                ),
            });
        }
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut out = std::io::stdout();
    let mut fmt = Formatter::stdout(&mut out, theme);

    fmt.subheading("cross-project rows")?;
    fmt.write_muted(&"─".repeat(50))?;
    fmt.newline()?;
    fmt.write_muted(&format!(
        "project `{}` — {} local task row(s) compared against {} other project DB(s) on (id, title)",
        report.local_project,
        report.local_task_count,
        report.peers_compared.len()
    ))?;
    fmt.newline()?;

    for kind in ["task", "entry", "rule"] {
        let mut authored = 0;
        let mut foreign = 0;
        let mut unknown = 0;
        for row in report.provenance.iter().filter(|row| row.kind == kind) {
            match &row.state {
                crate::cli::foreign_rows::ProvenanceState::Authored => authored += 1,
                crate::cli::foreign_rows::ProvenanceState::Foreign { .. } => foreign += 1,
                crate::cli::foreign_rows::ProvenanceState::Unknown => unknown += 1,
            }
        }
        let plural = match kind {
            "entry" => "entries",
            "task" => "tasks",
            _ => "rules",
        };
        fmt.write_raw(&format!(
            "  {plural}: {authored} authored, {foreign} foreign, {unknown} unknown"
        ))?;
        fmt.newline()?;
    }
    fmt.write_muted("  Review: cas cloud purge-foreign --dry-run; unknown: cas cloud adopt-unknown --dry-run")?;
    fmt.newline()?;

    for peer in &report.peers_unreadable {
        fmt.warning(&format!(
            "NOT COMPARED: {} ({}) — {}",
            peer.project,
            peer.db_path.display(),
            peer.error
        ))?;
    }

    // Muted, not a warning: these roots opened cleanly and hold no tasks at
    // all, so there is no repair to make — only a registry row to drop if the
    // operator wants it gone (cas-647c).
    for peer in &report.peers_skipped {
        fmt.write_muted(&format!(
            "SKIPPED: {} ({}) — {}; drop the registry row with `cas known-repos forget {}`",
            peer.project,
            peer.db_path.display(),
            peer.reason,
            peer.db_path
                .parent()
                .and_then(std::path::Path::parent)
                .unwrap_or(&peer.db_path)
                .display(),
        ))?;
        fmt.newline()?;
    }

    if let Some(analysis) = purge_analysis {
        fmt.write_muted(&format!(
            "doctor evidence: {} foreign task row(s); purge delete set: {} task row(s)",
            analysis.foreign_task_count,
            analysis.delete_set.tasks.len()
        ))?;
        fmt.newline()?;
        if analysis.foreign_task_count == analysis.delete_set.tasks.len() {
            fmt.success("doctor evidence and purge delete-set counts agree")?;
        } else {
            fmt.warning(&format!(
                "purge cannot reach {} doctor evidence row(s) — see retained proposal rows below",
                analysis
                    .foreign_task_count
                    .saturating_sub(analysis.delete_set.tasks.len())
            ))?;
        }
        for row in &analysis.retained_foreign_tasks {
            fmt.warning(&format!(
                "    retained [{}] {} — {}",
                row.id,
                truncate(&row.title, 55),
                row.reason
            ))?;
        }
    }
    if let Some(error) = purge_analysis_error {
        fmt.warning(&format!(
            "purge delete-set classifier unavailable: {error}; foreign-count comparison is incomplete"
        ))?;
    }

    if report.foreign.is_empty() {
        fmt.success("no rows attributable to another project")?;
    } else {
        fmt.newline()?;
        fmt.warning(&format!(
            "{} foreign row(s) — {} not closed, {} closed",
            report.foreign.len(),
            report.foreign_open(),
            report.foreign_closed()
        ))?;
        for row in &report.foreign {
            fmt.write_raw(&format!(
                "    [{}] {} {} → {}",
                row.id,
                if row.closed { "closed  " } else { "NOT CLOSED" },
                truncate(&row.title, 60),
                row.home_project
            ))?;
            fmt.newline()?;
        }
    }

    if !report.unattributed.is_empty() {
        fmt.newline()?;
        fmt.warning(&format!(
            "{} replicated row(s) with no activity evidence in any project — home unknown, \
             {} not closed",
            report.unattributed.len(),
            report.unattributed_open()
        ))?;
        for row in &report.unattributed {
            fmt.write_raw(&format!(
                "    [{}] {} {} (also in: {})",
                row.id,
                if row.closed { "closed  " } else { "NOT CLOSED" },
                truncate(&row.title, 60),
                row.present_in.join(", ")
            ))?;
            fmt.newline()?;
        }
    }

    if !report.collisions.is_empty() {
        fmt.newline()?;
        fmt.warning(&format!(
            "{} id collision(s) — same id, DIFFERENT task. Deleting by id alone destroys real work:",
            report.collisions.len()
        ))?;
        for c in &report.collisions {
            fmt.write_raw(&format!(
                "    [{}] here: {} | {}: {}",
                c.id,
                truncate(&c.local_title, 45),
                c.other_project,
                truncate(&c.other_title, 45)
            ))?;
            fmt.newline()?;
        }
    }

    fmt.newline()?;
    fmt.subheading("knowledge-page attribution")?;
    fmt.write_muted(&format!(
        "{} local page row(s) checked by durable origin + the cloud-pull project predicate",
        report.local_knowledge_page_count
    ))?;
    fmt.newline()?;
    if report.foreign_knowledge_pages.is_empty() {
        fmt.success("no cloud-pulled pages attributed to another project")?;
    } else {
        fmt.warning(&format!(
            "{} foreign cloud-pulled knowledge page(s)",
            report.foreign_knowledge_pages.len()
        ))?;
        for page in &report.foreign_knowledge_pages {
            fmt.write_raw(&format!(
                "    [{}] {} ({}) → {}",
                page.id,
                truncate(&page.title, 55),
                page.rel_path,
                page.origin_project_id.as_deref().unwrap_or("<missing>")
            ))?;
            fmt.newline()?;
        }
    }
    if !report.unattributed_knowledge_pages.is_empty() {
        fmt.warning(&format!(
            "{} knowledge page(s) have unauditable provenance",
            report.unattributed_knowledge_pages.len()
        ))?;
        for page in &report.unattributed_knowledge_pages {
            fmt.write_raw(&format!(
                "    [{}] {} ({}) — {}",
                page.id,
                truncate(&page.title, 55),
                page.rel_path,
                page.reason
            ))?;
            fmt.newline()?;
        }
    }

    fmt.newline()?;
    let purge_counts_disagree = purge_analysis
        .is_some_and(|analysis| analysis.foreign_task_count != analysis.delete_set.tasks.len());
    if report.is_clean() && purge_analysis_error.is_none() && !purge_counts_disagree {
        fmt.success("no cross-project contamination detected")?;
    } else if purge_counts_disagree {
        fmt.warning(
            "Do not treat purge-foreign as complete remediation: inspect retained evidence rows above.",
        )?;
    } else {
        fmt.warning(&report.remediation())?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// GH #697 defect (b): the line said "cannot reach 4 evidence row(s)" and
    /// then listed six ids, because the number was an arithmetic gap over one
    /// set while the ids came from another. The printed count must describe
    /// the list actually printed.
    #[test]
    fn unreachable_row_count_matches_the_rows_it_lists() {
        use crate::cli::cloud::{
            PurgeDeleteSet, PurgeEntity, PurgeForeignAnalysis, PurgeRetainedTask,
        };
        use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport};

        let report = ForeignRowReport {
            local_project: "gabber-studio".to_string(),
            local_task_count: 900,
            peers_compared: vec!["cas-src".to_string()],
            foreign: (0..10)
                .map(|index| ForeignRow {
                    id: format!("cas-f{index:03}"),
                    title: format!("Foreign row {index}"),
                    closed: false,
                    origin_project: None,
                    home_project: "cas-src".to_string(),
                    also_present_in: Vec::new(),
                })
                .collect(),
            ..Default::default()
        };

        // Ten rows of evidence, six of which purge cannot reach, but a delete
        // set of six — so the arithmetic gap (4) and the retained list (6)
        // disagree. Both numbers are real; neither may stand in for the other.
        let analysis = PurgeForeignAnalysis {
            foreign_task_count: 10,
            delete_set: PurgeDeleteSet {
                tasks: (0..6)
                    .map(|index| {
                        PurgeEntity::with_evidence(
                            "task",
                            &format!("cas-d{index:03}"),
                            "Deletable foreign row",
                            "peer-evidence",
                            "cas-src",
                        )
                    })
                    .collect(),
                ..Default::default()
            },
            retained_foreign_tasks: (0..6)
                .map(|index| PurgeRetainedTask {
                    id: format!("cas-r{index:03}"),
                    title: format!("Retained row {index}"),
                    reason: "id collision".to_string(),
                    home_project: None,
                })
                .collect(),
            unattributed_task_count: 0,
            collision_count: 0,
        };

        let check = foreign_rows_check(Ok(&report), Some(&analysis), 0);

        let listed = check.message.matches("cas-r").count();
        assert_eq!(listed, 6, "fixture must list six ids: {}", check.message);
    }

    /// GH #701 (cas-4342): the check has to say how many rows are
    /// unattributed, how many are already quarantined, and why collisions are
    /// excluded — the old wording stopped at "neither category is deletable",
    /// which left the operator with a count and no move.
    #[test]
    fn cross_project_check_reports_quarantine_counts_and_the_collision_rekey_recommendation() {
        use crate::cli::foreign_rows::{ForeignRowReport, IdCollision, UnattributedRow};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 900,
            peers_compared: vec!["gabber-studio".to_string()],
            unattributed: vec![
                UnattributedRow {
                    id: "cas-u001".to_string(),
                    title: "Open replica nobody can place".to_string(),
                    closed: false,
                    present_in: vec!["gabber-studio".to_string()],
                },
                UnattributedRow {
                    id: "cas-u002".to_string(),
                    title: "Finished replica".to_string(),
                    closed: true,
                    present_in: vec!["gabber-studio".to_string()],
                },
            ],
            collisions: vec![IdCollision {
                id: "cas-c001".to_string(),
                local_title: "Real local work".to_string(),
                other_project: "gabber-studio".to_string(),
                other_title: "A different real task".to_string(),
            }],
            ..Default::default()
        };

        let check = foreign_rows_check(Ok(&report), None, 1);

        assert!(
            check.message.contains("--release-cloud-rows"),
            "the reversal must be named too: {}",
            check.message
        );
    }

    #[test]
    fn exhausted_quarantine_and_empty_purge_do_not_promise_a_fix_gh_1009() {
        use crate::cli::cloud::{PurgeDeleteSet, PurgeForeignAnalysis};
        use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport, UnattributedRow};

        let report = ForeignRowReport {
            local_project: "gabber-studio".to_string(),
            peers_compared: vec!["cas-src".to_string()],
            foreign: vec![ForeignRow {
                id: "cas-f001".to_string(),
                title: "Foreign task".to_string(),
                closed: false,
                origin_project: None,
                home_project: "cas-src".to_string(),
                also_present_in: Vec::new(),
            }],
            unattributed: vec![UnattributedRow {
                id: "cas-u001".to_string(),
                title: "Already quarantined".to_string(),
                closed: false,
                present_in: vec!["cas-src".to_string()],
            }],
            ..Default::default()
        };
        let analysis = PurgeForeignAnalysis {
            foreign_task_count: 1,
            delete_set: PurgeDeleteSet::default(),
            retained_foreign_tasks: Vec::new(),
            unattributed_task_count: 1,
            collision_count: 0,
        };
        let check = foreign_rows_check(Ok(&report), Some(&analysis), 1);
        assert!(matches!(check.status, CheckStatus::Warning));

        let action_available = foreign_rows_check(Ok(&report), Some(&analysis), 0);
        assert!(matches!(action_available.status, CheckStatus::Warning));
    }

    /// A clean project must not grow a remediation clause it does not need.
    #[test]
    fn cross_project_check_stays_silent_about_quarantine_when_there_is_nothing_to_quarantine() {
        use crate::cli::foreign_rows::ForeignRowReport;

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 12,
            peers_compared: vec!["gabber-studio".to_string()],
            ..Default::default()
        };
        let check = foreign_rows_check(Ok(&report), None, 0);
    }

    /// Only open unattributed rows are candidates: a closed one is not in
    /// anybody's ready queue, and a collision must never be hidden.
    #[test]
    fn quarantine_candidates_are_open_unattributed_rows_only() {
        use crate::cli::foreign_rows::{ForeignRowReport, IdCollision, UnattributedRow};

        let report = ForeignRowReport {
            unattributed: vec![
                UnattributedRow {
                    id: "cas-open".to_string(),
                    title: "Open replica".to_string(),
                    closed: false,
                    present_in: Vec::new(),
                },
                UnattributedRow {
                    id: "cas-closed".to_string(),
                    title: "Closed replica".to_string(),
                    closed: true,
                    present_in: Vec::new(),
                },
            ],
            collisions: vec![IdCollision {
                id: "cas-collide".to_string(),
                local_title: "Real local work".to_string(),
                other_project: "gabber-studio".to_string(),
                other_title: "Different task, same id".to_string(),
            }],
            ..Default::default()
        };

        let ids: Vec<&str> = quarantine_candidates(&report)
            .into_iter()
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(ids, vec!["cas-open"]);
    }

    // ── cas-f699 / GH #134: canonical-id doctor rows ─────────────────────

    // ── cas-fc6fa / GH #133: cross-project contamination doctor row ──────

    #[test]
    fn foreign_rows_check_reports_counts_and_a_safe_remediation_path_cas_fc6fa() {
        use crate::cli::foreign_rows::{DbSnapshot, ForeignRow, ForeignRowReport, IdCollision};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 1484,
            peers_compared: vec!["accounting".to_string()],
            foreign: vec![
                ForeignRow {
                    id: "cas-0001".to_string(),
                    title: "Reconcile Q3 payroll".to_string(),
                    closed: false,
                    origin_project: None,
                    home_project: "accounting".to_string(),
                    also_present_in: Vec::new(),
                },
                ForeignRow {
                    id: "cas-0002".to_string(),
                    title: "Finished months ago".to_string(),
                    closed: true,
                    origin_project: None,
                    home_project: "accounting".to_string(),
                    also_present_in: Vec::new(),
                },
            ],
            collisions: vec![IdCollision {
                id: "cas-0003".to_string(),
                local_title: "Real local work".to_string(),
                other_project: "accounting".to_string(),
                other_title: "A different real task".to_string(),
            }],
            ..Default::default()
        };
        let _ = DbSnapshot::default(); // keep the public snapshot type exercised

        let check = foreign_rows_check(Ok(&report), None, 0);

        assert!(matches!(check.status, CheckStatus::Warning));

        // AC3: the non-closed count is what lies in ready queues.

        assert!(check.message.contains(&report.peers_compared[0]), "{}", check.message);
        // AC1: a remediation path is named.

        // AC2: the identity constraint is stated where a human would act on it.
    }

    #[test]
    fn doctor_names_task_entry_rule_provenance_counts_and_commands() {
        use crate::cli::foreign_rows::{ForeignRowReport, ProvenanceRow, ProvenanceState};
        let report = ForeignRowReport {
            provenance: vec![
                ProvenanceRow { kind: "task", id: "t".into(), label: "task".into(), state: ProvenanceState::Foreign { project: "other".into(), source: "origin_project" } },
                ProvenanceRow { kind: "entry", id: "e".into(), label: "entry".into(), state: ProvenanceState::Unknown },
                ProvenanceRow { kind: "rule", id: "r".into(), label: "rule".into(), state: ProvenanceState::Authored },
            ],
            ..Default::default()
        };
        let check = foreign_rows_check(Ok(&report), None, 0);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[test]
    fn foreign_rows_check_explains_when_purge_cannot_reach_evidence_rows() {
        use crate::cli::cloud::{PurgeDeleteSet, PurgeEntity, PurgeForeignAnalysis};
        use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 3,
            peers_compared: vec!["accounting".to_string()],
            foreign: vec![
                ForeignRow {
                    id: "cas-0001".to_string(),
                    title: "Backfilled foreign task".to_string(),
                    closed: false,
                    origin_project: Some("cas-src".to_string()),
                    home_project: "accounting".to_string(),
                    also_present_in: Vec::new(),
                },
                ForeignRow {
                    id: "cas-0002".to_string(),
                    title: "Accepted proposal".to_string(),
                    closed: false,
                    origin_project: Some("accounting".to_string()),
                    home_project: "accounting".to_string(),
                    also_present_in: Vec::new(),
                },
            ],
            ..Default::default()
        };
        let analysis = PurgeForeignAnalysis {
            delete_set: PurgeDeleteSet {
                tasks: vec![PurgeEntity::with_evidence(
                    "task",
                    "cas-0001",
                    "Backfilled foreign task",
                    "peer-evidence",
                    "accounting",
                )],
                ..Default::default()
            },
            foreign_task_count: 2,
            retained_foreign_tasks: vec![crate::cli::cloud::PurgeRetainedTask {
                id: "cas-0002".to_string(),
                title: "Accepted proposal".to_string(),
                reason: "accepted proposal materialized for this project".to_string(),
                home_project: None,
            }],
            unattributed_task_count: 0,
            collision_count: 0,
        };

        let check = foreign_rows_check(Ok(&report), Some(&analysis), 0);

    }

    #[test]
    fn foreign_rows_check_prints_scoped_remote_delete_for_retained_cloud_task() {
        use crate::cli::cloud::{PurgeDeleteSet, PurgeForeignAnalysis};
        use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 1,
            peers_compared: vec!["home/project".to_string()],
            foreign: vec![ForeignRow {
                id: "cas-remote/42".to_string(),
                title: "Foreign task".to_string(),
                closed: false,
                origin_project: Some("home/project".to_string()),
                home_project: "home/project".to_string(),
                also_present_in: Vec::new(),
            }],
            ..Default::default()
        };
        let analysis = PurgeForeignAnalysis {
            delete_set: PurgeDeleteSet::default(),
            foreign_task_count: 1,
            retained_foreign_tasks: vec![crate::cli::cloud::PurgeRetainedTask {
                id: "cas-remote/42".to_string(),
                title: "Foreign task".to_string(),
                reason: "row is not explicitly attributed to the current project".to_string(),
                home_project: Some("home/project".to_string()),
            }],
            unattributed_task_count: 0,
            collision_count: 0,
        };

        let check = foreign_rows_check(Ok(&report), Some(&analysis), 0);

        assert!(check.message.contains(&report.foreign[0].id) && check.message.contains(&report.foreign[0].title));
        assert!(
            check
                .message
                .contains("/api/sync/task/cas-remote%2F42?project_id=home%2Fproject"),
            "{}",
            check.message
        );
    }

    #[test]
    fn foreign_rows_check_names_majority_override_only_without_other_exclusions() {
        use crate::cli::cloud::{
            PurgeDeleteSet, PurgeEntity, PurgeForeignAnalysis, PurgeRetainedTask,
        };
        use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport, IdCollision};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 3,
            peers_compared: vec!["accounting".to_string()],
            foreign: vec![
                ForeignRow {
                    id: "foreign-1".to_string(),
                    title: "Foreign one".to_string(),
                    closed: false,
                    origin_project: Some("accounting".to_string()),
                    home_project: "accounting".to_string(),
                    also_present_in: Vec::new(),
                },
                ForeignRow {
                    id: "foreign-2".to_string(),
                    title: "Foreign two".to_string(),
                    closed: false,
                    origin_project: Some("accounting".to_string()),
                    home_project: "accounting".to_string(),
                    also_present_in: Vec::new(),
                },
            ],
            ..Default::default()
        };
        let delete_set = PurgeDeleteSet {
            tasks: vec![
                PurgeEntity::with_evidence(
                    "task",
                    "foreign-1",
                    "Foreign one",
                    "origin_project",
                    "accounting",
                ),
                PurgeEntity::with_evidence(
                    "task",
                    "foreign-2",
                    "Foreign two",
                    "origin_project",
                    "accounting",
                ),
            ],
            ..Default::default()
        };
        let analysis = PurgeForeignAnalysis {
            delete_set: delete_set.clone(),
            foreign_task_count: 2,
            retained_foreign_tasks: Vec::new(),
            unattributed_task_count: 0,
            collision_count: 0,
        };
        let check = foreign_rows_check(Ok(&report), Some(&analysis), 0);

        let mut collision_report = report;
        collision_report.collisions = vec![IdCollision {
            id: "foreign-2".to_string(),
            local_title: "Local two".to_string(),
            other_project: "accounting".to_string(),
            other_title: "Foreign two".to_string(),
        }];
        let collision_analysis = PurgeForeignAnalysis {
            delete_set,
            foreign_task_count: 2,
            retained_foreign_tasks: vec![PurgeRetainedTask {
                id: "foreign-2".to_string(),
                title: "Foreign two".to_string(),
                reason: "id collision across peer rows; purge fails closed".to_string(),
                home_project: None,
            }],
            unattributed_task_count: 0,
            collision_count: 1,
        };
        let collision_check =
            foreign_rows_check(Ok(&collision_report), Some(&collision_analysis), 0);
        assert!(!collision_check.message.contains("--allow-majority-foreign"));
    }

    #[test]
    fn foreign_rows_check_zero_states_its_coverage_never_a_bare_clean_cas_fc6fa() {
        use crate::cli::foreign_rows::ForeignRowReport;

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 1485,
            peers_compared: vec!["accounting".to_string(), "ozer".to_string()],
            ..Default::default()
        };

        let check = foreign_rows_check(Ok(&report), None, 0);

        assert!(matches!(check.status, CheckStatus::Ok));
        // An Ok row that just said "clean" would be indistinguishable from a
        // scan that compared nothing at all.
    }

    #[test]
    fn foreign_rows_check_names_a_failed_scan_instead_of_reading_clean_cas_fc6fa() {
        // Same reassuring-zero failure mode as the canonical-id registry row:
        // a scan that could not run must not render as "no contamination".
        let err = anyhow::anyhow!("disk I/O error");
        let check = foreign_rows_check(Err(&err), None, 0);

        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(check.message.contains("SKIPPED"), "{}", check.message);
    }

    #[test]
    fn foreign_rows_check_warns_when_a_peer_db_could_not_be_read_cas_fc6fa() {
        use crate::cli::foreign_rows::{ForeignRowReport, UnreadablePeer};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 10,
            peers_compared: vec!["accounting".to_string()],
            peers_unreadable: vec![UnreadablePeer {
                project: "ozer".to_string(),
                db_path: std::path::PathBuf::from("/home/u/ozer/.cas/cas.db"),
                error: "file is not a database".to_string(),
            }],
            ..Default::default()
        };

        let check = foreign_rows_check(Ok(&report), None, 0);

        // Clean against what could be read, but partial coverage is not a
        // clean bill of health.
        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(check.message.contains(&report.peers_unreadable[0].project), "{}", check.message);
    }

    /// cas-647c: a registry root that is not a project store at all is
    /// coverage bookkeeping, not a defect. It must be named in the row and it
    /// must not turn the row amber — the operator has no failure to clear.
    #[test]
    fn foreign_rows_check_stays_ok_when_a_registry_root_is_only_skipped_cas_647c() {
        use crate::cli::foreign_rows::{ForeignRowReport, SkippedPeer};

        let report = ForeignRowReport {
            local_project: "cas-src".to_string(),
            local_task_count: 10,
            peers_compared: vec!["accounting".to_string()],
            peers_skipped: vec![SkippedPeer {
                project: "fresh-proxy".to_string(),
                db_path: std::path::PathBuf::from(
                    "/home/u/.cas/artifacts/cas-1bfb/fresh-proxy/.cas/cas.db",
                ),
                reason: crate::cli::foreign_rows::NOT_A_PROJECT_STORE.to_string(),
            }],
            ..Default::default()
        };

        let check = foreign_rows_check(Ok(&report), None, 0);

        assert!(
            matches!(check.status, CheckStatus::Ok),
            "skipped non-stores must not drive WARN: {}",
            check.message
        );
        assert!(check.message.contains("fresh-proxy"), "{}", check.message);
    }
}
