//! The merge line's two passes, each on its own blocking task: staging builds
//! the next landing candidate, closeouts land proven deliveries and close
//! landed ones. A closeout that takes minutes holds back neither the next
//! candidate nor the GitHub poll.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

use crate::factory_delivery_wake as delivery_wake;
use cas_workflow::landing_line::LandingLine;

const STAGING_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct MergeLine {
    staging: Option<JoinHandle<()>>,
    staged_at: Option<Instant>,
    /// The candidates the last staging pass found proven.
    landing: Arc<LandingLine>,
    closeouts: Option<JoinHandle<()>>,
    closed_out_at: Option<Instant>,
    /// The proven heads the last closeout pass started with.
    offered: Vec<String>,
}

impl MergeLine {
    /// Start each pass that is due. A newly proven candidate lands at once;
    /// closeouts otherwise run every `closeout_interval`.
    pub async fn tick(&mut self, root: &Path, session: &str, closeout_interval: Duration) {
        if let Some(pass) = self.staging.take_if(|pass| pass.is_finished())
            && let Err(error) = pass.await
        {
            tracing::warn!(%error, "landing candidate pass failed");
        }
        if let Some(pass) = self.closeouts.take_if(|pass| pass.is_finished())
            && let Err(error) = pass.await
        {
            tracing::warn!(%error, "delivery closeout pass failed");
        }
        let due = |last: Option<Instant>, interval| last.is_none_or(|at| at.elapsed() >= interval);
        if self.staging.is_none() && due(self.staged_at, STAGING_INTERVAL) {
            self.staged_at = Some(Instant::now());
            let (root, session, landing) = (root.to_path_buf(), session.to_string(), self.landing.clone());
            self.staging = Some(tokio::task::spawn_blocking(move || {
                match delivery_wake::stage_landing_candidates(&root, &session, &landing.tried_heads()) {
                    Ok(proven) => landing.set_proven(proven),
                    Err(error) => tracing::warn!(%error, "landing candidate pass deferred"),
                }
            }));
        }
        let proven = self.landing.proven();
        let newly_proven = proven.iter().any(|candidate| !self.offered.contains(&candidate.head));
        if self.closeouts.is_none() && (newly_proven || due(self.closed_out_at, closeout_interval)) {
            self.closed_out_at = Some(Instant::now());
            self.offered = proven.iter().map(|candidate| candidate.head.clone()).collect();
            let (root, session, landing) = (root.to_path_buf(), session.to_string(), self.landing.clone());
            let runtime = tokio::runtime::Handle::current();
            self.closeouts = Some(tokio::task::spawn_blocking(move || {
                if let Err(error) = runtime.block_on(
                    crate::factory_ci_retry::retry_pending_after(&root, &session, &landing, &proven),
                ) {
                    tracing::warn!(%error, "CI merge retry scan failed");
                }
                // A candidate proven meanwhile lands first, in the next pass.
                if landing.has_newer(&proven) {
                    return;
                }
                if let Err(error) = runtime.block_on(delivery_wake::reconcile_contained(&root, &session)) {
                    tracing::warn!(%error, "contained delivery reconcile deferred");
                }
                if landing.has_newer(&proven) {
                    return;
                }
                // After the closeouts, so a landed delivery's branch can be reused.
                if let Err(error) = delivery_wake::follow_parked_pushes(&root, &session) {
                    tracing::warn!(%error, "parked push follow deferred");
                }
            }));
        }
    }
}
