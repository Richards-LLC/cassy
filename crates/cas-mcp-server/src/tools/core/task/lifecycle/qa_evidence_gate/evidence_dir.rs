//! Where a task keeps its evidence.

use std::path::{Path, PathBuf};

use cas_types::Task;

pub const FLOW_FILE_NAME: &str = "FLOW.md";

pub fn task_qa_artifacts_dir(cas_root: &Path, base: &Path, task: &Task) -> PathBuf {
    let [scoped, legacy] = crate::config::factory_task_artifact_dirs(cas_root, base, &task.id);
    let cited = crate::qa_evidence::cited_bundle_path(&task.notes);
    // Project evidence wins even over a historical citation. A flat task id
    // alone cannot identify its project; legacy evidence requires an explicit
    // task citation rather than an implicit same-id lookup.
    let legacy_cited = cited.as_deref().is_some_and(|path| {
        let path = crate::qa_evidence::expand_home(path);
        path.starts_with(&legacy) && std::fs::symlink_metadata(path).is_ok()
    });
    let scoped_evidence = scoped.join("LEDGER.md").exists()
        || scoped.join(FLOW_FILE_NAME).exists()
        || scoped.join("qa").exists()
        || scoped.join("terminal-qa").exists();
    if !scoped_evidence && legacy_cited
        && crate::config::canonical_factory_task_artifact_dir(base, &legacy).is_some()
    {
        legacy
    } else {
        scoped
    }
}

/// The task's resolved evidence directory, as the close gate reads it.
pub fn task_evidence_dir(cas_root: &Path, task: &Task) -> Result<PathBuf, String> {
    let config = crate::config::Config::load(cas_root).map_err(|e| e.to_string())?;
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    Ok(task_qa_artifacts_dir(cas_root, &paths.base, task))
}
