//! `delivery_identity` through the `cas` application: a branch target is
//! read at the application's freshest ref.

use crate::bounded_process::Command;
use crate::delivery_identity::*;

/// The epic's incident: walked UI deliveries were voided when a merge that
/// touched no rendered file moved the target.
#[test]
fn identity_survives_a_target_move_that_leaves_the_surface_alone() {
    let repo = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(repo.path()).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
    };
    let commit = |branch: &str, path: &str| {
        run(&["checkout", "-q", branch]);
        let file = repo.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, path).unwrap();
        run(&["add", "-A"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", path]);
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "seed"]);
    run(&["branch", "lane"]);
    commit("lane", "hub-web/src/card.ts");
    let qa = crate::config::QaConfig {
        user_facing_paths: vec!["hub-web/**".into(), "!hub-web/dist/**".into()],
        ..Default::default()
    };
    let measure = || {
        let identity = DeliveryIdentity::measure(repo.path(), "lane", "main", None).unwrap();
        (identity.paths.clone(), identity.surface_fingerprint(&qa).unwrap())
    };
    let walked = measure();
    assert_eq!(walked.0, ["hub-web/src/card.ts"]);

    commit("main", "cas-cli/src/hooks/guard.rs");
    commit("main", "hub-web/dist/app.js");
    assert_eq!(measure(), walked);

    commit("main", "hub-web/src/other.ts");
    let moved = measure();
    assert_eq!(moved.0, walked.0);
    assert_ne!(moved.1, walked.1);
}
