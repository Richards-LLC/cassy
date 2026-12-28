//! Guide access by project ID, for callers that must not supply a path.

use std::path::PathBuf;

use super::{Entry, Guide, GuideError};
use crate::store::registered_projects::{KeyRefusal, keyed_projects, resolve_project};

/// The checkout registered on this machine under `id`, a registered key or an exact origin.
pub fn registered_root(id: &str) -> Result<PathBuf, GuideError> {
    let projects = keyed_projects()
        .map_err(|_| GuideError::Io { reason: "could not be matched because the registered project list is unreadable" })?;
    match resolve_project(&projects, id) {
        Ok(project) => Ok(project.root.clone()),
        Err(KeyRefusal::Unknown) => Err(GuideError::UnknownProject),
        Err(KeyRefusal::Conflict) => {
            Err(GuideError::Conflict { reason: "more than one project on this machine matches this ID" })
        }
    }
}

impl Guide {
    /// The saved entry for a slug, stored ID or registered key. A project registered on this
    /// machine is read through its checkout, which adds its scan and drift.
    pub fn read(&self, id: &str) -> Result<Entry, GuideError> {
        let saved = match self.show(id) {
            Err(GuideError::UnknownProject) => None,
            saved => Some(saved?),
        };
        let key = saved.as_ref().map_or(Some(id), |entry| entry.project.cassy_project_id.as_deref());
        let root = key.map_or(Err(GuideError::UnknownProject), registered_root);
        match (root, saved) {
            (Err(GuideError::UnknownProject), Some(saved)) => Ok(saved),
            (root, _) => {
                let entry = self.preview(&root?)?;
                if entry.revision.is_some() { Ok(entry) } else { Err(GuideError::UnknownProject) }
            }
        }
    }
}
