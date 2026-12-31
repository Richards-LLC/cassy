//! Models served on this machine, found through OpenCode's own settings.
//!
//! A server's `/models` answer is the list: what is loaded changes while the
//! settings stay the same. A provider counts as local by its address, never by
//! its name, and every address a request could use has to be this machine's.

use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use url::Url;

/// A local server lists its models at once, even while it answers a worker.
pub(crate) const SERVER_TIMEOUT: Duration = Duration::from_secs(2);

/// Providers with a hosted route of their own. No address in the user's or a
/// project's settings turns one of these into a local one.
const HOSTED_PROVIDERS: [&str; 6] = ["qwencloud", "hosted-token-plan", "alibaba", "alibaba-cn", "hosted-payg", "deepseek"];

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
    /// Every address its requests could use is this machine's.
    pub local: bool,
    /// Why it can't run now.
    pub problem: Option<String>,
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

    /// What each document says of `provider`, the winning one first.
    fn provider(&self, provider: &str) -> impl Iterator<Item = &Value> {
        self.0.iter().rev().map(move |source| &source["info"]["providers"][provider])
    }

    fn model(&self, provider: &str, id: &str) -> impl Iterator<Item = &Value> {
        self.provider(provider).map(move |entry| &entry["models"][id]).filter(|model| model.is_object())
    }

    /// Whether the settings define this model, rather than only its provider.
    pub(crate) fn defines(&self, provider: &str, id: &str) -> bool {
        self.model(provider, id).next().is_some()
    }

    /// Whether this model is meant to stay on this machine: its provider says so
    /// by name, or it or its provider has an address here.
    pub(crate) fn is_local(&self, provider: &str, id: &str) -> bool {
        let here = |raw: &str| require_loopback(raw, id).is_ok();
        !HOSTED_PROVIDERS.contains(&provider)
            && (claims_local(provider)
                || self.model(provider, id).find_map(base_url).is_some_and(here)
                || self.provider(provider).find_map(base_url).is_some_and(here))
    }

    /// Where requests for `selector` go. Refuses any address off this machine.
    pub(crate) fn target(&self, selector: &str) -> Result<LocalTarget, String> {
        let (provider, id) = selector.split_once('/').unwrap_or((selector, ""));
        if HOSTED_PROVIDERS.contains(&provider) {
            return Err(format!("{provider} is a hosted provider, so {selector} is not a local model"));
        }
        if id.contains('#') {
            return Err(format!(
                "OpenCode reads what follows `#` in {selector} as an effort. Give the model a name without it in OpenCode's settings"
            ));
        }
        // A model's own address wins over its provider's.
        let raw = self
            .model(provider, id)
            .find_map(base_url)
            .or_else(|| self.provider(provider).find_map(base_url))
            .ok_or_else(|| format!("OpenCode's settings give no address (baseURL) for {selector}"))?;
        let endpoint = require_loopback(raw, selector)?;

        // OpenCode merges the chosen variant's settings over the model's. Check
        // the effective address of every variant before calling the model local.
        let mut checked = BTreeSet::new();
        for model in self.model(provider, id) {
            for variant in model["variants"].as_array().into_iter().flatten() {
                if let Some(raw) = base_url(variant)
                    && variant["id"].as_str().is_none_or(|id| checked.insert(id))
                {
                    require_loopback(raw, selector)?;
                }
            }
        }
        let served = self.model(provider, id).find_map(|model| model["modelID"].as_str()).unwrap_or(id);
        Ok(LocalTarget { endpoint, served: served.to_string() })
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
                models.map(String::as_str).chain([""]).any(|id| self.target(&format!("{provider}/{id}")).is_ok())
            })
            .collect()
    }

    /// Every model of the local providers: those the settings define, and those
    /// the servers answer for right now.
    pub(crate) fn local_models(&self) -> Vec<LocalModel> {
        let providers = self.providers();
        let mut answers: HashMap<Url, Result<Vec<ServedModel>, String>> = HashMap::new();
        let mut ask = |endpoint: &Url| {
            answers.entry(endpoint.clone()).or_insert_with(|| served_models(endpoint, SERVER_TIMEOUT)).clone()
        };
        let mut found = Vec::new();
        for provider in providers {
            let defined: BTreeSet<&String> = self
                .provider(provider)
                .filter_map(|entry| entry["models"].as_object())
                .flat_map(|models| models.keys())
                .collect();
            // A model the settings rename or turn off is not offered again
            // under the server's name for it.
            let mut covered = BTreeSet::new();
            for id in defined.into_iter().filter(|id| self.is_local(provider, id)) {
                let selector = format!("{provider}/{id}");
                let target = self.target(&selector);
                covered.insert(target.as_ref().map_or_else(|_| id.clone(), |target| target.served.clone()));
                if self.model(provider, id).find_map(|model| model["disabled"].as_bool()) == Some(true) {
                    continue;
                }
                found.push(LocalModel {
                    selector,
                    local: target.is_ok(),
                    problem: target.and_then(|target| require_served(&target, ask(&target.endpoint)?)).err(),
                });
            }
            // An empty model name leaves only the provider's own address.
            let here = self.is_local(provider, "").then(|| self.target(&format!("{provider}/")).ok()).flatten();
            for model in here.and_then(|target| ask(&target.endpoint).ok()).into_iter().flatten() {
                if covered.insert(model.id.clone()) {
                    let selector = format!("{provider}/{}", model.id);
                    let problem = self.target(&selector).err();
                    found.push(LocalModel { selector, local: problem.is_none(), problem });
                }
            }
        }
        found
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
                "the local model server at {shown} did not answer: {problem}. Cassy does not start it. Start it in a terminal of your own, load the model and keep it open, then retry. For the local Qwen4 that is `oc-qwen4`"
            )
        })?
        .into_json()
        .map_err(|error| format!("{shown} did not list its models as JSON: {error}"))?;
    Ok(answer["data"]
        .as_array()
        .into_iter()
        .flatten()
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
            settings.target(&format!("{provider}/m/x"))
        };
        let at = |address: &str| serde_json::json!({"baseURL": address});
        for here in ["http://localhost:5/v1", "http://[::1]:5/v1", "http://127.9.0.1:5/v1"] {
            let found = target("lmstudio", serde_json::json!({"models": {"m/x": {"settings": at(here), "modelID": "real"}}})).unwrap();
            assert_eq!((found.endpoint.as_str(), found.served.as_str()), (here, "real"));
        }
        let away = at("http://192.168.1.9:5/v1");
        for entry in [
            serde_json::json!({"models": {"m/x": {"settings": away}}}),
            serde_json::json!({"models": {"m/x": {"variants": [{"id": "high", "settings": away}]}}}),
        ] {
            let error = target("lmstudio", entry).unwrap_err();
            assert!(error.contains("192.168.1.9"), "{error}");
        }
        assert!(target("deepseek", serde_json::json!({})).is_err());
    }
}
