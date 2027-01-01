//! Which model reviews a delivery: `[llm.reviewer]` over the lane registry.

use super::*;

pub fn codex_verifier_model(
    reviewer: &LlmRoleConfig,
    account: &crate::account_registry::Account,
    installed: &dyn Fn() -> Option<String>,
) -> Result<(String, Option<String>), String> {
    use crate::factory_auth_health::{CodexModelSupport, codex_account_model_support, codex_model_for_account};
    let recipe = verifier_recipe(reviewer, cas_mux::SupervisorCli::Codex)?;
    let now = chrono::Utc::now();
    if !matches!(codex_account_model_support(&account.folder, &recipe.model, now, installed), CodexModelSupport::Unsupported { .. }) {
        return Ok((recipe.model.clone(), None));
    }
    if reviewer.model.as_ref() == Some(&recipe.model) {
        return Err(format!("codex account {} does not list {}, set by llm.reviewer.model", account.name, recipe.model));
    }
    // A catalogue without the verifier's model runs the stock Codex spawn's
    // catalogue-safe chain: the stock model, then its registry fallbacks.
    let stock = cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex);
    let model = codex_model_for_account(&account.folder, stock, now, installed).ok_or_else(|| format!(
        "codex account {} lists neither {}, {stock} nor their registry fallbacks", account.name, recipe.model,
    ))?;
    Ok((model, Some(recipe.model.clone())))
}

/// `[llm.reviewer]` as it is on disk now, so a change reaches the next review.
pub(super) fn reviewer_settings(root: &Path) -> Result<LlmRoleConfig, String> {
    let sources = cas_factory::ConfigSources {
        project_config: Some(root.join("config.toml")),
        ..Default::default()
    };
    let (cli, model, effort) = cas_factory::configured_reviewer(&sources)
        .map_err(|error| format!("llm.reviewer: {error}"))?;
    Ok(LlmRoleConfig {
        harness: cli.map(|cli| cli.backend().name().to_string()),
        model,
        reasoning_effort: effort.map(|effort| effort.to_string()),
    })
}

/// Keep the headless review on the same checked, pinned OpenCode launch as
/// a worker, with no worker identity or worker startup instructions.
pub(super) fn local_command(
    local: &cas_factory::spec_resolver::LocalConfig,
    reviewer: &LlmRoleConfig,
    worktree: &Path,
    output: &Path,
) -> Result<Command, String> {
    let model = reviewer.model.as_deref();
    let harness = reviewer.harness.as_deref()
        .or_else(|| model.and_then(cas_factory::model_harness).map(|cli| cli.backend().name()))
        .unwrap_or("automatic");
    local.check("reviewer", harness, model)?;
    let model = model.ok_or("llm.reviewer.model is required")?;
    let state = output.parent().ok_or("missing review directory")?.to_path_buf();
    let mut config = cas_pty::PtyConfig::opencode(
        "reviewer", "reviewer", worktree.to_owned(), Some(&state),
        None, None, Some(model), reviewer.reasoning_effort.as_deref(), None,
    );
    let inline = config.env.iter_mut().find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        .ok_or("missing OpenCode settings")?;
    let mut settings: serde_json::Value = serde_json::from_str(&inline.1).map_err(|e| e.to_string())?;
    let mut agent = settings["agent"]["cassy-worker"].take();
    agent["prompt"] = "Review the delivery read-only and print the requested verdict JSON.".into();
    settings["agent"] = serde_json::json!({"reviewer": agent, "title": {"model": model}});
    settings["default_agent"] = "reviewer".into();
    settings["mcp"] = serde_json::json!({});
    inline.1 = settings.to_string();
    cas_pty::settle_opencode_launch(&mut config)
        .map_err(|e| format!("llm.reviewer.model={model:?}: {e}"))?;
    config.env.retain(|(key, _)| !key.starts_with("CAS_"));
    let environment = LaunchEnvironment {
        executable: "opencode".into(),
        set: config.env.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
        remove: config.env_remove.into_iter().map(Into::into).collect(),
    };
    let mut command = verifier_process(&environment, worktree);
    command.args(["run", "--standalone", "--agent", "reviewer", "--model", model]);
    Ok(command)
}

/// The harness `[llm.reviewer]` names, directly or through its model.
pub(super) fn reviewer_cli(reviewer: &LlmRoleConfig) -> Result<Option<cas_mux::SupervisorCli>, String> {
    let cli = match (reviewer.harness.as_deref(), reviewer.model.as_deref()) {
        (Some(harness), _) => harness.parse()
            .map_err(|_| format!("llm.reviewer.harness {harness:?} is not a harness"))?,
        (None, Some(model)) => cas_factory::model_harness(model)
            .ok_or_else(|| format!("llm.reviewer.model {model:?} names no known provider; set llm.reviewer.harness too"))?,
        (None, None) => return Ok(None),
    };
    cas_factory::reviewer_recipe_for_cli(cli).map_err(|error| format!("llm.reviewer: {error}"))?;
    Ok(Some(cli))
}

/// Strict selection can remove candidates, never restore one excluded by quota.
pub(super) fn reviewer_first(
    configured: Option<cas_mux::SupervisorCli>,
    mut order: Vec<cas_mux::SupervisorCli>,
    strict: bool,
) -> Vec<cas_mux::SupervisorCli> {
    if strict {
        order.retain(|cli| Some(*cli) == configured);
    } else {
        order.sort_by_key(|cli| Some(*cli) != configured);
    }
    order
}

/// The registry's reviewer recipe with `[llm.reviewer]` applied on its harness.
pub(super) fn verifier_recipe(
    reviewer: &LlmRoleConfig,
    cli: cas_mux::SupervisorCli,
) -> Result<cas_factory::RouteRecipe, String> {
    let mut recipe = cas_factory::reviewer_recipe_for_cli(cli)?.clone();
    if reviewer_cli(reviewer)?.is_none_or(|configured| configured == cli) {
        if let Some(model) = &reviewer.model {
            recipe.model.clone_from(model);
        }
        if let Some(effort) = &reviewer.reasoning_effort {
            recipe.default_effort = effort.parse().map_err(|error| format!("llm.reviewer.reasoning_effort: {error}"))?;
        }
        let spec = cas_mux::WorkerSpec {
            cli, model: Some(recipe.model.clone()), effort: Some(recipe.default_effort), ..Default::default()
        };
        cas_factory::validate_for_role(&spec, "llm.reviewer.model")
            .map_err(|error| format!("llm.reviewer: {error}"))?;
    }
    Ok(recipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reviewer_model_in_settings_runs_the_next_review_cas_010f0() {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("config.toml"),
            "[llm]\nmodel = \"claude-opus-5\"\n[llm.reviewer]\nmodel = \"claude-nova-7\"\nreasoning_effort = \"low\"\n",
        )
        .unwrap();
        let reviewer = reviewer_settings(root).unwrap();
        assert_eq!(
            reviewer_first(reviewer_cli(&reviewer).unwrap(), verifier_order(Codex).to_vec(), false),
            [Claude, Codex, Agy],
            "the configured reviewer goes first even on a Codex delivery"
        );
        let stock = cas_factory::reviewer_recipe_for_cli(Codex).unwrap();
        assert_eq!(verifier_recipe(&reviewer, Codex).unwrap(), *stock);

        let env = LaunchEnvironment { executable: "claude".into(), set: Vec::new(), remove: Vec::new() };
        let prompt = root.join("prompt.txt");
        let output = root.join("verdict.json");
        let dispatch = super::super::tests::fixture_dispatch("vdispatch-nova", "cas-010f0");
        std::fs::write(root.join("config.toml"), "[llm.reviewer]\nmodel = \"claude-nova-8\"\n").unwrap();
        let built = command(&reviewer, root, &dispatch, &env, root, &prompt, &output, Claude, None, None).unwrap();
        let args: Vec<_> = built.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..5], ["-p", "--model", "claude-nova-7", "--effort", "low"], "one review runs the settings it was selected with");

        let malformed = LlmRoleConfig { model: Some("claude-nova".into()), ..Default::default() };
        assert!(verifier_recipe(&malformed, Claude).unwrap_err().contains("llm.reviewer.model"));

        let gateway = cas_mux::gateway::VerifierTransport::new_for_test(
            "http://127.0.0.1:8317".into(), "k".into(), vec![stock.model.clone()],
        );
        let Err(LaunchFailure::Environment(refused)) = launch_gateway(&reviewer, false, Codex, &gateway, &HashMap::new(), None) else {
            panic!("an unserved reviewer model must refuse, not fall back");
        };
        assert!(refused.contains("claude-nova-7") && refused.contains("llm.reviewer.model"), "{refused}");
    }
}
