//! cas-c7bf: a provisioner of another build refuses every spawn the same way.
//! Its first typed refusal opens one incident. The failed request and the
//! queued spawns end with a terminal state, and the supervisor gets one
//! wake-eligible notice. Later spawns are refused without provisioning until
//! the provisioner executable changes. With no live worker the daemon moves
//! itself onto the installed build; that build's probe runs off the control
//! loop with a deadline.
use super::append_spawn_audit;
use super::spawn_queue::describe_pending_spawn;
use crate::factory::app::provisioning::ProvisionBuildMismatch;
use crate::factory::daemon::{FactoryDaemon, PendingSpawn};
use crate::store::open_prompt_queue_store;
use std::path::{Path, PathBuf};

const SUMMARY: &str = "Factory build differs from its provisioner";

type InstalledTarget = anyhow::Result<(PathBuf, String)>;

pub struct BuildSkew {
    refusal: String,
    /// The worker whose spawn met the refusal; it names the notice envelope.
    worker: String,
    task_id: Option<String>,
    /// The failed request and every queued spawn the incident dropped.
    accounted: Vec<String>,
    provisioner: Option<ExecutableIdentity>,
    probe: Option<tokio::task::JoinHandle<InstalledTarget>>,
}

/// Which file the provisioner executable is. A different one may run another
/// build, so it ends the incident.
#[derive(Debug, PartialEq, Eq)]
struct ExecutableIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn provisioner_identity() -> Option<ExecutableIdentity> {
    use std::os::unix::fs::MetadataExt;
    let path = crate::factory::app::provisioning::provisioner_executable().ok()?;
    let metadata = std::fs::metadata(path).ok()?;
    Some(ExecutableIdentity {
        dev: metadata.dev(),
        ino: metadata.ino(),
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn spawn_label(description: String, request_id: Option<i64>) -> String {
    match request_id {
        Some(id) => format!("{description} (request {id})"),
        None => description,
    }
}

fn enqueue_notice(cas_dir: &Path, supervisor: &str, session: &str, prompt: &str) -> anyhow::Result<()> {
    open_prompt_queue_store(cas_dir)?.enqueue_urgent_with_outcome(
        "director",
        supervisor,
        prompt,
        Some(session),
        Some(SUMMARY),
        Some(cas_store::NotificationPriority::Critical),
        false,
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    super::super::delivery::wake_daemon_after_enqueue(cas_dir);
    Ok(())
}

impl FactoryDaemon {
    /// The first typed refusal opens the incident. The caller has already
    /// released this spawn's slot and pending pane.
    pub(super) fn open_build_skew(
        &mut self,
        mismatch: &ProvisionBuildMismatch,
        request_id: Option<i64>,
        worker: &str,
        task_id: Option<&str>,
    ) {
        let refusal = mismatch.to_string();
        self.app.set_error(format!("Failed to spawn worker: {refusal}"));
        // Ends the request `failed`; the incident notice reports it.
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
        for pending in std::mem::take(&mut self.pending_spawns) {
            if !matches!(pending, PendingSpawn::Anonymous { .. } | PendingSpawn::Named { .. }) {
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
                "dequeue",
                "cancelled",
                &format!("{description}: dropped, {refusal}"),
            );
            accounted.push(spawn_label(description, request_id));
        }
        let live = self.app.worker_names().len();
        self.build_skew = Some(BuildSkew {
            refusal,
            worker: worker.to_owned(),
            task_id: task_id.map(str::to_owned),
            accounted,
            provisioner: provisioner_identity(),
            probe: (live == 0).then(|| {
                tokio::spawn(super::super::super::reexec::installed_reexec_target())
            }),
        });
        if live > 0 {
            self.report_build_skew_unrecovered(&format!(
                "{live} worker(s) are live, so the daemon did not reexec itself"
            ));
        }
    }

    /// Whether an installed-build probe still waits to be settled.
    pub(in super::super) fn build_skew_probing(&self) -> bool {
        self.build_skew.as_ref().is_some_and(|skew| skew.probe.is_some())
    }

    /// Settles a finished installed-build probe: reexec onto that build, or
    /// tell the supervisor why the daemon could not.
    pub(super) async fn advance_build_skew(&mut self) {
        let Some(probe) = self
            .build_skew
            .as_mut()
            .and_then(|skew| skew.probe.take_if(|probe| probe.is_finished()))
        else {
            return;
        };
        let target = probe
            .await
            .unwrap_or_else(|error| Err(anyhow::anyhow!("the installed-build probe stopped: {error}")))
            .and_then(|target| {
                // A respawn or recycle may have relaunched one meanwhile.
                let live = self.app.worker_names().len();
                anyhow::ensure!(live == 0, "{live} worker(s) are live");
                Ok(target)
            });
        let (binary, build) = match target {
            Ok(target) => target,
            Err(error) => {
                self.report_build_skew_unrecovered(&format!(
                    "The daemon did not reexec itself: {error:#}"
                ));
                return;
            }
        };
        let Some(announce) = self.build_skew_prompt(&format!(
            "No worker is live, so the daemon is re-executing onto the installed build {build} at {} now; \
             the session and its panes stay up. Re-issue these spawns once it is back.",
            binary.display()
        )) else {
            return;
        };
        // A poll may already have dequeued rows this image would carry away.
        // Stop polling and account for them as cancelled first.
        let mut ingress = std::mem::take(&mut self.queue_jobs.spawn_ingress);
        ingress.cancel(&mut self.queue_jobs, SUMMARY, true);
        self.queue_jobs.spawn_ingress = ingress;
        // Returns only when the reexec refused; success replaces this image.
        let refused = self.reexec_onto_installed_build(&binary, &build, &announce).await;
        self.queue_jobs.spawn_ingress.resume();
        if let Err(error) = refused {
            self.app.set_error(format!("Automatic reexec onto {build} refused: {error:#}"));
            self.report_build_skew_unrecovered(&format!(
                "The automatic reexec onto build {build} refused: {error:#}"
            ));
        }
    }

    /// A spawn popped during the incident is refused without provisioning
    /// while the provisioner is unchanged. Returns the spawn when it may
    /// proceed.
    pub(super) fn refuse_spawn_during_build_skew(&mut self, action: PendingSpawn) -> Option<PendingSpawn> {
        if !matches!(action, PendingSpawn::Anonymous { .. } | PendingSpawn::Named { .. }) {
            return Some(action);
        }
        let Some(skew) = self.build_skew.as_ref() else {
            return Some(action);
        };
        if skew.provisioner != provisioner_identity() {
            tracing::info!("cas-c7bf: the provisioner executable changed; spawns provision again");
            self.build_skew = None;
            return Some(action);
        }
        let refusal = skew.refusal.clone();
        let envelope_worker = skew.worker.clone();
        let next = if skew.probe.is_some() {
            "The daemon is moving onto the installed build now; re-issue this spawn once it is back.".to_owned()
        } else {
            format!("Run `{}`, then re-issue this spawn.", self.reexec_command())
        };
        let (description, request_id, holds_spawn_slot) = describe_pending_spawn(&action);
        if holds_spawn_slot {
            self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
        }
        let (name, task_id) = match &action {
            PendingSpawn::Named { name, task_id, .. } => (Some(name.as_str()), task_id.as_deref()),
            PendingSpawn::Anonymous { task_id, .. } => (None, task_id.as_deref()),
            _ => (None, None),
        };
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
        let message = format!(
            "Factory spawn {} failed. {detail}. {next}",
            spawn_label(description, request_id)
        );
        let prompt = crate::prompt_revalidation::attach_blocker_envelope(
            &message,
            name.unwrap_or(&envelope_worker),
            task_id,
        );
        self.defer_build_skew_notice(prompt);
        None
    }

    /// The one notice when automatic recovery cannot complete.
    fn report_build_skew_unrecovered(&mut self, reason: &str) {
        let next = format!(
            "{reason}. Run `{}` to move it onto the installed build, then re-issue these spawns. \
             Until the provisioner changes, this daemon refuses new spawns without provisioning.",
            self.reexec_command()
        );
        if let Some(prompt) = self.build_skew_prompt(&next) {
            self.defer_build_skew_notice(prompt);
        }
    }

    fn build_skew_prompt(&self, outcome: &str) -> Option<String> {
        let skew = self.build_skew.as_ref()?;
        let message = format!(
            "Worker provisioning refused: {}. Failed or dropped: {}. {outcome}",
            skew.refusal,
            skew.accounted.join("; "),
        );
        Some(crate::prompt_revalidation::attach_blocker_envelope(
            &message,
            &skew.worker,
            skew.task_id.as_deref(),
        ))
    }

    fn reexec_command(&self) -> String {
        let session = &self.session_name;
        let session = if session.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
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
        super::super::store_worker::persist_or_defer("notify supervisor of provision build skew", move || {
            enqueue_notice(&cas_dir, &supervisor, &session, &prompt)
        });
    }

    /// Queues `prompt` now; the reexec calls this just before its exec.
    pub(in crate::factory::daemon) fn enqueue_build_skew_notice(&self, prompt: &str) -> anyhow::Result<()> {
        enqueue_notice(self.app.cas_dir(), self.app.supervisor_name(), &self.session_name, prompt)
    }
}
