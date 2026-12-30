use super::*;
use std::process::Command;

const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

/// The populated Guide registry's Cassy entry, an entry that predates Cassy IDs, and keys the model does not know.
const REGISTRY: &str = r#"# Project registry for the Hitchhiker's Guide to Petra Stella.
# "verified: false" means the config exists, not that the target is live.
schema_version: 1
vault_convention:
  dev_template: "ps-{slug}-dev"
  prod_template: "ps-{slug}-prod"
  shared_dev: "ps-shared-dev"
  service_account_template: "sa-ps-{slug}-dev"
projects:
  - slug: cassy
    x_runbook_owner: "kept"
    name: "Cassy"
    repo: "Richards-LLC/cassy"
    classification: assigned
    classification_reason: "Core assigned project from Dec 28 brief"
    scope: internal
    cassy_project_id: "github.com/richards-llc/cassy"
    primary_owner: "TBD"
    backup_owner: "TBD"
    slack_channel: "cas-internal"
    vaults:
      dev: "ps-cassy-dev"
      prod: "ps-cassy-prod"
    service_account: "sa-ps-cassy-dev"
    env_files:
      - ".env.op"
    docs:
      - title: "Cassy README"
        url: "https://github.com/Richards-LLC/cassy/blob/main/README.md"
        link_status: "verified"
        x_checked_by: "kept"
    rehearsal_status: "unverified"
    strings:
      - key: repo_url
        label: "Repository"
        value: "https://github.com/Richards-LLC/cassy"
        kind: repo
    ci_deploy:
      x_pipeline_owner: "kept"
      ci_provider: "GitHub Actions"
      workflows:
        - ".github/workflows/ci.yml"
      targets:
        - platform: other
          environment: "unknown"
          method: "GitHub Releases"
          notes: "Detected from .github/workflows/release.yml; Linux and macOS archives"
          verified: false
          x_region: "kept"
    detected:
      x_scanned_by: "kept"
      files: {}
  - slug: roambench
    name: "RoamBench"
    repo: "Richards-LLC/roambench"
    classification: legacy
    classification_reason: "Retired"
    primary_owner: "TBD"
    backup_owner: "TBD"
    slack_channel: null
    vaults:
      dev: "ps-roambench-dev"
      prod: "ps-roambench-prod"
    service_account: "sa-ps-roambench-dev"
    env_files:
      - ".env.op"
    docs: []
    rehearsal_status: "unverified"
x_generated_by: "hand"
"#;

/// A registered Cassy project with a pinned key and a GitHub origin.
fn project(key: &str, repo: &str) -> tempfile::TempDir {
    root(&format!("[project]\ncanonical_id = \"{key}\"\n"), &format!("git@github.com:{repo}.git"))
}

fn root(config: &str, origin: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".cas")).unwrap();
    std::fs::write(root.join(".cas/config.toml"), config).unwrap();
    for args in [&["init", "-q"][..], &["remote", "add", "origin", origin]] {
        assert!(Command::new("git").arg("-C").arg(root).args(args).status().unwrap().success());
    }
    dir
}

fn checkout() -> (tempfile::TempDir, Guide) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(FILE), REGISTRY).unwrap();
    let guide = Guide::at(dir.path()).unwrap();
    (dir, guide)
}

fn text(guide: &Guide) -> String {
    std::fs::read_to_string(guide.dir().join(FILE)).unwrap()
}

fn every_field(project: &mut Project) {
    project.scope = Some(ProjectScope::Internal);
    project.primary_owner = "Avery".into();
    project.backup_owner = "Blake".into();
    project.slack_channel = Some("cas-internal".into());
    project.rehearsal_status = RehearsalStatus::Verified;
    project.docs.push(DocLink {
        title: "Release runbook".into(),
        url: "https://github.com/Richards-LLC/cassy/blob/main/docs/RELEASE_SLACK_RUBRIC.md".into(),
        link_status: LinkStatus::Unverified,
    });
    project.strings.push(ProjectString {
        key: "ios_bundle_id".into(),
        label: "iOS bundle ID".into(),
        value: "com.petrastella.cassy".into(),
        kind: StringKind::Identifier,
    });
    project.strings.push(ProjectString {
        key: "staging_url".into(),
        label: "Staging".into(),
        value: "https://staging.example.com".into(),
        kind: StringKind::Url,
    });
    let target = |platform, environment: &str, method: &str| DeployTarget {
        platform,
        environment: environment.into(),
        method: method.into(),
        url: Some("https://example.com/releases".into()),
        notes: None,
        verified: true,
    };
    project.docs[0].link_status = LinkStatus::Broken;
    let ci = project.ci_deploy.as_mut().unwrap();
    ci.workflows.push(".github/workflows/release.yml".into());
    ci.targets[0].verified = true;
    ci.targets.extend([
        target(DeployPlatform::Web, "production", "Vercel"),
        target(DeployPlatform::MobileIos, "testflight", "EAS Submit"),
        target(DeployPlatform::MobileAndroid, "internal", "Play Console"),
    ]);
    ci.rollback = Some("Promote the previous release, then revert the merge.".into());
    ci.last_audited = Some("2026-12-28".into());
    project.procedures.push(Procedure {
        title: "Cut a release".into(),
        summary: "Tag, wait for publish, announce.".into(),
        doc_url: Some("https://github.com/Richards-LLC/cassy/blob/main/README.md".into()),
        steps: vec!["Run the release script".into(), "Post the notes".into()],
        verified: false,
    });
}

#[test]
fn a_registered_project_keeps_its_guide_id_and_every_field_across_a_save() {
    let (_dir, guide) = checkout();
    let host = tempfile::tempdir().unwrap();
    assert_eq!(Guide::remember_in(host.path(), guide.dir()), Guide::resolve(None, host.path()));
    let before = text(&guide);

    let cassy = project("cas-src", "Richards-LLC/cassy");
    let read = guide.preview(cassy.path()).unwrap();
    assert_eq!((read.state, read.project.cassy_project_id.as_deref()), (State::Linked, Some("github.com/richards-llc/cassy")));
    let mut edit = read.project.clone();
    edit.docs[0] = DocLink { title: "Elsewhere".into(), url: "https://example.com/elsewhere".into(), link_status: LinkStatus::Unverified };
    assert!(matches!(guide.save(cassy.path(), read.revision.as_deref(), &edit), Err(GuideError::Conflict { .. })));
    assert_eq!(text(&guide), before);

    let mut edit = read.project.clone();
    every_field(&mut edit);
    guide.save(cassy.path(), read.revision.as_deref(), &edit).unwrap();
    assert_eq!(guide.preview(cassy.path()).unwrap().project, edit);

    let after = text(&guide);
    let (entry, next) = (before.find("  - slug: cassy\n").unwrap(), before.find("  - slug: roambench\n").unwrap());
    assert_eq!(after[..entry], before[..entry]);
    assert!(after.ends_with(&before[next..]));
    for unknown in ["x_runbook_owner", "x_checked_by", "x_pipeline_owner", "x_region", "x_scanned_by"] {
        assert!(after.contains(&format!("{unknown}: kept\n")), "{unknown} was dropped");
    }

    let roambench = project("roambench-key", "richards-llc/RoamBench");
    let read = guide.preview(roambench.path()).unwrap();
    assert_eq!(read.state, State::Unlinked);
    guide.save(roambench.path(), read.revision.as_deref(), &read.project).unwrap();
    assert_eq!(guide.show("roambench-key").unwrap().project.slug, "roambench");

    let fresh = project("fresh-key", "Acme/Fresh_App");
    let read = guide.preview(fresh.path()).unwrap();
    assert_eq!((read.state, &read.revision), (State::New, &None));
    guide.save(fresh.path(), None, &read.project).unwrap();
    assert_eq!(guide.show("fresh-key").unwrap().project.slug, "fresh-app");
    assert_eq!(guide.list(Some(ProjectScope::Internal)).unwrap().len(), 1);
}

#[test]
fn an_edit_read_before_someone_elses_change_is_refused() {
    let (_dir, guide) = checkout();
    let cassy = project("cas-src", "Richards-LLC/cassy");
    let read = guide.preview(cassy.path()).unwrap();

    let theirs = text(&guide).replacen("slack_channel: \"cas-internal\"", "slack_channel: \"cas-oncall\"", 1);
    std::fs::write(guide.dir().join(FILE), &theirs).unwrap();

    let mut edit = read.project.clone();
    edit.primary_owner = "Avery".into();
    assert_eq!(guide.save(cassy.path(), read.revision.as_deref(), &edit), Err(GuideError::Stale));
    assert_eq!(text(&guide), theirs);
}

#[test]
fn a_pasted_credential_is_refused_without_being_repeated_or_written() {
    let (_dir, guide) = checkout();
    let cassy = project("cas-src", "Richards-LLC/cassy");
    let read = guide.preview(cassy.path()).unwrap();
    let before = text(&guide);

    let mut pasted = serde_json::json!(read.project);
    pasted["strings"][0]["value"] = format!("https://api.example.com/hook?t={TOKEN}").into();
    let refused = guide.save(cassy.path(), read.revision.as_deref(), &parse_project(&pasted.to_string()).unwrap()).unwrap_err();
    assert_eq!(refused, GuideError::Secret { field: "strings[0].value".into() });
    pasted["scope"] = TOKEN.into();
    pasted["deploy_key"] = TOKEN.into();
    let misplaced = parse_project(&pasted.to_string()).unwrap_err();

    let origin = format!("https://deploy:{TOKEN}@github.com/Richards-LLC/cassy.git?token={TOKEN}#{TOKEN}");
    let by_origin = guide.preview(root("", &origin).path()).unwrap();
    assert_eq!((by_origin.state, by_origin.project.cassy_project_id.as_deref()), (State::Linked, Some("github.com/richards-llc/cassy")));
    let pinned = guide.preview(project(TOKEN, "Richards-LLC/cassy").path()).unwrap_err();
    assert!(matches!(pinned, GuideError::UntrustedRoot { .. }));

    for shown in [format!("{refused} {misplaced} {pinned}"), serde_json::json!([refused, misplaced, pinned, by_origin]).to_string()] {
        assert!(!shown.contains("ghp_"), "{shown}");
    }
    assert_eq!(text(&guide), before);
}

#[test]
fn hitchhiker_gets_only_its_own_projects_private_token() {
    use crate::guide::{Caller, RunRefusal, TokenError, TokenStore, hitchhiker};
    use std::os::unix::fs::{PermissionsExt, symlink};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let chmod = |path: &Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let bin = tempfile::tempdir().unwrap();
    let stub = bin.path().join("hitchhiker");
    let script = "#!/bin/sh\necho \"$*|$HITCHHIKER_HUB|$GIT_TERMINAL_PROMPT|$SSH_AUTH_SOCK|${OP_SERVICE_ACCOUNT_TOKEN-unset}|${OP_CONNECT_HOST-unset}|${OP_CONNECT_TOKEN-unset}\"\n";
    std::fs::write(&stub, script).unwrap();
    chmod(&stub, 0o755);
    env.set("HITCHHIKER_BIN", &stub);
    env.set("CAS_OP_TOKENS_DIR", env.home().join("op-tokens"));
    env.set("SSH_AUTH_SOCK", "agent.sock");
    for name in ["OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_HOST", "OP_CONNECT_TOKEN"] {
        env.set(name, "ambient");
    }

    let (_dir, guide) = checkout();
    let cassy = project("cas-src", "Richards-LLC/cassy");
    let caller = Caller { project_root: Some(cassy.path().into()), agent: true, worker: false };
    let store = TokenStore::configured().unwrap();
    let start = |project: Option<&str>, line: &str| {
        let args: Vec<OsString> = line.split(' ').map(Into::into).collect();
        hitchhiker(&guide, &store, &caller, project, &args)
    };
    let ran = |project, line| String::from_utf8(start(project, line).unwrap().output().unwrap().stdout).unwrap();
    let token_refusal = |line| start(None, line).unwrap_err().downcast::<TokenError>().unwrap();
    let run_refusal = |project| start(project, "sync pull").unwrap_err().downcast::<RunRefusal>().unwrap();
    let hub = guide.dir().display();

    for line in ["secrets seed", "--hub elsewhere project plan cassy", "setup cassy", "env plan", "env generate"] {
        assert_eq!(token_refusal(line), TokenError::Missing { account: "sa-ps-cassy-dev".into() }, "{line}");
    }
    assert_eq!(ran(None, "sync pull"), format!("--non-interactive sync pull|{hub}|0|agent.sock|unset|unset|unset\n"));

    let path = store.set("sa-ps-cassy-dev", "cassy-token\r\n".as_bytes()).unwrap();
    store.set("sa-ps-roambench-dev", "roambench-token".as_bytes()).unwrap();
    let bits = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!((bits(&path), bits(path.parent().unwrap())), (0o600, 0o700));
    for bad in ["", "\n", "two\nlines"] {
        assert_eq!(store.set("sa-ps-cassy-dev", bad.as_bytes()), Err(TokenError::InvalidToken));
    }
    assert_eq!(store.set("../escape", "x".as_bytes()), Err(TokenError::InvalidAccount));
    assert_eq!(ran(Some("cassy"), "secrets seed"), format!("--non-interactive secrets seed|{hub}|0|agent.sock|cassy-token|unset|unset\n"));
    assert_eq!(std::env::var("OP_SERVICE_ACCOUNT_TOKEN").unwrap(), "ambient");
    assert_eq!(run_refusal(Some("roambench")), RunRefusal::OtherProject);

    let namesake = project("elsewhere-key", "Someone/roambench");
    let stranger = Caller { project_root: Some(namesake.path().into()), ..Caller::default() };
    let refused = hitchhiker(&guide, &store, &stranger, None, &["list".into()]).unwrap_err();
    assert!(matches!(refused.downcast::<GuideError>().unwrap(), GuideError::Conflict { .. }));
    let linked = text(&guide).replace("  - slug: roambench\n", "  - slug: roambench\n    cassy_project_id: \"elsewhere\"\n");
    std::fs::write(guide.dir().join(FILE), linked).unwrap();
    let unlinked = project("another-key", "Someone/elsewhere");
    let newcomer = Caller { project_root: Some(unlinked.path().into()), ..Caller::default() };
    assert!(hitchhiker(&guide, &store, &newcomer, None, &["list".into()]).is_ok());

    chmod(&path, 0o000);
    assert!(matches!(token_refusal("sync pull"), TokenError::Unsafe { .. }));
    chmod(&path, 0o644);
    assert!(matches!(token_refusal("sync pull"), TokenError::Unsafe { .. }));
    let real = path.with_extension("real");
    std::fs::rename(&path, &real).unwrap();
    chmod(&real, 0o600);
    symlink(&real, &path).unwrap();
    assert!(matches!(token_refusal("sync pull"), TokenError::Unsafe { .. }));
    assert!(store.clear("sa-ps-cassy-dev").unwrap() && real.exists());

    let link = env.home().join("linked-tokens");
    symlink(path.parent().unwrap(), &link).unwrap();
    env.set("CAS_OP_TOKENS_DIR", &link);
    let linked = TokenStore::configured().unwrap();
    let account = "sa-ps-roambench-dev";
    let refusals = [linked.set(account, "x".as_bytes()).err(), linked.load(account).err(), linked.clear(account).err()];
    assert!(refusals.iter().all(|refusal| matches!(refusal, Some(TokenError::Unsafe { .. }))), "{refusals:?}");
    env.set("CAS_OP_TOKENS_DIR", cassy.path().join("op-tokens"));
    assert!(matches!(TokenStore::configured(), Err(TokenError::NoFolder(_))));
    let locked = env.home().join("locked");
    std::fs::create_dir(&locked).unwrap();
    env.set("CAS_OP_TOKENS_DIR", locked.join("op-tokens"));
    chmod(&locked, 0o000);
    let unreadable = TokenStore::configured();
    chmod(&locked, 0o700);
    assert!(matches!(unreadable, Err(TokenError::NoFolder(_))));

    chmod(&stub, 0o775);
    assert_eq!(run_refusal(None), RunRefusal::UnsafeProgram);
}
