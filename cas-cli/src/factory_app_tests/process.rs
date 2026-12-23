// Drives `cas_factory_runtime::factory::daemon::process` through hosts only this application installs.

use crate::ui::factory::daemon::process::tests::*;
use crate::ui::factory::daemon::process::*;
use crate::store::{AgentStore, TaskStore};
use std::io::{Read, Write};

/// cas-a5c0 (cas-2992 item 2): the macOS subprocess relaunch carries the
/// resolved worker and supervisor specs, so a `--worker-spec` override
/// (cli, model, effort, account dir) is not silently lost on re-exec. The
/// arguments parse as `cas factory daemon`, and resolving them again
/// yields the specs the parent resolved.
#[test]
fn subprocess_relaunch_carries_resolved_specs_cas_a5c0() {
    use crate::ui::factory::daemon::runtime::lifecycle::lifecycle_test_hooks;
    let config = relaunch_config();
    let args = daemon_relaunch_args(&config);

    let mut argv: Vec<std::ffi::OsString> = vec!["cas".into()];
    argv.extend(args.iter().cloned());
    lifecycle_test_hooks().parse_cli(argv).expect("relaunch arguments parse as `cas factory daemon`");

    assert_eq!(flag_values(&args, "--worker-host"), ["cas-owner-train"]);
    let worker_jsons = flag_values(&args, "--worker-spec-json");
    assert_eq!(worker_jsons.len(), 2, "{args:?}");
    let missing = std::path::PathBuf::from("/nonexistent/cas-a5c0/config.toml");
    let sources = cas_factory::spec_resolver::ConfigSources {
        worker_spec_jsons: worker_jsons,
        user_config: Some(missing.clone()),
        project_config: Some(missing.clone()),
        ..Default::default()
    };
    let resolved = cas_factory::spec_resolver::resolve_specs(2, sources).unwrap();
    for (got, want) in resolved.iter().zip(&config.factory_config.resolved_worker_specs) {
        assert_eq!(
            (&got.name, got.cli, &got.model, got.effort, &got.config_dir),
            (&want.name, want.cli, &want.model, want.effort, &want.config_dir)
        );
    }

    let supervisor_json = flag_values(&args, "--supervisor-spec-json");
    assert_eq!(supervisor_json.len(), 1, "{args:?}");
    let sources = cas_factory::spec_resolver::ConfigSources {
        supervisor_spec_json: supervisor_json.into_iter().next(),
        user_config: Some(missing.clone()),
        project_config: Some(missing),
        ..Default::default()
    };
    let supervisor = cas_factory::spec_resolver::resolve_supervisor_spec(sources).unwrap();
    let want = config.factory_config.resolved_supervisor_spec.as_ref().unwrap();
    assert_eq!(
        (supervisor.cli, &supervisor.model, supervisor.effort),
        (want.cli, &want.model, want.effort)
    );
}
