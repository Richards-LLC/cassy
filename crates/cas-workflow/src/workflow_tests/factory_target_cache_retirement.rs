//! `factory_target_cache_retirement` tests that need nothing from the `cas` application.
#![cfg(unix)]

use fs2::FileExt;
use std::io;

use crate::factory_target_cache::*;
use std::fs;
use crate::test_fixtures::factory_target_cache_retirement::*;

#[test]
fn reused_checkout_path_replaces_slot_whose_target_was_deleted_cas_a0a4() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, root, worker, _) = fixture();
    let root = root.canonicalize().unwrap();
    let worker = worker.canonicalize().unwrap();
    owner::assign_slot(&root, &worker, Some("cas-old")).unwrap();
    let deleted = crate::factory_scratch::worker_target_dir(&worker);
    fs::remove_dir_all(&deleted).unwrap();
    let path = worker.to_str().unwrap();
    git(root.parent().unwrap(), &["worktree", "remove", "--force", path]);
    git(root.parent().unwrap(), &["worktree", "add", "-q", path, "factory/retired"]);

    let lock_path = root.join("worker-target-owners")
        .join(format!("{}.lock", owner::slot_key(&deleted).unwrap()));
    let lease = fs::File::open(&lock_path).unwrap();
    lease.lock_exclusive().unwrap();
    let held = owner::assign_slot(&root, &worker, Some("cas-new")).unwrap_err();
    assert_eq!(held.kind(), io::ErrorKind::WouldBlock, "{held}");
    assert_eq!(crate::factory_scratch::worker_target_dir(&worker), deleted, "a held lease keeps the assignment");

    let aside = lock_path.with_extension("aside");
    fs::rename(&lock_path, &aside).unwrap();
    fs::write(&lock_path, b"").unwrap();
    owner::assign_slot(&root, &worker, Some("cas-new")).unwrap_err();
    assert_eq!(crate::factory_scratch::worker_target_dir(&worker), deleted, "a replaced lease keeps the assignment");
    fs::rename(&aside, &lock_path).unwrap();
    drop(lease);

    owner::assign_slot(&root, &worker, Some("cas-new")).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&worker);
    assert_ne!(target, deleted);
    assert!(target.join(owner::MARKER).is_file());
}
