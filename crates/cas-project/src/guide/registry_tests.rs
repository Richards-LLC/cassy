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
    pasted["strings"][0]["value"] = "https://api.example.com/hook?api-key=s3cret".into();
    let by_name = guide.save(cassy.path(), read.revision.as_deref(), &parse_project(&pasted.to_string()).unwrap());
    assert_eq!(by_name, Err(refused.clone()));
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

#[cfg(unix)]
#[test]
fn onboarding_is_revision_checked_and_verifies_the_selected_hub_after_sync() {
    use crate::guide::{Caller, OnboardMode::{Apply, Preview}, OnboardStatus, TokenStore};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let person = Caller::default();
    let (_dir, guide) = checkout();
    let hub = guide.dir();
    let registry = hub.join(FILE);
    let initial = serde_yaml::from_str::<Json>(REGISTRY).unwrap();
    fs::write(&registry, initial.to_string()).unwrap();
    let cassy = project("cas-src", "Richards-LLC/cassy");
    let fresh = project("fresh-key", "Acme/Fresh_App");
    let cli = env.home().join(".local/bin/hitchhiker");
    fs::create_dir_all(cli.parent().unwrap()).unwrap();
    fs::write(&cli, include_bytes!("fixtures/hitchhiker")).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    env.set("PATH", "/usr/bin:/bin");
    assert!(Command::new(&cli).arg("init-fixture").current_dir(hub).env_clear()
        .env("PATH", "/usr/bin:/bin").status().unwrap().success());
    let git = |args: &[&str]| {
        let output = crate::store::known_repos::local_git_probe(hub)
            .env("GIT_ALLOW_PROTOCOL", "file").args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        output.stdout
    };
    env.set("OP_SERVICE_ACCOUNT_TOKEN", TOKEN);
    env.set("SSH_AUTH_SOCK", "/fixture/agent");
    let probe = crate::store::known_repos::local_git_probe(cassy.path())
        .args(["-c", "alias.check-env=!test -z \"$OP_SERVICE_ACCOUNT_TOKEN$SSH_AUTH_SOCK\"", "check-env"])
        .status().unwrap();
    assert!(probe.success());
    fs::write(hub.join("expect-host-ssh"), "").unwrap();
    env.set("HITCHHIKER_HUB", hub);
    env.remove("HITCHHIKER_BIN");
    let mut env = env.enter_dir(cassy.path());
    let configured = Guide::configured().unwrap();
    assert_eq!(configured, guide);
    let onboard = |edit: Option<&Project>, mode| configured.onboard(&person, cassy.path(), edit, mode);
    let (other_dir, _) = checkout();
    env.set("HITCHHIKER_HUB", other_dir.path());
    assert!(matches!(onboard(None, Preview), Err(GuideError::Conflict { .. })));
    env.set("HITCHHIKER_HUB", hub);
    env.set("HITCHHIKER_BIN", "hitchhiker");
    assert!(matches!(onboard(None, Preview), Err(GuideError::Unsafe { .. })));
    env.remove("HITCHHIKER_BIN");
    for (marker, status) in [("old-cli", OnboardStatus::Unsupported), ("auth-required", OnboardStatus::AuthRequired)] {
        fs::write(hub.join(marker), "").unwrap();
        let offline = onboard(None, Preview).unwrap();
        assert_eq!(offline.status, status);
        assert_eq!(offline.capabilities, ["preview"]);
        assert_eq!(offline.entry.project.docs.len(), 1);
        assert!(onboard(None, Apply { revision: Some("not-current"), evidence: "", sync: true }).is_err());
        fs::remove_file(hub.join(marker)).unwrap();
    }
    let workflows = cassy.path().join(".github/workflows");
    fs::create_dir_all(&workflows).unwrap();
    let unsafe_name = workflows.join(format!("{TOKEN}.yml"));
    fs::write(&unsafe_name, "name: deploy").unwrap();
    let stage = || assert!(Command::new("git").args(["add", "-A", ".github"]).status().unwrap().success());
    stage();
    let error = onboard(None, Preview).unwrap_err();
    assert!(matches!(error, GuideError::Secret { .. }));
    assert!(!error.to_string().contains(TOKEN));
    let workflow = workflows.join("deploy.yml");
    fs::rename(unsafe_name, &workflow).unwrap();
    stage();
    let plan = onboard(None, Preview).unwrap();
    assert_eq!(plan.infra.as_ref().unwrap().services[0].vendor_name, "Neon");
    assert_eq!(plan.status, OnboardStatus::Preview);
    assert_eq!(plan.capabilities, ["preview", "apply", "sync"]);
    assert_ne!(plan.revision, plan.entry.revision);
    assert!(plan.vaults.iter().all(|v| v.state == "unverified"));
    assert!(!serde_json::json!(plan).to_string().contains(TOKEN));
    for field in ["primary_owner", "backup_owner", "procedures", "infra", "ci_deploy.targets"] {
        assert!(plan.missing.iter().any(|name| name == field));
    }
    let mut edit = plan.entry.project;
    every_field(&mut edit);
    edit.rehearsal_status = RehearsalStatus::Unverified;
    let doc = cassy.path().join("apps/web/README.md");
    let procedure = cassy.path().join("docs/ship.md");
    fs::create_dir_all(doc.parent().unwrap()).unwrap();
    fs::create_dir_all(procedure.parent().unwrap()).unwrap();
    fs::write(&doc, "Read me").unwrap();
    edit.docs[1].url = "apps/web/README.md".into();
    let mut placeholder = edit.clone();
    placeholder.procedures[0].summary.clear();
    placeholder.procedures[0].doc_url = Some("TBD".into());
    placeholder.procedures[0].steps = vec![" ".into(), "unknown".into()];
    assert!(onboard(Some(&placeholder), Preview).unwrap().missing.iter().any(|name| name == "procedures"));
    edit.procedures[0].doc_url = Some("docs/ship.md".into());
    let broken = onboard(Some(&edit), Preview).unwrap();
    assert!(broken.entry.drift.iter().any(|finding| finding.subject == "Cut a release"));
    fs::write(&procedure, "Ship").unwrap();
    let changed = onboard(Some(&edit), Preview).unwrap();
    assert!(changed.changed.iter().any(|field| field == "procedures"));
    assert!(!changed.entry.drift.iter().any(|finding| finding.subject == "Cut a release"));
    assert_ne!(broken.evidence, changed.evidence);
    let apply = |revision, sync| onboard(Some(&edit), Apply { revision, evidence: &changed.evidence, sync });
    fs::write(&workflow, "name: new deploy").unwrap();
    assert_eq!(apply(changed.revision.as_deref(), true), Err(GuideError::Stale));
    fs::write(&workflow, "name: deploy").unwrap();
    fs::remove_file(&doc).unwrap();
    assert_eq!(apply(changed.revision.as_deref(), true), Err(GuideError::Stale));
    fs::write(&doc, "Read me").unwrap();
    assert_eq!(apply(None, true), Err(GuideError::Stale));
    assert_eq!(text(&guide), initial.to_string());
    assert!(!hub.join("guide/infra").exists());

    let mut unsafe_record = initial.clone();
    unsafe_record["projects"][0]["x_runbook_owner"] = TOKEN.into();
    let unsafe_input = unsafe_record.to_string();
    fs::write(&registry, &unsafe_input).unwrap();
    let error = onboard(Some(&edit), Preview).unwrap_err();
    assert!(matches!(error, GuideError::Secret { .. }));
    assert!(!error.to_string().contains(TOKEN));
    assert_eq!(text(&guide), unsafe_input);

    let mut concurrent = initial.clone();
    concurrent["projects"][0]["x_runbook_owner"] = "changed outside Cassy".into();
    fs::write(&registry, concurrent.to_string()).unwrap();
    assert_eq!(apply(plan.revision.as_deref(), true), Err(GuideError::Stale));
    assert_eq!(text(&guide), concurrent.to_string());
    let current = onboard(Some(&edit), Preview).unwrap();
    env.set("HITCHHIKER_BIN", &cli);
    for marker in ["dirty", "queued", "staged", "wrong-upstream"] {
        fs::write(hub.join(marker), "").unwrap();
        assert!(matches!(apply(current.revision.as_deref(), true), Err(GuideError::Conflict { .. })));
        assert_eq!(text(&guide), concurrent.to_string());
        fs::remove_file(hub.join(marker)).unwrap();
    }
    // Only an approved apply checks the vaults, with this project's saved token and never the ambient one.
    let store = TokenStore::configured().unwrap();
    let token = store.set("sa-ps-cassy-dev", "cassy-token".as_bytes()).unwrap();
    store.set("sa-ps-roambench-dev", "roambench-token".as_bytes()).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(apply(current.revision.as_deref(), false), Err(GuideError::Unsafe { .. })));
    assert_eq!(text(&guide), concurrent.to_string());
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(onboard(Some(&edit), Preview).unwrap().vaults.iter().all(|vault| vault.state == "unverified"));
    let local = apply(current.revision.as_deref(), false).unwrap();
    assert_eq!([&local.vaults[0].state, &local.vaults[1].state], ["no_access", "missing"]);
    assert_eq!(local.status, OnboardStatus::LocalOnly);
    assert_eq!(guide.show("cassy").unwrap().project, edit);
    let saved: Json = serde_yaml::from_str(&text(&guide)).unwrap();
    assert_eq!(saved["projects"][1], initial["projects"][1]);
    assert_eq!(saved["projects"][0]["x_runbook_owner"], "changed outside Cassy");
    assert_eq!(saved["projects"][0]["docs"][0]["x_checked_by"], "kept");
    assert_eq!(local.infra, plan.infra);
    assert_ne!(local.evidence, plan.evidence);
    let retry_local = Apply { revision: local.revision.as_deref(), evidence: &local.evidence, sync: true };
    fs::remove_file(&procedure).unwrap();
    assert_eq!(onboard(None, retry_local), Err(GuideError::Stale));
    fs::write(&procedure, "Ship").unwrap();
    let raw = text(&guide);
    fs::write(&registry, raw.replace("x_runbook_owner", TOKEN)).unwrap();
    let error = onboard(None, retry_local).unwrap_err();
    assert!(matches!(error, GuideError::Secret { .. }));
    assert!(!error.to_string().contains(TOKEN));
    fs::write(&registry, &raw).unwrap();
    fs::write(&workflow, "name: different").unwrap();
    assert_eq!(onboard(None, retry_local), Err(GuideError::Stale));
    fs::write(&workflow, "name: deploy").unwrap();
    let snapshot = hub.join("guide/infra/cassy.json");
    let original = fs::read_to_string(&snapshot).unwrap();
    let mut unsafe_snapshot: Json = serde_json::from_str(&original).unwrap();
    unsafe_snapshot["metadata"] = TOKEN.into();
    fs::write(&snapshot, unsafe_snapshot.to_string()).unwrap();
    assert!(matches!(onboard(None, Preview), Err(GuideError::Secret { .. })));
    assert!(matches!(onboard(None, retry_local), Err(GuideError::Secret { .. })));
    fs::write(&snapshot, original.replace("Neon", "Other")).unwrap();
    assert_eq!(onboard(None, retry_local), Err(GuideError::Stale));
    fs::write(&snapshot, original).unwrap();
    assert!(!hub.join("remote.json").exists());
    assert!(!local.missing.iter().any(|field| field == "infra"));

    let draft = guide.onboard(&person, fresh.path(), None, Preview).unwrap();
    let create = Apply { revision: None, evidence: &draft.evidence, sync: true };
    assert!(draft.revision.is_none() && draft.missing.iter().any(|field| field == "docs"));
    let config = fresh.path().join(".cas/config.toml");
    let pin = fs::read_to_string(&config).unwrap();
    fs::write(&config, pin.replace("fresh-key", "another-key")).unwrap();
    assert_eq!(guide.onboard(&person, fresh.path(), None, create), Err(GuideError::Stale));
    assert_eq!(text(&guide), raw);
    assert!(!hub.join("guide/infra/fresh-app.json").exists());
    fs::write(&config, pin).unwrap();
    // Same branch and identical starting commit, different destination.
    git(&["clone", "-q", "--bare", ".git/fixture.git", ".git/other.git"]);
    let other_tip = || git(&["--git-dir=.git/other.git", "rev-parse", "refs/heads/main"]);
    let start = git(&["rev-parse", "refs/remotes/origin/main"]);
    assert_eq!(other_tip(), start);
    git(&["remote", "set-url", "origin", ".git/other.git"]);
    assert_eq!(guide.onboard(&person, fresh.path(), None, create), Err(GuideError::Stale));
    assert_eq!(text(&guide), raw);
    git(&["remote", "set-url", "origin", ".git/fixture.git"]);
    git(&["branch", "-m", "different"]);
    assert_eq!(guide.onboard(&person, fresh.path(), None, create), Err(GuideError::Stale));
    git(&["branch", "-m", "main"]);
    fs::write(hub.join("sync-fails"), "").unwrap();
    let failed = guide.onboard(&person, fresh.path(), Some(&draft.entry.project), create).unwrap();
    assert_eq!(failed.status, OnboardStatus::SyncFailed);
    assert!(failed.recovery.is_some());
    assert_eq!(guide.onboard(&person, fresh.path(), None, create), Err(GuideError::Stale));
    fs::remove_file(hub.join("sync-fails")).unwrap();
    let retry = Apply { revision: failed.revision.as_deref(), evidence: &failed.evidence, sync: true };
    fs::write(hub.join("wrong-upstream"), "").unwrap();
    assert!(matches!(guide.onboard(&person, fresh.path(), None, retry), Err(GuideError::Conflict { .. })));
    assert!(!hub.join("remote.json").exists());
    fs::remove_file(hub.join("wrong-upstream")).unwrap();
    git(&["remote", "set-url", "origin", ".git/other.git"]);
    assert_eq!(guide.onboard(&person, fresh.path(), None, retry), Err(GuideError::Stale));
    assert_eq!(other_tip(), start);
    git(&["remote", "set-url", "origin", ".git/fixture.git"]);
    git(&["config", "remote.origin.pushurl", ".git/other.git"]);
    assert_eq!(guide.onboard(&person, fresh.path(), None, retry), Err(GuideError::Stale));
    assert!(!hub.join("remote.json").exists());
    git(&["config", "--unset", "remote.origin.pushurl"]);
    fs::write(hub.join("omit-snapshot"), "").unwrap();
    let incomplete = guide.onboard(&person, fresh.path(), None, retry).unwrap();
    assert_eq!(incomplete.status, OnboardStatus::SyncFailed);
    assert_eq!(incomplete.revision, failed.revision);
    fs::remove_file(hub.join("omit-snapshot")).unwrap();
    let synced = guide.onboard(&person, fresh.path(), None, retry).unwrap();
    assert_eq!(synced.status, OnboardStatus::Synced);
    assert!(synced.vaults.iter().all(|vault| vault.state == "unverified"));
    let bytes = text(&guide);
    assert_eq!(guide.onboard(&person, fresh.path(), None, retry).unwrap().status, OnboardStatus::Synced);
    assert_eq!(text(&guide), bytes);
    assert_eq!(fs::read_to_string(hub.join("remote.json")).unwrap(), bytes);
    assert_eq!(guide.list(None).unwrap().len(), 3);
    assert_eq!(guide.show("fresh-key").unwrap().project, draft.entry.project);
    assert!(onboarding_cli::inventory(hub, "fresh-app").unwrap().is_some());
    let tracking = git(&["rev-parse", "refs/remotes/origin/main"]);
    git(&["--git-dir=.git/fixture.git", "update-ref", "-d", "refs/heads/main"]);
    assert_eq!(git(&["rev-parse", "refs/remotes/origin/main"]), tracking);
    assert_eq!(guide.onboard(&person, fresh.path(), None, retry).unwrap().status, OnboardStatus::SyncFailed);
    assert!(git(&["ls-remote", "--refs", "origin", "refs/heads/main"]).is_empty());

    // Nothing may run for a worker, or while the remote's effective URL holds a credential.
    let calls = hub.join("calls");
    fs::write(&calls, "").unwrap();
    let refused = |caller: &Caller, mode| {
        let error = guide.onboard(caller, fresh.path(), None, mode).unwrap_err();
        assert!(matches!(error, GuideError::Unsafe { .. } | GuideError::UntrustedRoot { .. }), "{error}");
        assert!(!format!("{error:?}").contains("s3cret"), "{error}");
        assert_eq!(fs::read_to_string(&calls).unwrap(), "");
        assert_eq!(text(&guide), bytes);
    };
    let good = git(&["config", "--get", "remote.origin.url"]);
    for (key, value) in [
        ("remote.origin.url", "https://user:s3cret@git.invalid/hub.git"),
        ("remote.origin.url", "https://git.invalid/hub.git?api-key=s3cret"),
        ("remote.origin.pushurl", "https://git.invalid/hub.git?auth=s3cret"),
        ("remote.other.url", "https://s3cret@git.invalid/hub.git"),
        ("url.https://s3cret@git.invalid/.insteadOf", ".git/"),
    ] {
        git(&["config", key, value]);
        refused(&person, Preview);
        refused(&person, retry);
        git(&["config", "--unset", key]);
        git(&["config", "remote.origin.url", std::str::from_utf8(&good).unwrap().trim()]);
    }
    // A bare-URL upstream is not a listed remote. Sharing must stop before the status call that would fetch it.
    git(&["config", "branch.main.remote", "https://s3cret@git.invalid/hub.git"]);
    assert!(guide.onboard(&person, fresh.path(), None, retry).is_err());
    assert!(!fs::read_to_string(&calls).unwrap().contains("sync"));
    git(&["config", "branch.main.remote", "origin"]);

    // An agent may onboard only its own project, even beside a new project that drafts the same slug.
    fs::write(&calls, "").unwrap();
    let namesake = project("namesake-key", "Someone/Fresh_App");
    let supervisor = |root: Option<&Path>| Caller { project_root: root.map(Into::into), agent: true, worker: false };
    for other in [Some(cassy.path()), Some(namesake.path()), None] {
        refused(&supervisor(other), Preview);
        refused(&supervisor(other), retry);
    }
    refused(&Caller { worker: true, ..supervisor(Some(fresh.path())) }, Preview);
    guide.onboard(&supervisor(Some(fresh.path())), fresh.path(), None, Preview).unwrap();
    assert!(fs::read_to_string(&calls).unwrap().starts_with("capabilities"));
    fs::write(&calls, "").unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    refused(&person, Preview);
    env.set("CAS_AGENT_ROLE", "worker");
    refused(&person, Preview);
    refused(&person, retry);
}

#[test]
fn a_git_remote_url_may_name_an_ssh_login_but_never_a_credential() {
    for url in [
        "https://user:s3cret@host/hub.git", "https://s3cret@host/hub.git", "HTTPS://s3cret@host/hub.git",
        "ssh://git:s3cret@host/hub.git", "ssh://git%3As3cret@host/hub.git", "git:s3cret@host:hub.git",
        &format!("ssh://{TOKEN}@host/hub.git"), "https://host/hub.git?token=s3cret",
        "https://host/hub.git?api-key=s3cret", "ssh://git@host/hub.git?auth=s3cret", "git@host:hub.git?x=s3cret",
        "https://host/hub.git#s3cret", "https::https://host/s3cret", "ext::helper --pass s3cret",
    ] {
        assert!(onboarding_cli::has_credential(url), "{url}");
    }
    for url in ["https://host/hub.git", "git@host:team/hub.git", "ssh://git@host:22/hub.git", "ssh://git@[::1]/hub.git", "/srv/a@b/hub.git", "file:///srv/a@b/hub.git"] {
        assert!(!onboarding_cli::has_credential(url), "{url}");
    }
}

/// A stand-in `op` and a real terminal. Each of `keys` is typed after its prompt appears.
#[cfg(unix)]
#[test]
fn only_a_person_at_a_terminal_reveals_or_changes_one_secret_of_their_project() {
    use crate::guide::{Caller, SecretAction::{self, *}, SecretTarget, secret_item};
    use cas_runtime::config::operator_policy::InvocationContext;
    use std::ffi::CStr;
    use std::io::{Read, Write};
    use std::os::{fd::FromRawFd, unix::fs::PermissionsExt};

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let op = home.join(".local/bin/op");
    std::fs::create_dir_all(op.parent().unwrap()).unwrap();
    let script = r#"#!/bin/sh
cd "$HOME" && echo "$*" >> calls
case "$1 $2" in
"read "*) printf 'old-secret\033[2J' ;;
"item list") echo '[{"id":"itm1","title":"api"},{"id":"itm2","title":"twin"},{"id":"itm3","title":"twin"}]' ;;
"item get") cat item ;;
*) [ ! -e deaf ] || exit 0
   cat > written
   [ /dev/fd/1 -ef /dev/null ] && [ /dev/fd/2 -ef /dev/null ] && echo discarded >> calls
   [ ! -e fail ] ;;
esac
"#;
    std::fs::write(&op, script).unwrap();
    std::fs::set_permissions(&op, std::fs::Permissions::from_mode(0o755)).unwrap();
    let item = r#"{"id":"itm1","title":"api","version":3,"category":"API_CREDENTIAL","fields":[{"id":"KEY","type":"CONCEALED","label":"KEY","value":"old-secret"},{"id":"f2","label":"OTHER","value":"kept \u0041"}]}"#;
    std::fs::write(home.join("item"), item).unwrap();

    let (_dir, guide) = checkout();
    let cassy = project("cas-src", "Richards-LLC/cassy");
    let unsaved = project("fresh-key", "Acme/fresh");
    let person = InvocationContext { stdin_is_terminal: true, stdout_is_terminal: true, ..Default::default() };
    // Returns the outcome, what the terminal showed, op's calls and op's stdin.
    let run = |context: &InvocationContext, root: &Path, action: SecretAction, item: &str, keys: &[(&str, &str)]| {
        let _ = std::fs::remove_file(home.join("calls"));
        let _ = std::fs::remove_file(home.join("written"));
        let (mut master, mut slave) = (0, 0);
        // SAFETY: both out-pointers are valid, and the null name, settings and size are allowed.
        let opened = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_eq!(opened, 0);
        // SAFETY: openpty just returned these descriptors, nothing else owns them, and the name is copied at once.
        let (mut master, slave, name) = unsafe {
            let name = CStr::from_ptr(libc::ttyname(slave)).to_str().unwrap().to_owned();
            (std::fs::File::from_raw_fd(master), std::fs::File::from_raw_fd(slave), name)
        };
        std::thread::scope(|scope| {
            let shown = scope.spawn(move || {
                let (mut shown, mut seen, mut buffer) = (String::new(), 0, [0; 4096]);
                let mut keys = keys.iter().peekable();
                while let Ok(n @ 1..) = master.read(&mut buffer) {
                    shown.push_str(std::str::from_utf8(&buffer[..n]).unwrap());
                    if let Some((prompt, typed)) = keys.peek()
                        && let Some(at) = shown[seen..].find(prompt)
                    {
                        seen += at + prompt.len();
                        master.write_all(typed.as_bytes()).unwrap();
                        keys.next();
                    }
                }
                assert!(keys.next().is_none(), "a prompt never appeared: {shown}");
                shown
            });
            let caller = Caller { project_root: Some(root.into()), ..Caller::default() };
            let target = SecretTarget { prod: false, item, field: "KEY" };
            let outcome = secret_item(action, target, &guide, &caller, context, Path::new(&name)).map_err(|error| format!("{error:#}"));
            drop(slave);
            let file = |name| std::fs::read_to_string(home.join(name)).unwrap_or_default();
            (outcome, shown.join().unwrap(), file("calls"), file("written"))
        })
    };

    let with = |name: &str| InvocationContext { env_names: [name.to_owned()].into(), ..person.clone() };
    let refused = [
        with("CAS_AGENT_ROLE"),
        with("OP_SERVICE_ACCOUNT_TOKEN"),
        with("OP_CONNECT_TOKEN"),
        InvocationContext { ancestors: vec!["claude".into()], ..person.clone() },
        InvocationContext { cgroup: "0::/user.slice/cas-worker-example".into(), ..person.clone() },
        InvocationContext { stdin_is_terminal: false, ..person.clone() },
    ];
    for action in [Reveal, Create, Rotate] {
        let scopes = [(&person, unsaved.path(), "api"), (&person, cassy.path(), "../ps-other-dev/api"), (&person, cassy.path(), "--vault=Private")];
        for (context, root, item) in refused.iter().map(|context| (context, cassy.path(), "api")).chain(scopes) {
            let (outcome, shown, calls, _) = run(context, root, action, item, &[]);
            assert!(outcome.is_err() && shown.is_empty() && calls.is_empty(), "{action:?} {context:?} {item}: {outcome:?} {shown} {calls}");
        }
    }

    let person = |action, item: &str, keys: &[(&str, &str)]| run(&person, cassy.path(), action, item, keys);
    let (outcome, shown, calls, _) = person(Reveal, "api", &[("to clear.", "x")]);
    assert_eq!((outcome.as_deref(), calls.as_str()), (Ok("ps-cassy-dev"), "read --no-newline op://ps-cassy-dev/api/KEY\n"));
    let (before, after) = shown.split_once("old-secret\\u{1b}[2J").unwrap();
    assert!(before.starts_with("\x1b[?1049h") && after.ends_with("\x1b[2J\x1b[H\x1b[?1049l"), "{shown:?}");

    const LIST: &str = "item list --vault ps-cassy-dev --format json\n";
    let typed = ("cancels.", "new-\"secreté\x7f\rline\r\x04");
    let (outcome, shown, calls, written) = person(Create, "fresh", &[typed, ("to cancel.", "y")]);
    assert!(outcome.is_ok() && !shown.contains("new-"), "{outcome:?} {shown}");
    assert_eq!(calls, format!("{LIST}item create --vault ps-cassy-dev -\ndiscarded\n"));
    let value = "new-\"secret\nline";
    let fields = serde_json::json!([{"id": "KEY", "label": "KEY", "type": "CONCEALED", "value": value}]);
    assert_eq!(
        serde_json::from_str::<Json>(&written).unwrap(),
        serde_json::json!({"title": "fresh", "category": "API_CREDENTIAL", "fields": fields})
    );

    let (outcome, shown, calls, written) = person(Rotate, "api", &[typed, ("to cancel.", "y")]);
    assert!(outcome.is_ok() && !shown.contains("secret"), "{outcome:?} {shown}");
    assert_eq!(
        calls,
        format!("{LIST}item get itm1 --vault ps-cassy-dev --format json --reveal\nitem edit itm1 --vault ps-cassy-dev\ndiscarded\n")
    );
    let mut expected: Json = serde_json::from_str(item).unwrap();
    expected["fields"][0]["value"] = value.into();
    assert_eq!(serde_json::from_str::<Json>(&written).unwrap(), expected);

    for (action, item, keys) in [
        (Create, "fresh", &[("cancels.", "new\x03")][..]),
        (Create, "fresh", &[typed, ("to cancel.", "\r")]),
        (Rotate, "api", &[typed, ("to cancel.", "n")]),
        (Create, "fresh", &[("cancels.", "\x04")]),
        (Create, "api", &[]),
        (Rotate, "fresh", &[]),
        (Rotate, "twin", &[]),
    ] {
        let (outcome, _, calls, _) = person(action, item, keys);
        assert!(outcome.is_err(), "{action:?} {item}");
        assert_eq!(calls, LIST, "{action:?} {item}");
    }

    std::fs::write(home.join("fail"), "").unwrap();
    for (action, item) in [(Create, "fresh"), (Rotate, "api")] {
        let error = person(action, item, &[typed, ("to cancel.", "y")]).0.unwrap_err();
        assert!(error.contains("did not confirm the write") && !error.contains("secret"), "{error}");
    }
    // `op` stops reading an item larger than the pipe, under the signal setting the CLI runs with.
    std::fs::write(home.join("deaf"), "").unwrap();
    std::fs::write(home.join("item"), item.replace("kept", &"k".repeat(200_000))).unwrap();
    // SAFETY: this restores the default action and installs no handler.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let error = person(Rotate, "api", &[typed, ("to cancel.", "y")]).0.unwrap_err();
    // SAFETY: as above; Rust programs start with the signal ignored.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    assert!(error.contains("did not confirm the write"), "{error}");
    for unsafe_item in [
        item.replace("API_CREDENTIAL", "LOGIN"),
        item.replace("\"version\"", "\"files\":[],\"version\""),
        item.replace("f2", "KEY"),
        "old-secret".into(),
    ] {
        std::fs::write(home.join("item"), &unsafe_item).unwrap();
        let (outcome, _, _, written) = person(Rotate, "api", &[typed, ("to cancel.", "y")]);
        let error = outcome.unwrap_err();
        assert!(written.is_empty() && !error.contains("old-secret"), "{error}");
    }
}
