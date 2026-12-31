//! `cas default <provider>` — persist the supervisor harness without launching.
//!
//! This is the standalone "persist + exit" surface of the provider-shortcut
//! feature (cas-7f2c). The `--default` flag on `cas factory --supervisor-cli`
//! covers "launch AND persist"; this module covers "persist only" (no launch).

use clap::Args;

use crate::cli::config::operator_ops::guard_operator_config;
use crate::cli::config::update_config_in_place;
use crate::config::{Config, LlmRoleConfig};
use crate::config::operator_policy::InvocationContext;
use crate::store::known_repos::host_cas_dir;

/// Arguments for `cas default`
#[derive(Args, Debug, Clone)]
pub struct DefaultArgs {
    /// Provider to persist as the default supervisor harness (`claude`, `codex`, `grok`, `agy`, or `opencode`)
    pub provider: String,
}

/// Persist `[llm.supervisor] harness = "<provider>"` to `~/.cas/config.toml`
/// and print a one-line confirmation.  Exits 0 on success; non-zero on an
/// unknown provider or a filesystem error.
pub fn execute(args: &DefaultArgs) -> anyhow::Result<()> {
    let provider = validate_provider(&args.provider)?;

    persist_supervisor_harness(provider)
}

/// Validate that `s` is "claude", "codex", "grok", "agy", or "opencode"; return the normalised
/// lowercase string on success, or a descriptive error on failure.
pub(crate) fn validate_provider(s: &str) -> anyhow::Result<&str> {
    match s.trim() {
        "claude" => Ok("claude"),
        "codex" => Ok("codex"),
        "grok" => Ok("grok"),
        "agy" => Ok("agy"),
        "opencode" => Ok("opencode"),
        other => {
            anyhow::bail!("Unknown provider '{other}'. Use 'claude', 'codex', 'grok', 'agy', or 'opencode'.")
        }
    }
}

/// Set `llm.supervisor.harness` in `~/.cas/config.toml` and print it, dropping
/// a saved `llm.supervisor.model` the new harness cannot run. Every other key
/// and comment stays. A malformed file is refused, not replaced.
pub(crate) fn persist_supervisor_harness(provider: &str) -> anyhow::Result<()> {
    let host_dir = host_cas_dir();
    std::fs::create_dir_all(&host_dir)?;
    let mut config = Config::load(&host_dir)?;
    let mut edit = |key: &str, apply: &dyn Fn(&mut LlmRoleConfig)| {
        update_config_in_place(
            &mut config,
            key,
            &host_dir,
            |before, after| {
                apply(after.llm.get_or_insert_default().supervisor.get_or_insert_default());
                Ok(before.llm.as_ref().and_then(|llm| llm.supervisor.clone()))
            },
            |before, after| guard_operator_config(before, after, InvocationContext::from_process),
        )
    };
    let saved = edit("llm.supervisor.harness", &|role| role.harness = Some(provider.to_string()))?;
    println!("supervisor default set to {provider}");
    if let Some(model) = saved.and_then(|supervisor| supervisor.model)
        && cas_factory::validate_model_matches_cli(provider.parse().map_err(anyhow::Error::msg)?, &model).is_err()
    {
        edit("llm.supervisor.model", &|role| role.model = None)?;
        println!("removed llm.supervisor.model = {model:?}, which {provider} cannot run");
    }
    if let Err(error) = cas_factory::resolve_supervisor_spec(cas_factory::ConfigSources {
        user_config: Some(host_dir.join("config.toml")),
        ..Default::default()
    }) {
        eprintln!("Warning: the next launch will be refused: {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_provider_accepts_claude_codex_grok_agy() {
        assert_eq!(validate_provider("claude").unwrap(), "claude");
        assert_eq!(validate_provider("codex").unwrap(), "codex");
        assert_eq!(validate_provider("grok").unwrap(), "grok");
        assert_eq!(validate_provider("agy").unwrap(), "agy");
    }

    #[test]
    fn validate_provider_trims_whitespace() {
        assert_eq!(validate_provider("  grok  ").unwrap(), "grok");
    }

    #[test]
    fn validate_provider_rejects_unknown_and_mentions_grok_in_error() {
        let err = validate_provider("openai").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Unknown provider 'openai'"), "got: {msg}");
        assert!(msg.contains("grok"), "error should mention grok: {msg}");
    }

    #[test]
    fn execute_changes_only_the_supervisor_harness_cas_73f74() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let host_dir = host_cas_dir();
        std::fs::create_dir_all(&host_dir).unwrap();
        let path = host_dir.join("config.toml");
        // Codex runs the saved model; OpenCode does not, so only that key goes.
        let settings = |harness: &str, model: &str| format!(
            "# mine\n[factory.defaults]\neffort = \"low\"\nmodel_note = 1\n\n[custom]\nkeep = 1\n\n[llm.supervisor]\nharness = \"{harness}\"\n{model}reasoning_effort = \"high\"\n"
        );
        let model = "model = \"gpt-6.3-astra\"\n";
        std::fs::write(&path, settings("claude", model)).unwrap();
        for (provider, kept) in [("codex", model), ("opencode", "")] {
            execute(&DefaultArgs { provider: provider.to_string() }).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), settings(provider, kept));
        }
    }

    #[test]
    fn execute_preserves_malformed_host_config() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let host_dir = host_cas_dir();
        std::fs::create_dir_all(&host_dir).unwrap();
        let config_path = host_dir.join("config.toml");
        let original = "[project]\naliases = []\nlse\n";
        std::fs::write(&config_path, original).unwrap();

        let error = execute(&DefaultArgs {
            provider: "codex".to_string(),
        })
        .unwrap_err()
        .to_string();

        assert_eq!(std::fs::read_to_string(config_path).unwrap(), original);
    }
}
