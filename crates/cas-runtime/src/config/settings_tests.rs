use super::*;

/// cas-0bf4: defaults for the two resource-contention knobs must stay
/// stable — they ship as the on-by-default mitigation for factory
/// worker wedges. A careless refactor that flipped `nice_cargo` to
/// `false` or `cargo_build_jobs` to `""` would silently disable the
/// cap on every new install.
#[test]
fn factory_config_defaults_cargo_contention_knobs() {
    let fc = FactoryConfig::default();
    assert_eq!(
        fc.cargo_build_jobs, "auto",
        "cargo_build_jobs default must be 'auto' so cas-pty computes the cap"
    );
    assert!(
        fc.nice_cargo,
        "nice_cargo default must be true so workers run niced relative to supervisor"
    );
    assert_eq!(
        fc.max_concurrent_builders, 4,
        "max_concurrent_builders default must keep the fleet at four builders"
    );
    assert_eq!(fc.message_max_chars, 1200);
    assert_eq!(fc.message_max_chars_escalation, 2500);
    assert_eq!(fc.note_max_chars, 1500);
    assert!(fc.retired_keys().is_empty());
}

/// Round-trip: a persisted config with no factory section deserializes
/// to the same defaults as `Default::default()`. Guards against a
/// future serde attribute mismatch that would change read-vs-default
/// divergence (the classic "silent config drift" bug).
#[test]
fn factory_config_roundtrips_through_toml_empty_section() {
    let toml_str = "[factory]\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(
        fc.cargo_build_jobs,
        FactoryConfig::default().cargo_build_jobs
    );
    assert_eq!(fc.nice_cargo, FactoryConfig::default().nice_cargo);
    assert_eq!(
        fc.max_concurrent_builders,
        FactoryConfig::default().max_concurrent_builders
    );
    assert_eq!(
        fc.stall_threshold_secs,
        FactoryConfig::default().stall_threshold_secs
    );
    assert_eq!(fc.stall_after_secs, 600);
    assert_eq!(
        fc.epic_base_branch,
        FactoryConfig::default().epic_base_branch
    );
    assert_eq!(fc.epic_base_branch, None);
    assert_eq!(fc.target_cache_high_watermark_percent, 85);
    assert_eq!(fc.target_cache_low_watermark_percent, 75);
    assert_eq!(fc.target_cache_min_idle_secs, 7200);
    assert_eq!(fc.target_cache_retention_count, 1);
    assert_eq!(fc.message_max_chars, 1200);
    assert_eq!(fc.message_max_chars_escalation, 2500);
    assert_eq!(fc.note_max_chars, 1500);
    assert!(fc.retired_keys().is_empty());
}

#[test]
fn factory_target_cache_policy_is_configurable() {
    let toml_str = "[factory]\ntarget_cache_high_watermark_percent = 90\ntarget_cache_low_watermark_percent = 70\ntarget_cache_min_idle_secs = 7200\ntarget_cache_retention_count = 2\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.target_cache_high_watermark_percent, 90);
    assert_eq!(fc.target_cache_low_watermark_percent, 70);
    assert_eq!(fc.target_cache_min_idle_secs, 7200);
    assert_eq!(fc.target_cache_retention_count, 2);
}

#[test]
fn factory_build_concurrency_cap_is_configurable() {
    let toml_str = "[factory]\nmax_concurrent_builders = 6\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.max_concurrent_builders, 6);
}

/// cas-fd0a: a config file written before the retirement still loads with the
/// retired sweep keys; they are recognised, ignored and never written back.
#[test]
fn retired_merge_sweep_keys_load_and_are_dropped_on_save() {
    let toml_str = "[factory]\nmerge_sweep = false\nmerge_sweep_timeout_secs = 42\n\
                        merge_sweep_quiet_secs = 0\nrelease_gate_home_dir = \"/srv/gate\"\n\
                        merge_sweep_command = \"pnpm test:ci\"\nmerge_sweep_cwd = \"web\"\n\
                        max_concurrent_builders = 6\n\
                        [factory.merge_sweep_env]\nSYNC_PUSH_POSTGRES_URL = \"postgres://u:hunter2@db/t\"\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("an old config with sweep keys still loads");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.max_concurrent_builders, 6, "the other settings survive");
    assert_eq!(
        fc.retired_keys(),
        vec![
            "merge_sweep",
            "merge_sweep_timeout_secs",
            "merge_sweep_quiet_secs",
            "release_gate_home_dir",
            "merge_sweep_command",
            "merge_sweep_cwd",
            "merge_sweep_env",
        ]
    );
    let saved = toml::to_string(fc).unwrap();
    assert!(!saved.contains("merge_sweep"), "{saved}");
    assert!(!saved.contains("release_gate_home_dir"), "{saved}");
    assert!(
        !format!("{fc:?}").contains("hunter2"),
        "values are never kept"
    );
}

#[test]
fn worker_build_jobs_alias_is_configurable() {
    let toml_str = "[factory]\nworker_build_jobs = \"3\"\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.cargo_build_jobs, "3");
}

/// cas-b538: configs saved before the Neon default froze `["vercel"]` and
/// `["*vercel*"]`; they now read as the current default, which is no
/// longer written out. An operator's own list stays as set.
#[test]
fn frozen_pre_neon_worker_deny_lists_read_as_the_current_default() {
    let parse = |toml_str: &str| -> FactoryConfig {
        let mut parsed: std::collections::HashMap<String, FactoryConfig> =
            toml::from_str(toml_str).expect("valid toml");
        parsed.remove("factory").expect("section present")
    };
    let frozen = parse(
        "[factory]\nworker_denied_clis = [\"vercel\"]\nworker_denied_mcp_tools = [\"*vercel*\"]\n",
    );
    assert_eq!(frozen.worker_denied_clis, default_worker_denied_clis());
    assert_eq!(
        frozen.worker_denied_mcp_tools,
        default_worker_denied_mcp_tools()
    );
    let saved = toml::to_string(&frozen).unwrap();
    assert!(!saved.contains("worker_denied"), "{saved}");

    let custom = parse("[factory]\nworker_denied_clis = [\"gh\"]\nworker_denied_mcp_tools = []\n");
    assert_eq!(custom.worker_denied_clis, ["gh"]);
    assert!(custom.worker_denied_mcp_tools.is_empty());
}

/// cas-9829: `stall_threshold_secs` defaults to a few minutes
/// (`cas_factory::DEFAULT_STALL_THRESHOLD_SECS`) and is overridable via
/// `.cas/config.toml`. A regression that silently ignored the TOML
/// value would leave every operator stuck with the default, unable to
/// tune stall detection for their workload.
#[test]
fn factory_config_stall_threshold_secs_configurable() {
    let toml_str = "[factory]\nstall_threshold_secs = 120\nstall_after_secs = 42\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.stall_threshold_secs, 120);
    assert_eq!(fc.stall_after_secs, 42);
    assert_eq!(
        FactoryConfig::default().stall_threshold_secs,
        cas_factory::DEFAULT_STALL_THRESHOLD_SECS
    );
}

#[test]
fn factory_config_context_recycle_threshold_is_configurable() {
    let toml_str =
        "[factory]\ncontext_recycle_threshold_percent = 90\nrestart_worker_between_tasks = true\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.context_recycle_threshold_percent, 90);
    assert!(fc.restart_worker_between_tasks);
    assert!(!FactoryConfig::default().restart_worker_between_tasks);
    let legacy: FactoryConfig = toml::from_str("").unwrap();
    assert!(!legacy.restart_worker_between_tasks);
    assert_eq!(
        FactoryConfig::default().context_recycle_threshold_percent,
        80
    );
}

#[test]
fn factory_config_delivery_stalled_thresholds_are_configurable() {
    let toml_str =
        "[factory]\ndelivery_stalled_priority_secs = 45\ndelivery_stalled_normal_secs = 120\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.delivery_stalled_priority_secs, 45);
    assert_eq!(fc.delivery_stalled_normal_secs, 120);
    assert_eq!(
        FactoryConfig::default().delivery_stalled_priority_secs,
        5 * 60,
        "cas-badb: an unread message escalates within five minutes"
    );
    assert_eq!(
        FactoryConfig::default().delivery_stalled_normal_secs,
        5 * 60
    );
}

/// cas-7199 / cas-a487: `[factory] strict_cli` defaults to `false`
/// (fall back to Claude with a warning) and is overridable to `true`
/// (bail instead of falling back on a missing Codex install/login).
#[test]
fn factory_config_strict_cli_configurable() {
    assert!(!FactoryConfig::default().strict_cli);

    let toml_str = "[factory]\nstrict_cli = true\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert!(fc.strict_cli);
}

/// cas-b082: `epic_base_branch` defaults to `None` (repo default branch)
/// and is overridable via `.cas/config.toml` — staging-first shops set
/// `epic_base_branch = "staging"` so epic auto-branch creation and
/// worker-spawn base resolution stop needing a manual
/// `git branch -f epic/... origin/staging` correction after the fact.
#[test]
fn factory_config_epic_base_branch_configurable() {
    let toml_str = "[factory]\nepic_base_branch = \"staging\"\n";
    let parsed: std::collections::HashMap<String, FactoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let fc = parsed.get("factory").expect("section present");
    assert_eq!(fc.epic_base_branch.as_deref(), Some("staging"));
    assert_eq!(FactoryConfig::default().epic_base_branch, None);
}

#[test]
fn staging_config_defaults_to_one_gib_threshold() {
    let sc = StagingConfig::default();
    assert_eq!(
        sc.tmpfs_warning_threshold_bytes,
        DEFAULT_TMPFS_WARNING_THRESHOLD_BYTES
    );
    assert_eq!(sc.staging_dir, None);
    assert_eq!(sc.scratch_root, None);
}

#[test]
fn staging_config_roundtrips_staging_dir_and_threshold() {
    let toml_str = "[staging]\nstaging_dir = \"/mnt/durable/cas-staging\"\nscratch_root = \"/mnt/durable/cas-scratch\"\ntmpfs_warning_threshold_bytes = 2048\n";
    let parsed: std::collections::HashMap<String, StagingConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let sc = parsed.get("staging").expect("section present");
    assert_eq!(sc.staging_dir.as_deref(), Some("/mnt/durable/cas-staging"));
    assert_eq!(sc.scratch_root.as_deref(), Some("/mnt/durable/cas-scratch"));
    assert_eq!(sc.tmpfs_warning_threshold_bytes, 2048);
}

#[test]
fn staging_config_accepts_large_artifact_dir_alias() {
    let toml_str = "[staging]\nlarge_artifact_dir = \"/mnt/datacube/staging\"\n";
    let parsed: std::collections::HashMap<String, StagingConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let sc = parsed.get("staging").expect("section present");
    assert_eq!(sc.staging_dir.as_deref(), Some("/mnt/datacube/staging"));
    assert_eq!(
        sc.tmpfs_warning_threshold_bytes,
        DEFAULT_TMPFS_WARNING_THRESHOLD_BYTES
    );
}

/// `Config::configured_epic_base_branch` is the shared read path used by
/// both epic-branch creation and worker-spawn base resolution — assert
/// it actually reads the TOML-persisted value end to end (not just that
/// `FactoryConfig` deserializes correctly in isolation).
#[test]
fn configured_epic_base_branch_reads_persisted_toml_value() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nepic_base_branch = \"staging\"\n",
    )
    .unwrap();

    assert_eq!(
        crate::config::Config::configured_epic_base_branch(temp.path()),
        Some("staging".to_string())
    );
}

/// No `.cas/config.toml` at all (fresh repo) must resolve to `None`, not
/// error — callers fall back to `GitOperations::default_branch()`.
#[test]
fn configured_epic_base_branch_none_when_config_absent() {
    let temp = tempfile::TempDir::new().unwrap();
    assert_eq!(
        crate::config::Config::configured_epic_base_branch(temp.path()),
        None
    );
}

/// cas-39f5: the `[memory]` section must default `session_learn_auto`
/// to `false`. A regression that flips the default to `true` would
/// silently start spending Haiku tokens on every `Stop` hook in every
/// install — exactly the failure mode the kill-switch was designed
/// to prevent. Round-trip an empty `[memory]` section to confirm the
/// serde default, and parse the explicit-true form to confirm the
/// opt-in path still works.
#[test]
fn memory_config_defaults_session_learn_auto_off() {
    let default_cfg = MemoryConfig::default();
    assert!(
        !default_cfg.session_learn_auto,
        "MemoryConfig::default().session_learn_auto must be false — the \
             v1 rollout is opt-in. Flipping this default is the wrong way to \
             enable session-learn; users must set the flag in .cas/config.toml."
    );
    assert_eq!(default_cfg.session_learn_min_turns, 10);
    assert_eq!(default_cfg.session_learn_min_minutes, 120);
}

#[test]
fn memory_config_roundtrips_through_toml_empty_section() {
    let toml_str = "[memory]\n";
    let parsed: std::collections::HashMap<String, MemoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let mc = parsed.get("memory").expect("section present");
    assert!(
        !mc.session_learn_auto,
        "empty [memory] section must deserialize with session_learn_auto = false"
    );
    assert_eq!(mc.session_learn_min_turns, 10);
    assert_eq!(mc.session_learn_min_minutes, 120);
}

#[test]
fn memory_config_roundtrips_explicit_opt_in() {
    let toml_str = "[memory]\nsession_learn_auto = true\n";
    let parsed: std::collections::HashMap<String, MemoryConfig> =
        toml::from_str(toml_str).expect("valid toml");
    let mc = parsed.get("memory").expect("section present");
    assert!(
        mc.session_learn_auto,
        "explicit session_learn_auto = true must deserialize as opt-in"
    );
}

/// Round-trip via TOML deserialization for the new `Option<String>`
/// top-level `harness` field (cas-fbac). Explicit values at every level
/// (top-level + both role overrides) must survive the String -> Option
/// type change unchanged.
#[test]
fn harness_for_role_toml_roundtrip() {
    let toml_str = r#"
[llm]
harness = "codex"

[llm.supervisor]
harness = "claude"

[llm.worker]
harness = "codex"
"#;
    #[derive(serde::Deserialize)]
    struct Wrapper {
        llm: LlmConfig,
    }
    let parsed: Wrapper = toml::from_str(toml_str).expect("valid toml");
    let llm = parsed.llm;
    assert_eq!(
        llm.harness_for_role("supervisor"),
        "claude",
        "supervisor harness override must survive TOML deserialization"
    );
    assert_eq!(
        llm.harness_for_role("worker"),
        "codex",
        "worker harness override must survive TOML deserialization"
    );
    // Top-level fallback still works after round-trip
    assert_eq!(
        llm.harness_for_role("orchestrator"),
        "codex",
        "top-level harness must survive TOML deserialization"
    );
}

/// Unset harnesses survive serialization without becoming explicit pins.
#[test]
fn harness_empty_config_roundtrips_to_claude_for_both_roles() {
    let llm = LlmConfig::default();
    let serialized = toml::to_string(&llm).expect("serialize default LlmConfig");
    assert!(
        !serialized.contains("harness"),
        "unset top-level harness must be omitted from serialized TOML \
             (skip_serializing_if), not written as an explicit value; got:\n{serialized}"
    );

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Wrapper {
        llm: LlmConfig,
    }
    let wrapped = toml::to_string(&Wrapper { llm }).expect("serialize wrapped LlmConfig");
    let parsed: Wrapper = toml::from_str(&wrapped).expect("deserialize round-tripped TOML");
    let llm = parsed.llm;

    assert_eq!(
        llm.harness_for_role("worker"),
        "claude",
        "round-tripped empty config must retain the worker default"
    );
    assert_eq!(
        llm.harness_for_role("supervisor"),
        "claude",
        "round-tripped empty config: supervisor must stay on the literal claude default"
    );
}

// ── cas-05e3 / cas-fbac: stock worker default ───────────────────────────

/// Empty config → the stock harness, and a model alone names its harness.
/// `cas_factory::resolve_workers` owns the model and effort.
#[test]
// pin: Stock worker routing is a shipped compatibility policy; empty config must retain this harness.
fn worker_stock_default_kicks_in_when_nothing_configured() {
    let llm = LlmConfig::default();
    assert_eq!(
        llm.harness_for_role("worker"),
        STOCK_WORKER_HARNESS,
        "empty config must resolve worker harness to the stock default"
    );
    let codex = cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex);
    for source in ["harness = 'codex'".to_string(), "[worker]\nharness = 'codex'".to_string(), format!("[worker]\nmodel = '{codex}'")] {
        let llm: LlmConfig = toml::from_str(&source).unwrap();
        assert_eq!(llm.harness_for_role("worker"), "codex");
    }
}

/// The stock harness is a worker-only default; an empty config must leave the
/// supervisor on Claude.
#[test]
fn supervisor_does_not_receive_worker_stock_default() {
    let llm = LlmConfig::default();
    assert_eq!(
        llm.harness_for_role("supervisor"),
        "claude",
        "supervisor harness must stay \"claude\" on empty config — stock is worker-only"
    );
}

/// cas-499c (operator ruling): the tree-sitter symbol index is ON by default. It had never
/// run on any install because this defaulted to false, so `code_search` was permanently a
/// stub. Flipping it back would silently re-disable the feature for every new install.
#[test]
fn code_config_is_enabled_by_default() {
    assert!(CodeConfig::default().enabled);
}

/// A persisted config that omits `enabled` (or omits `[code]` entirely) must also resolve
/// to on — a `#[serde(default)]` on the bool would quietly resolve to false instead.
#[test]
fn code_config_enabled_defaults_on_when_absent_from_toml() {
    let parsed: std::collections::HashMap<String, CodeConfig> =
        toml::from_str("[code]\n").expect("valid toml");
    assert!(
        parsed.get("code").expect("section present").enabled,
        "an empty [code] section must resolve enabled=true"
    );

    let with_other_keys: std::collections::HashMap<String, CodeConfig> =
        toml::from_str("[code]\ndebounce_ms = 750\n").expect("valid toml");
    assert!(
        with_other_keys
            .get("code")
            .expect("section present")
            .enabled
    );

    // And an explicit opt-out is still honoured.
    let opted_out: std::collections::HashMap<String, CodeConfig> =
        toml::from_str("[code]\nenabled = false\n").expect("valid toml");
    assert!(!opted_out.get("code").expect("section present").enabled);
}
