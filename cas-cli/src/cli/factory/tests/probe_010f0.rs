use super::*;

#[test]
fn probe_unknown_default_cas_010f0() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let host = env.home().join(".cas");
    std::fs::create_dir_all(&host).unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let show = |r: Result<String, String>| r.unwrap_or_else(|e| format!("REFUSED {}", e.chars().take(150).collect::<String>()));
    for (harness, model) in [("claude", "claude-opus-9-9"), ("claude", "claude-nova-7"), ("claude", "claude-opus-9-9-preview"), ("claude", "nova-7"), ("codex", "gpt-9-nova"), ("codex", "nova-7"), ("agy", "gemini-9-nova")] {
        for with_harness in [true, false] {
            let h = if with_harness { format!("harness = \"{harness}\"\n") } else { String::new() };
            std::fs::write(host.join("config.toml"), format!("[llm.worker]\n{h}model = \"{model}\"\n[llm.supervisor]\n{h}model = \"{model}\"\n")).unwrap();
            let llm = Config::load(&root).unwrap().llm();
            let mut sources = ConfigSources { project_config: Some(root.join("config.toml")), ..Default::default() };
            let fmt = |s: &cas_mux::WorkerSpec| format!("{:?} {:?} {:?}", s.cli, s.model, s.effort);
            let worker = resolve_initial_worker_specs(1, &sources, &llm).map(|s| fmt(&s[0])).map_err(|e| e.to_string());
            let mcp = crate::mcp::tools::service::factory_ops::build_spawn_spec_json_with_project_config(None, None, None, Some(root.join("config.toml")));
            let (args, _, _) = apply_config_cli_defaults(&parse_factory_flags(&[]), Some(&root));
            let mut sup = |cli: Option<&str>| {
                sources.cli_flag = cli.map(|c| parse_supervisor_cli(c).unwrap());
                resolve_supervisor_spec(sources.clone()).map_err(|e| e.to_string())
                    .and_then(|mut s| normalize_supervisor_spec(&mut s, &sources).map(|()| fmt(&s)).map_err(|e| e.to_string()))
            };
            println!("PROBE {harness}/{model} harness_set={with_harness}");
            println!("  worker cli : {}", show(worker));
            println!("  worker mcp : {}", show(mcp));
            println!("  super noflag: {}", show(sup(None)));
            println!("  super cli={:?}: {}", args.supervisor_cli, show(sup(args.supervisor_cli.as_deref())));
        }
    }
    panic!("probe output above");
}
