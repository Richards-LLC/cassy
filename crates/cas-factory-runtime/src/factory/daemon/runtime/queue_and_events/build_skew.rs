use super::{append_spawn_audit, append_whole_request_spawn_audit};
use super::spawn_queue::describe_pending_spawn;
use crate::factory::app::provisioning::{ProvisionBuildMismatch, probe_build_hash_within};
use crate::factory::daemon::reexec::{
    INSTALLED_BUILD_PROBE_DEADLINE, InstalledReexecTarget, PostReexecNotice,
    installed_binary_path, installed_reexec_target,
};
use crate::factory::daemon::{FactoryDaemon, PendingSpawn};
use crate::store::{SpawnAction, open_prompt_queue_store};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(in crate::factory::daemon) const BUILD_SKEW_SUMMARY: &str =
    "Factory build differs from its provisioner";
const MAX_REPROBES_ON_CHANGE: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::factory::daemon) struct ExecutableIdentity {
    path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime_secs: i64,
    mtime_nsec: i64,
    ctime_secs: i64,
    ctime_nsec: i64,
}

type ProbeSnapshot = (Option<ExecutableIdentity>, Option<ExecutableIdentity>);

enum BuildSkewPhase {
    Probing {
        probe: tokio::task::JoinHandle<(anyhow::Result<InstalledReexecTarget>, bool)>,
        reprobes_remaining: u8,
        initial_provisioner: Option<ExecutableIdentity>,
        snapshot: ProbeSnapshot,
    },
    Refusing {
        provisioner: Option<ExecutableIdentity>,
    },
}

pub(in crate::factory::daemon) struct BuildSkew {
    refusal: String,
    worker: String,
    task_id: Option<String>,
    accounted: Vec<String>,
    phase: BuildSkewPhase,
}

impl Drop for BuildSkew {
    fn drop(&mut self) {
        if let BuildSkewPhase::Probing { probe, .. } = &self.phase {
            probe.abort();
        }
    }
}

fn executable_identity(path: &Path) -> Option<ExecutableIdentity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some(ExecutableIdentity {
        path: path.to_path_buf(),
        dev: metadata.dev(),
        ino: metadata.ino(),
        len: metadata.len(),
        mtime_secs: metadata.mtime(),
        mtime_nsec: metadata.mtime_nsec(),
        ctime_secs: metadata.ctime(),
        ctime_nsec: metadata.ctime_nsec(),
    })
}

fn provisioner_identity() -> Option<ExecutableIdentity> {
    let path = crate::factory::app::provisioning::provisioner_executable().ok()?;
    executable_identity(&path)
}

fn installed_identity() -> Option<ExecutableIdentity> {
    let path = installed_binary_path().ok()?;
    executable_identity(&path)
}

fn current_snapshot() -> ProbeSnapshot {
    (provisioner_identity(), installed_identity())
}

fn spawn_probe(
    cas_dir: PathBuf,
    check_provisioner_match: bool,
    snapshot: ProbeSnapshot,
) -> tokio::task::JoinHandle<(anyhow::Result<InstalledReexecTarget>, bool)> {
    tokio::spawn(async move {
        let result = installed_reexec_target().await;
        let provisioner_matches = check_provisioner_match
            && matches!(result, Ok(InstalledReexecTarget::MatchesDaemon { .. }))
            && provisioner_matches_daemon(&snapshot.0, &snapshot.1).await;
        super::super::delivery::wake_daemon_after_enqueue(&cas_dir);
        (result, provisioner_matches)
    })
}

async fn provisioner_matches_daemon(
    provisioner_id: &Option<ExecutableIdentity>,
    installed_id: &Option<ExecutableIdentity>,
) -> bool {
    if provisioner_id.is_some() && provisioner_id == installed_id {
        return true;
    }
    let Ok(executable) = crate::factory::app::provisioning::provisioner_executable() else {
        return false;
    };
    probe_build_hash_within(&executable, INSTALLED_BUILD_PROBE_DEADLINE)
        .await
        .is_ok_and(|hash| hash == crate::factory::session::build_hash())
}

fn spawn_label(description: String, request_id: Option<i64>) -> String {
    match request_id {
        Some(id) => format!("{description} (request {id})"),
        None => description,
    }
}

fn describe_dequeued_spawn_request(row: &cas_store::SpawnRequest) -> String {
    let description = if !row.worker_names.is_empty() {
        format!("dequeued spawn of '{}'", row.worker_names.join(", "))
    } else {
        let count = row.count.unwrap_or(1).max(1);
        if count == 1 {
            "dequeued spawn of one worker".to_owned()
        } else {
            format!("dequeued spawn of {count} workers")
        }
    };
    spawn_label(description, Some(row.id))
}

fn build_skew_prompt(
    refusal: &str,
    worker: &str,
    task_id: Option<&str>,
    accounted: &[String],
    outcome: &str,
) -> String {
    let message = format!(
        "Worker provisioning refused: {refusal}. Failed or dropped: {}. {outcome}",
        accounted.join("; "),
    );
    crate::prompt_revalidation::attach_blocker_envelope(&message, worker, task_id)
}

pub(in crate::factory::daemon) fn enqueue_build_skew_notice_now(
    cas_dir: &Path,
    supervisor: &str,
    session: &str,
    summary: &str,
    prompt: &str,
    wake: bool,
) -> anyhow::Result<i64> {
    let id = open_prompt_queue_store(cas_dir)?
        .enqueue_urgent_with_outcome(
            "director",
            supervisor,
            prompt,
            Some(session),
            Some(summary),
            Some(cas_store::NotificationPriority::Critical),
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )?
        .id();
    if wake {
        super::super::delivery::wake_daemon_after_enqueue(cas_dir);
    }
    Ok(id)
}

pub(in crate::factory::daemon) fn retract_build_skew_notice(
    cas_dir: &Path,
    notice_id: i64,
    detail: &str,
) {
    let direct = {
        let _grant = cas_store::wait_budget::grant_waits_for(
            super::super::store_worker::SHUTDOWN_STORE_WAIT_BUDGET,
        );
        open_prompt_queue_store(cas_dir)
            .and_then(|queue| Ok(queue.mark_superseded(notice_id, detail)?))
    };
    if let Err(error) = direct {
        tracing::warn!(%error, notice_id, "deferring retraction of superseded build-skew notice");
        let cas_dir = cas_dir.to_path_buf();
        let detail = detail.to_owned();
        super::super::store_worker::persist_or_defer(
            "retract superseded build-skew notice",
            move || {
                open_prompt_queue_store(&cas_dir)?.mark_superseded(notice_id, &detail)?;
                Ok::<(), anyhow::Error>(())
            },
        );
    }
}

impl FactoryDaemon {
    pub(super) fn open_build_skew(
        &mut self,
        mismatch: &ProvisionBuildMismatch,
        request_id: Option<i64>,
        worker: &str,
        task_id: Option<&str>,
    ) {
        let refusal = mismatch.to_string();
        crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
            self.app.cas_dir(),
            worker,
            &[],
        );
        self.app
            .set_error(format!("Failed to spawn worker: {refusal}"));
        append_spawn_audit(
            self.app.cas_dir(),
            &self.session_name,
            request_id,
            Some(worker),
            "provision",
            "failed",
            &refusal,
        );
        let mut accounted = vec![spawn_label(format!("spawn of '{worker}'"), request_id)];
        let provisioner = provisioner_identity();
        let live = self.app.worker_names().len();
        if live > 0 {
            self.drain_pending_spawns_for_build_skew(&refusal, &mut accounted);
            self.build_skew = Some(BuildSkew {
                refusal,
                worker: worker.to_owned(),
                task_id: task_id.map(str::to_owned),
                accounted,
                phase: BuildSkewPhase::Refusing { provisioner },
            });
            self.report_build_skew_unrecovered(&format!(
                "{live} worker(s) are live, so the daemon did not reexec itself"
            ));
            return;
        }
        let snapshot = (provisioner.clone(), installed_identity());
        let probe = spawn_probe(self.app.cas_dir().to_path_buf(), false, snapshot.clone());
        self.build_skew = Some(BuildSkew {
            refusal,
            worker: worker.to_owned(),
            task_id: task_id.map(str::to_owned),
            accounted,
            phase: BuildSkewPhase::Probing {
                probe,
                reprobes_remaining: MAX_REPROBES_ON_CHANGE,
                initial_provisioner: provisioner,
                snapshot,
            },
        });
    }

    pub(in crate::factory::daemon) fn build_skew_probing(&self) -> bool {
        matches!(
            self.build_skew.as_ref().map(|skew| &skew.phase),
            Some(BuildSkewPhase::Probing { .. })
        )
    }

    pub(in crate::factory::daemon) fn restore_build_skew_after_fallback(
        &mut self,
        provisioner: Option<ExecutableIdentity>,
    ) {
        self.build_skew = Some(BuildSkew {
            refusal: "previous automatic build-skew reexec rolled back before adoption".into(),
            worker: self.app.supervisor_name().to_owned(),
            task_id: None,
            accounted: Vec::new(),
            phase: BuildSkewPhase::Refusing { provisioner },
        });
    }

    pub(super) fn clear_build_skew_on_reset(&mut self, dropped: &mut Vec<String>) {
        if let Some(skew) = self.build_skew.take()
            && matches!(skew.phase, BuildSkewPhase::Probing { .. })
        {
            dropped.extend(skew.accounted.iter().cloned());
        }
    }

    fn drain_pending_spawns_for_build_skew(&mut self, refusal: &str, accounted: &mut Vec<String>) {
        for pending in std::mem::take(&mut self.pending_spawns) {
            if !matches!(
                pending,
                PendingSpawn::Anonymous { .. } | PendingSpawn::Named { .. }
            ) {
                self.pending_spawns.push_back(pending);
                continue;
            }
            let (description, request_id, holds_spawn_slot) = describe_pending_spawn(&pending);
            if holds_spawn_slot {
                self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            }
            let name = match &pending {
                PendingSpawn::Named { name, .. } => Some(name.as_str()),
                _ => None,
            };
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                request_id,
                name,
                "provision",
                "failed",
                &format!("{description}: dropped, {refusal}"),
            );
            accounted.push(spawn_label(description, request_id));
        }
    }

    async fn settle_spawn_ingress_for_build_skew(
        &mut self,
        refusal: &str,
        accounted: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        self.queue_jobs.spawn_ingress.pause();
        let flushed = self
            .queue_jobs
            .flush_for_reexec(self.app.cas_dir(), Duration::from_secs(5))
            .await;
        let mut ingress = std::mem::take(&mut self.queue_jobs.spawn_ingress);
        let batches = ingress.take_undelivered_batches(&mut self.queue_jobs);
        self.queue_jobs.spawn_ingress = ingress;
        for batch in batches {
            let batch = match batch {
                Ok(batch) => batch,
                Err(error) => {
                    tracing::warn!(%error, "undelivered spawn poll failed during build-skew recovery");
                    continue;
                }
            };
            for (id, _) in batch.stalled {
                self.reported_stalled_spawn_requests.insert(id);
            }
            for row in batch.requests {
                if row.action == SpawnAction::Spawn {
                    let label = describe_dequeued_spawn_request(&row);
                    let detail = format!("{label}: cancelled before build-skew reexec, {refusal}");
                    append_whole_request_spawn_audit(
                        self.app.cas_dir(),
                        &self.session_name,
                        Some(row.id),
                        "dequeue",
                        "cancelled",
                        &detail,
                    );
                    accounted.push(label);
                } else {
                    self.enqueue_non_spawn_request(row);
                }
            }
        }
        flushed
    }

    pub(super) async fn advance_build_skew(&mut self) {
        let probe_ready = matches!(
            self.build_skew.as_ref().map(|skew| &skew.phase),
            Some(BuildSkewPhase::Probing { probe, .. }) if probe.is_finished()
        );
        if !probe_ready {
            return;
        }
        let mut skew = self.build_skew.take().expect("checked above");
        let BuildSkewPhase::Probing {
            probe,
            reprobes_remaining,
            initial_provisioner,
            snapshot,
        } = std::mem::replace(
            &mut skew.phase,
            BuildSkewPhase::Refusing { provisioner: None },
        )
        else {
            unreachable!();
        };

        let (probed, provisioner_matches) = probe.await.unwrap_or_else(|error| {
            (
                Err(anyhow::anyhow!(
                    "the installed-build probe stopped: {error}"
                )),
                false,
            )
        });
        let now_snapshot = current_snapshot();
        if now_snapshot != snapshot && reprobes_remaining > 0 {
            let check_provisioner = now_snapshot.0 != initial_provisioner;
            skew.phase = BuildSkewPhase::Probing {
                probe: spawn_probe(
                    self.app.cas_dir().to_path_buf(),
                    check_provisioner,
                    now_snapshot.clone(),
                ),
                reprobes_remaining: reprobes_remaining - 1,
                initial_provisioner,
                snapshot: now_snapshot,
            };
            self.build_skew = Some(skew);
            return;
        }

        let target = match probed {
            Ok(InstalledReexecTarget::MatchesDaemon { binary, build }) => {
                if now_snapshot.0 != initial_provisioner && provisioner_matches {
                    let outcome = format!(
                        "The provisioner at {} now matches this daemon's build {build}; \
                         queued and future spawns will proceed normally. Re-issue any failed \
                         spawns above if still wanted.",
                        binary.display()
                    );
                    let prompt = build_skew_prompt(
                        &skew.refusal,
                        &skew.worker,
                        skew.task_id.as_deref(),
                        &skew.accounted,
                        &outcome,
                    );
                    self.defer_build_skew_notice(prompt);
                    return;
                }
                Err(anyhow::anyhow!(
                    "the installed cas at {} is this daemon's own build {build}",
                    binary.display()
                ))
            }
            Ok(InstalledReexecTarget::DifferentBuild { binary, build }) => Ok((binary, build)),
            Err(error) => Err(error),
        };

        let live = self.app.worker_names().len();
        let target = target.and_then(|pair| {
            anyhow::ensure!(live == 0, "{live} worker(s) are live");
            Ok(pair)
        });

        let (binary, build) = match target {
            Ok(pair) => pair,
            Err(error) => {
                self.drain_pending_spawns_for_build_skew(&skew.refusal, &mut skew.accounted);
                skew.phase = BuildSkewPhase::Refusing {
                    provisioner: now_snapshot.0,
                };
                self.build_skew = Some(skew);
                self.report_build_skew_unrecovered(&format!(
                    "The daemon did not reexec itself: {error:#}"
                ));
                return;
            }
        };

        self.drain_pending_spawns_for_build_skew(&skew.refusal, &mut skew.accounted);
        if let Err(error) = self
            .settle_spawn_ingress_for_build_skew(&skew.refusal, &mut skew.accounted)
            .await
        {
            self.queue_jobs.spawn_ingress.resume();
            skew.phase = BuildSkewPhase::Refusing {
                provisioner: provisioner_identity(),
            };
            self.build_skew = Some(skew);
            self.report_build_skew_unrecovered(&format!(
                "The daemon could not flush spawn ingress before reexec onto build {build}: {error:#}"
            ));
            return;
        }

        let failed_provisioner = provisioner_identity();
        let recovered_prompt = build_skew_prompt(
            &skew.refusal,
            &skew.worker,
            skew.task_id.as_deref(),
            &skew.accounted,
            &format!(
                "No worker is live, so the daemon re-executed onto the installed build {build} \
                 at {}; the session and its panes stayed up. Re-issue these spawns now.",
                binary.display()
            ),
        );
        let fallback_prompt = build_skew_prompt(
            &skew.refusal,
            &skew.worker,
            skew.task_id.as_deref(),
            &skew.accounted,
            &format!(
                "Automatic reexec onto build {build} at {} failed before adoption and restored \
                 the previous image. Run `{}` to move it onto the installed build, then re-issue \
                 these spawns. Until the provisioner changes, this daemon refuses new spawns \
                 without provisioning.",
                binary.display(),
                self.reexec_command()
            ),
        );
        let notice = PostReexecNotice {
            summary: BUILD_SKEW_SUMMARY.to_owned(),
            recovered_prompt,
            fallback_prompt,
            pre_queued_notice_id: None,
            failed_provisioner,
        };
        let refused = self.reexec_onto_installed_build(&binary, &build, notice).await;
        self.queue_jobs.spawn_ingress.resume();
        if let Err(error) = refused {
            self.app
                .set_error(format!("Automatic reexec onto {build} refused: {error:#}"));
            skew.phase = BuildSkewPhase::Refusing {
                provisioner: provisioner_identity(),
            };
            self.build_skew = Some(skew);
            self.report_build_skew_unrecovered(&format!(
                "The automatic reexec onto build {build} refused: {error:#}"
            ));
        }
    }

    pub(super) fn refuse_spawn_during_build_skew(
        &mut self,
        action: PendingSpawn,
    ) -> Option<PendingSpawn> {
        if !matches!(
            action,
            PendingSpawn::Anonymous { .. } | PendingSpawn::Named { .. }
        ) {
            return Some(action);
        }
        let Some(skew) = self.build_skew.as_ref() else {
            return Some(action);
        };
        match &skew.phase {
            BuildSkewPhase::Probing { .. } => {
                self.pending_spawns.push_front(action);
                return None;
            }
            BuildSkewPhase::Refusing { provisioner } => {
                if *provisioner != provisioner_identity() {
                    tracing::info!("the provisioner executable changed; spawns provision again");
                    self.build_skew = None;
                    return Some(action);
                }
            }
        }
        let refusal = skew.refusal.clone();
        let envelope_worker = skew.worker.clone();
        let mut refused = vec![action];
        for pending in std::mem::take(&mut self.pending_spawns) {
            if matches!(
                pending,
                PendingSpawn::Anonymous { .. } | PendingSpawn::Named { .. }
            ) {
                refused.push(pending);
            } else {
                self.pending_spawns.push_back(pending);
            }
        }
        let mut labels = Vec::with_capacity(refused.len());
        let mut first_worker: Option<String> = None;
        let mut first_task_id: Option<String> = None;
        for pending in refused {
            let (description, request_id, holds_spawn_slot) = describe_pending_spawn(&pending);
            if holds_spawn_slot {
                self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            }
            let (name, task_id) = match &pending {
                PendingSpawn::Named { name, task_id, .. } => {
                    (Some(name.as_str()), task_id.as_deref())
                }
                PendingSpawn::Anonymous { task_id, .. } => (None, task_id.as_deref()),
                _ => (None, None),
            };
            if first_worker.is_none() {
                first_worker = name.map(str::to_owned);
            }
            if first_task_id.is_none() {
                first_task_id = task_id.map(str::to_owned);
            }
            let detail = format!("{description} refused without provisioning: {refusal}");
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                request_id,
                name,
                "provision",
                "failed",
                &detail,
            );
            labels.push(spawn_label(description, request_id));
        }
        let message = format!(
            "Factory spawn failed ({}). Refused without provisioning: {refusal}. Run `{}`, then re-issue these spawns.",
            labels.join("; "),
            self.reexec_command()
        );
        let prompt = crate::prompt_revalidation::attach_blocker_envelope(
            &message,
            first_worker.as_deref().unwrap_or(&envelope_worker),
            first_task_id.as_deref(),
        );
        self.defer_build_skew_notice(prompt);
        None
    }

    fn report_build_skew_unrecovered(&mut self, reason: &str) {
        let Some(skew) = self.build_skew.as_ref() else {
            return;
        };
        let next = format!(
            "{reason}. Run `{}` to move it onto the installed build, then re-issue these spawns. \
             Until the provisioner changes, this daemon refuses new spawns without provisioning.",
            self.reexec_command()
        );
        let prompt = build_skew_prompt(
            &skew.refusal,
            &skew.worker,
            skew.task_id.as_deref(),
            &skew.accounted,
            &next,
        );
        self.defer_build_skew_notice(prompt);
    }

    fn reexec_command(&self) -> String {
        let session = &self.session_name;
        let session = if session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            session.clone()
        } else {
            format!("'{}'", session.replace('\'', r"'\''"))
        };
        format!("cas factory reexec --session={session}")
    }

    fn defer_build_skew_notice(&self, prompt: String) {
        let cas_dir = self.app.cas_dir().to_path_buf();
        let supervisor = self.app.supervisor_name().to_owned();
        let session = self.session_name.clone();
        super::super::store_worker::persist_or_defer(
            "notify supervisor of provision build skew",
            move || {
                enqueue_build_skew_notice_now(
                    &cas_dir,
                    &supervisor,
                    &session,
                    BUILD_SKEW_SUMMARY,
                    &prompt,
                    true,
                )
                .map(|_| ())
            },
        );
    }
}
