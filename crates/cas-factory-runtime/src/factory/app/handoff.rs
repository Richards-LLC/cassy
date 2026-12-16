//! Rebuild ephemeral UI/store caches around inherited live panes.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct AppHandoff {
    pub cas_dir: PathBuf,
    project_dir: PathBuf,
    pub session: String,
    #[serde(default)]
    pub worker_host: bool,
    pub mux: cas_mux::MuxHandoff,
    supervisor_name: String,
    worker_names: Vec<String>,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_cli: cas_mux::SupervisorCli,
    worktree_config: Option<crate::worktree::WorktreeConfig>,
    worktree_repo: Option<PathBuf>,
    tabbed: bool,
    auto_prompt: AutoPromptConfig,
    notify_enabled: bool,
    notify_backend: String,
    notify_also_bell: bool,
    record_enabled: bool,
    recording_session_id: Option<String>,
    lead_session_id: Option<String>,
    #[serde(default)]
    supervisor_boot_brief_digest: Option<[u8; 32]>,
    session_to_pane: HashMap<String, String>,
    operator_draft_hold: bool,
    #[serde(default)]
    wake_draft_hold: bool,
}

/// Shared metadata shape for daemon queues and app-owned jobs. Missing clocks
/// and identities stay explicit rather than being inferred from display names.
pub fn reexec_job_blocker(
    kind: &str,
    worker: &str,
    occurrence: &str,
    started: Option<Instant>,
    now: Instant,
) -> String {
    let elapsed = started
        .map(|at| format!("{}s", now.saturating_duration_since(at).as_secs()))
        .unwrap_or_else(|| "unknown".into());
    format!("kind={kind} worker={worker} occurrence={occurrence} elapsed={elapsed}")
}

impl FactoryApp {
    /// Returns the cleanup jobs marked failed past their deadline (cas-c7bf):
    /// they no longer block, and the reexec reports them as cleared.
    pub fn ensure_reexec_jobs_idle<'a>(
        &mut self,
        mut blockers: Vec<String>,
        crash_occurrences: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> anyhow::Result<Vec<String>> {
        self.apply_finished_worker_cleanups();
        let now = Instant::now();
        let cleared = self.expire_worker_cleanups_at(now);
        blockers.extend(self.pending_workers.iter().map(|worker| {
            reexec_job_blocker(
                "provisioning",
                &worker.name,
                "untracked",
                Some(worker.started_at),
                now,
            )
        }));
        let ordinary = self.worktree_cleanup_jobs.iter().map(|job| {
            ("worktree_cleanup", job.worker.as_str(), job.occurrence.as_str(), Some(job.started), !job.expired)
        });
        let crashes = crash_occurrences.into_iter().map(|(worker, occurrence)| {
            ("crash_cleanup", worker, occurrence, None, true)
        });
        let mut tracked = HashMap::new();
        for (kind, worker, occurrence, started, blocks) in ordinary.chain(crashes) {
            // A failed (expired) job still carries its reservation; it just
            // no longer blocks (cas-c7bf).
            *tracked.entry(worker).or_insert(0) += 1;
            if blocks {
                blockers.push(reexec_job_blocker(kind, worker, occurrence, started, now));
            }
        }
        // A reservation no job carries has nothing left to finish and cannot
        // be waited out. The handoff rebuilds reservations empty, so abandon
        // it instead of refusing reexec for the rest of the session (GH #2356).
        let untracked: Vec<(String, usize)> = self
            .crash_cleanups_pending
            .iter()
            .filter_map(|(worker, count)| {
                let carried = tracked.get(worker.as_str()).copied().unwrap_or(0);
                Some((worker.clone(), count.checked_sub(carried).filter(|n| *n != 0)?))
            })
            .collect();
        for (worker, count) in untracked {
            tracing::warn!(%worker, count, "reexec abandons crash cleanup reservations that no job carries");
            for _ in 0..count {
                self.abandon_crash_cleanup(&worker);
            }
        }
        blockers.sort();
        anyhow::ensure!(
            blockers.is_empty(),
            "Reexec blocked by active jobs: {}. Retry after these jobs settle. A worktree cleanup unfinished after \
             {} minutes is marked failed and stops blocking; its next daemon start retries it.{}",
            blockers.join("; "),
            crate::factory::app::render_and_ops::epic_workers::WORKER_CLEANUP_DEADLINE.as_secs() / 60,
            if cleared.is_empty() { String::new() } else { format!(" Marked failed: {}.", cleared.join("; ")) },
        );
        Ok(cleared)
    }

    pub async fn prepare_handoff(&mut self) -> anyhow::Result<AppHandoff> {
        // Reexec already reported the jobs it cleared.
        self.ensure_reexec_jobs_idle(Vec::new(), [])?;
        Ok(AppHandoff {
            cas_dir: self.cas_dir.clone(),
            project_dir: self.project_dir.clone(),
            worker_host: self.worker_host,
            session: self
                .factory_session
                .clone()
                .ok_or_else(|| anyhow::anyhow!("No factory session"))?,
            mux: self.mux.prepare_handoff().await?,
            supervisor_name: self.supervisor_name.clone(),
            worker_names: self.worker_names.clone(),
            supervisor_cli: self.supervisor_cli,
            worker_cli: self.worker_cli,
            worktree_config: self.worktree_manager.as_ref().map(|m| m.handoff_config()),
            worktree_repo: self
                .worktree_manager
                .as_ref()
                .map(|m| m.repo_root().to_path_buf()),
            tabbed: self.tabbed_workers,
            auto_prompt: self.auto_prompt.clone(),
            notify_enabled: self.notifier.is_enabled(),
            notify_backend: match self.notifier.configuration().backend {
                super::super::notification::NotifyBackend::Native => "native",
                super::super::notification::NotifyBackend::Bell => "bell",
                super::super::notification::NotifyBackend::ITerm2 => "iterm2",
            }
            .into(),
            notify_also_bell: self.notifier.configuration().also_bell,
            record_enabled: self.record_enabled,
            recording_session_id: self.recording_session_id.clone(),
            lead_session_id: self.lead_session_id.clone(),
            supervisor_boot_brief_digest: self.supervisor_boot_brief_digest,
            session_to_pane: self.session_to_pane.clone(),
            operator_draft_hold: self.operator_draft_hold,
            wake_draft_hold: self.wake_draft_hold,
        })
    }

    pub fn from_handoff(state: &AppHandoff) -> anyhow::Result<Self> {
        let mux = cas_mux::Mux::from_handoff(&state.mux)?;
        let manager = match (&state.worktree_config, &state.worktree_repo) {
            (Some(config), Some(repo)) => Some(WorktreeManager::new(repo, config.clone())?),
            _ => None,
        };
        let data = DirectorData::load_for_project(
            &state.cas_dir,
            None,
            false,
            crate::cloud::resolve_canonical_id(&state.cas_dir).as_deref(),
        )?;
        let mut app = Self::from_init_result(
            state.cas_dir.clone(),
            mux,
            manager,
            data,
            state.supervisor_name.clone(),
            state.worker_names.clone(),
            super::super::notification::NotifyConfig {
                enabled: state.notify_enabled,
                backend: match state.notify_backend.as_str() {
                    "bell" => super::super::notification::NotifyBackend::Bell,
                    "iterm2" => super::super::notification::NotifyBackend::ITerm2,
                    _ => super::super::notification::NotifyBackend::Native,
                },
                also_bell: state.notify_also_bell,
            },
            state.tabbed,
            state.auto_prompt.clone(),
            state.supervisor_cli,
            state.worker_cli,
            state.mux.cols,
            state.mux.rows,
            state.record_enabled,
            state.recording_session_id.clone(),
            state.lead_session_id.clone(),
            state.project_dir.clone(),
            state.worker_host,
        )?;
        app.set_factory_session(state.session.clone());
        app.supervisor_boot_brief_digest = state.supervisor_boot_brief_digest;
        app.session_to_pane = state.session_to_pane.clone();
        app.operator_draft_hold = state.operator_draft_hold;
        app.wake_draft_hold = state.wake_draft_hold;
        Ok(app)
    }
}
