use crate::config::meta::registry::ConfigRegistry;
use crate::config::meta::types::{ConfigMeta, ConfigType, Constraint};

// gate-audit[input]: Registers configuration documentation containing refusal examples; it makes no request decision.
pub(super) fn register_coordination_lease_telemetry_and_missing(registry: &mut ConfigRegistry) {
    // Runtime FactoryConfig fields must also be discoverable and settable.
    for (key, name, description, value_type, default, constraint) in [
        ("factory.design_review_bug_threshold", "Epic Design Review Bug Threshold",
         "Pause starts and spawns on an epic after this many stakeholder-reported P0/P1 Bug tasks within design_review_window_hours; the operator lifts the pause with a reason.",
         ConfigType::Int, "5", Constraint::Range(1, 1000)),
        ("factory.design_review_window_hours", "Epic Design Review Window",
         "Rolling window in hours, measured from report task creation. Only Bug tasks labelled stakeholder-reported with P0/P1 count, including closed reports.",
         ConfigType::Int, "48", Constraint::Range(1, 8760)),
        ("factory.autostaff.enabled", "Daemon Autostaff",
         "The factory daemon keeps up to autostaff.max_workers fresh workers busy on eligible ready tasks, without supervisor action. Each spawn sends the supervisor a receipt; a morning line goes to the operator at 7 AM local.",
         ConfigType::Bool, "false", Constraint::None),
        ("factory.autostaff.max_workers", "Autostaff Worker Cap",
         "Live plus booting workers in this factory session that autostaff fills up to.",
         ConfigType::Int, "6", Constraint::Range(0, 255)),
        ("factory.autostaff.max_priority", "Autostaff Maximum Priority",
         "Highest priority number autostaff staffs: 1 means P0 and P1.",
         ConfigType::Int, "1", Constraint::Range(0, 4)),
        ("factory.autostaff.require_github_issue", "Autostaff Requires GitHub Issue",
         "Only staff tasks whose title, description, design, acceptance criteria or external ref cites a GitHub issue.",
         ConfigType::Bool, "true", Constraint::None),
        ("factory.autostaff.bugs_only", "Autostaff Bugs Only",
         "Only staff Bug tasks; features, epics and spikes wait for the operator.",
         ConfigType::Bool, "true", Constraint::None),
        ("factory.autostaff.target", "Autostaff Target Branch",
         "Branch a task's work target must name; tasks targeting epic or missing branches are never staffed.",
         ConfigType::String, "main", Constraint::NotEmpty),
        ("factory.autostaff.cli", "Autostaff Worker CLI",
         "Harness for autostaffed workers; empty uses the session default.",
         ConfigType::String, "", Constraint::None),
        ("factory.autostaff.model", "Autostaff Worker Model",
         "Model for autostaffed workers; empty uses the session default.",
         ConfigType::String, "", Constraint::None),
        ("factory.autostaff.effort", "Autostaff Worker Effort",
         "Reasoning effort for autostaffed workers; empty uses the session default.",
         ConfigType::String, "", Constraint::None),
        ("factory.focus_mode", "Operator Focus",
         "Operator intent inherited by every worker and reviewer brief, for example visible chunks first.",
         ConfigType::String, "", Constraint::None),
        ("factory.slot_id", "Cloud Supervisor Slot",
         "Stable Cloud reader slot override. Empty derives the slot from machine id, canonical project id, supervisor role and factory session. Use an override to retain a slot across different factory sessions or machines; sharing an override intentionally supersedes the earlier registration.",
         ConfigType::String, "", Constraint::None),
        ("factory.warn_stale_assignment", "Warn on Stale Worker Assignment",
         "Warn when assigning a task to a worker whose worktree is behind its sync target.",
         ConfigType::Bool, "true", Constraint::None),
        ("factory.block_stale_assignment", "Block Stale Worker Assignment",
         "Refuse assignment when a worker is behind its sync target by stale_threshold_commits or more.",
         ConfigType::Bool, "true", Constraint::None),
        ("factory.stale_threshold_commits", "Stale Worktree Commit Threshold",
         "Number of commits behind the sync target that triggers stale assignment blocking.",
         ConfigType::Int, "1", Constraint::Min(0)),
        ("factory.stall_threshold_secs", "Worker Activity Stall Threshold",
         "Seconds without observable worker activity before reporting a stall despite a fresh heartbeat.",
         ConfigType::Int, "300", Constraint::Min(0)),
        ("factory.restart_worker_between_tasks", "Restart Worker Between Tasks",
         "Start a fresh worker conversation between queued tasks, retaining its name, worktree and launch recipe. Applies to newly selected handoffs; context-used notices work either way.",
         ConfigType::Bool, if crate::config::DEFAULT_RESTART_WORKER_BETWEEN_TASKS { "true" } else { "false" }, Constraint::None),
        ("factory.context_recycle_threshold_percent", "Worker Context Recycle Threshold",
         "Context occupancy percentage at which a worker is asked to checkpoint and restart on its task, receives measured-usage MCP notices, and idle status recommends recycling; requires a harness-reported context window (200,000 input tokens when unknown). Claude workers are asked by 320,000 input tokens at the latest, before Claude compacts. Unknown accounting is labeled unknown.",
         ConfigType::Int, "80", Constraint::Range(1, 100)),
        ("factory.stall_after_secs", "Supervisor Silence Threshold",
         "Seconds of supervisor MCP silence before actionable focused-epic state produces a forward-motion wake.",
         ConfigType::Int, "600", Constraint::Min(0)),
        ("factory.active_check_secs", "Active-Work Check Interval",
         "Seconds between supervisor checks while factory work is active. The daemon arms the check with the first open work and retires it when the last ends; 0 arms none and values under 60 run as 60.",
         ConfigType::Int, "0", Constraint::Min(0)),
        ("factory.delivery_stalled_priority_secs", "Priority Message Delivery Threshold",
         "Seconds before an unread critical or high-priority coordination message produces a delivery-stalled notice.",
         ConfigType::Int, "300", Constraint::Min(0)),
        ("factory.delivery_stalled_normal_secs", "Normal Message Delivery Threshold",
         "Seconds before an unread normal-priority coordination message produces a delivery-stalled notice.",
         ConfigType::Int, "300", Constraint::Min(0)),
        ("factory.strict_cli", "Require Requested Worker CLI",
         "Refuse fallback to another harness when the requested Codex CLI is unavailable; also enabled by --strict-cli.",
         ConfigType::Bool, "false", Constraint::None),
        ("factory.release_train", "Release Train",
         "Retired compatibility setting. Always false; deliveries target main through the merge queue.",
         ConfigType::Bool, "false", Constraint::None),
        ("factory.target_cache_high_watermark_percent", "Cargo Cache High Watermark",
         "Filesystem usage percentage that signals factory Cargo cache pressure.",
         ConfigType::Int, "85", Constraint::Range(0, 100)),
        ("factory.target_cache_low_watermark_percent", "Cargo Cache Cleanup Watermark",
         "Stop cache cleanup once projected filesystem usage reaches this percentage.",
         ConfigType::Int, "75", Constraint::Range(0, 100)),
        ("factory.target_cache_min_idle_secs", "Cargo Cache Minimum Idle Time",
         "Preserve caches and previews written more recently than this many seconds during explicit garbage collection.",
         ConfigType::Int, "7200", Constraint::Min(0)),
        ("factory.target_cache_retention_count", "Warm Cargo Cache Retention",
         "Number of newest stale worker caches retained warm, also bounding parked deliveries with warm target/debug caches.",
         ConfigType::Int, "1", Constraint::Min(0)),
    ] {
        registry.register(ConfigMeta {
            key,
            section: "factory",
            name,
            description,
            value_type,
            default,
            constraint,
            advanced: true,
            requires_feature: None,
            keywords: &["factory", "worker", "resources"],
            use_cases: &["Tune factory runtime behavior for this project"],
        });
    }
    registry.register(ConfigMeta {
        key: "factory.auto_route_builds", section: "factory", name: "Route Build Overflow to Peers",
        description: "When spawn admission is saturated, ask a fresh same-account, same-repo peer with free slots to staff a new task. Disable to release existing routes to local admission.",
        value_type: ConfigType::Bool, default: "true", constraint: Constraint::None,
        advanced: false, requires_feature: None,
        keywords: &["factory", "build", "capacity", "peer", "routing"],
        use_cases: &["Place build work on another machine when local builders are busy"],
    });
    registry.register(ConfigMeta {
        key: "factory.nice_cargo",
        section: "factory",
        name: "Lower Worker Scheduling Priority",
        description: "Run factory workers with nice -n 10 so Cargo builds leave the supervisor responsive. Disable for single-worker sessions or benchmarking.",
        value_type: ConfigType::Bool,
        default: "true",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "worker", "cargo", "nice", "priority"],
        use_cases: &["Keep the supervisor responsive during worker builds"],
    });
    registry.register(ConfigMeta {
        key: "factory.commander_mirror_enabled",
        section: "factory",
        name: "Supervisor Reply Mirroring",
        description: "Operator-only automatic supervisor reply capture in local history, independent of prior messages or supervisor status. False opts out; re-enabling excludes disabled-period replies. Terminal questions and explicit operator messages remain recorded. Cloud requires enrollment.",
        value_type: ConfigType::Bool,
        default: "true",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "operator", "commander", "mirror", "privacy"],
        use_cases: &["See supervisor replies without first sending a message", "Opt out of automatic supervisor reply capture"],
    });
    for (key, harness, name) in [
        ("harness.agy.transport", "agy", "Antigravity Transport"),
        ("harness.opencode.transport", "opencode", "OpenCode Transport"),
    ] {
        registry.register(ConfigMeta {
            key, section: "harness", name,
            description: "How Cassy drives this harness: pty reads and types into its terminal screen, acp speaks the Agent Client Protocol to the installed CLI. Applies to agents started after the change.",
            value_type: ConfigType::String,
            default: cas_types::harness_transport::TransportKind::default_for(harness).as_str(),
            constraint: Constraint::OneOf(vec!["pty".into(), "acp".into()]), advanced: true, requires_feature: None,
            keywords: &["harness", "transport", "acp", "antigravity", "opencode"],
            use_cases: &["Run this harness in its terminal instead of using ACP"],
        });
    }
    for (key, name, description, value_type, default) in [
        ("factory.claude.remote_control", "Claude Supervisor Remote Control", "Opt in to Claude Remote Control for the supervisor only. Workers remain network-quiet. Requires installed CLI support.", ConfigType::Bool, "false"),
        ("factory.claude.fallback_model", "Claude Overload Fallback Model", "Explicit Claude fallback model for workers and supervisor. Empty clears it. Requires installed CLI support; model availability is resolved by Claude.", ConfigType::String, ""),
    ] {
        registry.register(ConfigMeta {
            key, section: "factory", name, description, value_type, default,
            constraint: Constraint::None, advanced: false, requires_feature: None,
            keywords: &["factory", "claude", "remote", "fallback", "model"],
            use_cases: &["Configure supported Claude launch options"],
        });
    }
    for (key, name, description, value_type, default) in [
        ("factory.gateway.enabled", "Home-Gateway Transport", "Route supervisors and workers through the home gateway without local OAuth logins. Inherits ~/.cas/config.toml unless overridden per project; fails closed when unreachable.", ConfigType::Bool, "false"),
        ("factory.gateway.endpoint", "Home-Gateway Endpoint", "Hub base URL without /v1, usually set in the user-level ~/.cas/config.toml. Only loopback and tailnet hosts (100.64.0.0/10, *.ts.net) are accepted. Empty clears it.", ConfigType::String, ""),
        ("factory.gateway.key_file", "Home-Gateway Client Key File", "Path to the hub client key file, mode 0600. Only the path is stored; the key is read when a worker starts. Empty clears it.", ConfigType::String, ""),
        ("factory.gateway.dashboard", "Home-Gateway Dashboard", "User-level only. The hub's existing usage dashboard (CPA Manager Plus) base URL, read for Commander's hub account inventory. Loopback and tailnet hosts only. Empty clears it.", ConfigType::String, ""),
        ("factory.gateway.dashboard_key_file", "Home-Gateway Dashboard Key File", "User-level only. Path to the dashboard admin key file, mode 0600. Cassy uses it only for read-only requests and never sends it to Commander. Empty clears it.", ConfigType::String, ""),
    ] {
        registry.register(ConfigMeta {
            key, section: "factory", name, description, value_type, default,
            constraint: Constraint::None, advanced: true, requires_feature: None,
            keywords: &["factory", "worker", "gateway", "hub", "proxy", "transport"],
            use_cases: &["Route workers through the operator's own model hub"],
        });
    }
    registry.register(ConfigMeta {
        key: "factory.claude.worker_mcp", section: "factory",
        name: "Claude Worker MCP Scope",
        description: "cas_only uses a private strict CAS-only configuration (default). inherit loads native MCP scopes only when no supervisor-only MCP/environment denials exist; otherwise launch refuses. Supervisors and Codex are unchanged.",
        value_type: ConfigType::String, default: "cas_only",
        constraint: Constraint::OneOf(vec!["cas_only".into(), "inherit".into()]),
        advanced: false, requires_feature: None,
        keywords: &["factory", "claude", "worker", "mcp", "scope", "inherit"],
        use_cases: &["Let Claude workers use additional native MCP servers in this project"],
    });
    registry.register(ConfigMeta {
        key: "factory.claude.worker_sandbox", section: "factory",
        name: "Claude Worker OS Sandbox",
        description: "shadow (default) runs macOS Claude workers' Bash tool in the OS sandbox with the generated profile, and the write-containment text guards it replaces (H-22, H-28, H-29, H-33) only log would-deny counts; H-11, H-12, H-14 and H-16 still deny. off launches workers without the sandbox and the text guards enforce. Linux, supervisors and MCP are unchanged.",
        value_type: ConfigType::String, default: "shadow",
        constraint: Constraint::OneOf(vec!["shadow".into(), "off".into()]),
        advanced: false, requires_feature: None,
        keywords: &["factory", "claude", "worker", "sandbox", "seatbelt", "shadow"],
        use_cases: &["Turn the Claude worker OS sandbox off if it blocks normal work"],
    });
    // FACTORY SECTION
    // ============================================================
    for (key, name, description) in [
        ("factory.supervisor_only_mcp", "Supervisor-only MCP Servers", "Exact MCP server names excluded from worker project configuration, inherited Claude MCP scopes, native Codex servers and proxy connections. Supervisors retain them; empty keeps existing policy."),
        ("factory.supervisor_only_env", "Supervisor-only Environment", "Environment variable names removed from every worker, even when a project proxy grants them. Machine credential bootstrap cannot restore them. Supervisors retain them; empty keeps existing credential protections."),
        ("factory.worker_credential_env", "Worker Credential Environment", "Explicit environment names granted to every worker harness from the operator environment or existing credential-file/profile resolution. Missing names warn without refusing spawn; supervisor_only_env wins conflicts. Factory identity variables cannot be granted."),
    ] {
        registry.register(ConfigMeta {
            key, section: "factory", name, description,
            value_type: ConfigType::StringList, default: "", constraint: Constraint::None,
            advanced: false, requires_feature: None,
            keywords: &["factory", "worker", "supervisor", "mcp", "credentials", "environment"],
            use_cases: &["Keep deployment and production database access on the supervisor"],
        });
    }
    // cas-d757 (GH #1219): operator-authenticated CLIs and tools, denied to
    // factory workers by the pre-tool hook.
    for (key, name, default, description) in [
        ("factory.worker_denied_clis", "Worker-denied CLIs", "vercel,neonctl", "Operator-only. Executables a factory worker's shell may not run (matched on basename, through env/sudo/sh -c/npx-style wrappers), because without credentials they start a login that prompts the operator. The worker is told to ask the supervisor with a blocker. Supervisors are unaffected; empty disables the guard."),
        ("factory.worker_denied_mcp_tools", "Worker-denied MCP Tools", "*vercel*,*neon*", "Operator-only. MCP and connector tool-name patterns a factory worker may not call (case-insensitive; `*` matches any characters), including calls dispatched through mcp_execute. The worker is told to ask the supervisor with a blocker. Supervisors are unaffected; empty disables the guard."),
    ] {
        registry.register(ConfigMeta {
            key, section: "factory", name, description,
            value_type: ConfigType::StringList, default, constraint: Constraint::None,
            advanced: false, requires_feature: None,
            keywords: &["factory", "worker", "supervisor", "vercel", "auth", "deny", "mcp"],
            use_cases: &["Keep operator-authenticated CLIs such as vercel away from workers"],
        });
    }
    registry.register(ConfigMeta {
        key: "factory.write_roots",
        section: "factory",
        name: "Project Write Roots",
        description: "Operator-only. Directories outside the worktree where this project's supervisor and workers may create, edit and delete files. Set with `cas config set factory.write_roots \"/mnt/models,~/.gabber-support\"` (empty clears). Run from $HOME, it sets ~/.cas/config.toml, whose roots apply to every project alongside each project's own. Your Downloads folder (XDG_DOWNLOAD_DIR on Linux, else ~/Downloads) is always a root and needs no entry. Paths are canonicalized at set time; /, $HOME, its ancestors and anything containing or inside this project's .cas are refused (folders inside ~/.cas are allowed in the user-level list). Agents cannot change it.",
        value_type: ConfigType::StringList,
        default: "",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "write", "roots", "workspace", "outside", "directories", "operator"],
        use_cases: &[
            "Let agents in every project save into a model store or QA rig",
            "Let agents write systemd user units or request files in another repository",
        ],
    });
    registry.register(ConfigMeta {
        key: "factory.artifacts_root",
        section: "factory",
        name: "Durable Task Artifacts Root",
        description: "Real-disk parent for project-scoped durable proof. Workers write in their worktree, this root/<project-key>/<task-id>, or a harness scratchpad. Task briefs provide the exact directory; legacy flat evidence remains readable. Bare /tmp and stray home files are blocked.",
        value_type: ConfigType::String,
        default: "~/.cas/artifacts",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "artifacts", "proof", "durable", "workspace", "tmpfs"],
        use_cases: &[
            "Set to a durable volume such as /mnt/datacube/agent-scratch",
            "Leave unset to use ~/.cas/artifacts",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.codex_home",
        section: "factory",
        name: "Worker Codex Account",
        description: "Default Codex account directory for spawn_workers on this project and machine. Explicit batch or per-worker config_dir wins; otherwise this preference overrides inherited accounts and quota recommendations, including lane requests. Existing account paths, ~/ paths and aliases are supported. Empty uses the account recommender.",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "worker", "codex", "account", "home", "preference"],
        use_cases: &["Pin workers to the operator's chosen Codex account"],
    });

    registry.register(ConfigMeta {
        key: "factory.scratch_root",
        section: "factory",
        name: "Worker Build Scratch Root",
        description: "Absolute base for regenerable worker build output. When set, each factory worker's Cargo target lives at <root>/<project-key>/targets/<worktree> and published target baselines at <root>/<project-key>/build-cache, which must share one filesystem so seeding can hard-link. Empty keeps <worktree>/target and .cas/build-cache. Running workers move on respawn; rebuild the baseline with scripts/refresh-worker-build-cache.sh after changing it.",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "scratch", "target", "cargo", "build-cache", "disk", "drive", "cache"],
        use_cases: &[
            "Put worker Cargo targets and build-cache baselines on a dedicated scratch drive such as /mnt/rewind/cas",
            "Leave empty to keep targets inside each worker checkout",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.worker_local_gate",
        section: "factory",
        name: "Worker Local Gate",
        description: "Shell command a factory worker's push runs from the repository root before the push leaves the machine: the project's cheap local CI (lint plus touched tests), for example `pnpm ci:local`. A failure stops the push. Empty runs nothing.",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "worker", "push", "lint", "ci", "local", "gate", "pre-push"],
        use_cases: &[
            "Set to `pnpm ci:local` so lint and test failures stop at the worker instead of costing a CI run",
            "Leave empty when the project has no cheap local gate",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.release_command",
        section: "factory",
        name: "Release Command",
        description: "Command that cuts or promotes a release from the release train, run from the repository root on the train branch. The \"train ready to cut\" notice names it; Cassy never runs it. Empty names scripts/release.sh when the repository has one.",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "release", "train", "promotion", "cut", "staging"],
        use_cases: &[
            "Set to the staging-to-main promotion command in a project that releases by promotion",
            "Leave empty in a repository that has scripts/release.sh",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.supervisor_message_debounce_secs", section: "factory", name: "Supervisor Message Debounce",
        description: "Seconds to collect directed supervisor messages into one submitted turn.", value_type: ConfigType::Int, default: "20",
        constraint: Constraint::Range(0, 300), advanced: false, requires_feature: None,
        keywords: &["factory", "message", "wake", "cost"],
        use_cases: &["Bound directed-message wake latency and token cost"],
    });

    registry.register(ConfigMeta {
        key: "factory.supervisor_message_wakes_per_hour", section: "factory", name: "Supervisor Message Wake Cap",
        description: "Maximum wakes per sender and recipient in a rolling hour; further messages wait for another turn.", value_type: ConfigType::Int, default: "6",
        constraint: Constraint::Range(1, 1000), advanced: false, requires_feature: None,
        keywords: &["factory", "message", "wake", "cost"],
        use_cases: &["Bound directed-message wake latency and token cost"],
    });

    registry.register(ConfigMeta {
        key: "factory.supervisor_wake_input_budget", section: "factory", name: "Supervisor Latest-call Input Cap",
        description: "Optional latest-call input ceiling for idle-boundary supervisor clearing. When set it caps the percentage budget and applies when the model window is unknown. Unset ((default)): a known window uses the percentage alone and an unknown one uses 300000. 0 disables automatic clearing.", value_type: ConfigType::Int, default: "(default)",
        constraint: Constraint::Range(0, 100_000_000), advanced: false, requires_feature: None,
        keywords: &["factory", "supervisor", "context", "handoff", "clear", "cost"],
        use_cases: &["Clear supervisor context under measured prompt pressure without counting repeated cache reads"],
    });

    registry.register(ConfigMeta {
        key: "factory.supervisor_context_budget_percent", section: "factory", name: "Supervisor Context Budget Percent",
        description: "Share of the model's context window a supervisor turn may fill before the idle-boundary clear, so one value scales across 512K and 1M models. Claude supervisors are not cleared by size: Claude compacts by itself. Inherits ~/.cas/config.toml unless the project sets it.", value_type: ConfigType::Int, default: "80",
        constraint: Constraint::Range(1, 100), advanced: false, requires_feature: None,
        keywords: &["factory", "supervisor", "context", "window", "percent", "clear"],
        use_cases: &["Set one supervisor clear threshold per machine for every model window size"],
    });

    registry.register(ConfigMeta {
        key: "factory.message_max_chars",
        section: "factory",
        name: "Agent Message Character Cap",
        description: "Reject ordinary coordination message bodies longer than this many characters. Store detailed evidence under [factory] artifacts_root/<project-key>/<task-id>/ and send its path with a short summary.",
        value_type: ConfigType::Int,
        default: "1200",
        constraint: Constraint::Range(1, 1_000_000),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "message", "coordination", "cap", "characters", "traffic"],
        use_cases: &["Keep ordinary worker-to-worker traffic compact", "Raise the cap only when a project has a specific short-message need"],
    });

    registry.register(ConfigMeta {
        key: "factory.message_max_chars_escalation",
        section: "factory",
        name: "Escalation Message Character Cap",
        description: "Reject blocker and merge-request coordination message bodies longer than this many characters. These escalation types receive structured CAS envelopes and have a larger default budget.",
        value_type: ConfigType::Int,
        default: "2500",
        constraint: Constraint::Range(1, 1_000_000),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "message", "blocker", "merge", "escalation", "cap"],
        use_cases: &["Allow concise blocker evidence and merge receipts", "Keep escalations bounded while preserving their structured context"],
    });

    registry.register(ConfigMeta {
        key: "factory.note_max_chars",
        section: "factory",
        name: "Task Note Character Cap",
        description: "Reject appended task notes longer than this many characters. Store detailed evidence under [factory] artifacts_root/<project-key>/<task-id>/ and send the path with a short summary.",
        value_type: ConfigType::Int,
        default: "4000",
        constraint: Constraint::Range(1, 1_000_000),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "task", "notes", "cap", "characters", "traffic"],
        use_cases: &["Keep task timelines readable", "Use supervisor review overrides for durable discovery or decision evidence"],
    });

    registry.register(ConfigMeta {
        key: "factory.max_workers",
        section: "factory",
        name: "Maximum Workers",
        description: "In project config, limits this project's live workers. In ~/.cas/config.toml, limits all live workers on the machine (default 8). Spawn admission and advertised peer capacity honor both limits, counting current heartbeats and live harness processes.",
        value_type: ConfigType::Int,
        default: "8",
        constraint: Constraint::Range(1, 256),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "workers", "routing", "capacity"],
        use_cases: &["Keep task placement within the host's worker capacity"],
    });

    registry.register(ConfigMeta {
        key: "factory.max_concurrent_builders",
        section: "factory",
        name: "Maximum Concurrent Builders",
        description: "Builder cap for worker compile checks and targeted tests, enforced with OS slot locks. spawn_workers also checks configured PSI/memory pressure, or the load ratio when PSI is unavailable; force=true overrides only the spawn-time soft guard.",
        value_type: ConfigType::Int,
        default: "4",
        constraint: Constraint::Range(1, 256),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "cargo", "build", "concurrency", "load", "workers"],
        use_cases: &[
            "Keep a shared 32-core host at four concurrent builders",
            "Raise the cap only when the host has spare CPU capacity",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.build_guard.max_load_ratio",
        section: "factory",
        name: "Fallback Maximum Load Ratio",
        description: "Positive finite load/CPU ceiling when neither CPU PSI nor measured CPU utilisation is available. On macOS this is a fallback if native CPU sampling fails. Memory thresholds remain independent.",
        value_type: ConfigType::Float,
        default: "1.0",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "cargo", "build", "admission", "pressure", "load", "memory"],
        use_cases: &["Tune build admission on a shared host without changing builder slots"],
    });

    registry.register(ConfigMeta {
        key: "factory.build_guard.max_cpu_pressure_percent",
        section: "factory",
        name: "Maximum CPU Pressure (%)",
        description: "Maximum CPU PSI some avg10 stall percentage on Linux, or measured CPU utilisation over a 250 ms window on macOS (0..100). Either measurement replaces the raw-load test when available.",
        value_type: ConfigType::Float,
        default: "90.0",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "cargo", "build", "admission", "pressure", "load", "memory"],
        use_cases: &["Tune build admission on a shared host without changing builder slots"],
    });

    registry.register(ConfigMeta {
        key: "factory.build_guard.max_memory_pressure_percent",
        section: "factory",
        name: "Maximum Memory Pressure (%)",
        description: "Maximum Linux memory PSI stall percentage (0..100), using some avg60 with an avg10 fallback. Rechecked even for an admitted proof continuation.",
        value_type: ConfigType::Float,
        default: "10.0",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "cargo", "build", "admission", "pressure", "load", "memory"],
        use_cases: &["Tune build admission on a shared host without changing builder slots"],
    });

    registry.register(ConfigMeta {
        key: "factory.build_guard.min_available_memory_gib",
        section: "factory",
        name: "Minimum Available Memory (GiB)",
        description: "Minimum MemAvailable before build admission. Zero disables this floor; PSI and the hard builder cap still apply.",
        value_type: ConfigType::Int,
        default: "2",
        constraint: Constraint::Range(0, 65536),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "cargo", "build", "admission", "pressure", "load", "memory"],
        use_cases: &["Tune build admission on a shared host without changing builder slots"],
    });

    registry.register(ConfigMeta {
        key: "factory.worker_memory_high_gib",
        section: "factory",
        name: "Worker Build Memory High (GiB)",
        description: "Per-build MemoryHigh in a dedicated systemd user scope. 0 shares half of host RAM across max_concurrent_builders, bounded to 256 MiB..16 GiB per build. Unavailable user scopes and non-Linux hosts log and run unscoped.",
        value_type: ConfigType::Int,
        default: "0",
        constraint: Constraint::Range(0, 65536),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "cargo", "build", "memory", "systemd", "scope", "workers"],
        use_cases: &["Keep worker compilation from swapping out the supervisor and daemon"],
    });

    registry.register(ConfigMeta {
        key: "factory.render_max_fps",
        section: "factory",
        name: "Factory TUI Output Frame Cap (focused pane)",
        description: "Most frames per second the factory TUI draws for output from the focused pane. Input echo and layout changes are drawn at once; read when the factory daemon starts.",
        value_type: ConfigType::Int,
        default: "15",
        constraint: Constraint::Range(1, 120),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "tui", "render", "fps", "frames", "terminal", "latency"],
        use_cases: &["Lower the repaint rate when the host terminal is busy painting worker output"],
    });

    registry.register(ConfigMeta {
        key: "factory.render_unfocused_fps",
        section: "factory",
        name: "Factory TUI Output Frame Cap (other panes)",
        description: "Most frames per second the factory TUI draws for output from visible panes other than the focused one. Panes not on screen never draw. The two caps add up, so output frames reach at most render_max_fps + render_unfocused_fps per second (20 by default); read when the factory daemon starts.",
        value_type: ConfigType::Int,
        default: "5",
        constraint: Constraint::Range(1, 120),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "tui", "render", "fps", "frames", "terminal", "workers"],
        use_cases: &["Keep busy worker panes from repainting the whole factory TUI"],
    });

    registry.register(ConfigMeta {
        key: "factory.tool_output_tokens",
        section: "factory",
        name: "Agent Shell Output Cap (tokens)",
        description: "Factory tool output budget. Codex gets tool_output_token_limit. Claude Bash successes and MCP proxy text keep both ends at four bytes per token, with a Bash file path or a session-scoped proxy handle for the full result. Proxy images share 128 KiB of base64. Read at daemon startup. CAS_FACTORY_TOOL_OUTPUT_TOKENS overrides the setting. 0 disables factory previews.",
        value_type: ConfigType::Int,
        default: "4000",
        constraint: Constraint::Range(0, 100000),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "tokens", "shell", "bash", "output", "truncate", "claude", "codex"],
        use_cases: &["Keep one noisy command from flooding an agent's context"],
    });

    registry.register(ConfigMeta {
        key: "factory.spawn_min_free_gib",
        section: "factory",
        name: "Worker Spawn Minimum Free Space (GiB)",
        description: "Refuse worker spawns below this available-space floor before checkout or reuse, whether target seeding is enabled or not. Failure names spawn_disk_floor. 0 disables the floor.",
        value_type: ConfigType::Int,
        default: "25",
        constraint: Constraint::Range(0, 65536),
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "cargo", "seed", "disk", "space", "workers"],
        use_cases: &["Fail a low-disk spawn before creating or reusing its worktree"],
    });

    registry.register(ConfigMeta {
        key: "factory.prompt_retention_days",
        section: "factory",
        name: "Prompt Queue Retention (days)",
        description: "Days a terminal prompt-queue row (delivered, acknowledged, suppressed or abandoned) is kept before it is deleted with its delivery receipts, by the maintenance sweep and by the canonical daemon every 15 minutes in transactions of at most 1,000 rows. Pending rows and rows that carry a relay episode key are never deleted by retention, except a supervisor-queue outbox key whose notification is already delivered or gone. gc_cleanup force=true uses the same window. 0 disables the sweep.",
        value_type: ConfigType::Int,
        default: "7",
        constraint: Constraint::Range(0, 3650),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "prompt", "queue", "retention", "gc", "cleanup", "messages"],
        use_cases: &[
            "Keep a week of message forensics while bounding queue growth",
            "Set 0 to keep every terminal prompt row",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.event_telemetry_retention_days",
        section: "factory",
        name: "Telemetry Event Retention (days)",
        description: "Days high-volume telemetry events (supervisor_injected, supervisor_notified, agent_heartbeat, worker_file_edited, worker_subagent_spawned, worker_subagent_completed) stay in the events table. The canonical daemon deletes older rows every 15 minutes in transactions of at most 1,000 rows, whether or not the project is idle. Lifecycle events such as tasks, commits and verification are never pruned by this window. 0 disables the sweep.",
        value_type: ConfigType::Int,
        default: "14",
        constraint: Constraint::Range(0, 3650),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "events", "telemetry", "retention", "prune", "database", "size"],
        use_cases: &[
            "Bound cas.db growth from supervisor injection telemetry",
            "Set 0 to keep every telemetry event",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.prompt_transcript_retention_days",
        section: "factory",
        name: "Prompt Transcript Retention (days)",
        description: "Days a captured prompt keeps its session transcript (prompts.messages_json). The canonical daemon clears older transcripts every 15 minutes in transactions of at most 1,000 rows, whether or not the project is idle. The prompt row, its text and its provenance keys (id, session, agent, task, content hash) are kept, so blame and attribution still resolve; no reader consumes the transcript. 0 disables the trim.",
        value_type: ConfigType::Int,
        default: "7",
        constraint: Constraint::Range(0, 3650),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "prompt", "transcript", "retention", "messages", "database", "size"],
        use_cases: &[
            "Bound cas.db growth from per-session prompt transcripts",
            "Set 0 to keep every transcript",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.supervisor_queue_retention_days",
        section: "factory",
        name: "Supervisor Queue Retention (days)",
        description: "Days a finished supervisor-queue notification is kept: an outbox notification whose prompt was delivered, or a pulled notification that was processed. The canonical daemon deletes older finished rows every 15 minutes in transactions of at most 1,000 rows. Pending and undelivered notifications are never deleted, nor are keys that can recur for the same subject (worker-attention:, integration:). 0 disables the sweep.",
        value_type: ConfigType::Int,
        default: "14",
        constraint: Constraint::Range(0, 3650),
        advanced: true,
        requires_feature: None,
        keywords: &["factory", "supervisor", "queue", "notification", "retention", "database", "size"],
        use_cases: &[
            "Bound cas.db growth from delivered lifecycle notifications",
            "Set 0 to keep every supervisor notification",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.worker_build_jobs",
        section: "factory",
        name: "Worker Cargo Build Jobs",
        description: "Per-worker CARGO_BUILD_JOBS cap. The default auto value is max(2, available CPUs / 4); factory.cargo_build_jobs remains accepted as a compatibility alias. Set a numeric value to override the computed cap.",
        value_type: ConfigType::String,
        default: "auto",
        constraint: Constraint::NotEmpty,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "worker", "cargo", "build", "jobs", "throttle"],
        use_cases: &[
            "Keep each worker at a bounded Cargo parallelism",
            "Set a numeric cap when the fleet size differs from the default four workers",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.epic_base_branch",
        section: "factory",
        name: "Epic Base Branch",
        description: "Integration branch epics and workers are cut from, and the work target a task without one defaults to. Empty uses the repository's detected default branch (origin/HEAD, then an existing main, master, develop or trunk, then init.defaultBranch).",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["factory", "epic", "base", "branch", "trunk", "staging", "target", "integration"],
        use_cases: &[
            "Cut epics and workers from staging in a staging-first repository",
            "Leave empty to use the repository's default branch",
        ],
    });

    registry.register(ConfigMeta {
        key: "factory.ai_enrichment.enabled",
        section: "factory",
        name: "AI Enrichment",
        description: "DEFAULT OFF. Enabling this sends redacted terminal transcript excerpts to a third-party API from a machine that may hold secrets. Configure a local OpenAI-compatible endpoint when transcripts must not leave the machine or tailnet.",
        value_type: ConfigType::Bool,
        default: "false",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["commander", "summary", "session", "privacy", "transcript", "AI"],
        use_cases: &["Enable concise session titles and phase cards", "Keep disabled when terminal excerpts must never reach a provider"],
    });
    registry.register(ConfigMeta {
        key: "factory.ai_enrichment.endpoint",
        section: "factory",
        name: "Session Summary Provider Endpoint",
        description: "OpenAI Responses-compatible endpoint used for opt-in session summaries. Point this at a local provider to keep redacted transcript excerpts on the machine or tailnet.",
        value_type: ConfigType::String,
        default: "https://api.openai.com/v1/responses",
        constraint: Constraint::NotEmpty,
        advanced: true,
        requires_feature: None,
        keywords: &["summary", "provider", "endpoint", "local model", "privacy"],
        use_cases: &["Use the OpenAI Responses API", "Use an OpenAI-compatible local model server"],
    });
    registry.register(ConfigMeta {
        key: "factory.ai_enrichment.provider",
        section: "factory",
        name: "AI Enrichment Provider",
        description: "Provider protocol for the shared AI enrichment worker. Use openai or openai-compatible.",
        value_type: ConfigType::String,
        default: "openai",
        constraint: Constraint::OneOf(vec!["openai".to_string(), "openai-compatible".to_string()]),
        advanced: true,
        requires_feature: None,
        keywords: &["AI", "provider", "local model"],
        use_cases: &["Use OpenAI", "Use an OpenAI-compatible local endpoint"],
    });
    registry.register(ConfigMeta {
        key: "factory.ai_enrichment.api_key_env",
        section: "factory",
        name: "AI Enrichment API Key Environment Variable",
        description: "Name of the environment variable containing the provider credential. The credential is used only as an Authorization header and is never placed in model input.",
        value_type: ConfigType::String,
        default: "OPENAI_API_KEY",
        constraint: Constraint::NotEmpty,
        advanced: true,
        requires_feature: None,
        keywords: &["AI", "API key", "environment", "credential"],
        use_cases: &["Use OPENAI_API_KEY", "Use a local provider without setting the variable"],
    });
    registry.register(ConfigMeta {
        key: "factory.ai_enrichment.model",
        section: "factory",
        name: "Session Summary Model",
        description: "Low-cost model used for session-card summaries.",
        value_type: ConfigType::String,
        default: "gpt-5.6-luna",
        constraint: Constraint::NotEmpty,
        advanced: true,
        requires_feature: None,
        keywords: &["summary", "model", "luna"],
        use_cases: &["Pin the guide-recommended gpt-5.6-luna model"],
    });
    registry.register(ConfigMeta {
        key: "factory.ai_enrichment.effort",
        section: "factory",
        name: "AI Enrichment Reasoning Effort",
        description: "Reasoning effort for low-latency enrichment. The shared worker requires low effort.",
        value_type: ConfigType::String,
        default: "low",
        constraint: Constraint::OneOf(vec!["low".to_string()]),
        advanced: true,
        requires_feature: None,
        keywords: &["AI", "effort", "latency", "cost"],
        use_cases: &["Keep low for fast, inexpensive summarization"],
    });

    // COORDINATION SECTION
    // ============================================================
    registry.register(ConfigMeta {
            key: "coordination.mode",
            section: "coordination",
            name: "Coordination Mode",
            description: "Agent coordination mode. 'local' for standalone operation, 'cloud' for multi-device sync via Cassy Cloud.",
            value_type: ConfigType::String,
            default: "local",
            constraint: Constraint::OneOf(vec!["local".to_string(), "cloud".to_string()]),
            advanced: false,
            requires_feature: None,
            keywords: &["coordination", "mode", "local", "cloud", "sync", "multi-device"],
            use_cases: &[
                "Use 'local' for single-machine development",
                "Use 'cloud' for team collaboration or multi-device sync",
            ],
        });

    registry.register(ConfigMeta {
            key: "coordination.cloud_url",
            section: "coordination",
            name: "Cloud URL",
            description: "URL of the Cassy Cloud server for cloud coordination mode. Only used when coordination.mode is 'cloud'.",
            value_type: ConfigType::String,
            default: "",
            constraint: Constraint::None,
            advanced: true,
            requires_feature: None,
            keywords: &["cloud", "url", "server", "endpoint", "api"],
            use_cases: &[
                "Set to your Cassy Cloud instance URL",
                "Leave empty to use default Cassy Cloud",
            ],
        });

    // ============================================================
    // LEASE SECTION
    // ============================================================
    registry.register(ConfigMeta {
            key: "lease.default_duration_mins",
            section: "lease",
            name: "Default Duration",
            description: "Default task lease duration in minutes. Tasks are automatically released if the lease expires without renewal.",
            value_type: ConfigType::Int,
            default: "30",
            constraint: Constraint::Range(1, 480),
            advanced: false,
            requires_feature: None,
            keywords: &["lease", "duration", "timeout", "task", "minutes"],
            use_cases: &[
                "Increase for long-running tasks",
                "Decrease for faster task turnover in multi-agent scenarios",
            ],
        });

    registry.register(ConfigMeta {
            key: "lease.max_duration_mins",
            section: "lease",
            name: "Max Duration",
            description: "Maximum allowed task lease duration in minutes. Prevents tasks from being locked indefinitely.",
            value_type: ConfigType::Int,
            default: "240",
            constraint: Constraint::Range(30, 1440),
            advanced: true,
            requires_feature: None,
            keywords: &["lease", "maximum", "limit", "cap", "duration"],
            use_cases: &[
                "Increase for very long tasks that need extended ownership",
                "Decrease to ensure faster task recycling",
            ],
        });

    registry.register(ConfigMeta {
        key: "lease.heartbeat_interval_secs",
        section: "lease",
        name: "Heartbeat Interval",
        description: "How often agents send heartbeats to renew their task leases, in seconds.",
        value_type: ConfigType::Int,
        default: "300",
        constraint: Constraint::Range(30, 900),
        advanced: true,
        requires_feature: None,
        keywords: &["heartbeat", "interval", "renewal", "keepalive", "ping"],
        use_cases: &[
            "Decrease for more responsive lease management",
            "Increase to reduce overhead in stable environments",
        ],
    });

    registry.register(ConfigMeta {
            key: "lease.expiry_grace_secs",
            section: "lease",
            name: "Expiry Grace Period",
            description: "Grace period in seconds after a lease expires before the task is released. Allows for network delays.",
            value_type: ConfigType::Int,
            default: "120",
            constraint: Constraint::Range(30, 600),
            advanced: true,
            requires_feature: None,
            keywords: &["grace", "expiry", "buffer", "delay", "tolerance"],
            use_cases: &[
                "Increase for unreliable network conditions",
                "Decrease for faster task recycling on failures",
            ],
        });

    // ============================================================
    // TELEMETRY SECTION
    // ============================================================
    registry.register(ConfigMeta {
            key: "telemetry.enabled",
            section: "telemetry",
            name: "Enable Telemetry",
            description: "Enable anonymous usage telemetry to help improve Cassy. Opt-in via CAS_TELEMETRY=1 or this setting. No personal or code data is collected.",
            value_type: ConfigType::Bool,
            default: "false",
            constraint: Constraint::None,
            advanced: false,
            requires_feature: None,
            keywords: &["telemetry", "analytics", "usage", "metrics", "anonymous"],
            use_cases: &[
                "Disable for complete privacy",
                "Enable to help improve Cassy with anonymous usage data",
            ],
        });

    // ============================================================
    // MISSING FROM EXISTING SECTIONS
    // ============================================================

    // tasks.block_exit_on_open
    registry.register(ConfigMeta {
            key: "tasks.block_exit_on_open",
            section: "tasks",
            name: "Block Exit on Open Tasks",
            description: "Prevent session exit when there are open tasks assigned to the agent. Ensures tasks are completed or reassigned before stopping.",
            value_type: ConfigType::Bool,
            default: "true",
            constraint: Constraint::None,
            advanced: false,
            requires_feature: None,
            keywords: &["block", "exit", "open", "tasks", "prevent", "stop"],
            use_cases: &[
                "Disable to allow stopping with unfinished tasks",
                "Enable to ensure all tasks are handled before exit",
            ],
        });

    // notifications.on_permission_prompt
    registry.register(ConfigMeta {
        key: "notifications.on_permission_prompt",
        section: "notifications",
        name: "On Permission Prompt",
        description: "Show notification when Claude Code requests a permission prompt.",
        value_type: ConfigType::Bool,
        default: "false",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &[
            "permission",
            "prompt",
            "notification",
            "approval",
            "request",
        ],
        use_cases: &[
            "Enable to be alerted when Claude needs approval",
            "Disable if permission prompts are too frequent",
        ],
    });

    // notifications.on_idle_prompt
    registry.register(ConfigMeta {
        key: "notifications.on_idle_prompt",
        section: "notifications",
        name: "On Idle Prompt",
        description: "Show notification when Claude Code becomes idle awaiting input.",
        value_type: ConfigType::Bool,
        default: "false",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["idle", "prompt", "notification", "waiting", "input"],
        use_cases: &[
            "Enable to be alerted when Claude is waiting for you",
            "Disable to reduce notification noise",
        ],
    });

    // notifications.on_auth_success
    registry.register(ConfigMeta {
        key: "notifications.on_auth_success",
        section: "notifications",
        name: "On Auth Success",
        description: "Show notification when Cassy Cloud authentication succeeds.",
        value_type: ConfigType::Bool,
        default: "false",
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["auth", "authentication", "login", "success", "cloud"],
        use_cases: &[
            "Enable to confirm cloud login",
            "Disable if auth notifications are unnecessary",
        ],
    });

    // notifications.webhook_url
    registry.register(ConfigMeta {
            key: "notifications.webhook_url",
            section: "notifications",
            name: "Webhook URL",
            description: "Optional webhook URL for sending notifications to external services (Slack, Discord, etc.).",
            value_type: ConfigType::String,
            default: "",
            constraint: Constraint::None,
            advanced: true,
            requires_feature: None,
            keywords: &["webhook", "url", "slack", "discord", "external", "integration"],
            use_cases: &[
                "Set to Slack webhook URL for team notifications",
                "Set to Discord webhook for personal alerts",
                "Leave empty to disable external notifications",
            ],
        });
}
