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
    rehearsal_status: "unverified"
    strings:
      - key: repo_url
        label: "Repository"
        value: "https://github.com/Richards-LLC/cassy"
        kind: repo
    ci_deploy:
      ci_provider: "GitHub Actions"
      workflows:
        - ".github/workflows/ci.yml"
      targets:
        - platform: other
          environment: "unknown"
          method: "GitHub Releases"
          notes: "Detected from .github/workflows/release.yml; Linux and macOS archives"
          verified: false
  - slug: roambench
    name: "RoamBench"
    repo: "Richards-LLC/roambench"
    classification: candidate
    classification_reason: "Candidate obligation from Dec 28 brief"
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

/// A registered Cassy project: a pinned key and a GitHub origin.
fn project(key: &str, repo: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".cas")).unwrap();
    std::fs::write(root.join(".cas/config.toml"), format!("[project]\ncanonical_id = \"{key}\"\n")).unwrap();
    let origin = format!("git@github.com:{repo}.git");
    for args in [&["init", "-q"][..], &["remote", "add", "origin", &origin]] {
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
    project.ci_deploy = Some(CiDeploy {
        ci_provider: Some("GitHub Actions".into()),
        workflows: vec![".github/workflows/release.yml".into()],
        targets: vec![
            target(DeployPlatform::Web, "production", "Vercel"),
            target(DeployPlatform::MobileIos, "testflight", "EAS Submit"),
            target(DeployPlatform::MobileAndroid, "internal", "Play Console"),
        ],
        rollback: Some("Promote the previous release, then revert the merge.".into()),
        last_audited: Some("2026-12-28".into()),
    });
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

    // The registered key is a pin; the Guide stores the same checkout's origin.
    let cassy = project("cas-src", "Richards-LLC/cassy");
    let read = guide.preview(cassy.path()).unwrap();
    assert_eq!((read.state, read.project.cassy_project_id.as_deref()), (State::Linked, Some("github.com/richards-llc/cassy")));
    let mut edit = read.project.clone();
    every_field(&mut edit);
    guide.save(cassy.path(), read.revision.as_deref(), &edit).unwrap();
    assert_eq!(guide.preview(cassy.path()).unwrap().project, edit);

    let after = text(&guide);
    let (entry, next) = (before.find("  - slug: cassy\n").unwrap(), before.find("  - slug: roambench\n").unwrap());
    assert_eq!(after[..entry], before[..entry]);
    assert!(after.ends_with(&before[next..]));
    assert!(after.contains("    x_runbook_owner: kept\n"));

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

    let patch = format!(r#"{{"strings":[{{"key":"deploy","label":"Deploy hook","value":"https://api.example.com/hook?t={TOKEN}","kind":"url"}}]}}"#);
    let refused = guide.save(cassy.path(), read.revision.as_deref(), &read.project.patched(&patch).unwrap()).unwrap_err();
    assert_eq!(refused, GuideError::Secret { field: "strings[0].value".into() });

    let misplaced = read.project.patched(&format!(r#"{{"scope":"{TOKEN}","deploy_key":"{TOKEN}"}}"#)).unwrap_err();
    for error in [&refused, &misplaced] {
        let shown = format!("{error} {}", serde_json::json!(error));
        assert!(!shown.contains(TOKEN) && !shown.contains("ghp_"), "{shown}");
    }
    assert_eq!(text(&guide), before);
}
