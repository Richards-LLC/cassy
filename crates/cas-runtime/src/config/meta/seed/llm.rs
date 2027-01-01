use crate::config::meta::registry::ConfigRegistry;
use crate::config::meta::types::{ConfigMeta, ConfigType, Constraint};

pub(super) fn register_llm(registry: &mut ConfigRegistry) {
    for (key, name, description, value_type, default) in [
        ("llm.local_only", "Local only", "Restrict this project’s agent launches to local allowlists.", ConfigType::Bool, "false"),
        ("llm.local.harnesses", "Local harnesses", "Allowed local harnesses, e.g. opencode.", ConfigType::StringList, ""),
        ("llm.local.models", "Local models", "Allowed local provider/model selectors.", ConfigType::StringList, ""),
        ("llm.local.external_web_ok", "External web", "Permit external web search and fetch tools in local-only mode.", ConfigType::Bool, "false"),
        ("llm.local.verifier_fallback", "Local reviewer fallback", "When the local verifier is unavailable, hand review to the supervisor or refuse.", ConfigType::String, "supervisor_direct"),
        ("llm.local.image_hosts", "Local image hosts", "Exact hostnames allowed for local image generation.", ConfigType::StringList, ""),
        ("llm.local.image_mcp_servers", "Local image servers", "Exact MCP server names allowed for local image generation.", ConfigType::StringList, ""),
    ] {
        registry.register(ConfigMeta {
            key, section: "llm", name, description, value_type, default,
            constraint: if key == "llm.local.verifier_fallback" {
                Constraint::OneOf(vec!["supervisor_direct".into(), "refuse".into()])
            } else { Constraint::None },
            advanced: false, requires_feature: None, keywords: &["llm", "local"],
            use_cases: &["Keep project work on approved local models"],
        });
    }
    let registered = cas_factory::registered_harnesses().expect("embedded lane registry must be valid");
    let name = |cli: &cas_mux::SupervisorCli| cli.backend().name().to_owned();
    let harnesses = Constraint::OneOf(registered.iter().map(name).collect());
    // OpenCode is a storable preference even before it has an automatic reviewer.
    let reviewers = Constraint::OneOf(
        registered
            .iter()
            .filter(|&&cli| {
                cli == cas_mux::SupervisorCli::OpenCode
                    || cas_factory::reviewer_recipe_for_cli(cli).is_ok()
            })
            .map(name)
            .collect(),
    );

    registry.register(ConfigMeta {
        key: "llm.harness",
        section: "llm",
        name: "Harness",
        description: "Default CLI harness for supervisors and workers. Role settings override this choice.",
        value_type: ConfigType::String,
        default: "(default)",
        constraint: harnesses.clone(),
        advanced: false,
        requires_feature: None,
        keywords: &["llm", "harness", "cli", "claude", "codex", "grok", "opencode", "agy", "agent", "binary"],
        use_cases: &[
            "Set to 'claude' for Claude Code agents",
            "Set to 'codex' for OpenAI Codex agents",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.model",
        section: "llm",
        name: "Model",
        description: "Default model to use within the harness. Examples: 'claude-sonnet-4-5-20250929', 'gpt-5.3-codex'. If not set, the harness uses its built-in default.",
        value_type: ConfigType::String,
        default: "(default)",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["llm", "model", "claude", "gpt", "sonnet", "opus", "codex"],
        use_cases: &[
            "Set a specific model for all agents",
            "Override the harness default model",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.reasoning_effort",
        section: "llm",
        name: "Reasoning Effort",
        description: "Reasoning effort level. Supported by some models to control thinking depth. Claude models support 'low', 'medium', 'high', 'xhigh' and 'max'.",
        value_type: ConfigType::String,
        default: "(default)",
        constraint: Constraint::OneOf(vec!["low".to_string(), "medium".to_string(), "high".to_string(), "xhigh".to_string(), "max".to_string()]),
        advanced: true,
        requires_feature: None,
        keywords: &["llm", "reasoning", "effort", "thinking", "depth"],
        use_cases: &[
            "Set to 'high' for complex tasks requiring deep reasoning",
            "Set to 'low' for simple tasks to save cost/time",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.supervisor.harness",
        section: "llm",
        name: "Supervisor Harness",
        description: "Override harness for supervisor agents. Falls back to llm.harness if not set.",
        value_type: ConfigType::String,
        default: "(inherit)",
        constraint: harnesses.clone(),
        advanced: false,
        requires_feature: None,
        keywords: &["llm", "supervisor", "harness", "cli", "override"],
        use_cases: &[
            "Use a different CLI for the supervisor than workers",
            "Run supervisor on Claude while workers use Codex",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.supervisor.model",
        section: "llm",
        name: "Supervisor Model",
        description: "Override model for supervisor agents. Inherits llm.model, then the built-in supervisor default. Any id your account or gateway serves works; without a harness setting the model picks its own. Cassy refuses a wrong id before launch through the gateway and on direct Codex; on other direct accounts the harness itself reports it.",
        value_type: ConfigType::String,
        default: "(inherit)",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["llm", "supervisor", "model", "override"],
        use_cases: &[
            "Use a more capable model for the supervisor",
            "Use Opus for supervisor, Sonnet for workers",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.supervisor.reasoning_effort",
        section: "llm",
        name: "Supervisor Reasoning Effort",
        description: "Override reasoning effort for supervisor agents. Inherits llm.reasoning_effort, then the built-in supervisor default.",
        value_type: ConfigType::String,
        default: "(inherit)",
        constraint: Constraint::OneOf(vec!["low".to_string(), "medium".to_string(), "high".to_string(), "xhigh".to_string(), "max".to_string()]),
        advanced: true,
        requires_feature: None,
        keywords: &["llm", "supervisor", "reasoning", "effort", "override"],
        use_cases: &[
            "Set higher reasoning for supervisor planning tasks",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.worker.harness",
        section: "llm",
        name: "Worker Harness",
        description: "Override harness for worker agents. Fallback chain: [llm.worker.harness] → [llm.harness] → stock worker default (claude).",
        value_type: ConfigType::String,
        default: "(inherit)",
        constraint: harnesses,
        advanced: false,
        requires_feature: None,
        keywords: &["llm", "worker", "harness", "cli", "override"],
        use_cases: &["Use a different CLI for workers than the supervisor"],
    });

    // cas-05e3: `default:` stays as `(inherit)` (the literal value of the
    // serialised config when no override is set) so `cas config diff` does
    // not flag every fresh install as "modified". The new stock-default
    // behaviour is surfaced via `description:` instead — `cas config
    // describe llm.worker.model` shows the full fallback chain.
    registry.register(ConfigMeta {
        key: "llm.worker.model",
        section: "llm",
        name: "Worker Model",
        description: "Override model for worker agents. Fallback chain: [llm.worker.model] → [llm.model] → built-in worker default. Any id your account or gateway serves works, and the next spawn uses it, except lane spawns, which run the lane registry recipe. Cassy refuses a wrong id before launch through the gateway and on direct Codex; on other direct accounts the harness itself reports it.",
        value_type: ConfigType::String,
        default: "(inherit)",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["llm", "worker", "model", "override"],
        use_cases: &[
            "Use a cost-effective model for workers",
            "Use a custom model for workers while preserving the supervisor model",
        ],
    });

    registry.register(ConfigMeta {
        key: "llm.worker.reasoning_effort",
        section: "llm",
        name: "Worker Reasoning Effort",
        description: "Override reasoning effort for worker agents. Fallback chain: [llm.worker.reasoning_effort] → [llm.reasoning_effort] → the selected model's built-in default.",
        value_type: ConfigType::String,
        default: "(inherit)",
        constraint: Constraint::OneOf(vec!["low".to_string(), "medium".to_string(), "high".to_string(), "xhigh".to_string(), "max".to_string()]),
        advanced: true,
        requires_feature: None,
        keywords: &["llm", "worker", "reasoning", "effort", "override"],
        use_cases: &[
            "Set lower reasoning for routine worker tasks",
        ],
    });

    for (key, name, description, constraint) in [
        ("llm.reviewer.harness", "Reviewer Harness", "Preferred harness for automatic pre-merge review. OpenCode can be saved, but automatic review requires Claude, Codex or Antigravity. If unset, llm.reviewer.model selects the harness.",
            reviewers),
        ("llm.reviewer.model", "Reviewer Model", "Model for the automatic pre-merge reviewer on its harness. Any id your account or gateway serves works, and the next review uses it. Cassy refuses a wrong id before launch through the gateway and on direct Codex; on other direct accounts the harness itself reports it. Does not inherit llm.model.",
            Constraint::None),
        ("llm.reviewer.reasoning_effort", "Reviewer Reasoning Effort", "Reasoning effort for the automatic pre-merge reviewer. Unset, the harness's built-in reviewer effort applies.",
            Constraint::OneOf(["low", "medium", "high", "xhigh", "max"].map(String::from).to_vec())),
    ] {
        registry.register(ConfigMeta {
            key,
            section: "llm",
            name,
            description,
            value_type: ConfigType::String,
            default: "(inherit)",
            constraint,
            advanced: false,
            requires_feature: None,
            keywords: &["llm", "reviewer", "verifier", "review", "model", "override"],
            use_cases: &["Review with a newly released model"],
        });
    }
}
