//! Models served on this machine, found through OpenCode's own settings.
//!
//! A server's `/models` answer is the list: what is loaded changes while the
//! settings stay the same. A provider counts as local by its address, never by
//! its name, and every address a request could use has to be this machine's.

use crate::ServingRoute;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use url::Url;

/// A local server lists its models at once, even while it answers a worker.
pub(crate) const SERVER_TIMEOUT: Duration = Duration::from_secs(2);

/// The hosted route of `provider`, spelled exactly as OpenCode reads it. No
/// address in the user's or a project's settings turns one of these into a local
/// provider, and every provider without one has to be local.
pub fn hosted_route(provider: &str) -> Option<ServingRoute> {
    match provider {
        "qwencloud" | "hosted-token-plan" => Some(ServingRoute::HostedTokenPlan),
        "alibaba" | "alibaba-cn" | "hosted-payg" => Some(ServingRoute::HostedPayg),
        "deepseek" => Some(ServingRoute::HostedLogin),
        _ => None,
    }
}

/// `local` or `local-<name>`: a provider that claims a server on this machine.
fn claims_local(provider: &str) -> bool {
    provider == "local" || provider.starts_with("local-")
}

/// Where OpenCode sends a local model's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTarget {
    pub endpoint: Url,
    /// The server's name for the model; the settings may give it another.
    pub served: String,
}

/// One model of this machine's servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalModel {
    /// `provider/model`, as OpenCode takes it.
    pub selector: String,
    /// Variant IDs in declaration order.
    pub variants: Vec<String>,
    /// The configured selection, or the reasoning effort in the base model settings.
    pub default_variant: Option<String>,
    /// Every address its requests could use is this machine's.
    pub local: bool,
    /// Why it can't run now.
    pub problem: Option<String>,
}

/// What a launch that names no model can choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSelection {
    /// The settings' own default as `provider/model`, a hosted one included.
    pub configured: Option<String>,
    pub models: Vec<LocalModel>,
    /// Why a local provider's own server offers no model, where no entry in
    /// `models` says so. With both lists empty, the settings name no server on
    /// this machine.
    pub server_problems: Vec<String>,
}

/// One model a local server answers for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedModel {
    pub id: String,
    /// The context window, when the server reports it.
    pub context: Option<u64>,
}

/// The settings documents in force, as `opencode debug config` lists them.
/// Later documents win.
pub(crate) struct Settings(Vec<Value>);

impl Settings {
    pub(crate) fn parse(listing: &str) -> Result<Self, String> {
        serde_json::from_str(listing)
            .map(Self)
            .map_err(|_| "OpenCode did not list its settings as JSON".to_string())
    }

    pub(crate) fn default_model(&self) -> Option<String> {
        self.0.iter().rev().find_map(|source| {
            let model = &source["info"]["model"];
            // 2.7.0 lists the settings file's `provider/model` as an object.
            let named = || Some(format!("{}/{}", model["providerID"].as_str()?, model["model"].as_str()?));
            model.as_str().map(str::to_string).or_else(named)
        })
    }

    /// What each document says of `provider`, the winning one first.
    fn provider(&self, provider: &str) -> impl DoubleEndedIterator<Item = &Value> {
        self.0.iter().rev().map(move |source| &source["info"]["providers"][provider])
    }

    fn model(&self, provider: &str, id: &str) -> impl DoubleEndedIterator<Item = &Value> {
        self.provider(provider).map(move |entry| &entry["models"][id]).filter(|model| model.is_object())
    }

    /// Declared choices and the variant selected by the user's model setting.
    pub(crate) fn variants(&self, provider: &str, id: &str) -> (Vec<String>, Option<&str>) {
        let mut variants = Vec::new();
        for model in self.model(provider, id).rev() {
            for variant in model["variants"].as_array().into_iter().flatten().filter_map(|v| v["id"].as_str()) {
                if !variants.iter().any(|v| v == variant) {
                    variants.push(variant.to_owned());
                }
            }
        }
        let selection = self.0.iter().rev().find_map(|source| source["info"].get("model"));
        let default_variant = selection.and_then(|model| {
            if model["providerID"] == provider && model["model"] == id {
                model["variant"].as_str()
            } else {
                model.as_str()?.strip_prefix(&format!("{provider}/{id}"))?.strip_prefix('#')
            }
        }).filter(|v| variants.iter().any(|id| id == *v));
        (variants, default_variant)
    }

    pub(crate) fn base_effort(&self, provider: &str, id: &str) -> Option<&str> {
        self.model(provider, id).find_map(|model| model["settings"]["reasoningEffort"].as_str())
    }

    /// Whether the settings define this model, rather than only its provider.
    pub(crate) fn defines(&self, provider: &str, id: &str) -> bool {
        self.model(provider, id).next().is_some()
    }

    /// What the settings call this model when it isn't one to chat with, such as
    /// `embedding`. OpenCode keeps those out of its sessions.
    fn other_type(&self, provider: &str, id: &str) -> Option<&str> {
        self.model(provider, id).find_map(|model| model["type"].as_str()).filter(|kind| *kind != "chat")
    }

    /// Whether this model is meant to stay on this machine: its provider says so
    /// by name, or it or its provider has an address here.
    pub(crate) fn is_local(&self, provider: &str, id: &str) -> bool {
        let here = |raw: &str| require_loopback(raw, id).is_ok();
        hosted_route(provider).is_none()
            && (claims_local(provider)
                || self.model(provider, id).find_map(base_url).is_some_and(here)
                || self.provider(provider).find_map(base_url).is_some_and(here))
    }

    /// Where requests for `selector` go when it runs at the effort `variant`.
    /// Refuses any address off this machine, that of another effort included.
    pub(crate) fn target(&self, selector: &str, variant: Option<&str>) -> Result<LocalTarget, String> {
        let (provider, id) = selector.split_once('/').unwrap_or((selector, ""));
        if hosted_route(provider).is_some() {
            return Err(format!("{provider} is a hosted provider, so {selector} is not a local model"));
        }
        // Match the catalog: a server ID behind a configured alias is not
        // an independent choice that can bypass the alias's settings.
        if self.is_off(provider, id) || (!id.is_empty() && !self.defines(provider, id)
            && self.model_names(provider).any(|name| self.served(provider, name) == id))
        {
            return Err(format!("{selector} is disabled or listed under another name in OpenCode's settings"));
        }
        if id.contains('#') {
            return Err(format!(
                "OpenCode reads what follows `#` in {selector} as an effort. Give the model a name without it in OpenCode's settings"
            ));
        }
        if let Some(kind) = self.other_type(provider, id) {
            return Err(format!("OpenCode's settings call {selector} a model for {kind}, so no agent can run on it"));
        }
        // OpenCode merges the settings of each variant by its id, later entries
        // winning, and the chosen one's over the model's. `default` chooses none.
        let mut variants = HashMap::new();
        for entry in self.model(provider, id).flat_map(|model| model["variants"].as_array().into_iter().flatten().rev()) {
            if let Some(raw) = base_url(entry) {
                variants.entry(entry["id"].as_str().unwrap_or_default()).or_insert(raw);
            }
        }
        for raw in variants.values() {
            require_loopback(raw, selector)?;
        }
        // The variant's own address wins over the model's, and that over the provider's.
        let raw = variant
            .filter(|variant| *variant != "default")
            .and_then(|variant| variants.get(variant).copied())
            .or_else(|| self.model(provider, id).find_map(base_url))
            .or_else(|| self.provider(provider).find_map(base_url))
            .ok_or_else(|| format!("OpenCode's settings give no address (baseURL) for {selector}"))?;
        let endpoint = require_loopback(raw, selector)?;
        Ok(LocalTarget { endpoint, served: self.served(provider, id).to_string() })
    }

    /// Whether the settings turn this model off.
    fn is_off(&self, provider: &str, id: &str) -> bool {
        self.model(provider, id).find_map(|model| model["disabled"].as_bool()) == Some(true)
    }

    /// The server's name for a model.
    fn served<'a>(&'a self, provider: &str, id: &'a str) -> &'a str {
        self.model(provider, id).find_map(|model| model["modelID"].as_str()).unwrap_or(id)
    }

    fn model_names(&self, provider: &str) -> impl Iterator<Item = &String> {
        self.provider(provider)
            .filter_map(|entry| entry["models"].as_object())
            .flat_map(|models| models.keys())
    }

    /// Every model the settings define and leave on, as `provider/model`.
    pub(crate) fn defined_models(&self) -> BTreeSet<String> {
        self.providers().into_iter()
            .flat_map(|provider| self.model_names(provider).filter(|id| !self.is_off(provider, id)).map(move |id| format!("{provider}/{id}")))
            .collect()
    }

    fn providers(&self) -> BTreeSet<&String> {
        self.0
            .iter()
            .filter_map(|source| source["info"]["providers"].as_object())
            .flat_map(|providers| providers.keys())
            .collect()
    }

    /// The providers that have an address on this machine, their own or one
    /// model's. OpenCode's policies read `*` and `?` in a name as wildcards, so
    /// such a name is left out.
    pub(crate) fn local_providers(&self) -> Vec<&String> {
        self.providers()
            .into_iter()
            .filter(|provider| !provider.contains(['*', '?']))
            .filter(|provider| {
                let models = self.provider(provider).filter_map(|entry| entry["models"].as_object()).flat_map(|models| models.keys());
                models
                    .map(String::as_str)
                    .chain([""])
                    .any(|id| !self.is_off(provider, id) && self.target(&format!("{provider}/{id}"), None).is_ok())
            })
            .collect()
    }

    /// Every model of the local providers: those the settings define, and those
    /// the servers answer for right now. No server is waited for past `deadline`.
    pub(crate) fn local_selection(&self, deadline: Option<Instant>) -> LocalSelection {
        let providers = self.providers();
        let mut answers: HashMap<Url, Result<Vec<ServedModel>, String>> = HashMap::new();
        let mut ask = |endpoint: &Url| {
            answers.entry(endpoint.clone()).or_insert_with(|| {
                let left = deadline.map_or(SERVER_TIMEOUT, |deadline| deadline.saturating_duration_since(Instant::now()));
                if left.is_zero() {
                    return Err(format!("no time was left to ask the local model server at {}", without_secrets(endpoint)));
                }
                served_models(endpoint, left.min(SERVER_TIMEOUT))
            }).clone()
        };
        let mut found: Vec<LocalModel> = Vec::new();
        let mut server_problems = Vec::new();
        for provider in providers {
            let earlier = found.len();
            let defined: BTreeSet<&String> = self.model_names(provider).collect();
            // The settings decide about each model they define, under its name
            // there and the server's: the live list does not offer it again.
            let mut covered: BTreeSet<String> =
                defined.iter().flat_map(|id| [id.as_str(), self.served(provider, id)]).map(str::to_string).collect();
            for id in defined.into_iter().filter(|id| self.is_local(provider, id)) {
                if self.is_off(provider, id) || self.other_type(provider, id).is_some() {
                    continue;
                }
                let selector = format!("{provider}/{id}");
                let target = self.target(&selector, None);
                let (variants, selected) = self.variants(provider, id);
                let default_variant = selected.or_else(|| self.base_effort(provider, id)).map(str::to_owned);
                found.push(LocalModel {
                    selector, variants, default_variant,
                    local: target.is_ok(),
                    problem: target.and_then(|target| require_served(&target, ask(&target.endpoint)?)).err(),
                });
            }
            if !self.is_local(provider, "") {
                continue;
            }
            // Without a model name this is the provider's own address.
            let endpoint = match self.target(provider, None) {
                Ok(target) => target.endpoint,
                Err(problem) => {
                    // Its models may each have an address of their own.
                    if found.len() == earlier {
                        server_problems.push(problem);
                    }
                    continue;
                }
            };
            let served = match ask(&endpoint) {
                Ok(served) => served,
                Err(problem) => {
                    if !found[earlier..].iter().any(|model| model.problem.as_ref() == Some(&problem)) {
                        server_problems.push(problem);
                    }
                    continue;
                }
            };
            for model in served {
                if covered.insert(model.id.clone()) {
                    let selector = format!("{provider}/{}", model.id);
                    let problem = self.target(&selector, None).err();
                    found.push(LocalModel { selector, local: problem.is_none(), problem, variants: Vec::new(), default_variant: None });
                }
            }
            if found.len() == earlier {
                server_problems.push(format!(
                    "the local model server at {} has no model loaded that an agent can run",
                    without_secrets(&endpoint)
                ));
            }
        }
        LocalSelection { configured: self.default_model(), models: found, server_problems }
    }
}

fn base_url(entry: &Value) -> Option<&str> {
    entry["settings"]["baseURL"].as_str()
}

fn require_loopback(raw: &str, model: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|error| format!("OpenCode's address for {model} is not a URL: {error}"))?;
    let here = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    if here {
        return Ok(url);
    }
    Err(format!(
        "OpenCode's settings send {model} to {}, which is not this machine, so it can't run as a local model",
        url.host_str().unwrap_or("an address without a host")
    ))
}

/// Check that a local server is up and serves `target`'s model now.
///
/// This only lists the models: a server with one slot answers that while
/// another worker keeps it busy, and a completion would wait its turn.
pub fn check_local_server(target: &LocalTarget, timeout: Duration) -> Result<ServedModel, String> {
    require_served(target, served_models(&target.endpoint, timeout)?)
}

fn require_served(target: &LocalTarget, served: Vec<ServedModel>) -> Result<ServedModel, String> {
    let names = served.iter().map(|model| model.id.as_str()).collect::<Vec<_>>().join(", ");
    served.into_iter().find(|model| model.id == target.served).ok_or_else(|| {
        format!(
            "the local model server at {} does not serve {}. It serves: {}",
            without_secrets(&target.endpoint),
            target.served,
            if names.is_empty() { "nothing" } else { &names }
        )
    })
}

fn served_models(endpoint: &Url, timeout: Duration) -> Result<Vec<ServedModel>, String> {
    let shown = without_secrets(endpoint);
    let mut list = shown.clone();
    list.set_path(&format!("{}/models", endpoint.path().trim_end_matches('/')));
    let answer: Value = ureq::AgentBuilder::new()
        .timeout(timeout)
        // A redirect could leave this machine.
        .redirects(0)
        .build()
        .get(list.as_str())
        .call()
        .map_err(|error| {
            let problem = match error {
                ureq::Error::Status(code, _) => format!("it returned HTTP {code}"),
                ureq::Error::Transport(_) => "connection failed or timed out".to_string(),
            };
            format!(
                "the local model server at {shown} did not answer: {problem}. Cassy does not start it. Start it in a terminal of your own, load the model and keep it open, then retry"
            )
        })?
        .into_json()
        .map_err(|error| format!("{shown} did not list its models as JSON: {error}"))?;
    Ok(answer["data"]
        .as_array()
        .into_iter()
        .flatten()
        // Some servers say which of their models can't chat.
        .filter(|model| !model["type"].as_str().is_some_and(|kind| kind.starts_with("embedding")))
        .filter_map(|model| {
            Some(ServedModel {
                id: model["id"].as_str()?.to_string(),
                // vLLM and llama.cpp, in that order.
                context: model["max_model_len"].as_u64().or_else(|| model["meta"]["n_ctx"].as_u64()),
            })
        })
        .collect())
}

fn without_secrets(url: &Url) -> Url {
    let mut safe = url.clone();
    let _ = safe.set_username("");
    let _ = safe.set_password(None);
    safe.set_query(None);
    safe.set_fragment(None);
    safe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_address_a_request_could_use_must_be_this_machines() {
        let target = |provider: &str, entry: Value| {
            let documents = serde_json::json!([
                {"info": {"providers": {provider: {"settings": {"baseURL": "http://127.0.0.1:1/v1"}}}}},
                {"info": {"providers": {provider: entry}}},
                {"type": "directory"},
            ]);
            let settings = Settings::parse(&documents.to_string()).unwrap();
            // Whatever may leave this machine is still held to the local rule.
            assert_eq!(settings.is_local(provider, "m/x"), provider != "deepseek");
            settings.target(&format!("{provider}/m/x"), Some("high"))
        };
        let at = |address: &str| serde_json::json!({"baseURL": address});
        for here in ["http://localhost:5/v1", "http://[::1]:5/v1", "http://127.9.0.1:5/v1"] {
            let found = target("lmstudio", serde_json::json!({"models": {"m/x": {"settings": at(here), "modelID": "real"}}})).unwrap();
            assert_eq!((found.endpoint.as_str(), found.served.as_str()), (here, "real"));
        }
        // The chosen effort's address is the one checked, its latest entry winning.
        let variants = serde_json::json!([
            {"id": "high", "settings": at("http://127.0.0.1:6/v1")},
            {"id": "low", "settings": at("http://127.0.0.1:7/v1")},
            {"id": "high", "settings": at("http://127.0.0.1:8/v1")},
        ]);
        let entry = serde_json::json!({"models": {"m/x": {"settings": at("http://127.0.0.1:5/v1"), "variants": variants}}});
        assert_eq!(target("lmstudio", entry).unwrap().endpoint.port(), Some(8));
        let away = at("http://192.168.1.9:5/v1");
        for entry in [
            serde_json::json!({"models": {"m/x": {"settings": away}}}),
            serde_json::json!({"models": {"m/x": {"variants": [{"id": "low", "settings": away}]}}}),
        ] {
            let error = target("lmstudio", entry).unwrap_err();
            assert!(error.contains("192.168.1.9"), "{error}");
        }
        assert!(target("deepseek", serde_json::json!({})).is_err());
    }
}
