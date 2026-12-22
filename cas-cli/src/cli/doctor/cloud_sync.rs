//! Cloud sync freshness, queue diagnostics, and retained conflicts.

use std::collections::BTreeMap;
use std::path::Path;

use super::{Check, CheckStatus};

pub(super) fn cloud_team_only_check(cas_root: &Path) -> Check {
    match crate::cloud::CloudConfig::load_from_cas_dir(cas_root) {
        Ok(config) if config.team_only => {
            let (held, held_label) = team_only_doctor_held_rows(cas_root, &config);
            match config.validate_team_only() {
                Ok(()) => Check::new(
                    "cloud team-only",
                    if held > 0 {
                        CheckStatus::Warning
                    } else {
                        CheckStatus::Ok
                    },
                    format!(
                        "on; project rows sync only to the configured team; {held} {held_label} held (team_only)"
                    ),
                ),
                Err(message) => Check::new(
                    "cloud team-only",
                    CheckStatus::Error,
                    format!("{message}; {held} {held_label} held (team_only)"),
                ),
            }
        }
        Ok(config) => {
            // cas-25c1: the cloud already said this project is team-owned.
            // A checkout that never got `cloud.team_only` keeps queueing
            // personal rows the cloud refuses; name the exact fix.
            let mismatch = crate::cloud::SyncQueue::open_read_only(cas_root)
                .ok()
                .and_then(|queue| {
                    crate::cli::cloud::team_only_mismatch_line(&queue, config.team_only)
                });
            match mismatch {
                Some(line) => Check::new("cloud team-only", CheckStatus::Warning, line),
                None => Check::new(
                    "cloud team-only",
                    CheckStatus::Ok,
                    "off; project rows use the default personal and team routing",
                ),
            }
        }
        Err(error) => Check::new(
            "cloud team-only",
            CheckStatus::Warning,
            format!("could not read cloud config: {error}"),
        ),
    }
}

fn team_only_doctor_held_rows(
    cas_root: &Path,
    config: &crate::cloud::CloudConfig,
) -> (usize, &'static str) {
    if config.active_team_id().is_some() {
        (
            crate::cli::cloud::team_only_held_personal_rows(cas_root).unwrap_or(0),
            "migratable personal row(s)",
        )
    } else {
        let count = crate::cloud::SyncQueue::open_read_only(cas_root)
            .and_then(|queue| queue.personal_row_count())
            .unwrap_or(0);
        (count, "personal row(s)")
    }
}

/// How old the newest pull watermark may get before doctor flags the store
/// (cas-9b5d). A live `cas serve` pulls every minute, so a day means no
/// session has synced this project in that time.
const CLOUD_PULL_STALE_AFTER: chrono::Duration = chrono::Duration::hours(24);

/// Flag a logged-in store whose cloud pull has gone stale (cas-9b5d).
///
/// Cloud sync runs only inside a live `cas serve`, which exists only while
/// an agent session is open in the project. A project nobody opens stops
/// syncing silently: prowl's petra-stella-cloud last pulled when its last
/// session ended, 13 days earlier. Freshness takes the newer of the personal
/// watermark and the active team's scoped one, so a team-linked store that
/// pulled in team scope is not reported stale.
pub(super) fn cloud_pull_freshness_check(cas_root: &Path) -> Option<Check> {
    cloud_pull_freshness_check_at(cas_root, chrono::Utc::now(), cloud_serve_is_live(cas_root))
}

/// Whether a `cas serve` daemon is accepting connections for this store.
fn cloud_serve_is_live(cas_root: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(crate::mcp::socket::socket_path(cas_root)).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = cas_root;
        false
    }
}

fn cloud_pull_freshness_check_at(
    cas_root: &Path,
    now: chrono::DateTime<chrono::Utc>,
    serve_live: bool,
) -> Option<Check> {
    const NAME: &str = "cloud pull freshness";
    // The daemon also syncs with the machine-wide login; inherit it in memory
    // only, since doctor must not write the project's cloud.json.
    let mut config = crate::cloud::CloudConfig::load_from_cas_dir(cas_root).ok()?;
    if !config.is_logged_in()
        && let Ok(user) = crate::cloud::CloudConfig::load_user()
    {
        config.inherit_credentials_from(&user);
    }
    if !config.is_logged_in() || crate::cloud::presence::opted_out(cas_root) {
        return None;
    }
    let queue = crate::cloud::SyncQueue::open_read_only(cas_root).ok()?;
    let project_id = crate::cloud::resolve_canonical_id_for_sync(cas_root).ok();
    let newest = queue.newest_pull_at(config.active_team_id().as_deref(), project_id.as_deref());
    let cause = if serve_live {
        "a `cas serve` is live for this store, so its sync is failing: inspect `cas cloud status` and `cas cloud queue --verbose`"
    } else {
        "no live `cas serve` for this store; cloud sync runs only while an agent session is open in the project. Run `cas cloud sync` here, or open a session, to catch up"
    };
    let Some(newest) = newest else {
        return Some(Check::new(
            NAME,
            CheckStatus::Warning,
            format!("logged in but this store has never pulled; {cause}"),
        ));
    };
    let age = now.signed_duration_since(newest);
    if age <= CLOUD_PULL_STALE_AFTER {
        return Some(Check::new(
            NAME,
            CheckStatus::Ok,
            format!("last pull {}", newest.to_rfc3339()),
        ));
    }
    Some(Check::new(
        NAME,
        CheckStatus::Warning,
        format!(
            "last pull {} ({} day(s) ago); {cause}",
            newest.to_rfc3339(),
            age.num_days()
        ),
    ))
}

pub(super) fn sync_warning_checks(warnings: &[crate::cloud::SyncWarningSummary]) -> Vec<Check> {
    warnings
        .iter()
        .map(|warning| {
            let name = if warning.entity_kind.contains("knowledge") {
                "foreign knowledge pages"
            } else {
                "foreign project rows"
            };
            Check::new(
                name,
                CheckStatus::Warning,
                format!("{} skipped ({})", warning.count, warning.project),
            )
        })
        .collect()
}

/// Count pulled entries, rules and skills this project did not author
/// (cas-3a90, GH #909). They stay readable locally but are never pushed from
/// here. Silent when there are none, so a clean project's report is unchanged.
pub(super) fn unauthored_pull_check(cas_root: &Path) -> Option<Check> {
    let counts = crate::cloud::SyncQueue::open(cas_root)
        .and_then(|queue| queue.unauthored_pull_counts())
        .ok()?;
    unauthored_pull_check_for(&counts)
}

fn unauthored_pull_check_for(counts: &BTreeMap<String, usize>) -> Option<Check> {
    let total: usize = counts.values().sum();
    if total == 0 {
        return None;
    }
    let breakdown = counts
        .iter()
        .map(|(entity_type, count)| format!("{entity_type}: {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(Check::new(
        "pulled rows not authored here",
        CheckStatus::Info,
        format!(
            "{total} pulled row(s) this project didn't author ({breakdown}). They arrived without \
             an origin project, stay readable here, and are never pushed from this project"
        ),
    ))
}

/// Surface retained Cloud fold conflicts even after the watermark advances.
pub(super) fn memory_fold_conflict_check(cas_root: &Path) -> Option<Check> {
    let ids = crate::cloud::SyncQueue::open_read_only(cas_root)
        .and_then(|queue| queue.memory_fold_conflict_ids())
        .ok()?;
    if ids.is_empty() {
        return None;
    }
    Some(Check::new(
        "folded memory conflicts",
        CheckStatus::Warning,
        format!(
            "{} folded memory id(s) had distinct copies; both retained.\nInspect: cas cloud conflicts --json",
            ids.len()
        ),
    ))
}

/// Report pulled task rows that were parked because they shared an id with a
/// different local task (cas-7a63, GH #1000). Silent when there are none, so a
/// clean project's report is unchanged.
pub(super) fn pull_id_collision_check(cas_root: &Path) -> Option<Check> {
    let ids = crate::cloud::SyncQueue::open(cas_root)
        .and_then(|queue| queue.pull_id_collisions(None))
        .ok()?
        .into_iter()
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    pull_id_collision_check_for(&ids)
}

fn pull_id_collision_check_for(ids: &[String]) -> Option<Check> {
    const SHOWN: usize = 5;
    if ids.is_empty() {
        return None;
    }
    let mut listed = ids
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > SHOWN {
        listed.push_str(&format!(", +{} more", ids.len() - SHOWN));
    }
    Some(Check::new(
        "pulled id collisions",
        CheckStatus::Warning,
        format!(
            "{} local task id(s) were also used by a different pulled task ({listed}). The pull \
             parked those rows and left the local tasks unchanged. Inspect the parked rows with \
             `cas cloud conflicts`",
            ids.len()
        ),
    ))
}

/// Distinguish an unlinked project's personal backlog from migratable rows
/// retained by team-linked sync. Neither diagnostic changes queue scope.
fn held_personal_notice(cas_root: &Path) -> Option<String> {
    if let Some(backlog) = crate::cli::cloud::unlinked_personal_backlog(cas_root) {
        return Some(backlog.notice());
    }
    crate::cloud::CloudConfig::load_from_cas_dir(cas_root)
        .ok()
        .filter(|config| config.active_team_id().is_some())
        .and_then(|config| {
            crate::cli::cloud::team_only_held_personal_rows(cas_root)
                .filter(|count| *count > 0)
                .map(|count| {
                    format!(
                        "{count} migratable personal row(s) held: team-linked sync drains only the team queue; cloud.team_only is {}. {}",
                        if config.team_only { "on" } else { "off" },
                        crate::cloud::SyncQueue::personal_backlog_remedy(config.team_only)
                    )
                })
        })
}

/// Surface the content backlog and cloud rejections independently of purge
/// safety. Reset terminal rows, push them, then preview the purge. The preview
/// reports unrelated queued rows as information because they survive cleanup.
pub(super) fn cloud_queue_check(cas_root: &Path) -> Check {
    let db_path = cas_root.join("cas.db");
    let conn = match rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        Ok(conn) => conn,
        Err(error) => {
            return Check {
                name: "cloud sync queue".to_string(),
                status: CheckStatus::Warning,
                message: format!("cannot count queued content changes: {error}"),
            };
        }
    };

    let held_notice = held_personal_notice(cas_root);

    let pending = match crate::cli::cloud::pending_content_pushes(&conn) {
        Ok(pending) => pending,
        Err(error) => {
            return Check {
                name: "cloud sync queue".to_string(),
                status: CheckStatus::Warning,
                message: append_held_notice(
                    format!("cannot count queued content changes: {error}"),
                    held_notice.as_deref(),
                ),
            };
        }
    };

    let mut by_type = BTreeMap::<String, usize>::new();
    for (entity_type, _) in &pending {
        *by_type.entry(entity_type.clone()).or_default() += 1;
    }
    let breakdown = by_type
        .iter()
        .map(|(entity_type, count)| format!("{entity_type}: {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    let registration_conflicts = cloud_queue_registration_conflicts(&conn);
    let rejections = cloud_queue_rejections(&conn);
    let unlinked_backlog = crate::cli::cloud::unlinked_personal_backlog(cas_root);
    let remediation = if let Some(backlog) = &unlinked_backlog {
        backlog.next_step
    } else if held_notice.is_some() && rejections.is_empty() {
        "Resolve the held personal rows above by reviewing `cas cloud queue migrate-to-team` (rows it reports as already on the team are pull echoes: preview `cas cloud queue --purge-pull-echoes --dry-run`); `cas cloud purge-foreign --dry-run` reports preserved queue rows separately."
    } else if rejections.iter().any(|(reason, _)| reason.eq_ignore_ascii_case("revision_conflict")) {
        crate::cloud::push_reason_hint("revision_conflict")
    } else if rejections.is_empty()
        || rejections
            .iter()
            .any(|(reason, _)| crate::cloud::push_rejection_is_retryable(reason))
    {
        "Run `cas cloud queue --retry`, then `cas cloud push` to deliver pending work; `cas cloud purge-foreign --dry-run` reports preserved queue rows separately."
    } else {
        "Run `cas cloud push` to deliver other pending work; resolve the rejection-specific blockers below before retrying their rows; `cas cloud purge-foreign --dry-run` reports preserved queue rows separately."
    };

    if !registration_conflicts.is_empty() {
        let parked = registration_conflicts
            .iter()
            .map(|(_, _, count)| *count)
            .sum::<usize>();
        let detail = registration_conflicts
            .iter()
            .map(|(reason, entity_type, count)| format!("{reason} ×{count} ({entity_type})"))
            .collect::<Vec<_>>()
            .join("; ");
        let remedy = "Resolve with `cas cloud project set <registered-canonical-id>` or a cloud-owner alias, then run `cas cloud sync`; parked rows are not transport retries.";
        let mut message = format!(
            "{} queued content change(s) await push ({breakdown}); {parked} pending-with-registration-conflict row(s) are parked-with-reason: {detail}. {remedy}",
            pending.len()
        );
        if !rejections.is_empty() {
            message.push_str(&format!(
                " The cloud refused {} parked row(s): {}",
                rejections.iter().map(|(_, count)| count).sum::<usize>(),
                describe_queue_rejections(&rejections)
            ));
        }
        message = append_held_notice(message, held_notice.as_deref());
        return Check {
            name: "cloud sync queue".to_string(),
            status: CheckStatus::Warning,
            message,
        };
    }

    let mut check = if pending.is_empty() && rejections.is_empty() {
        Check {
            name: "cloud sync queue".to_string(),
            status: if held_notice.is_some() { CheckStatus::Warning } else { CheckStatus::Ok },
            message: format!("0 queued content change(s) await push; {remediation}"),
        }
    } else if pending.is_empty() {
        Check {
            name: "cloud sync queue".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "0 queued content change(s) await push, but the cloud refused {} parked row(s): {}",
                rejections.iter().map(|(_, count)| count).sum::<usize>(),
                describe_queue_rejections(&rejections)
            ),
        }
    } else {
        Check {
            name: "cloud sync queue".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "{} queued content change(s) await push ({breakdown}); {remediation}{}",
                pending.len(),
                if rejections.is_empty() {
                    String::new()
                } else {
                    format!(
                        " The cloud refused {} parked row(s): {}",
                        rejections.iter().map(|(_, count)| count).sum::<usize>(),
                        describe_queue_rejections(&rejections)
                    )
                }
            ),
        }
    };
    check.message = append_held_notice(check.message, held_notice.as_deref());
    check
}

fn append_held_notice(mut message: String, held_notice: Option<&str>) -> String {
    if let Some(notice) = held_notice {
        message.push(' ');
        message.push_str(notice);
    }
    message
}

/// Pending rows annotated before a sync could attempt them because the cloud
/// rejected the project registration. They remain retryable (`retry_count = 0`)
/// but need identity repair, not a queue retry.
fn cloud_queue_registration_conflicts(
    conn: &rusqlite::Connection,
) -> Vec<(String, String, usize)> {
    let has_columns: bool = conn
        .query_row(
            "SELECT COUNT(*) = 2 FROM pragma_table_info('sync_queue') WHERE name IN ('last_outcome', 'last_reason')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if !has_columns {
        return Vec::new();
    }

    let Ok(mut stmt) = conn.prepare(
        "SELECT last_reason, entity_type, COUNT(*)
         FROM sync_queue
         WHERE retry_count < 5
           AND last_outcome = 'parked'
           AND last_reason IN ('project_registration_conflict', 'project_identity_conflict')
         GROUP BY last_reason, entity_type
         ORDER BY last_reason, entity_type",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)? as usize,
        ))
    }) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

/// Terminal queue rows the cloud itself refused, grouped by its reason.
///
/// A database written by a client that predates the per-row verdict columns
/// simply reports nothing here: doctor must not turn a missing column into a
/// warning about rejections that were never recorded.
fn cloud_queue_rejections(conn: &rusqlite::Connection) -> Vec<(String, usize)> {
    let has_columns: bool = conn
        .query_row(
            "SELECT COUNT(*) = 2 FROM pragma_table_info('sync_queue') WHERE name IN ('last_outcome', 'last_reason')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if !has_columns {
        return Vec::new();
    }

    let Ok(mut stmt) = conn.prepare(
        "SELECT CASE
                   WHEN NULLIF(TRIM(last_reason), '') IS NOT NULL THEN TRIM(last_reason)
                   WHEN instr(lower(COALESCE(last_error, '')), 'project_identity_conflict') > 0
                       THEN 'project_identity_conflict'
                   WHEN instr(lower(COALESCE(last_error, '')), 'project_mismatch') > 0
                       THEN 'project_mismatch'
                   WHEN instr(lower(COALESCE(last_error, '')), 'scope_mismatch') > 0
                       THEN 'scope_mismatch'
                   ELSE 'unspecified'
               END AS reason, COUNT(*)
         FROM sync_queue
         WHERE last_outcome = 'rejected'
            OR (
                NULLIF(TRIM(last_reason), '') IS NULL
                AND (
                    instr(lower(COALESCE(last_error, '')), 'project_identity_conflict') > 0
                    OR instr(lower(COALESCE(last_error, '')), 'project_mismatch') > 0
                    OR instr(lower(COALESCE(last_error, '')), 'scope_mismatch') > 0
                )
            )
         GROUP BY reason",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
    }) else {
        return Vec::new();
    };
    let mut rejections = rows.filter_map(Result::ok).collect::<Vec<_>>();
    rejections.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rejections
}

/// Name each refusal with the move that clears it. A reason without its
/// remediation leaves an operator holding a count and no next step.
fn describe_queue_rejections(rejections: &[(String, usize)]) -> String {
    rejections
        .iter()
        .map(|(reason, count)| {
            format!(
                "{reason} ×{count} — {}",
                crate::cloud::push_reason_hint(reason)
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn cas_4d39_unlinked_personal_backlog_is_visible_without_mutation() {
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let mut cloud = crate::cloud::CloudConfig::default();
        cloud.team_auto_promote = Some(false);
        cloud.save_to_cas_dir(&root).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        queue.enqueue(crate::cloud::EntityType::Task, "held", crate::cloud::SyncOperation::Upsert, Some("{}")).unwrap();
        queue.enqueue_for_team(crate::cloud::EntityType::Task, "team", crate::cloud::SyncOperation::Upsert, Some("{}"), "team").unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute("UPDATE sync_queue SET created_at = '2000-01-01T00:00:00+00:00', retry_count = 5 WHERE team_id = ''", []).unwrap();
        let before = queue.list_all(10).unwrap();
        let config_before = fs::read(root.join("cloud.json")).unwrap();

        assert!(held_personal_notice(&root).is_some());
        assert!(matches!(cloud_queue_check(&root).status, CheckStatus::Warning));
        let backlog = crate::cli::cloud::unlinked_personal_backlog(&root).unwrap();
        let json = serde_json::to_value(&backlog).unwrap();
        assert_eq!(json["count"], 1);
        assert_eq!(json["oldest_created_at"], "2000-01-01T00:00:00+00:00");
        assert!(json["oldest_age_secs"].as_i64().unwrap() > 86400);
        let after = queue.list_all(10).unwrap();
        assert_eq!(serde_json::to_value(after).unwrap(), serde_json::to_value(before).unwrap());
        assert_eq!(fs::read(root.join("cloud.json")).unwrap(), config_before);

        cloud.set_team("550e8400-e29b-41d4-a716-446655440000", "fixture");
        cloud.save_to_cas_dir(&root).unwrap();
        assert!(crate::cli::cloud::unlinked_personal_backlog(&root).is_none());
    }

    /// cas-9b5d: prowl's petra-stella-cloud had no open session for 13 days,
    /// so nothing pulled. Doctor names the stale pull and its cause, and a
    /// team-scoped pull counts as fresh (the cas-7e38 watermark trap).
    #[test]
    fn cas_db92_doctor_explains_single_held_personal_row_without_retry_advice() {
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, "p").unwrap();
        let mut cloud = crate::cloud::CloudConfig::default();
        cloud.set_team("550e8400-e29b-41d4-a716-446655440000", "fixture");
        cloud.save_to_cas_dir(&root).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut task = crate::types::Task::new("held".into(), "held".into());
        task.origin_project = Some("p".into());
        tasks.add(&task).unwrap();
        queue.enqueue(crate::cloud::EntityType::Task, "held", crate::cloud::SyncOperation::Upsert, Some(&serde_json::to_string(&task).unwrap())).unwrap();

        let check = cloud_queue_check(&root);
        assert!(matches!(check.status, CheckStatus::Warning));
        let held = held_personal_notice(&root).expect("one personal row is held");
        assert!(check.message.contains(&held), "{}", check.message);
        assert_eq!(crate::cli::cloud::team_only_held_personal_rows(&root), Some(1));

        queue.migrate_personal_to_team("550e8400-e29b-41d4-a716-446655440000", "p", true).unwrap();
        assert_eq!(held_personal_notice(&root), None);
        assert!(!cloud_queue_check(&root).message.contains(&held));
    }

    #[test]
    fn cas_db92_doctor_keeps_conflict_and_rejection_details_with_a_held_row() {
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, "p").unwrap();
        let mut cloud = crate::cloud::CloudConfig::default();
        cloud.set_team("550e8400-e29b-41d4-a716-446655440000", "fixture");
        cloud.save_to_cas_dir(&root).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let enqueue_task = |id: &str, private: bool| {
            let mut task = crate::types::Task::new(id.into(), id.into());
            task.origin_project = Some("p".into());
            if private {
                task.share = Some(crate::types::ShareScope::Private);
            }
            tasks.add(&task).unwrap();
            queue.enqueue(crate::cloud::EntityType::Task, id, crate::cloud::SyncOperation::Upsert, Some(&serde_json::to_string(&task).unwrap())).unwrap();
        };
        enqueue_task("held", false);
        enqueue_task("registration-conflict", true);
        enqueue_task("rejected", true);
        let conflict = queue.list_all(10).unwrap().into_iter().find(|row| row.entity_id == "registration-conflict").unwrap();
        queue.record_row_outcome(conflict.id, "parked", Some("project_registration_conflict")).unwrap();
        let rejected = queue.list_all(10).unwrap().into_iter().find(|row| row.entity_id == "rejected").unwrap();
        queue.record_row_outcome(rejected.id, "rejected", Some("team_owned_project")).unwrap();
        queue.enqueue(crate::cloud::EntityType::Task, "delete", crate::cloud::SyncOperation::Delete, None).unwrap();
        let check = cloud_queue_check(&root);
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(check.message.contains("project_registration_conflict"), "{}", check.message);
        assert!(check.message.contains("team_owned_project"), "{}", check.message);
    }

    #[test]
    fn cas_db92_team_only_check_counts_personal_rows_without_a_linked_team() {
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let mut config = crate::cloud::CloudConfig::default();
        config.team_only = true;
        config.save_to_cas_dir(&root).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        queue.enqueue(crate::cloud::EntityType::Task, "held", crate::cloud::SyncOperation::Upsert, Some("{}")).unwrap();

        let check = cloud_team_only_check(&root);
        assert!(matches!(check.status, CheckStatus::Error));
    }

    #[test]
    fn cas_9b5d_pull_freshness_flags_a_store_without_a_live_serve() {
        use crate::cloud::SyncQueue;
        let temp = TempDir::new().unwrap();
        fs::write(
            temp.path().join("config.toml"),
            "[project]\ncanonical_id = \"p\"\n",
        )
        .unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-16T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        fs::write(
            temp.path().join("cloud.json"),
            r#"{"endpoint":"https://cloud.invalid","token":"t","team_id":"team-1","team_slug":"team"}"#,
        )
        .unwrap();
        let queue = SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        queue
            .set_metadata("last_pull_at", "2026-10-02T14:27:08.386Z")
            .unwrap();

        let idle = cloud_pull_freshness_check_at(temp.path(), now, false).unwrap();
        assert!(matches!(idle.status, CheckStatus::Warning), "{}", idle.message);

        let live = cloud_pull_freshness_check_at(temp.path(), now, true).unwrap();
        assert!(matches!(live.status, CheckStatus::Warning), "{}", live.message);

        queue
            .set_metadata("last_team_pull_at_team-1_p", "2026-10-16T11:30:00Z")
            .unwrap();
        let fresh = cloud_pull_freshness_check_at(temp.path(), now, false).unwrap();
        assert!(matches!(fresh.status, CheckStatus::Ok), "{}", fresh.message);
    }

    /// cas-25c1: a checkout with `cloud.team_only` off whose personal rows
    /// the cloud rejected as `team_owned_project` is the prowl mismatch. Doctor
    /// must warn with the exact fix instead of reporting "off" as healthy.
    #[test]
    fn cas_25c1_team_only_check_flags_team_owned_rejections_while_off() {
        use crate::cloud::{EntityType, SyncOperation, SyncQueue};
        let temp = TempDir::new().unwrap();
        let healthy = cloud_team_only_check(temp.path());
        assert!(
            matches!(healthy.status, CheckStatus::Ok),
            "{}",
            healthy.message
        );

        let queue = SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        queue
            .enqueue(EntityType::Task, "owned", SyncOperation::Upsert, Some("{}"))
            .unwrap();
        let row = queue.list_all(10).unwrap().pop().unwrap();
        queue
            .record_row_outcome(row.id, "rejected", Some("team_owned_project"))
            .unwrap();
        drop(queue);

        let check = cloud_team_only_check(temp.path());
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
    }

    /// cas-3a90: pulled rows this project didn't author are counted per type;
    /// an empty ledger adds no row to the report.
    #[test]
    fn doctor_counts_pulled_rows_this_project_did_not_author() {
        let temp = TempDir::new().unwrap();
        let queue = crate::cloud::SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert!(unauthored_pull_check(temp.path()).is_none());
        for (entity_type, id) in [("entry", "e-1"), ("entry", "e-2"), ("rule", "r-1")] {
            queue
                .record_unauthored_pull(entity_type, id, "test")
                .unwrap();
        }
        let check = unauthored_pull_check(temp.path()).expect("counted");
        assert_eq!(check.name, "pulled rows not authored here");
        assert!(matches!(check.status, CheckStatus::Info));
    }

    #[test]
    fn cas_e29c_doctor_reports_retained_fold_conflicts_once_per_id() {
        let temp = TempDir::new().unwrap();
        let queue = crate::cloud::SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert!(memory_fold_conflict_check(temp.path()).is_none());
        for id in ["opaque-fold0123456789ab", "opaque-fold0123456789ab"] {
            queue
                .record_conflict(
                    "entry",
                    id,
                    "{}",
                    "local",
                    crate::cloud::MEMORY_FOLD_CONFLICT,
                    None,
                    None,
                )
                .unwrap();
        }
        queue
            .record_conflict(
                "task",
                "unrelated",
                "{}",
                "local",
                crate::cloud::MEMORY_FOLD_CONFLICT,
                None,
                None,
            )
            .unwrap();
        let check = memory_fold_conflict_check(temp.path()).unwrap();
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(!check.message.contains("0001-01-01"));
    }

    /// cas-7a63, cas-b885: each id used by two tasks is reported once, from a
    /// parked row or from a guard recorded before clashes were parked, and
    /// only while the two still differ.
    #[test]
    fn doctor_reports_pulled_id_collisions_while_the_pair_differs() {
        let temp = TempDir::new().unwrap();
        let tasks = crate::store::open_task_store_local(temp.path()).unwrap();
        let queue = crate::cloud::SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert!(pull_id_collision_check(temp.path()).is_none());

        let peer = |created: &str| serde_json::json!({"title": "Peer task", "created_at": created});
        let long_ago = "2026-09-08T13:25:06Z";
        for id in ["cas-f539", "cas-83ff", "cas-0e01"] {
            let mut task = crate::types::Task::new(id.into(), "Local task".into());
            task.created_at = "2026-12-16T19:51:52Z".parse().unwrap();
            tasks.add(&task).unwrap();
        }
        let record = |id: &str, body: serde_json::Value, strategy: &str| {
            queue.record_conflict("task", id, &body.to_string(), "local", strategy, None, None).unwrap();
        };
        let parked = |id: &str, note: &str| {
            record(id, serde_json::json!({"row": peer(long_ago), "reason": note}), crate::cloud::PULL_ID_COLLISION);
        };
        let guard = |id: &str, created: &str| {
            record(id, serde_json::json!({"rejected_remote": peer(created)}), "terminal_status_guard");
        };
        parked("cas-f539", "first");
        parked("cas-f539", "again");
        guard("cas-83ff", long_ago);
        // The same task, retitled on the other machine.
        guard("cas-0e01", "2026-12-16T19:51:52Z");

        let check = pull_id_collision_check(temp.path()).expect("collisions are reported");
        assert!(matches!(check.status, CheckStatus::Warning));
        for (id, times) in [("cas-f539", 1), ("cas-83ff", 1), ("cas-0e01", 0)] {
            assert_eq!(check.message.matches(id).count(), times, "{id}: {}", check.message);
        }

        for id in ["cas-f539", "cas-83ff"] {
            let mut task = tasks.get(id).unwrap();
            task.title = "Peer task".into();
            tasks.update(&task).unwrap();
        }
        assert!(pull_id_collision_check(temp.path()).is_none());
    }

    #[test]
    fn doctor_queue_check_names_retry_push_purge_and_exact_queued_counts() {
        use rusqlite::Connection;

        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let conn = Connection::open(cas_root.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                payload TEXT,
                team_id TEXT,
                project_id TEXT,
                created_at TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );
            INSERT INTO sync_queue
                (id, entity_type, entity_id, operation, created_at, retry_count)
            VALUES
                (1, 'entry', 'entry-a', 'upsert', '2026-09-01T00:00:00Z', 0),
                (2, 'entry', 'entry-b', 'upsert', '2026-09-01T00:00:01Z', 5),
                (3, 'task', 'task-a', 'upsert', '2026-09-01T00:00:02Z', 0),
                (4, 'knowledge_page', 'page-a', 'upsert', '2026-09-01T00:00:03Z', 0);
            "#,
        )
        .unwrap();

        let check = cloud_queue_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));

        let retry = check.message.find("cas cloud queue --retry").unwrap();
        let push = check.message.find("cas cloud push").unwrap();
        let purge = check
            .message
            .find("cas cloud purge-foreign --dry-run")
            .unwrap();
        assert!(
            retry < push && push < purge,
            "{message}",
            message = check.message
        );
    }

    /// GH #668: doctor names each cloud refusal and its repair instead of
    /// folding every parked row into one queue count. A legacy database with
    /// no verdict columns must still read clean rather than warn.
    #[test]
    fn doctor_queue_check_names_cloud_rejections_by_reason_with_remediation() {
        use rusqlite::Connection;

        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let conn = Connection::open(cas_root.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                payload TEXT,
                team_id TEXT,
                project_id TEXT,
                created_at TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                last_outcome TEXT,
                last_reason TEXT,
                failed_client_version TEXT
            );
            INSERT INTO sync_queue
                (id, entity_type, entity_id, operation, created_at, retry_count, last_outcome, last_reason)
            VALUES
                (1, 'entry', 'entry-a', 'upsert', '2026-09-01T00:00:00Z', 5, 'rejected', 'project_mismatch'),
                (2, 'entry', 'entry-b', 'upsert', '2026-09-01T00:00:01Z', 5, 'rejected', 'project_mismatch'),
                (3, 'task', 'task-a', 'upsert', '2026-09-01T00:00:02Z', 5, NULL, NULL);
            "#,
        )
        .unwrap();

        let check = cloud_queue_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(
            !check.message.contains("×3"),
            "a row with no cloud verdict is not a rejection: {}",
            check.message
        );

        for (reason, retry_now) in [
            ("invalid_json_nul", false),
            ("version_gate", false),
            ("unknown_server_reason", false),
            ("timeout", true),
        ] {
            conn.execute("UPDATE sync_queue SET last_reason = ?1 WHERE id IN (1, 2)", [reason]).unwrap();
            let check = cloud_queue_check(&cas_root);
            assert!(matches!(check.status, CheckStatus::Warning));

            assert!(check.message.contains(crate::cloud::push_reason_hint(reason)), "{}", check.message);
        }
    }

    #[test]
    fn doctor_queue_check_keeps_project_identity_conflict_separate_from_project_mismatch() {
        use rusqlite::Connection;

        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let conn = Connection::open(cas_root.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                payload TEXT,
                team_id TEXT,
                project_id TEXT,
                created_at TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                last_outcome TEXT,
                last_reason TEXT,
                failed_client_version TEXT
            );
            INSERT INTO sync_queue
                (id, entity_type, entity_id, operation, created_at, retry_count, last_outcome, last_reason)
            VALUES
                (1, 'task', 'task-mismatch', 'upsert', '2026-09-01T00:00:00Z', 5, 'rejected', 'project_mismatch'),
                (2, 'task', 'task-identity', 'upsert', '2026-09-01T00:00:01Z', 5, 'rejected', 'project_identity_conflict');
            "#,
        )
        .unwrap();

        let check = cloud_queue_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[test]
    fn doctor_queue_check_falls_back_to_identity_conflict_in_last_error() {
        use rusqlite::Connection;

        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let conn = Connection::open(cas_root.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                payload TEXT,
                team_id TEXT,
                project_id TEXT,
                created_at TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                last_outcome TEXT,
                last_reason TEXT,
                failed_client_version TEXT
            );
            INSERT INTO sync_queue
                (id, entity_type, entity_id, operation, created_at, retry_count, last_error)
            VALUES
                (1, 'task', 'task-legacy-identity', 'upsert', '2026-09-01T00:00:00Z', 5,
                 'Push failed with status 409: {"error":"project_identity_conflict"}');
            "#,
        )
        .unwrap();

        let check = cloud_queue_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning), "{}", check.message);
    }

    #[test]
    fn doctor_queue_check_does_not_prescribe_retry_for_pending_registration_conflicts() {
        use rusqlite::Connection;

        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let conn = Connection::open(cas_root.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                payload TEXT,
                team_id TEXT,
                project_id TEXT,
                created_at TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                last_outcome TEXT,
                last_reason TEXT,
                failed_client_version TEXT
            );
            INSERT INTO sync_queue
                (id, entity_type, entity_id, operation, created_at, retry_count,
                 last_error, last_outcome, last_reason)
            VALUES
                (1, 'task', 'task-a', 'upsert', '2026-09-01T00:00:00Z', 0,
                 'project_registration_conflict: requested github.com/richards-llc/pulse-card conflicts with registered pulse-card; run cas cloud project set pulse-card or file an alias with the cloud owner',
                 'parked', 'project_registration_conflict');
            "#,
        )
        .unwrap();

        let check = cloud_queue_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning), "{}", check.message);
        assert!(
            check.message.contains("pending-with-registration-conflict"),
            "{}",
            check.message
        );
        assert!(check.message.contains("parked-with-reason"), "{}", check.message);
    }

    #[test]
    fn doctor_queue_check_is_quiet_on_databases_without_the_verdict_columns() {
        use rusqlite::Connection;

        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let conn = Connection::open(cas_root.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                payload TEXT,
                team_id TEXT,
                project_id TEXT,
                created_at TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );
            "#,
        )
        .unwrap();

        let check = cloud_queue_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);
    }
}
