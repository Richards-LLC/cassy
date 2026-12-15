use std::cell::RefCell;

use crate::cli::integrate::violet::run;

use super::*;

#[derive(Default)]
struct RecordingProbe(RefCell<Vec<ServerConfig>>);

impl HubProbe for RecordingProbe {
    fn list_tools(&self, server: &ServerConfig) -> ProbeOutcome {
        self.0.borrow_mut().push(server.clone());
        live_tools()
    }
}

fn staging_probe_fixture(dir: &Path) -> (PathBuf, FakeEnv) {
    let project = write_project_proxy(
        dir,
        &format!(
            "allowlist = {:?}\n[servers.violet]\ntransport = \"http\"\nurl = \"https://staging.example.test/mcp/slack\"\nauth = \"env:STAGING_TOKEN\"\n[servers.violet.headers]\n{VIOLET_BYPASS_HEADER} = \"env:STAGING_BYPASS\"\nx-project-key = \"env:STAGING_KEY\"\n",
            canonical_entries()
        ),
    );
    let mut env = ready_env();
    for name in ["STAGING_TOKEN", "STAGING_BYPASS", "STAGING_KEY"] {
        env.0.insert(name.into(), "fixture-secret".into());
    }
    (project, env)
}

#[test]
fn cas_8121_integrate_probes_project_override() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let (project, env) = staging_probe_fixture(dir.path());
    let probe = RecordingProbe::default();
    let report = run(&test_args(), Some(&project), &paths, &env, &probe).unwrap();
    let config = ProxyConfig::load_from(&project).unwrap();
    assert_eq!(
        probe.0.borrow().as_slice(),
        &[config.servers[VIOLET_SERVER].clone()]
    );
    assert!(report.is_green(), "{report:?}");
    assert_eq!(report.url, "https://staging.example.test/mcp/slack");
}

#[test]
fn cas_8121_doctor_probes_project_override_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let (project, env) = staging_probe_fixture(dir.path());
    run(&test_args(), None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    let probe = RecordingProbe::default();
    let row = doctor_row(Some(&project), &paths, &env, &probe);
    let config = ProxyConfig::load_from(&project).unwrap();
    assert_eq!(
        probe.0.borrow().as_slice(),
        &[config.servers[VIOLET_SERVER].clone()]
    );
    assert_eq!(row.severity, DoctorSeverity::Ok);
    assert!(
        row.message
            .contains("https://staging.example.test/mcp/slack")
    );
}

#[test]
fn cas_8121_doctor_probes_machine_url_without_project_override() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        url: "https://machine.example.test/mcp/slack".into(),
        ..test_args()
    };
    let env = ready_env();
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    let probe = RecordingProbe::default();
    let row = doctor_row(None, &paths, &env, &probe);
    assert_eq!(server_endpoint(&probe.0.borrow()[0]), args.url);
    assert!(row.message.contains(&args.url));
}

#[test]
fn cas_8121_project_credentials_do_not_require_machine_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let (project, mut env) = staging_probe_fixture(dir.path());
    env.0.retain(|name, _| name.starts_with("STAGING_"));
    let probe = RecordingProbe::default();
    let report = run(&test_args(), Some(&project), &paths, &env, &probe).unwrap();
    assert!(report.is_green(), "{report:?}");
    assert!(report.remedy.is_none(), "{report:?}");
    assert_eq!(probe.0.borrow().len(), 1);
    assert_eq!(
        doctor_row(Some(&project), &paths, &env, &probe).severity,
        DoctorSeverity::Ok
    );
    assert_eq!(probe.0.borrow().len(), 2);
}

#[test]
fn cas_8121_missing_custom_header_stops_probe_without_exposing_values() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let (project, mut env) = staging_probe_fixture(dir.path());
    env.0.remove("STAGING_KEY");
    let probe = RecordingProbe::default();
    let report = run(&test_args(), Some(&project), &paths, &env, &probe).unwrap();
    assert!(!report.credentials_ready());
    assert!(matches!(report.probe, ProbeOutcome::Skipped { .. }));
    assert!(report.remedy.unwrap().contains("STAGING_KEY"));
    let row = doctor_row(Some(&project), &paths, &env, &probe);
    assert_eq!(row.severity, DoctorSeverity::Error);
    assert!(row.message.contains("STAGING_KEY"));
    assert!(!row.message.contains("fixture-secret"));
    assert!(probe.0.borrow().is_empty());
}

#[test]
fn cas_8121_sse_override_preserves_transport_and_headers() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let (project, env) = staging_probe_fixture(dir.path());
    let content = std::fs::read_to_string(&project)
        .unwrap()
        .replace("transport = \"http\"", "transport = \"sse\"");
    std::fs::write(&project, content).unwrap();
    let probe = RecordingProbe::default();
    run(&test_args(), Some(&project), &paths, &env, &probe).unwrap();
    assert_eq!(
        doctor_row(Some(&project), &paths, &env, &probe).severity,
        DoctorSeverity::Ok
    );
    let config = ProxyConfig::load_from(&project).unwrap();
    assert!(matches!(&probe.0.borrow()[0], ServerConfig::Sse { .. }));
    assert_eq!(
        probe.0.borrow().as_slice(),
        &[
            config.servers[VIOLET_SERVER].clone(),
            config.servers[VIOLET_SERVER].clone()
        ]
    );
}

#[test]
fn production_alias_tools_do_not_report_contract_drift() {
    let allowlisted = VIOLET_TOOLS.map(str::to_string);
    let live: Vec<_> = VIOLET_TOOLS
        .iter()
        .map(|tool| (*tool).to_owned())
        .chain(violet_compatibility().retired_tools.iter().cloned())
        .collect();
    assert!(tool_drift(&allowlisted, &live).is_empty());
    let missing_read: Vec<_> = VIOLET_TOOLS
        .iter()
        .filter(|tool| **tool != "violet_read")
        .map(|tool| (*tool).to_owned())
        .chain(violet_compatibility().retired_tools.iter().cloned())
        .collect();
    assert_eq!(
        tool_drift(&allowlisted, &missing_read).retired,
        ["violet_read"]
    );
}

#[test]
fn legacy_project_registration_retires_alias_and_preserves_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let project = write_project_proxy(
        dir.path(),
        &format!(
            r#"
# Legacy project registration is retired.
allowlist = ["{retired}.{read}", "{retired}.{post}", "neon.run_sql"]
worker_read_routes = ["{retired}.{read}"]
[worker_access]
{retired} = "read-only"
[servers.{retired}]
transport = "http"
url = "{url}"
auth = "env:{token}"
"#,
            retired = violet_compatibility().retired_server,
            read = violet_compatibility().retired_tools[0],
            post = violet_compatibility().retired_tools[1],
            url = violet_hub_url(),
            token = cmcp_core::config::violet_credential_names(TEST_TOKEN_ENV)[1]
        ),
    );
    let args = VioletArgs {
        no_harness: true,
        ..test_args()
    };
    let report = run(
        &args,
        Some(&project),
        &paths,
        &ready_env(),
        &FakeProbe(live_tools()),
    )
    .unwrap();
    assert!(report.is_green(), "{report:?}");
    let config = ProxyConfig::load_from(&project).unwrap();
    assert!(
        !config
            .servers
            .contains_key(&violet_compatibility().retired_server)
    );
    // GH #1164: the retired block pointed at this machine's hub with a
    // per-machine token name, so it is not renamed into a project-level
    // [servers.violet]; the machine registration supplies the server.
    assert!(!config.servers.contains_key(VIOLET_SERVER), "{config:?}");
    let note = &report.project_proxy.as_ref().unwrap().note;
    assert!(note.contains("same hub URL"), "{note}");
    assert_eq!(config.violet_allowlisted_tools(), VIOLET_TOOLS);
    assert_eq!(
        config.worker_access.get(VIOLET_SERVER),
        Some(&cmcp_core::config::WorkerAccess::ReadOnly)
    );
    assert!(
        config
            .worker_read_routes
            .iter()
            .any(|route| route.server == VIOLET_SERVER && route.tool == "violet_read")
    );
    assert!(config.allowlist.iter().any(|route| route.server == "neon"));
    assert!(
        std::fs::read_to_string(&project)
            .unwrap()
            .contains("# Legacy project")
    );
    let again = run(
        &args,
        Some(&project),
        &paths,
        &ready_env(),
        &FakeProbe(live_tools()),
    )
    .unwrap();
    assert_eq!(
        again.project_proxy.unwrap().state,
        WriteState::AlreadyCurrent
    );
}

#[test]
fn integrate_moves_an_installed_project_registration_to_violet_hub() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let c = violet_compatibility();
    let legacy = duplicate_server_block()
        .replace(violet_hub_url(), &c.legacy_hub_url)
        .replace(
            TEST_TOKEN_ENV,
            &cmcp_core::config::violet_credential_names(TEST_TOKEN_ENV)[1],
        )
        .replace(
            &format!("env:{VIOLET_DEFAULT_BYPASS_ENV}"),
            &format!("env:{}", c.legacy_bypass_env),
        );
    let project = write_project_proxy(
        dir.path(),
        &format!("allowlist = [\"violet.violet_read\", \"violet.violet_post\"]\n\n{legacy}"),
    );
    let args = VioletArgs {
        no_harness: true,
        ..test_args()
    };
    let report = run(
        &args,
        Some(&project),
        &paths,
        &ready_env(),
        &FakeProbe(live_tools()),
    )
    .unwrap();
    assert!(report.is_green(), "{report:?}");
    assert_eq!(report.url, "https://violet-hub.vercel.app/mcp/slack");
    let project_raw = std::fs::read_to_string(&project).unwrap();
    assert!(
        !project_raw.contains("[servers.violet]"),
        "identical to the machine registration once migrated: {project_raw}"
    );
    let machine = std::fs::read_to_string(&paths.user_proxy).unwrap();
    assert!(
        machine.contains("url = \"https://violet-hub.vercel.app/mcp/slack\""),
        "{machine}"
    );
    assert!(machine.contains(&format!("auth = \"env:{TEST_TOKEN_ENV}\"")));
    assert!(machine.contains(&format!("\"env:{VIOLET_DEFAULT_BYPASS_ENV}\"")));
    for text in [&project_raw, &machine] {
        for legacy in [
            c.legacy_hub_url.as_str(),
            c.legacy_token_prefix.as_str(),
            c.legacy_bypass_env.as_str(),
        ] {
            assert!(!text.contains(legacy), "{legacy} survived:\n{text}");
        }
    }
}

#[test]
fn doctor_and_violet_skill_carry_no_retired_hub_vocabulary() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let c = violet_compatibility();
    let legacy_token = cmcp_core::config::violet_credential_names(TEST_TOKEN_ENV)[1].clone();
    // An installed machine: former hostname, legacy names in the file and
    // in the environment.
    let mut config = ProxyConfig::default();
    config.ensure_violet_registration(violet_hub_url(), TEST_TOKEN_ENV, VIOLET_DEFAULT_BYPASS_ENV);
    config.add_server(
        VIOLET_SERVER.to_string(),
        ServerConfig::Http {
            url: c.legacy_hub_url.clone(),
            auth: Some(format!("env:{legacy_token}")),
            headers: HashMap::from([(
                VIOLET_BYPASS_HEADER.into(),
                format!("env:{}", c.legacy_bypass_env),
            )]),
            oauth: false,
        },
    );
    config.save_to(&paths.user_proxy).unwrap();
    let env = FakeEnv::with(&[
        (legacy_token.as_str(), FAKE_TOKEN),
        (c.legacy_bypass_env.as_str(), FAKE_BYPASS),
    ]);
    let row = doctor_row(None, &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(row.severity, DoctorSeverity::Ok, "{row:?}");
    assert!(row.message.contains(violet_hub_url()), "{row:?}");
    assert!(row.message.contains(TEST_TOKEN_ENV));

    let mut texts = vec![("doctor row", row.message)];
    for (path, text) in [
        (
            "SKILL.md",
            include_str!("../../../../builtins/skills/violet/SKILL.md"),
        ),
        (
            "references/attachments.md",
            include_str!("../../../../builtins/skills/violet/references/attachments.md"),
        ),
        (
            "references/push-wake.md",
            include_str!("../../../../builtins/skills/violet/references/push-wake.md"),
        ),
        (
            "references/contract.md",
            include_str!("../../../../builtins/skills/violet/references/contract.md"),
        ),
        (
            "references/publication.md",
            include_str!("../../../../builtins/skills/violet/references/publication.md"),
        ),
        (
            "references/registration.md",
            include_str!("../../../../builtins/skills/violet/references/registration.md"),
        ),
    ] {
        texts.push((path, text.to_string()));
    }
    for (source, text) in texts {
        let lower = text.to_ascii_lowercase();
        for legacy in [
            c.legacy_hub_url.as_str(),
            c.retired_server.as_str(),
            c.legacy_token_prefix.as_str(),
            c.legacy_bypass_env.as_str(),
            c.retired_tools[0].as_str(),
            c.retired_tools[1].as_str(),
        ] {
            assert!(
                !lower.contains(&legacy.to_ascii_lowercase()),
                "{source} names {legacy}"
            );
        }
    }
}

#[test]
fn drift_names_both_the_retired_and_the_new_tool() {
    // A full rename is both halves at once, and it blocks dispatch.
    let allowlist = vec![
        "slack_post_message".to_string(),
        "slack_read_channel".to_string(),
    ];
    let live = vec!["violet_post".to_string(), "violet_read".to_string()];
    let drift = tool_drift(&allowlist, &live);
    assert_eq!(drift.unallowlisted, vec!["violet_post", "violet_read"]);
    assert_eq!(
        drift.retired,
        vec!["slack_post_message", "slack_read_channel"]
    );
    assert!(drift.blocks_dispatch());
    let described = drift.describe(&live, &allowlist, None);
    assert!(described.contains("denied by policy"), "{described}");
    assert!(described.contains("slack_post_message"), "{described}");

    // A stale leftover next to the live routes is NOT an outage: every hub
    // tool is still admitted, so this must not block dispatch.
    let cluttered = vec![
        "violet_read".to_string(),
        "violet_post".to_string(),
        "slack_upload_file".to_string(),
    ];
    let stale = tool_drift(&cluttered, &live);
    assert!(stale.unallowlisted.is_empty());
    assert_eq!(stale.retired, vec!["slack_upload_file"]);
    assert!(!stale.blocks_dispatch());

    assert!(
        tool_drift(
            &["violet_read".to_string(), "violet_post".to_string()],
            &live,
        )
        .is_empty(),
        "order must not be treated as drift"
    );
}

#[test]
fn doctor_is_green_only_when_registered_exported_and_verified() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();

    // Unregistered machine: a warning that names the one command.
    let row = doctor_row(None, &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(row.severity, DoctorSeverity::Warning);

    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let row = doctor_row(None, &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(row.severity, DoctorSeverity::Ok, "{row:?}");
    assert!(row.message.contains("violet_read"), "{row:?}");
    // GH #1157: the row states `cas violet` readiness, not just registration.

    assert!(!row.message.contains(FAKE_TOKEN));
}

#[test]
fn doctor_is_red_with_the_exact_remedy_when_a_variable_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &ready_env(), &FakeProbe(live_tools())).unwrap();

    let row = doctor_row(
        None,
        &paths,
        &FakeEnv::with(&[(VIOLET_DEFAULT_BYPASS_ENV, FAKE_BYPASS)]),
        &FakeProbe(live_tools()),
    );
    assert_eq!(row.severity, DoctorSeverity::Error);
    assert!(row.message.contains(TEST_TOKEN_ENV), "{row:?}");
}

#[test]
fn doctor_names_missing_proxy_credential_variable() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let row = doctor_row(
        None,
        &paths,
        &env,
        &FakeProbe(ProbeOutcome::Unreachable {
            code: format!("missing_credential_env:{TEST_TOKEN_ENV}"),
        }),
    );
    assert_eq!(row.severity, DoctorSeverity::Warning);
    assert!(row.message.contains(TEST_TOKEN_ENV), "{row:?}");

    assert!(!row.message.contains("connection_failed"), "{row:?}");
}

#[test]
fn doctor_is_red_when_the_hub_tool_contract_drifts() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let row = doctor_row(
        None,
        &paths,
        &env,
        &FakeProbe(ProbeOutcome::Tools {
            tools: vec!["violet_read".to_string(), "violet_broadcast".to_string()],
            schema_problems: Vec::new(),
        }),
    );
    assert_eq!(row.severity, DoctorSeverity::Error);
    assert!(row.message.contains("violet_broadcast"), "{row:?}");

    assert!(
        row.message
            .contains(&paths.user_proxy.display().to_string()),
        "{row:?}"
    );

    let project = write_project_proxy(
        dir.path(),
        &format!("allowlist = {:?}\n", canonical_entries()),
    );
    let report = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(ProbeOutcome::Tools {
            tools: vec!["violet_read".to_string(), "violet_broadcast".to_string()],
            schema_problems: Vec::new(),
        }),
    )
    .unwrap();
    let entry = report.project_proxy.as_ref().unwrap();
    assert_eq!(entry.state, WriteState::AlreadyCurrent);
    assert!(entry.note.contains("this build's canonical"), "{entry:?}");
    assert!(!entry.note.contains("hub's current"), "{entry:?}");
    assert!(!report.is_green(), "{report:?}");
    let remedy = report.remedy.as_deref().unwrap();
    assert!(!remedy.contains("cas integrate violet"), "{remedy}");
    assert!(remedy.contains(&project.display().to_string()), "{remedy}");
    assert!(remedy.contains("violet.violet_broadcast"), "{remedy}");
}

/// The `violet_post` input schema both Claude Code and Codex received from
/// the hub on 2026-10-09, after violet_ps#26 (cas-96c0).
fn served_violet_post_schema() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/violet/violet_post_input_schema_20261009.json"
    ))
    .unwrap()
}

/// The shape the hub served before violet_ps#26: one top-level `anyOf`
/// branch per kind and no root `properties`. Claude Code dropped the
/// tool, and Codex agents read it as "kind is always message" (GH #1051).
fn pre_fix_any_of_violet_post_schema() -> serde_json::Value {
    let branch = |kind: &str, required: &[&str]| {
        serde_json::json!({
            "type": "object",
            "properties": {
                "channel": {"type": "string"},
                "kind": {"const": kind},
                "message_id": {"type": "string"},
                "text": {"type": "string"},
            },
            "required": required,
        })
    };
    serde_json::json!({
        "type": "object",
        "anyOf": [
            branch("message", &["channel", "kind", "text"]),
            branch("file", &["channel", "kind"]),
            branch("reaction", &["channel", "kind", "message_id"]),
            branch("edit", &["channel", "kind", "message_id", "text"]),
            branch("delete", &["channel", "kind", "message_id"]),
        ],
    })
}

#[test]
fn served_violet_post_schema_is_object_root_with_edit_and_delete_kinds() {
    let schema = served_violet_post_schema();
    assert_eq!(violet_post_schema_problems(&schema), Vec::<String>::new());
    // Pin the corrective guidance agents read when they try to edit with
    // kind=message (GH #1051).
    let message_id = schema["properties"]["message_id"]["description"]
        .as_str()
        .unwrap();
    assert!(message_id.contains("kind=edit"), "{message_id}");
    let kind = schema["properties"]["kind"]["description"]
        .as_str()
        .unwrap();
    for shape in ["edit: message_id, text", "delete: message_id"] {
        assert!(kind.contains(shape), "{kind}");
    }
}

#[test]
fn pre_fix_any_of_violet_post_schema_is_reported() {
    let problems = violet_post_schema_problems(&pre_fix_any_of_violet_post_schema());
    assert!(
        problems.iter().any(|p| p.contains("top-level anyOf")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.contains("kind is not an enum")),
        "{problems:?}"
    );
}

#[test]
fn violet_post_schema_without_edit_and_delete_kinds_is_reported() {
    let mut schema = served_violet_post_schema();
    schema["properties"]["kind"]["enum"] = serde_json::json!(["message", "file", "reaction"]);
    assert_eq!(
        violet_post_schema_problems(&schema),
        vec!["kind enum lacks edit, delete".to_string()]
    );
}

#[test]
fn doctor_and_receipt_are_red_when_the_hub_serves_an_unusable_violet_post_schema() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    let broken = ProbeOutcome::Tools {
        tools: VIOLET_TOOLS.iter().map(|t| t.to_string()).collect(),
        schema_problems: violet_post_schema_problems(&pre_fix_any_of_violet_post_schema()),
    };

    let report = run(&args, None, &paths, &env, &FakeProbe(broken.clone())).unwrap();
    assert!(!report.is_green(), "{report:?}");
    let remedy = report.remedy.as_deref().unwrap();
    assert!(remedy.contains("violet_ps"), "{remedy}");
    assert!(remedy.contains("top-level anyOf"), "{remedy}");

    let row = doctor_row(None, &paths, &env, &FakeProbe(broken));
    assert_eq!(row.severity, DoctorSeverity::Error, "{row:?}");
    assert!(row.message.contains("violet_post"), "{row:?}");
}

/// A machine whose project file still lists the retired `slack_*` names
/// alongside the live ones can post today: every hub tool is admitted. It
/// must read amber, not red — otherwise `cas doctor` reports an outage
/// where there is only clutter.
#[test]
fn doctor_is_amber_not_red_for_stale_entries_that_still_admit_every_hub_tool() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let project = dir.path().join("proxy.toml");
    std::fs::write(
        &project,
        "allowlist = [\"violet.violet_read\", \"violet.violet_post\", \
         \"violet.violet_reconcile_reply\", \"violet.slack_upload_file\"]\n",
    )
    .unwrap();

    let row = doctor_row(Some(&project), &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(row.severity, DoctorSeverity::Warning, "{row:?}");
    assert!(row.message.contains("slack_upload_file"), "{row:?}");

    // The stale entries are in the *project* file, and only naming it
    // makes the remedy checkable (cas-a0ab).
    assert!(
        row.message.contains(&project.display().to_string()),
        "{row:?}"
    );
    assert!(
        !row.message
            .contains(&paths.user_proxy.display().to_string()),
        "the machine file holds no stale entry and must not be blamed: {row:?}"
    );
}

/// The 2026-09-04 report (cas-a0ab): the machine file was already
/// canonical, an untracked project `.cas/proxy.toml` still named the
/// retired `slack_*` quartet, and because a project allowlist *replaces*
/// the machine one the command's "already-configured" receipt was a lie —
/// `cas doctor` kept warning after every re-run.
fn shadowing_project_proxy() -> String {
    let token_env = TEST_TOKEN_ENV;
    let hub_url = violet_hub_url();
    format!(
        "# project dispatch policy — keep the neon route\n\
     allowlist = [\n\
     \x20 \"neon.run_sql\",\n\
     \x20 \"violet.violet_read\",\n\
     \x20 \"violet.violet_post\",\n\
     \x20 \"violet.slack_list_channels\",\n\
     \x20 \"violet.slack_post_message\",\n\
     \x20 \"violet.slack_read_channel\",\n\
     \x20 \"violet.slack_upload_file\",\n\
     ]\n\
     \n\
     [servers.neon]\n\
     transport = \"stdio\"\n\
     command = \"neon-mcp\"\n\
     \n\
     [servers.violet]\n\
     transport = \"http\"\n\
     url = \"{hub_url}\"\n\
     auth = \"env:{token_env}\"\n\
     \n\
     [servers.violet.headers]\n\
     x-vercel-protection-bypass = \"env:VIOLET_VERCEL_BYPASS\"\n"
    )
}

/// A `[servers.violet]` block byte-equal in effect to the machine
/// registration `ensure_violet_registration` writes under the default
/// variable names — the only shape that is a true duplicate and so the
/// only one safe to drop.
fn duplicate_server_block() -> String {
    let token_env = TEST_TOKEN_ENV;
    let hub_url = violet_hub_url();
    format!(
        "[servers.violet]\ntransport = \"http\"\n\
         url = \"{hub_url}\"\n\
         auth = \"env:{token_env}\"\n\
         \n\
         [servers.violet.headers]\n\
         {VIOLET_BYPASS_HEADER} = \"env:{VIOLET_DEFAULT_BYPASS_ENV}\"\n"
    )
}

fn write_project_proxy(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("project").join(".cas").join("proxy.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn one_run_repairs_a_project_proxy_that_shadows_a_clean_machine_registration() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    // A machine file that is already canonical — the exact state that used
    // to make the command exit "already configured" and change nothing.
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    let project = write_project_proxy(dir.path(), &shadowing_project_proxy());

    let before = doctor_row(Some(&project), &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(before.severity, DoctorSeverity::Error, "{before:?}");

    let report = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    let entry = report.project_proxy.clone().expect("project file reported");
    assert_eq!(entry.state, WriteState::Written, "{report:?}");
    assert_eq!(entry.path, project);
    assert_eq!(report.registration, WriteState::AlreadyCurrent);
    assert!(report.is_green(), "{report:?}");
    assert_eq!(report.allowlist, VIOLET_TOOLS);

    let rewritten = std::fs::read_to_string(&project).unwrap();
    // Exact bytes: an operator-owned file must come back looking like an
    // operator wrote it — same comment, same multi-line array shape, same
    // key order — or nobody will trust the command with it twice.
    assert_eq!(
        rewritten,
        "# project dispatch policy — keep the neon route\n\
         allowlist = [\n\
         \x20 \"neon.run_sql\",\n\
         \x20 \"violet.violet_read\",\n\
         \x20 \"violet.violet_post\",\n\
         \x20 \"violet.violet_reconcile_reply\",\n\
         ]\n\
         \n\
         [servers.neon]\n\
         transport = \"stdio\"\n\
         command = \"neon-mcp\"\n"
    );
    let parsed = ProxyConfig::load_from(&project).unwrap();
    assert_eq!(parsed.violet_allowlisted_tools(), VIOLET_TOOLS);
    // Everything unrelated survives, comments included.
    assert!(
        parsed
            .allowlist
            .iter()
            .any(|route| route.server == "neon" && route.tool == "run_sql"),
        "{rewritten}"
    );
    assert!(parsed.servers.contains_key("neon"), "{rewritten}");
    assert!(
        rewritten.contains("# project dispatch policy"),
        "{rewritten}"
    );
    // The duplicate registration is gone: the machine file supplies it.
    assert!(!parsed.servers.contains_key(VIOLET_SERVER), "{rewritten}");

    // Doctor now agrees, which is the whole acceptance criterion.
    let after = doctor_row(Some(&project), &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(after.severity, DoctorSeverity::Ok, "{after:?}");

    // Idempotent: a second run is byte-identical and rewrites nothing.
    let second = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    assert_eq!(
        second.project_proxy.unwrap().state,
        WriteState::AlreadyCurrent
    );
    assert_eq!(std::fs::read_to_string(&project).unwrap(), rewritten);
}

/// A project file whose only Violet trace is the duplicate server
/// block: dropping the block alone would leave a file that admits nothing,
/// so the routes it evidently wanted are named explicitly.
#[test]
fn a_duplicate_server_block_without_routes_is_replaced_by_the_routes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    let project = write_project_proxy(dir.path(), &duplicate_server_block());

    let report = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    assert_eq!(
        report.project_proxy.as_ref().unwrap().state,
        WriteState::Written,
        "{report:?}"
    );
    assert!(report.is_green(), "{report:?}");

    let parsed = ProxyConfig::load_from(&project).unwrap();
    assert_eq!(parsed.violet_allowlisted_tools(), VIOLET_TOOLS);
    assert!(!parsed.servers.contains_key(VIOLET_SERVER));
    let row = doctor_row(Some(&project), &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(row.severity, DoctorSeverity::Ok, "{row:?}");
}

/// `--url` exists so a project can point at a staging hub, and the proxy
/// merges project server tables *over* machine ones. A block that differs
/// from the machine registration is therefore an override, not a
/// duplicate: dropping it would silently move the project to another
/// endpoint. The stale routes are still corrected around it.
#[test]
fn a_project_server_block_that_overrides_the_machine_registration_survives() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    const STAGING: &str = "https://staging.example.test/mcp/slack";
    let project = write_project_proxy(
        dir.path(),
        &format!(
            "allowlist = [\n\
             \x20 \"violet.violet_read\",\n\
             \x20 \"violet.slack_post_message\",\n\
             ]\n\
             \n\
             [servers.violet]\n\
             transport = \"http\"\n\
             url = \"{STAGING}\"\n\
             auth = \"env:VIOLET_SLACK_TOKEN_PROJECT_OVERRIDE\"\n"
        ),
    );

    let report = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    let entry = report.project_proxy.clone().unwrap();
    assert_eq!(entry.state, WriteState::Written, "{report:?}");
    assert!(entry.note.contains("kept [servers.violet]"), "{entry:?}");
    assert!(entry.note.contains(STAGING), "{entry:?}");

    let rendered = std::fs::read_to_string(&project).unwrap();
    let parsed = ProxyConfig::load_from(&project).unwrap();
    // The override survives, pointing where the project put it…
    let server = parsed
        .servers
        .get(VIOLET_SERVER)
        .expect("the override must survive");
    assert_eq!(server_endpoint(server), STAGING, "{rendered}");
    // …while the retired route it carried is corrected.
    assert_eq!(parsed.violet_allowlisted_tools(), VIOLET_TOOLS);

    // Keeping a block is not a change: a second run must not rewrite.
    let second = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    let second_entry = second.project_proxy.unwrap();
    assert_eq!(second_entry.state, WriteState::AlreadyCurrent, "{rendered}");
    assert!(
        second_entry
            .note
            .contains("overrides the machine registration"),
        "the override must stay visible on every run: {second_entry:?}"
    );
    assert_eq!(std::fs::read_to_string(&project).unwrap(), rendered);
}

/// Adding an `allowlist` key to a file that already opens a `[servers.…]`
/// table is the one edit that can silently produce a *different* document:
/// a root key emitted after a table header belongs to that table. This
/// pins the rendering, because the damage would be invisible until some
/// unrelated server stopped connecting.
#[test]
fn an_added_allowlist_stays_a_root_key_ahead_of_existing_server_tables() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    let project = write_project_proxy(
        dir.path(),
        &format!(
            "[servers.neon]\ntransport = \"stdio\"\ncommand = \"neon-mcp\"\n\n{}",
            duplicate_server_block()
        ),
    );

    run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();

    let rendered = std::fs::read_to_string(&project).unwrap();
    let parsed = ProxyConfig::load_from(&project).unwrap();
    assert_eq!(
        parsed.violet_allowlisted_tools(),
        VIOLET_TOOLS,
        "{rendered}"
    );
    assert!(parsed.servers.contains_key("neon"), "{rendered}");
    assert_eq!(parsed.servers.len(), 1, "{rendered}");
    assert!(
        rendered.find("allowlist").unwrap() < rendered.find("[servers.neon]").unwrap(),
        "the root key must precede the first table header:\n{rendered}"
    );
}

/// A project that declares its own policy and never mentions the hub is
/// not this command's to rewrite: widening its allowlist would be a
/// silent policy change. It is reported, with the exact edit, instead.
#[test]
fn a_project_proxy_that_names_no_hub_route_is_left_alone_and_named_in_the_remedy() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    let original = "allowlist = [\"neon.run_sql\"]\n";
    let project = write_project_proxy(dir.path(), original);

    let report = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    let entry = report.project_proxy.clone().unwrap();
    assert_eq!(entry.state, WriteState::Skipped, "{report:?}");
    assert_eq!(std::fs::read_to_string(&project).unwrap(), original);
    assert!(!report.is_green(), "{report:?}");
    let remedy = report.remedy.clone().unwrap();
    assert!(remedy.contains(&project.display().to_string()), "{remedy}");
    assert!(remedy.contains("violet.violet_read"), "{remedy}");
    assert!(
        !remedy.contains("Re-run `cas integrate violet`"),
        "re-running cannot fix this, so it must not be offered: {remedy}"
    );
}

#[test]
fn dry_run_does_not_touch_a_shadowing_project_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        dry_run: true,
        ..test_args()
    };
    let project = write_project_proxy(dir.path(), &shadowing_project_proxy());

    let report = run(
        &args,
        Some(&project),
        &paths,
        &ready_env(),
        &FakeProbe(live_tools()),
    )
    .unwrap();
    assert_eq!(report.project_proxy.unwrap().state, WriteState::Planned);
    assert_eq!(
        std::fs::read_to_string(&project).unwrap(),
        shadowing_project_proxy()
    );
}

/// An `allowlist` that is not an array cannot be edited safely, and
/// guessing would destroy operator configuration. The machine file is
/// still written, and the error names the one path to repair.
#[test]
fn a_malformed_project_allowlist_is_refused_by_name_after_the_machine_file_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    let project = write_project_proxy(
        dir.path(),
        "allowlist = \"violet.violet_read\"\n[servers.violet]\n\
         transport = \"http\"\nurl = \"https://x\"\n",
    );

    let error = run(
        &args,
        Some(&project),
        &paths,
        &ready_env(),
        &FakeProbe(live_tools()),
    )
    .unwrap_err();
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains(&project.display().to_string()),
        "{rendered}"
    );
    assert!(paths.user_proxy.is_file(), "machine file must still land");
}

#[test]
fn doctor_reports_a_project_proxy_file_that_shadows_the_machine_allowlist() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let project = dir.path().join("proxy.toml");
    std::fs::write(&project, "allowlist = [\"neon.run_sql\"]\n").unwrap();

    let row = doctor_row(Some(&project), &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(row.severity, DoctorSeverity::Error);

    assert!(row.message.contains("violet.violet_read"), "{row:?}");
    assert!(
        row.message.contains(&project.display().to_string()),
        "{row:?}"
    );
}

#[test]
fn unauthorized_hub_never_reaches_the_ok_row() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..test_args()
    };
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let row = doctor_row(None, &paths, &env, &FakeProbe(ProbeOutcome::Unauthorized));
    assert_eq!(row.severity, DoctorSeverity::Error);
    assert!(row.message.contains("401"), "{row:?}");
    assert!(row.message.contains("invalid_token"), "{row:?}");

    assert!(!row.message.contains(FAKE_TOKEN));
}

// -----------------------------------------------------------------------
// GH #1164: same-URL project override loop; claude-code entry verification
// -----------------------------------------------------------------------

fn same_url_override_project(dir: &Path) -> PathBuf {
    write_project_proxy(
        dir,
        &format!(
            "allowlist = [\n\
             \x20 \"violet.violet_read\",\n\
             \x20 \"violet.violet_post\",\n\
             ]\n\
             \n\
             [servers.violet]\n\
             transport = \"http\"\n\
             url = \"{}\"\n\
             auth = \"env:VIOLET_SLACK_TOKEN_CASSY_PROXY\"\n",
            violet_hub_url()
        ),
    )
}

fn no_harness_args() -> VioletArgs {
    VioletArgs {
        no_harness: true,
        ..test_args()
    }
}

/// GH #1164 part 1: a committed project block naming another machine's
/// token for the *same* hub URL left integrate stale forever, advising
/// `cas login`, which never mints that token. It is dropped, and the
/// machine registration's own token verifies the hub.
#[test]
fn a_same_url_project_override_naming_another_token_is_dropped_gh_1164() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = no_harness_args();
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    let project = same_url_override_project(dir.path());

    let probe = RecordingProbe::default();
    let report = run(&args, Some(&project), &paths, &env, &probe).unwrap();

    let entry = report.project_proxy.clone().expect("project file reported");
    assert_eq!(entry.state, WriteState::Written, "{report:?}");
    assert!(entry.note.contains("dropped [servers.violet]"), "{entry:?}");
    assert!(entry.note.contains("same hub URL"), "{entry:?}");
    let parsed = ProxyConfig::load_from(&project).unwrap();
    assert!(!parsed.servers.contains_key(VIOLET_SERVER), "{parsed:?}");

    let probed = probe.0.borrow();
    assert_eq!(probed.len(), 1, "the machine registration must be verified");
    match &probed[0] {
        ServerConfig::Http { auth, .. } => {
            assert_eq!(
                auth.as_deref(),
                Some(format!("env:{TEST_TOKEN_ENV}").as_str())
            )
        }
        other => panic!("unexpected probe server {other:?}"),
    }
    assert!(report.is_green(), "{report:?}");
    assert_eq!(report.remedy, None, "{report:?}");
}

/// A distinct-URL override is a deliberate staging target and is kept. When
/// its token is missing, the advice names the override, not `cas login`
/// (which can never mint a token a project file invented).
#[test]
fn a_missing_override_token_names_the_override_not_cas_login_gh_1164() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = no_harness_args();
    const STAGING: &str = "https://staging.example.test/mcp/slack";
    let project = write_project_proxy(
        dir.path(),
        &format!(
            "allowlist = [\n  \"violet.violet_read\",\n  \"violet.violet_post\",\n]\n\n\
             [servers.violet]\ntransport = \"http\"\nurl = \"{STAGING}\"\n\
             auth = \"env:STAGING_ONLY_TOKEN\"\n"
        ),
    );
    let report = run(
        &args,
        Some(&project),
        &paths,
        &env,
        &FakeProbe(live_tools()),
    )
    .unwrap();
    let remedy = report
        .remedy
        .clone()
        .expect("a missing token needs a remedy");
    assert!(remedy.contains("STAGING_ONLY_TOKEN"), "{remedy}");
    assert!(remedy.contains(&project.display().to_string()), "{remedy}");
    assert!(!remedy.contains("cas login"), "{remedy}");
}

/// A rejected hub client bearer is not repaired by signing in again: the
/// remedy names the variable, the credentials file and the re-mint path.
#[test]
fn a_rejected_bearer_remedy_names_the_variable_and_re_mint_not_cas_login_gh_1164() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let report = run(
        &no_harness_args(),
        None,
        &paths,
        &env,
        &FakeProbe(ProbeOutcome::Unauthorized),
    )
    .unwrap();
    let remedy = report.remedy.clone().expect("401 needs a remedy");
    assert!(remedy.contains(TEST_TOKEN_ENV), "{remedy}");
    assert!(
        remedy.contains(&paths.credentials_file.display().to_string()),
        "{remedy}"
    );
    assert!(remedy.contains("re-run `cas integrate violet`"), "{remedy}");
    assert!(!remedy.contains("cas login"), "{remedy}");
    assert!(
        !CREDENTIALS_HINT.contains("cas login"),
        "{CREDENTIALS_HINT}"
    );
}
