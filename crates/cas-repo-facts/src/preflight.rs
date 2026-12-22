//! What factory preflight asks of the checkout it runs in.

use std::path::Path;

use crate::bounded_process::BoundedCommandError;

mod repository_probe;

#[derive(Debug, Clone)]
pub struct RepositoryFacts {
    pub selector: String,
    pub target_branch: String,
}

#[derive(Debug, Clone, Copy)]
pub enum RepositoryFailure {
    Missing(&'static str),
    Wrong,
    Ambiguous,
    StaleBinding,
    TimedOut,
    CandidateLimit,
}

/// One probe shares the collection deadline across provenance and checkout resolution.
pub trait RepositoryProbe {
    fn git_output(&self, root: &Path, args: &[&str]) -> Result<String, BoundedCommandError>;
    fn collect_repository_facts(
        &self,
        project_root: &Path,
        cas_root: &Path,
    ) -> Result<RepositoryFacts, RepositoryFailure>;
}
