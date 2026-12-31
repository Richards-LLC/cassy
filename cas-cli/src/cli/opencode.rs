//! `cas opencode` — launch the Cassy factory with an OpenCode supervisor, and
//! the model such a supervisor runs when none is named.

use std::time::Duration;

use cas_pty::{LocalSelection, OpenCodeAt, ServingRoute};
use clap::Args;

use super::factory::FactoryArgs;
use crate::opencode_preflight::{opencode_route_for_selector, preflight_opencode_model};

/// Arguments for `cas opencode [factory-args...]`.
#[derive(Args, Clone, Debug)]
pub struct OpenCodeArgs {
    /// Model the supervisor runs, as OpenCode names it.
    #[arg(long, value_name = "PROVIDER/MODEL", conflicts_with = "supervisor_spec")]
    pub model: Option<String>,

    #[command(flatten)]
    pub factory: FactoryArgs,
}

impl OpenCodeArgs {
    pub(crate) fn factory_args(&self) -> FactoryArgs {
        let mut args = self.factory.clone();
        args.supervisor_cli = Some("opencode".to_string());
        args.supervisor_cli_explicit = true;
        if let Some(model) = &self.model {
            args.supervisor_spec = Some(serde_json::json!({"cli": "opencode", "model": model}).to_string());
        }
        args
    }
}

/// The model an OpenCode supervisor started from `at` runs when neither the
/// launch nor Cassy's settings name one.
pub(crate) fn supervisor_model(at: &OpenCodeAt) -> anyhow::Result<String> {
    at.local_selection(None)
        .and_then(choose)
        .map_err(|reason| anyhow::anyhow!("Cannot choose a model for the OpenCode supervisor: {reason}"))
}

/// An `opencode` wrapper may start the model's server when a launch names it,
/// and hold its answer until the model is loaded. Prowl's waits up to 180 s.
const COLD_START: Duration = Duration::from_secs(190);

/// Refuse a supervisor whose model cannot run now, before any session changes.
pub(crate) fn check_supervisor_model(model: &str, at: &OpenCodeAt) -> anyhow::Result<()> {
    let check = || {
        if opencode_route_for_selector(model)? == ServingRoute::Local {
            println!("Checking {model}. If its server is starting, this can take up to 3 minutes.");
            at.local_target(model, Some(COLD_START))?;
        }
        preflight_opencode_model(model, at)
    };
    check().map_err(|reason: String| anyhow::anyhow!("supervisor launch refused: {reason}"))
}

/// OpenCode's own choice when it stays on this machine, else the only model
/// loaded here. The choice may name a server that is still cold: the launch
/// check starts from the model's name and has the last word.
fn choose(found: LocalSelection) -> Result<String, String> {
    const NAME_ONE: &str = "Name one with `cas opencode --model provider/model`";
    if let Some(model) = found.configured {
        let provider = model.split_once('/').map_or(model.as_str(), |(provider, _)| provider);
        if cas_pty::hosted_route(provider).is_some() {
            return Err(format!(
                "OpenCode is set to {model}, which does not run on this machine. {NAME_ONE}, or use `--model {model}` to run that one"
            ));
        }
        return Ok(model);
    }
    let (ready, down): (Vec<_>, Vec<_>) =
        found.models.into_iter().partition(|model| model.local && model.problem.is_none());
    match ready.as_slice() {
        [only] => Ok(only.selector.clone()),
        [] => {
            let why: String = down.iter()
                .filter_map(|model| Some(format!("\n  {}: {}", model.selector, model.problem.as_ref()?)))
                .chain(found.server_problems.iter().map(|problem| format!("\n  {problem}")))
                .collect();
            Err(format!(
                "OpenCode's settings choose no model and none is loaded on this machine. Load one, or set `model` in OpenCode's settings{why}"
            ))
        }
        several => {
            let names: Vec<_> = several.iter().map(|model| model.selector.as_str()).collect();
            Err(format!("{} models are loaded on this machine: {}. {NAME_ONE}", names.len(), names.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_pty::LocalModel;

    #[test]
    fn a_supervisor_without_a_named_model_stays_on_this_machine() {
        let model = |selector: &str, problem: Option<&str>| LocalModel {
            selector: selector.into(),
            local: true,
            problem: problem.map(String::from),
        };
        let pick = |configured: Option<&str>, models: &[LocalModel]| {
            choose(LocalSelection { configured: configured.map(String::from), models: models.to_vec(), server_problems: vec![] })
        };
        let (one, two) = (model("lab/one", None), model("lab/two", None));
        let cold = model("lab/cold", Some("connection refused"));

        // A cold configured model is kept, never swapped for a loaded one.
        assert_eq!(pick(Some("lab/cold"), &[one.clone(), cold.clone()]).unwrap(), "lab/cold");
        assert_eq!(pick(None, &[cold.clone(), one.clone()]).unwrap(), "lab/one");

        let hosted = pick(Some("deepseek/deepseek-flash"), &[one.clone()]).unwrap_err();
        assert!(hosted.contains("--model deepseek/deepseek-flash"), "{hosted}");
        let several = pick(None, &[one, two]).unwrap_err();
        assert!(["lab/one", "lab/two", "--model"].iter().all(|part| several.contains(part)), "{several}");
        let none = pick(None, &[cold]).unwrap_err();
        assert!(["lab/cold", "connection refused"].iter().all(|part| none.contains(part)), "{none}");
        let remote = LocalModel { local: false, ..model("lab/away", Some("not on this machine")) };
        let away = pick(None, &[remote]).unwrap_err();
        assert!(away.contains("lab/away: not on this machine"), "{away}");
        // Settings that give only a server's address list no model while it is down.
        let offline = choose(LocalSelection {
            configured: None,
            models: vec![],
            server_problems: vec!["no answer at 127.0.0.1:1".into()],
        }).unwrap_err();
        assert!(offline.contains("no answer at 127.0.0.1:1"), "{offline}");
    }
}
