//! `task_ownership` through the `cas` application: this unit-test binary has
//! no `--internal-task-ownership-probe` flag, so an isolated ownership read
//! re-executes this ignored entry point instead.

use crate::task_ownership::run_internal_ownership_probe;
use std::path::Path;

#[test]
#[ignore = "exec entry point for isolated ownership inspection"]
fn ownership_probe_child() {
    let phase = std::env::var("CAS_OWNERSHIP_PROBE_PHASE").unwrap();
    let db = std::env::var_os("CAS_OWNERSHIP_PROBE_DB").unwrap();
    let output = std::env::var_os("CAS_OWNERSHIP_PROBE_OUTPUT").unwrap();
    run_internal_ownership_probe(&phase, Path::new(&db), Path::new(&output)).unwrap();
}
