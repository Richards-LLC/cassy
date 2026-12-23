//! What the merge line's two passes tell each other: staging names the proven
//! candidates, closeouts name the ones whose landing they have tried.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::supervisor_notices::{self, Recipient};

/// A landing candidate whose CI run passed and that is not on its target yet.
#[derive(Debug, Clone)]
pub struct ProvenCandidate {
    pub head: String,
    pub repo: PathBuf,
    pub target: String,
    pub tasks: Vec<String>,
}

/// A proven candidate lands before any other merge work starts. That lasts
/// for one try at each of its deliveries: a landing that is refused or keeps
/// failing gives the line back.
#[derive(Default)]
pub struct LandingLine(Mutex<Line>);

#[derive(Default)]
struct Line {
    proven: Vec<ProvenCandidate>,
    /// Heads whose landing was tried, with how often. Newest last.
    tried: Vec<(String, u32)>,
}

const MAX_TRIED: usize = 32;
/// The supervisor hears of a proven candidate that failed to land this often.
const REPORTED_TRY: u32 = 2;

impl LandingLine {
    fn line(&self) -> MutexGuard<'_, Line> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_proven(&self, proven: Vec<ProvenCandidate>) {
        self.line().proven = proven;
    }

    pub fn proven(&self) -> Vec<ProvenCandidate> {
        self.line().proven.clone()
    }

    pub fn tried_heads(&self) -> Vec<String> {
        self.line().tried.iter().map(|(head, _)| head.clone()).collect()
    }

    /// A candidate was proven that is neither in `known` nor tried.
    pub fn has_newer(&self, known: &[ProvenCandidate]) -> bool {
        let line = self.line();
        line.proven.iter().any(|candidate| !known.iter().any(|own| own.head == candidate.head)
            && !line.tried.iter().any(|(head, _)| *head == candidate.head))
    }

    /// Each delivery of `proven` had its turn. A candidate that still is not
    /// on its target stops holding other work, and the log says why; when it
    /// fails again the supervisor is told once.
    pub fn tried(&self, root: &Path, session: &str, proven: &[ProvenCandidate], outcomes: &[(String, String)]) {
        for candidate in proven {
            let tries = {
                let mut line = self.line();
                let tries = line.tried.iter().find(|(head, _)| *head == candidate.head).map_or(1, |(_, tries)| tries + 1);
                line.tried.retain(|(head, _)| *head != candidate.head);
                line.tried.push((candidate.head.clone(), tries));
                let excess = line.tried.len().saturating_sub(MAX_TRIED);
                line.tried.drain(..excess);
                tries
            };
            if crate::worktree::GitOperations::new(candidate.repo.clone())
                .is_ancestor(&candidate.head, &format!("refs/remotes/origin/{}", candidate.target))
            {
                continue;
            }
            let why = candidate.tasks.iter().map(|task| {
                let outcome = outcomes.iter().find(|(own, _)| own == task)
                    .map_or("no automatic merge is armed for it", |(_, outcome)| outcome);
                format!("{task}: {outcome}")
            }).collect::<Vec<_>>().join("; ");
            tracing::warn!(head = %candidate.head, target = %candidate.target, tries, %why,
                "proven landing candidate did not land; other merge work resumes");
            if tries == REPORTED_TRY
                && let Err(error) = report(root, session, candidate, &why)
            {
                tracing::warn!(%error, "unlanded candidate notice deferred");
            }
        }
    }
}

/// The landing of a proven candidate that is still in flight keeps failing.
fn report(root: &Path, session: &str, candidate: &ProvenCandidate, why: &str) -> Result<(), crate::error::CasError> {
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    report_unlanded(
        root, &supervisor_notices::resolve(&agents, None, Some(session)), &candidate.head, &candidate.target,
        &format!("{why}. It was tried {REPORTED_TRY} times and other merge work continues. \
                  Retry worktree_merge for the deliveries that are held."),
    )
}

/// One notice per head, whether the queue gave the candidate up or its
/// landing keeps failing.
pub fn report_unlanded(
    root: &Path, recipient: &Recipient, head: &str, target: &str, why: &str,
) -> Result<(), crate::error::CasError> {
    supervisor_notices::enqueue_once(
        root, recipient, "landing_proven_unlanded",
        &format!("Landing candidate {head:.12} passed CI but did not land on {target}: {why}"), head, None,
    )
}
