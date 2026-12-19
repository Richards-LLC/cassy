use super::*;
use serde_json::json;

/// A raw `.claude.json` shaped like the live one: unrelated top-level state,
/// other projects with their own fields, and an untrusted entry for the cwd.
fn raw_config(cwd: &str) -> String {
    format!(
        r#"{{
  "numStartups": 412,
  "oauthAccount": {{"emailAddress": "someone@example.test", "organizationUuid": "org-1"}},
  "mcpServers": {{"cas": {{"command": "cas", "args": ["serve"]}}}},
  "tipsHistory": {{"a": 3, "b": 1.5}},
  "projects": {{
    "/home/a/other": {{"hasTrustDialogAccepted": false, "allowedTools": ["Bash"], "lastCost": 0.25}},
    "{cwd}": {{"allowedTools": [], "history": ["x"], "hasTrustDialogAccepted": false}}
  }}
}}"#
    )
}

fn without_trust_flag(mut value: Value, key: &str) -> Value {
    value["projects"][key]
        .as_object_mut()
        .unwrap()
        .remove(CLAUDE_TRUST_FIELD);
    value
}

#[test]
fn cas_0f5b_raw_merge_sets_only_the_trust_flag_and_keeps_every_other_value() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("worktree");
    std::fs::create_dir(&cwd).unwrap();
    let cwd = std::fs::canonicalize(&cwd).unwrap();
    let key = cwd.to_string_lossy().to_string();
    let config = dir.path().join(".claude.json");
    std::fs::write(&config, raw_config(&key)).unwrap();
    let before: Value = serde_json::from_str(&raw_config(&key)).unwrap();

    let outcome = ensure_claude_project_trusted_in(&config, &cwd).unwrap();
    assert_eq!(outcome, ClaudeTrustOutcome::Added(vec![key.clone()]));

    let after: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(after["projects"][&key][CLAUDE_TRUST_FIELD], json!(true));
    // Every other key and value, including the cwd entry's own fields and the
    // other project's explicit false, is exactly as it was.
    assert_eq!(
        without_trust_flag(after.clone(), &key),
        without_trust_flag(before, &key)
    );
    assert_eq!(after["projects"]["/home/a/other"][CLAUDE_TRUST_FIELD], json!(false));

    // Idempotent: a second call writes nothing.
    let mtime = std::fs::metadata(&config).unwrap().modified().unwrap();
    assert_eq!(
        ensure_claude_project_trusted_in(&config, &cwd).unwrap(),
        ClaudeTrustOutcome::AlreadyPresent
    );
    assert_eq!(std::fs::metadata(&config).unwrap().modified().unwrap(), mtime);
}

#[test]
fn cas_0f5b_missing_config_and_missing_projects_are_created() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = std::fs::canonicalize(dir.path()).unwrap();
    let config = dir.path().join("cfg/.claude.json");
    ensure_claude_project_trusted_in(&config, &cwd).unwrap();
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert!(is_trusted(&after, &cwd.to_string_lossy()));

    let flat = dir.path().join("flat.json");
    std::fs::write(&flat, r#"{"numStartups": 1}"#).unwrap();
    ensure_claude_project_trusted_in(&flat, &cwd).unwrap();
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&flat).unwrap()).unwrap();
    assert_eq!(after["numStartups"], json!(1));
    assert!(is_trusted(&after, &cwd.to_string_lossy()));
}

#[test]
fn cas_0f5b_refuses_to_rewrite_a_config_it_cannot_parse() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = std::fs::canonicalize(dir.path()).unwrap();
    for body in ["{not json", "[1, 2]", r#"{"projects": []}"#, r#"{"projects": {"KEY": 3}}"#] {
        let config = dir.path().join(".claude.json");
        let body = body.replace("KEY", &cwd.to_string_lossy());
        std::fs::write(&config, &body).unwrap();
        assert!(
            ensure_claude_project_trusted_in(&config, &cwd).is_err(),
            "must refuse {body}"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), body, "left untouched");
    }
    assert_eq!(
        ensure_claude_project_trusted_in(&dir.path().join("x.json"), Path::new("relative/dir"))
            .unwrap(),
        ClaudeTrustOutcome::Skipped("agent cwd is not absolute; cannot key a Claude trust entry")
    );
}

/// A live session can leave `.claude.json` truncated mid-write. An existing
/// empty or whitespace-only file must refuse the launch and stay
/// byte-identical, never be replaced by `{"projects": …}`.
#[test]
fn cas_0f5b_refuses_an_existing_empty_config_and_leaves_it_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = std::fs::canonicalize(dir.path()).unwrap();
    let config = dir.path().join(".claude.json");
    for body in [&b""[..], b"   \n\t"] {
        std::fs::write(&config, body).unwrap();
        assert!(
            ensure_claude_project_trusted_in(&config, &cwd).is_err(),
            "must refuse an existing config of {body:?}"
        );
        assert_eq!(std::fs::read(&config).unwrap(), body, "left byte-identical");
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".claude.json.cas-") && name != ".claude.json.cas-lock")
        .collect();
    assert!(leftovers.is_empty(), "no temp file left behind: {leftovers:?}");
}

#[cfg(unix)]
#[test]
fn cas_0f5b_keeps_the_file_mode_and_a_managed_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let cwd = std::fs::canonicalize(dir.path()).unwrap();
    let real = dir.path().join("real.json");
    std::fs::write(&real, r#"{"numStartups": 2}"#).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join(".claude.json");
    symlink(&real, &link).unwrap();
    ensure_claude_project_trusted_in(&link, &cwd).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
    assert!(is_trusted(&after, &cwd.to_string_lossy()));
}

#[test]
fn cas_0f5b_config_path_prefers_the_agent_config_dir() {
    assert_eq!(
        claude_global_config_path(Some("/x/cfg")),
        Some(PathBuf::from("/x/cfg/.claude.json"))
    );
}

#[test]
fn cas_d896_linked_worktree_trusts_both_worktree_and_enclosing_repo_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let repo = root.join("repo");

    // 1. Absolute gitdir: without commondir (fallback via .git/worktrees/<name>).
    let abs_gitdir = repo.join(".git/worktrees/w-abs");
    let abs_wt = repo.join(".cas/worktrees/w-abs");
    std::fs::create_dir_all(&abs_gitdir).unwrap();
    std::fs::create_dir_all(&abs_wt).unwrap();
    std::fs::write(
        abs_wt.join(".git"),
        format!("gitdir: {}\n", abs_gitdir.display()),
    )
    .unwrap();

    let abs_config = root.join("abs.claude.json");
    let abs_wt_key = abs_wt.to_string_lossy().to_string();
    let repo_key = repo.to_string_lossy().to_string();
    let outcome = ensure_claude_project_trusted_in(&abs_config, &abs_wt).unwrap();
    assert_eq!(
        outcome,
        ClaudeTrustOutcome::Added(vec![abs_wt_key.clone(), repo_key.clone()])
    );
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&abs_config).unwrap()).unwrap();
    assert!(is_trusted(&saved, &abs_wt_key));
    assert!(is_trusted(&saved, &repo_key));
    assert_eq!(
        ensure_claude_project_trusted_in(&abs_config, &abs_wt).unwrap(),
        ClaudeTrustOutcome::AlreadyPresent
    );

    // 2. Relative gitdir: + commondir (and symlinked path exercises both raw + canonical keys).
    let rel_gitdir = repo.join(".git/worktrees/w-rel");
    let rel_wt = repo.join(".cas/worktrees/w-rel");
    std::fs::create_dir_all(&rel_gitdir).unwrap();
    std::fs::create_dir_all(&rel_wt).unwrap();
    std::fs::write(rel_gitdir.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        rel_wt.join(".git"),
        "gitdir: ../../../.git/worktrees/w-rel\n",
    )
    .unwrap();

    let rel_config = root.join("rel.claude.json");
    let rel_wt_key = rel_wt.to_string_lossy().to_string();
    let outcome = ensure_claude_project_trusted_in(&rel_config, &rel_wt).unwrap();
    assert_eq!(
        outcome,
        ClaudeTrustOutcome::Added(vec![rel_wt_key.clone(), repo_key.clone()])
    );
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&rel_config).unwrap()).unwrap();
    assert!(is_trusted(&saved, &rel_wt_key));
    assert!(is_trusted(&saved, &repo_key));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let linked_repo = root.join("repo-link");
        symlink(&repo, &linked_repo).unwrap();
        let linked_wt = linked_repo.join(".cas/worktrees/w-rel");
        let sym_config = root.join("sym.claude.json");
        let outcome = ensure_claude_project_trusted_in(&sym_config, &linked_wt).unwrap();
        assert_eq!(
            outcome,
            ClaudeTrustOutcome::Added(vec![
                linked_wt.to_string_lossy().to_string(),
                rel_wt_key,
                linked_repo.to_string_lossy().to_string(),
                repo_key,
            ])
        );
    }
}

#[test]
fn cas_d896_malformed_git_file_and_non_worktree_dirs_trust_only_workdir() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();

    // Real repo used as a target for submodule / broken-pointer negative controls.
    let parent_repo = root.join("parent-repo");
    std::fs::create_dir_all(parent_repo.join(".git/modules/sub")).unwrap();

    let malformed_cases: &[(&str, &[u8])] = &[
        ("empty", b""),
        ("garbage", b"not a gitdir pointer\n"),
        ("empty-target", b"gitdir:   \n"),
        ("multiline-control", b"gitdir: /tmp/a\n/tmp/b\n"),
        ("invalid-utf8", &[0xff, 0xfe, 0x00]),
        (
            "missing-target",
            b"gitdir: /nonexistent-cas-d896/.git/worktrees/w\n",
        ),
        ("submodule", b"gitdir: ../parent-repo/.git/modules/sub\n"),
    ];
    for (name, contents) in malformed_cases {
        let wt = root.join(format!("bad-{name}"));
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), contents).unwrap();
        let config = root.join(format!("bad-{name}.claude.json"));
        let wt_key = wt.to_string_lossy().to_string();
        assert_eq!(
            ensure_claude_project_trusted_in(&config, &wt).unwrap(),
            ClaudeTrustOutcome::Added(vec![wt_key.clone()]),
            "malformed case `{name}` must ignore `.git` and trust only workdir"
        );
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(saved["projects"].as_object().unwrap().len(), 1);
        assert!(is_trusted(&saved, &wt_key));
    }

    // Normal non-worktree git repo (.git is a directory) and plain directory (no .git).
    let plain_dir = root.join("plain-dir");
    std::fs::create_dir_all(&plain_dir).unwrap();
    for (label, workdir) in [("normal-repo", &parent_repo), ("plain-dir", &plain_dir)] {
        let config = root.join(format!("{label}.claude.json"));
        let key = workdir.to_string_lossy().to_string();
        assert_eq!(
            ensure_claude_project_trusted_in(&config, workdir).unwrap(),
            ClaudeTrustOutcome::Added(vec![key.clone()]),
            "`{label}` must trust only workdir"
        );
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(saved["projects"].as_object().unwrap().len(), 1);
        assert!(is_trusted(&saved, &key));
    }
}
