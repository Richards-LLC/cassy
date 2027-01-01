//! Bounded preflight for OpenCode's local and hosted OpenAI-compatible routes.
//!
//! A local route is identified by the address the user's own OpenCode settings
//! give its provider, and probed by listing the server's models: whatever the
//! user has loaded can run, without a receipt. The
//! pay-as-you-go probe also sends a one-token chat completion. The Token Plan probe is intentionally smaller: the completion
//! itself is the remote auth/answerability check, and no model-list request is
//! made. In particular, the Token Plan Anthropic endpoint has no model-list
//! route and must never be probed here. No probe persists response data or
//! includes response bodies in errors.

use std::time::Duration;

use cas_pty::{OpenCodeAt, ServingIdentity, ServingRoute};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

const MODEL_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(2);

/// DashScope pay-as-you-go credentials. The value is read only at probe time
/// and is never copied into a receipt, generated OpenCode config, or an error.
pub const DASHSCOPE_API_KEY_ENV: &str = "DASHSCOPE_API_KEY";

/// QwenCloud Token Plan credentials. Token Plan keys are dedicated `sk-sp-`
/// keys and are not interchangeable with DashScope pay-as-you-go keys.
pub const QWENCLOUD_TOKEN_PLAN_API_KEY_ENV: &str = "QWENCLOUD_TOKEN_PLAN_API_KEY";

/// International DashScope OpenAI-compatible endpoint from Qwen Cloud's
/// current API documentation.
pub const DASHSCOPE_INTL_ENDPOINT: &str = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";

/// Mainland China DashScope OpenAI-compatible endpoint.  Region selection is
/// explicit through `alibaba-cn/...`; it is never inferred from a failed
/// international request.
pub const DASHSCOPE_CN_ENDPOINT: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";

pub use cas_factory_ops::factory_preflight::{
    QWENCLOUD_TOKEN_PLAN_ENDPOINT, QWENCLOUD_TOKEN_PLAN_PROVIDER,
};

/// Canonical OpenCode provider id for DashScope pay-as-you-go.
pub const HOSTED_PAYG_PROVIDER: &str = "alibaba";
/// Legacy T8 name retained for callers that used the DashScope provider.
pub const HOSTED_QWEN_PROVIDER: &str = HOSTED_PAYG_PROVIDER;
pub const HOSTED_QWEN_CN_PROVIDER: &str = "alibaba-cn";
pub const HOSTED_QWEN_MODEL: &str = "qwen3.8-max";

/// Alternate explicit spelling accepted for operator configuration. The
/// canonical selector remains `qwencloud/qwen3.8-max`.
pub const HOSTED_TOKEN_PLAN_PROVIDER: &str = "hosted-token-plan";

/// Alternate explicit spelling accepted for operator configuration.
pub const HOSTED_PAYG_SELECTOR_PROVIDER: &str = "hosted-payg";

/// Qwen3.8-Max's own reasoning variants.  These are intentionally separate
/// from the local server's probed effort set.
pub const HOSTED_PAYG_ACCEPTED_EFFORTS: [cas_mux::Effort; 3] = [
    cas_mux::Effort::Low,
    cas_mux::Effort::Medium,
    cas_mux::Effort::XHigh,
];

/// QwenCloud's Token Plan qwen3.8-max table. The values currently match the
/// pay-as-you-go model, but the wire contract is separate: Token Plan uses
/// OpenAI-compatible `enable_thinking` body configuration and must not inherit
/// a future pay-as-you-go remapping.
pub const HOSTED_TOKEN_PLAN_ACCEPTED_EFFORTS: [cas_mux::Effort; 3] = [
    cas_mux::Effort::Low,
    cas_mux::Effort::Medium,
    cas_mux::Effort::XHigh,
];

/// T8 compatibility alias for the DashScope hosted effort table.
pub const HOSTED_QWEN_ACCEPTED_EFFORTS: [cas_mux::Effort; 3] = HOSTED_PAYG_ACCEPTED_EFFORTS;

/// Explicit hosted billing lane selected by the provider/model selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedLane {
    TokenPlan,
    Payg,
}

impl HostedLane {
    pub const fn route(self) -> ServingRoute {
        match self {
            Self::TokenPlan => ServingRoute::HostedTokenPlan,
            Self::Payg => ServingRoute::HostedPayg,
        }
    }

    pub const fn key_env(self) -> &'static str {
        match self {
            Self::TokenPlan => QWENCLOUD_TOKEN_PLAN_API_KEY_ENV,
            Self::Payg => DASHSCOPE_API_KEY_ENV,
        }
    }

    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::TokenPlan => QWENCLOUD_TOKEN_PLAN_ENDPOINT,
            Self::Payg => DASHSCOPE_INTL_ENDPOINT,
        }
    }

    pub const fn accepted_efforts(self) -> &'static [cas_mux::Effort] {
        match self {
            Self::TokenPlan => &HOSTED_TOKEN_PLAN_ACCEPTED_EFFORTS,
            Self::Payg => &HOSTED_PAYG_ACCEPTED_EFFORTS,
        }
    }

    pub const fn uses_model_list(self) -> bool {
        matches!(self, Self::Payg)
    }

    pub const fn wire_contract(self) -> &'static str {
        match self {
            Self::TokenPlan => "extra_body.enable_thinking",
            Self::Payg => "reasoning_effort",
        }
    }
}

/// A route selector carried by the OpenCode `provider/model` selector.
pub type OpenCodeRoute = ServingRoute;

/// Status of a route-specific support claim.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SupportClaimStatus {
    PendingKey,
    PendingConformance,
    Supported,
}

/// Secret-free, route-specific support evidence.
///
/// A local claim and a hosted claim are independent.  In particular, a
/// missing hosted key does not invalidate a local endpoint claim.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OpenCodeSupportClaim {
    pub route: ServingRoute,
    pub serving_identity: ServingIdentity,
    pub status: SupportClaimStatus,
}

/// Resolve the route-stamped typed receipt that is allowed to back a hosted
/// support claim. A local one needs an address on this machine instead. A live auth probe proves only that the endpoint answered;
/// it cannot substitute for the full PTY/session/lifecycle matrix.
fn support_claim_for_selector(
    selector: &str,
    at: &OpenCodeAt,
    settings_budget: Option<Duration>,
) -> Result<OpenCodeSupportClaim, String> {
    let route = opencode_route_for_selector(selector)?;
    let serving_identity = match route {
        ServingRoute::HostedTokenPlan | ServingRoute::HostedPayg => {
            hosted_serving_identity(selector)?
        }
        ServingRoute::Local => {
            // The user chose and loaded this model, so its address is the whole
            // check here. Whether its server answers is the preflight's.
            let target = at.local_target(selector, settings_budget)?;
            let (provider, _) = selector.split_once('/').unwrap_or((selector, ""));
            return Ok(OpenCodeSupportClaim {
                route,
                serving_identity: ServingIdentity {
                    provider: provider.to_string(),
                    model: target.served,
                    endpoint: safe_endpoint_display(&target.endpoint),
                },
                status: SupportClaimStatus::Supported,
            });
        }
        ServingRoute::HostedLogin => {
            let (provider, model) = selector.split_once('/').unwrap_or((selector, ""));
            ServingIdentity {
                provider: provider.to_string(),
                model: model.to_string(),
                endpoint: cas_pty::DEEPSEEK_ENDPOINT.to_string(),
            }
        }
        ServingRoute::Hosted => {
            return Err(
                "legacy OpenCode hosted route has no billing identity and cannot carry a support claim"
                    .to_string(),
            );
        }
    };
    let supported = cas_pty::harness_conformance_receipts()
        .map_err(|error| format!("OpenCode conformance receipt could not be decoded: {error}"))?
        .into_iter()
        .any(|receipt| {
            receipt.harness == cas_pty::Harness::OpenCode
                && receipt.route == Some(route)
                && receipt.serving_identity.as_ref() == Some(&serving_identity)
                && receipt.validates_pin()
        });
    Ok(OpenCodeSupportClaim {
        route,
        serving_identity,
        status: if supported {
            SupportClaimStatus::Supported
        } else {
            SupportClaimStatus::PendingConformance
        },
    })
}

/// Fail closed before queue insertion when a local model would leave this
/// machine, or a hosted one does not have a matching passing typed receipt. This gate is deliberately independent of
/// credentials: a valid key and successful tiny completion are necessary but
/// do not prove the factory lifecycle.
pub fn require_supported_selector(
    selector: &str,
    at: &OpenCodeAt,
    settings_budget: Option<Duration>,
) -> Result<OpenCodeSupportClaim, String> {
    let claim = support_claim_for_selector(selector, at, settings_budget)?;
    if claim.status == SupportClaimStatus::Supported {
        return Ok(claim);
    }
    Err(format!(
        "OpenCode route {} for selector {selector:?} at {} remains pending-conformance: no matching passing typed live receipt is embedded",
        match claim.route {
            ServingRoute::Local => "local",
            ServingRoute::HostedTokenPlan => "hosted-token-plan",
            ServingRoute::HostedPayg => "hosted-payg",
            ServingRoute::HostedLogin => "hosted-login",
            ServingRoute::Hosted => "hosted",
        },
        claim.serving_identity.endpoint,
    ))
}

/// Whether a launch from `at` can run `selector` now: a local model's address
/// and server, or a hosted one's receipt and its key or login.
pub fn preflight_opencode_model(selector: &str, at: &OpenCodeAt) -> Result<(), String> {
    preflight_model(selector, at, || Ok(at.models()?.iter().any(|model| model == selector)))
}

fn preflight_model(
    selector: &str,
    at: &OpenCodeAt,
    offered: impl FnOnce() -> Result<bool, String>,
) -> Result<(), String> {
    let claim = require_supported_selector(selector, at, None)?;
    let identity = &claim.serving_identity;
    match claim.route {
        ServingRoute::Local => preflight_local_endpoint(&identity.endpoint, &identity.model, MODEL_PREFLIGHT_TIMEOUT),
        ServingRoute::HostedLogin => {
            at.check_deepseek_login()?;
            if offered()? {
                Ok(())
            } else {
                Err(format!("OpenCode does not offer {selector}. Check that it is enabled in your OpenCode settings"))
            }
        }
        _ => preflight_hosted_from_env(selector, MODEL_PREFLIGHT_TIMEOUT).map(|_| ()),
    }
}

/// One model of the machine's OpenCode, as a launch sheet offers it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OpenCodeLaunchModel {
    pub id: String,
    /// Cassy may start this model: this machine serves it, or Cassy holds a
    /// passing check of it.
    pub checked: bool,
    /// Every address its requests could use is this machine's.
    pub local: bool,
    /// Why it can't start now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Check structured identities and parsed CLI selectors before publishing
/// them. Startup uses the exact keys, including ones we cannot display.
pub fn public_opencode_selector(id: &str) -> bool {
    let Some((provider, model)) = id.split_once('/') else { return false };
    let component = |part: &str| {
        let lower = part.to_ascii_lowercase();
        let key = lower.strip_prefix("sk-").or_else(|| lower.split_once("-sk-").map(|(_, key)| key));
        !part.is_empty() && !matches!(part, "." | "..")
            && part.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-+:".contains(&c))
            && !key.is_some_and(|key| key.len() >= 6)
            && !lower.split_once(':').is_some_and(|(field, _)| matches!(field,
                "authorization" | "auth" | "bearer" | "accesstoken" | "access_token" | "token"
                | "apikey" | "api_key" | "api-key" | "key" | "secret" | "credential" | "password"))
    };
    component(provider) && !provider.contains(':') && model.split('/').all(component)
        && cas_core::secrets::first_secret(id).is_none()
}

/// Every model a launch from `at` could name, the startable ones first: what the
/// local servers answer for now, then what else OpenCode lists.
/// DeepSeek's checked model is there without a login too, with what is missing.
pub fn opencode_launch_models(at: &OpenCodeAt) -> Result<Vec<OpenCodeLaunchModel>, String> {
    at.check_install()?;
    let receipts = cas_pty::harness_conformance_receipts().map_err(|error| error.to_string())?;
    let checked = |id: &str| {
        receipts.iter().filter(|receipt| receipt.harness == cas_pty::Harness::OpenCode && receipt.validates_pin())
            .filter(|receipt| receipt.route != Some(ServingRoute::Local))
            .filter_map(|receipt| receipt.serving_identity.as_ref())
            .any(|identity| id.split_once('/') == Some((identity.provider.as_str(), identity.model.as_str())))
    };
    let mut models: Vec<OpenCodeLaunchModel> = at.local_models()?.into_iter()
        .filter(|model| public_opencode_selector(&model.selector))
        .map(|model| OpenCodeLaunchModel {
            id: model.selector, checked: true, local: model.local,
            reason: model.problem.map(|_| "Check the local server and load the model, then refresh.".into()),
        })
        .collect();
    let offered = at.models()?;
    let missing = (!offered.iter().any(|id| id == cas_pty::DEEPSEEK_MODEL)).then(|| cas_pty::DEEPSEEK_MODEL.to_string());
    let others: Vec<String> = offered.iter().cloned().chain(missing)
        .filter(|id| public_opencode_selector(id) && !models.iter().any(|model| model.id == *id)).collect();
    models.extend(others.into_iter().map(|id| {
        let checked = checked(&id);
        let reason = if checked {
            preflight_model(&id, at, || Ok(offered.contains(&id))).err().map(|_| {
                if id == cas_pty::DEEPSEEK_MODEL {
                    "Check the DeepSeek login in this profile’s auth.json and enable the model.".into()
                } else {
                    "Check this profile’s provider settings and refresh.".into()
                }
            })
        } else {
            Some("Not checked with Cassy yet".to_string())
        };
        OpenCodeLaunchModel { id, checked, local: false, reason }
    }));
    models.sort_by_key(|model| (model.reason.is_some(), !model.checked));
    Ok(models)
}

/// Evidence returned after hosted provider authentication and model probes.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HostedEndpointPreflight {
    pub route: ServingRoute,
    pub serving_identity: ServingIdentity,
    pub loaded_models: Vec<String>,
    pub accepted_efforts: Vec<String>,
    pub authenticated: bool,
    pub answerable: bool,
}

/// Classify a complete OpenCode provider/model selector into one explicit
/// serving route. Requiring the provider prefix is important: a hosted
/// failure must never silently fall back to a local endpoint (or vice versa).
/// A provider without a hosted route can only be local. Its name proves
/// nothing, so [`require_supported_selector`] checks its address.
pub fn opencode_route_for_selector(selector: &str) -> Result<ServingRoute, String> {
    let selector = selector.trim();
    let Some((provider, model)) = selector.split_once('/') else {
        return Err(format!(
            "OpenCode model selector {selector:?} must explicitly name a route as provider/model; use the provider of a model server on this machine, or deepseek/deepseek-flash"
        ));
    };
    if provider.trim().is_empty() || model.trim().is_empty() {
        return Err(format!(
            "OpenCode model selector {selector:?} must contain a non-empty provider and model"
        ));
    }
    Ok(cas_pty::hosted_route(provider).unwrap_or(ServingRoute::Local))
}

/// Return the explicit hosted billing lane selected by a provider/model
/// selector. A selector without a provider is rejected rather than inferred.
pub fn hosted_lane_for_selector(selector: &str) -> Result<HostedLane, String> {
    let Some((provider, _model)) = selector.trim().split_once('/') else {
        return Err(format!(
            "hosted OpenCode selector {selector:?} must explicitly name a lane as provider/model"
        ));
    };
    match provider.trim().to_ascii_lowercase().as_str() {
        QWENCLOUD_TOKEN_PLAN_PROVIDER | HOSTED_TOKEN_PLAN_PROVIDER => Ok(HostedLane::TokenPlan),
        HOSTED_PAYG_PROVIDER | HOSTED_QWEN_CN_PROVIDER | HOSTED_PAYG_SELECTOR_PROVIDER => {
            Ok(HostedLane::Payg)
        }
        other => Err(format!(
            "OpenCode hosted provider {other:?} is not a supported billing lane; choose {QWENCLOUD_TOKEN_PLAN_PROVIDER:?} for Token Plan or {HOSTED_PAYG_PROVIDER:?} for pay-as-you-go"
        )),
    }
}

/// Return the documented hosted endpoint for a provider selector.
pub fn hosted_endpoint_for_provider(provider: &str) -> Result<&'static str, String> {
    match provider.trim().to_ascii_lowercase().as_str() {
        QWENCLOUD_TOKEN_PLAN_PROVIDER | HOSTED_TOKEN_PLAN_PROVIDER => {
            Ok(QWENCLOUD_TOKEN_PLAN_ENDPOINT)
        }
        HOSTED_PAYG_PROVIDER | HOSTED_PAYG_SELECTOR_PROVIDER => Ok(DASHSCOPE_INTL_ENDPOINT),
        HOSTED_QWEN_CN_PROVIDER => Ok(DASHSCOPE_CN_ENDPOINT),
        other => Err(format!(
            "OpenCode hosted provider {other:?} is unsupported; expected {QWENCLOUD_TOKEN_PLAN_PROVIDER:?}, {HOSTED_PAYG_PROVIDER:?}, or {HOSTED_QWEN_CN_PROVIDER:?}"
        )),
    }
}

/// Validate the hosted route's model and return its secret-free identity.
pub fn hosted_serving_identity(selector: &str) -> Result<ServingIdentity, String> {
    let Some((provider, model)) = selector.trim().split_once('/') else {
        return Err(format!(
            "hosted OpenCode selector {selector:?} must be provider/model"
        ));
    };
    let provider = provider.trim().to_ascii_lowercase();
    let model = model.trim();
    let lane = hosted_lane_for_selector(selector)?;
    if model != HOSTED_QWEN_MODEL {
        return Err(format!(
            "hosted OpenCode provider {provider:?} on the {} lane currently supports model {HOSTED_QWEN_MODEL:?}; received {model:?}",
            lane_name(lane)
        ));
    }
    let endpoint = hosted_endpoint_for_provider(&provider)?.to_string();
    Ok(ServingIdentity {
        provider,
        model: model.to_string(),
        endpoint,
    })
}

/// Validate a requested effort against the selected hosted lane's own table.
/// The provider compatibility layer may map OpenAI values; rejecting them here
/// preserves the exact Cassy request in the spawn spec.
pub fn validate_hosted_effort(effort: Option<cas_mux::Effort>) -> Result<(), String> {
    validate_hosted_effort_for_lane(HostedLane::Payg, effort)
}

pub fn validate_hosted_effort_for_lane(
    lane: HostedLane,
    effort: Option<cas_mux::Effort>,
) -> Result<(), String> {
    let Some(effort) = effort else {
        return Ok(());
    };
    if lane.accepted_efforts().contains(&effort) {
        return Ok(());
    }
    Err(format!(
        "hosted OpenCode {} lane model {HOSTED_QWEN_MODEL:?} rejects effort {effort}; accepted {} efforts: [{}] (accepted hosted efforts: [{}]). No effort remapping is performed.",
        lane_name(lane),
        lane_name(lane),
        format_efforts(lane.accepted_efforts()),
        format_efforts(lane.accepted_efforts())
    ))
}

fn lane_name(lane: HostedLane) -> &'static str {
    match lane {
        HostedLane::TokenPlan => "hosted-token-plan",
        HostedLane::Payg => "hosted-payg",
    }
}

fn format_efforts(efforts: &[cas_mux::Effort]) -> String {
    efforts
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Validate only the key's non-secret prefix against its explicit hosted lane.
/// This is intentionally separate from network probing so an accidental key
/// mix-up cannot consume a provider request or silently change billing.
pub fn validate_hosted_api_key(lane: HostedLane, api_key: Option<&str>) -> Result<(), String> {
    let key = api_key
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            format!(
                "{} lane requires {}; live hosted conformance remains pending-key",
                lane_name(lane),
                lane.key_env()
            )
        })?;
    let observed = key_prefix_class(key);
    let valid = match lane {
        HostedLane::TokenPlan => observed == "sk-sp-",
        HostedLane::Payg => matches!(observed, "sk-" | "sk-ws-"),
    };
    if valid {
        return Ok(());
    }
    let expected = match lane {
        HostedLane::TokenPlan => "sk-sp-",
        HostedLane::Payg => "sk- or sk-ws-",
    };
    Err(format!(
        "{} lane key prefix mismatch: expected {expected}, received {observed}; set {} for this lane. No secret was inspected or echoed.",
        lane_name(lane),
        lane.key_env()
    ))
}

fn key_prefix_class(key: &str) -> &'static str {
    if key.starts_with("sk-sp-") {
        "sk-sp-"
    } else if key.starts_with("sk-ws-") {
        "sk-ws-"
    } else if key.starts_with("sk-") {
        "sk-"
    } else {
        "unknown"
    }
}

/// Probe a hosted route with a key supplied by the caller.
///
/// Pay-as-you-go performs the T8 model-list plus one-token completion probe.
/// Token Plan performs only one-token completion: that request validates both
/// authentication and answerability, and deliberately avoids model discovery.
/// Only status classes and secret-free metadata are returned in errors; the key
/// is sent solely as an Authorization header and is never interpolated into
/// output.
pub fn preflight_hosted_endpoint(
    selector: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> Result<HostedEndpointPreflight, String> {
    let identity = hosted_serving_identity(selector)?;
    preflight_hosted_endpoint_at(selector, &identity.endpoint, api_key, timeout)
}

/// Probe a hosted selector against an explicit OpenAI-compatible endpoint.
///
/// The explicit endpoint form supports workspace/region-specific DashScope
/// domains and makes the probe deterministic in tests.  The selector still
/// controls the route and model identity; this endpoint is never allowed to
/// change a hosted request into a local one.
pub fn preflight_hosted_endpoint_at(
    selector: &str,
    endpoint: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> Result<HostedEndpointPreflight, String> {
    let lane = hosted_lane_for_selector(selector)?;
    let mut identity = hosted_serving_identity(selector)?;
    validate_hosted_api_key(lane, api_key)?;
    let key = api_key
        .expect("validated hosted API key must be present")
        .trim();
    if timeout.is_zero() {
        return Err(format!(
            "OpenCode hosted preflight for {selector:?} requires a positive timeout"
        ));
    }

    let endpoint_url = parse_provider_endpoint(endpoint)?;
    if endpoint_url.path().contains("/apps/anthropic") {
        return Err(format!(
            "{} lane preflight requires the OpenAI-compatible endpoint ending in /compatible-mode/v1; the /apps/anthropic endpoint has no model-list route and is not probed",
            lane_name(lane)
        ));
    }
    let display_endpoint = safe_endpoint_display(&endpoint_url);
    identity.endpoint = display_endpoint.clone();
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    let mut loaded_models = Vec::new();
    if lane.uses_model_list() {
        let models_url = endpoint_path(&endpoint_url, "models");
        let response = agent
            .get(&models_url)
            .set("Authorization", &format!("Bearer {key}"))
            .call()
            .map_err(|error| {
                format!(
                    "OpenCode {} preflight could not validate authentication at {display_endpoint}: {} (check {})",
                    lane_name(lane),
                    hosted_transport_error_class(&error),
                    lane.key_env()
                )
            })?;
        let payload: Value = response.into_json().map_err(|_| {
            format!(
                "OpenCode {} preflight reached {display_endpoint}, but the model listing was not valid JSON",
                lane_name(lane)
            )
        })?;
        loaded_models = model_ids(&payload);
        if !loaded_models.iter().any(|model| model == HOSTED_QWEN_MODEL) {
            let listed = if loaded_models.is_empty() {
                "none".to_string()
            } else {
                loaded_models.join(", ")
            };
            return Err(format!(
                "OpenCode {} preflight authenticated at {display_endpoint}, but model {HOSTED_QWEN_MODEL:?} is not available; endpoint reports: {listed}",
                lane_name(lane)
            ));
        }
    }

    let completions_url = endpoint_path(&endpoint_url, "chat/completions");
    let mut probe = serde_json::json!({
        "model": HOSTED_QWEN_MODEL,
        "messages": [{"role": "user", "content": "Reply with READY."}],
        "max_tokens": 1,
        "stream": false
    });
    if matches!(lane, HostedLane::TokenPlan) {
        // This is the direct HTTP equivalent of the SDK's extra_body. The
        // endpoint is OpenAI-compatible and QwenCloud uses this body flag to
        // pin the Token Plan thinking contract; no pay-as-you-go remapping is
        // inherited.
        probe["enable_thinking"] = Value::Bool(true);
    }
    let response = agent
        .post(&completions_url)
        .set("Authorization", &format!("Bearer {key}"))
        .set("Content-Type", "application/json")
        .send_json(probe)
        .map_err(|error| {
            format!(
                "OpenCode {} preflight {} model {HOSTED_QWEN_MODEL:?}, but its answer probe failed at {display_endpoint}: {}",
                lane_name(lane),
                if lane.uses_model_list() {
                    "found"
                } else {
                    "authenticated for"
                },
                hosted_transport_error_class(&error)
            )
        })?;
    let answer: Value = response.into_json().map_err(|_| {
        format!(
            "OpenCode {} preflight answer probe for model {HOSTED_QWEN_MODEL:?} returned invalid JSON",
            lane_name(lane)
        )
    })?;
    if !answer
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| !choices.is_empty())
    {
        return Err(format!(
            "OpenCode {} preflight answer probe for model {HOSTED_QWEN_MODEL:?} returned no choices",
            lane_name(lane)
        ));
    }

    Ok(HostedEndpointPreflight {
        route: lane.route(),
        serving_identity: identity,
        loaded_models,
        accepted_efforts: lane
            .accepted_efforts()
            .iter()
            .map(ToString::to_string)
            .collect(),
        authenticated: true,
        answerable: true,
    })
}

/// Probe the configured hosted key without exposing it to callers.
pub fn preflight_hosted_from_env(
    selector: &str,
    timeout: Duration,
) -> Result<HostedEndpointPreflight, String> {
    let lane = hosted_lane_for_selector(selector)?;
    let key = std::env::var(lane.key_env()).ok();
    preflight_hosted_endpoint(selector, key.as_deref(), timeout)
}

/// Check that a local OpenAI-compatible server is up and serves `model`.
///
/// `endpoint` is the provider base URL, for example `http://127.0.0.1:8000/v1`.
/// This only lists the models: a server with one slot answers that while
/// another worker keeps it busy, and a completion would wait its turn.
pub fn preflight_local_endpoint(endpoint: &str, model: &str, timeout: Duration) -> Result<(), String> {
    let target = cas_pty::LocalTarget { endpoint: parse_endpoint(endpoint)?, served: model.to_string() };
    cas_pty::check_local_server(&target, timeout).map(drop)
}

/// Check a future cloud provider's environment-key path without ever exposing
/// the key value.  The caller supplies the resolved value so config/TOML and
/// environment adapters can share the same validation behavior.
pub fn preflight_provider_env_key(
    provider: &str,
    env_key: &str,
    value: Option<&str>,
) -> Result<(), String> {
    let provider = provider.trim();
    let env_key = env_key.trim();
    if provider.is_empty() || env_key.is_empty() {
        return Err("provider and environment key are required".to_string());
    }
    if value.is_none_or(|value| value.trim().is_empty()) {
        return Err(format!(
            "OpenCode provider {provider:?} is missing its required environment key {env_key}"
        ));
    }
    Ok(())
}

fn parse_endpoint(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "OpenCode local-model preflight requires a configured endpoint (set the local provider base URL)"
                .to_string(),
        );
    }
    let url = Url::parse(trimmed).map_err(|error| {
        format!("OpenCode local-model preflight endpoint {trimmed:?} is invalid: {error}")
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(format!(
            "OpenCode local-model preflight endpoint {} must be an http(s) URL",
            safe_endpoint_display(&url)
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "OpenCode local-model preflight endpoint {} must not contain credentials; configure local access without embedding secrets in the URL",
            safe_endpoint_display(&url)
        ));
    }
    Ok(url)
}

fn parse_provider_endpoint(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed)
        .map_err(|error| format!("OpenCode hosted provider endpoint is invalid: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("OpenCode hosted provider endpoint must be an http(s) URL".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("OpenCode hosted provider endpoint must not contain credentials".to_string());
    }
    Ok(url)
}

fn endpoint_path(base: &Url, suffix: &str) -> String {
    let mut url = base.clone();
    let path = format!(
        "/{}/{}",
        base.path().trim_matches('/'),
        suffix.trim_matches('/')
    );
    url.set_path(path.trim_start_matches('/'));
    // Query strings are not part of the local provider contract. Dropping one
    // also guarantees that a token-like query value cannot reach the probe.
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn safe_endpoint_display(url: &Url) -> String {
    let mut safe = url.clone();
    let _ = safe.set_username("");
    let _ = safe.set_password(None);
    safe.set_query(None);
    safe.set_fragment(None);
    safe.to_string()
}

fn model_ids(payload: &Value) -> Vec<String> {
    payload
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect()
}

fn hosted_transport_error_class(error: &ureq::Error) -> &'static str {
    match error {
        ureq::Error::Status(code, _) => match *code {
            401 | 403 => "the hosted API key was rejected",
            404 => "the hosted provider endpoint returned not found",
            500..=599 => "the hosted provider returned a server error",
            _ => "the hosted provider returned an HTTP error",
        },
        ureq::Error::Transport(_) => "the hosted provider could not be reached or timed out",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn read_request(stream: &mut TcpStream) -> String {
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request headers");
            assert!(!line.is_empty(), "request ended before headers");
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().expect("content length");
                }
            }
            headers.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).expect("read request body");
        headers
    }

    fn respond(mut stream: TcpStream, body: &str) {
        read_request(&mut stream);
        respond_body(stream, body);
    }

    fn respond_body(mut stream: TcpStream, body: &str) {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).unwrap();
    }

    #[test]
    fn unreachable_endpoint_names_remediation_without_secret_query() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let error = preflight_local_endpoint(
            &format!("http://127.0.0.1:{port}/v1?api_key=secret"),
            "qwen-local",
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.contains(&format!("127.0.0.1:{port}")), "{error}");
        assert!(!error.contains("secret"), "secret leaked: {error}");
    }

    #[test]
    fn endpoint_credentials_are_rejected_without_echoing_them() {
        let error = preflight_local_endpoint(
            "http://operator:secret@127.0.0.1:8000/v1",
            "qwen-local",
            Duration::from_secs(1),
        )
        .unwrap_err();

        assert!(!error.contains("operator"), "username leaked: {error}");
        assert!(!error.contains(":secret@"), "password leaked: {error}");
    }

    #[test]
    fn a_local_server_must_serve_the_model() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let thread = thread::spawn(move || {
            for _ in 0..2 {
                let (models, _) = listener.accept().unwrap();
                respond(models, r#"{"data":[{"id":"qwen-local"}]}"#);
            }
        });
        preflight_local_endpoint(&endpoint, "qwen-local", Duration::from_secs(2)).unwrap();
        let error = preflight_local_endpoint(&endpoint, "other", Duration::from_secs(2)).unwrap_err();
        thread.join().unwrap();
        assert!(["other", "qwen-local"].iter().all(|part| error.contains(part)), "{error}");
    }

    #[test]
    fn cloud_provider_key_validation_never_echoes_the_value() {
        assert!(preflight_provider_env_key("cloud", "PROVIDER_KEY", Some("secret")).is_ok());
        let error = preflight_provider_env_key("cloud", "PROVIDER_KEY", None).unwrap_err();
        assert!(error.contains("PROVIDER_KEY"), "{error}");
    }

    #[test]
    fn hosted_selectors_are_explicit_and_route_specific() {
        assert_eq!(
            opencode_route_for_selector("local/qwen3.8"),
            Ok(ServingRoute::Local)
        );
        assert_eq!(
            opencode_route_for_selector("alibaba/qwen3.8-max"),
            Ok(ServingRoute::HostedPayg)
        );
        assert_eq!(
            opencode_route_for_selector("alibaba-cn/qwen3.8-max"),
            Ok(ServingRoute::HostedPayg)
        );
        assert_eq!(
            opencode_route_for_selector("qwencloud/qwen3.8-max"),
            Ok(ServingRoute::HostedTokenPlan)
        );
        let error = opencode_route_for_selector("qwen3.8-max").unwrap_err();
        assert!(error.contains("provider/model"), "{error}");
        assert_eq!(opencode_route_for_selector("lmstudio/mlx-community/fresh:7b"), Ok(ServingRoute::Local));
    }

    #[test]
    fn hosted_qwen_effort_table_rejects_openai_compatibility_remaps() {
        for effort in HOSTED_QWEN_ACCEPTED_EFFORTS {
            assert!(validate_hosted_effort(Some(effort)).is_ok());
        }
        for effort in [cas_mux::Effort::Minimal, cas_mux::Effort::High] {
            let error = validate_hosted_effort(Some(effort)).unwrap_err();
        }
        assert!(validate_hosted_effort(None).is_ok());
    }

    #[test]
    fn hosted_preflight_proves_auth_and_answerability_without_receipt_secret() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (requests_tx, requests_rx) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || {
            for body in [
                r#"{"object":"list","data":[{"id":"qwen3.8-max"}]}"#,
                r#"{"choices":[{"message":{"content":"READY"}}]}"#,
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                requests_tx.send(request).unwrap();
                respond_body(stream, body);
            }
        });

        let result = preflight_hosted_endpoint_at(
            "alibaba/qwen3.8-max",
            &endpoint,
            Some("sk-payg-test"),
            Duration::from_secs(2),
        )
        .unwrap();
        thread.join().unwrap();
        let requests: Vec<_> = requests_rx.into_iter().collect();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].contains("Authorization: Bearer sk-payg-test"));
        assert!(requests[1].contains("Authorization: Bearer sk-payg-test"));
        assert_eq!(result.route, ServingRoute::HostedPayg);
        assert_eq!(result.serving_identity.provider, "alibaba");
        assert_eq!(result.serving_identity.model, HOSTED_QWEN_MODEL);
        assert_eq!(result.serving_identity.endpoint, format!("{endpoint}/"));
        assert!(result.authenticated && result.answerable);
        assert_eq!(
            result.accepted_efforts,
            vec!["low".to_string(), "medium".to_string(), "xhigh".to_string()]
        );
        let receipt = serde_json::to_string(&result).unwrap();
        assert!(!receipt.contains("sk-payg-test"));
    }

    #[test]
    fn hosted_preflight_without_key_is_pending_and_secret_safe() {
        let error =
            preflight_hosted_endpoint("alibaba/qwen3.8-max", Some("  "), Duration::from_secs(1))
                .unwrap_err();
        assert!(error.contains(DASHSCOPE_API_KEY_ENV), "{error}");
        assert!(error.contains("pending-key"), "{error}");
    }

    #[test]
    fn hosted_lanes_refuse_cross_billing_key_prefixes_without_secret_echo() {
        assert!(validate_hosted_api_key(HostedLane::TokenPlan, Some("sk-sp-token")).is_ok());
        assert!(validate_hosted_api_key(HostedLane::Payg, Some("sk-payg-token")).is_ok());
        assert!(validate_hosted_api_key(HostedLane::Payg, Some("sk-ws-token")).is_ok());

        let token_error =
            validate_hosted_api_key(HostedLane::TokenPlan, Some("sk-payg-mismatch")).unwrap_err();
        assert!(token_error.contains("hosted-token-plan"), "{token_error}");
        assert!(token_error.contains("sk-sp-"), "{token_error}");
        assert!(token_error.contains("sk-"), "{token_error}");
        assert!(
            !token_error.contains("sk-payg-mismatch"),
            "key leaked: {token_error}"
        );

        let payg_error =
            validate_hosted_api_key(HostedLane::Payg, Some("sk-sp-mismatch")).unwrap_err();
        assert!(payg_error.contains("hosted-payg"), "{payg_error}");
        assert!(payg_error.contains("sk-sp-"), "{payg_error}");
        assert!(payg_error.contains("sk- or sk-ws-"), "{payg_error}");
        assert!(
            !payg_error.contains("sk-sp-mismatch"),
            "key leaked: {payg_error}"
        );
    }

    #[test]
    fn token_plan_preflight_is_one_openai_completion_without_model_listing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (request_tx, request_rx) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let size = stream.read(&mut buffer).unwrap();
                if size == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..size]);
                let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            request_tx
                .send(String::from_utf8_lossy(&request).into_owned())
                .unwrap();
            respond_body(stream, r#"{"choices":[{"message":{"content":"READY"}}]}"#);
        });

        let result = preflight_hosted_endpoint_at(
            "qwencloud/qwen3.8-max",
            &endpoint,
            Some("sk-sp-token-plan-test"),
            Duration::from_secs(2),
        )
        .unwrap();
        thread.join().unwrap();
        let request = request_rx.recv().unwrap();
        assert_eq!(request.matches("HTTP/1.1").count(), 1);
        assert!(
            request.starts_with("POST /chat/completions HTTP/1.1"),
            "{request}"
        );
        assert!(
            !request.contains("/models"),
            "Token Plan must not list models: {request}"
        );
        assert!(request.contains("enable_thinking"), "{request}");
        assert_eq!(result.route, ServingRoute::HostedTokenPlan);
        assert!(result.loaded_models.is_empty());
        assert!(result.authenticated && result.answerable);
        let receipt = serde_json::to_string(&result).unwrap();
        assert!(!receipt.contains("sk-sp-token-plan-test"));
    }

    #[test]
    fn token_plan_anthropic_endpoint_is_rejected_before_any_probe() {
        let error = preflight_hosted_endpoint_at(
            "qwencloud/qwen3.8-max",
            "https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic",
            Some("sk-sp-token"),
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(error.contains("OpenAI-compatible"), "{error}");
        assert!(error.contains("/apps/anthropic"), "{error}");
        assert!(!error.contains("sk-sp-token"), "secret leaked: {error}");
    }

    #[cfg(unix)]
    #[test]
    fn support_claim_gate_accepts_any_model_of_this_machine_and_receipted_hosted_ones() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let bin = tempfile::tempdir().unwrap();
        env.set("PATH", format!("{}:/usr/bin:/bin", bin.path().display()));
        let at = OpenCodeAt { folder: bin.path().to_path_buf(), path: None, profile: None };
        // OpenCode's settings listing: the user's file, then the launch's own.
        let settings_point_at = |endpoint: &str| {
            let listing = serde_json::json!([
                {"info": {"providers": {"lmstudio": {"settings": {"baseURL": endpoint}}}}},
                {"type": "document"}
            ]);
            let opencode = bin.path().join("opencode");
            std::fs::write(&opencode, format!("#!/bin/sh\necho '{listing}'\n")).unwrap();
            std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        settings_point_at("http://127.0.0.1:5003/v1");
        let local = require_supported_selector("lmstudio/mlx/fresh", &at, None).unwrap();
        assert_eq!((local.route, local.serving_identity.model.as_str()), (ServingRoute::Local, "mlx/fresh"));
        // The 1.18.23 Token Plan receipt is history.
        for refused in ["deepseek/deepseek-v4-pro", "qwencloud/qwen3.8-max", "alibaba/qwen3.8-max"] {
            let error = require_supported_selector(refused, &at, None).unwrap_err();
            assert!(error.contains("pending-conformance"), "{error}");
        }
        settings_point_at("http://192.168.1.9:5003/v1");
        let away = require_supported_selector("lmstudio/mlx/fresh", &at, None).unwrap_err();
        assert!(away.contains("192.168.1.9"), "{away}");
        assert_eq!(require_supported_selector("deepseek/deepseek-flash", &at, None).unwrap().route, ServingRoute::HostedLogin);
        for refused in ["google/gemini-4-neon", "opencode/free", "openai/gpt-6.3-astra"] {
            assert!(require_supported_selector(refused, &at, None).is_err());
        }
    }

    /// The hub's own PATH may lack OpenCode, so the launch's is the one asked.
    #[cfg(unix)]
    #[test]
    fn a_launch_sheet_learns_which_models_can_start_and_what_to_run_for_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("PATH", "/usr/bin:/bin");
        let bin = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .current_dir(repo.path()).args(args).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            output.stdout
        };
        git(&["init", "-q"]);
        let scratch = tempfile::tempdir().unwrap();
        env.set("TMPDIR", scratch.path());
        let loaded = std::sync::Arc::new(std::sync::Mutex::new(r#"{"data":[{"id":"mlx/gemma-9"},{"id":"fresh:7b"}]}"#));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answer = loaded.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let body = *answer.lock().unwrap();
                respond(stream, body);
            }
        });
        // A configured provider lists its models even without credentials.
        // Like 2.6.7, only a database it creates gets the user's logins.
        let script = r#"#!/bin/sh
set -e
mkdir -p "${OPENCODE_DB%/*}" "$XDG_STATE_HOME"
[ -e "$OPENCODE_DB" ] || cp "$HOME/login" "$OPENCODE_DB" 2>/dev/null || touch "$OPENCODE_DB"
case "$*" in
  *--cassy-flag-check*) echo "  Unrecognized flag: --cassy-flag-check in command opencode" >&2; exit 1 ;;
  debug*)
    # Prowl's wrapper serves one profile and says so for any other provider.
    case "$OPENCODE_CONFIG_CONTENT" in *'"resource":"other"'*) echo "refused with apiKey sk-private" >&2; exit 1 ;; esac
    if [ -f opencode.json ]; then
      cat opencode.json
    else
      echo '[{"info":{"providers":{"local-qwen4":{"settings":{"baseURL":"http://127.0.0.1:1/v1"},"models":{"qwen4-35b":{}}},"lmstudio":{"settings":{"baseURL":"http://127.0.0.1:PORT/v1"}}}}}]'
    fi ;;
  models*)
    printf 'local-qwen4/qwen4-35b\ndeepseek/deepseek-flash\ndeepseek/flash\n' ;;
  'auth list --format json --standalone')
    test -n "$(find "${OPENCODE_DB%/*}" -prune -perm 700 -print)"
    if [ -s "$OPENCODE_DB" ]; then
      echo '[{"id":"deepseek","name":"DeepSeek","connections":[{"type":"credential","id":"fixture","label":"Default","method":"key"}]}]'
    else
      echo '[{"id":"deepseek","name":"DeepSeek","connections":[{"type":"env","name":"DEEPSEEK_API_KEY"}]}]'
    fi ;;
esac
"#;
        let opencode = bin.path().join("opencode");
        std::fs::write(&opencode, script.replace("PORT", &port.to_string())).unwrap();
        std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o700)).unwrap();
        let at = OpenCodeAt { folder: repo.path().into(), path: Some(format!("{}:/usr/bin:/bin", bin.path().display())), profile: None };
        let models = opencode_launch_models(&at).unwrap();
        assert_eq!(models.iter().map(|model| (model.id.as_str(), model.checked, model.local, model.reason.is_none())).collect::<Vec<_>>(), [
            ("lmstudio/mlx/gemma-9", true, true, true), ("lmstudio/fresh:7b", true, true, true),
            ("local-qwen4/qwen4-35b", true, true, false), ("deepseek/deepseek-flash", true, false, false), ("deepseek/flash", false, false, false)]);
        assert!(models[2].reason.as_deref().is_some_and(|reason| reason.contains("local server") && !reason.contains("127.0.0.1")), "{models:?}");
        assert!(models[3].reason.as_deref().is_some_and(|reason| reason.contains("auth.json")), "{models:?}");
        preflight_opencode_model("lmstudio/fresh:7b", &at).unwrap();
        let refused = at.local_target("other/model", None).unwrap_err();
        assert!(refused.contains("before it listed its settings") && !refused.contains("sk-private"), "{refused}");
        *loaded.lock().unwrap() = r#"{"data":[{"id":"newer:3b"}]}"#;
        assert!(preflight_opencode_model("lmstudio/fresh:7b", &at).unwrap_err().contains("newer:3b"));
        assert!(preflight_opencode_model(cas_pty::DEEPSEEK_MODEL, &at).unwrap_err().contains("auth.json"));
        std::fs::write(dirs::home_dir().unwrap().join("login"), "key").unwrap();
        let ready: Vec<_> = opencode_launch_models(&at).unwrap().into_iter().filter(|model| model.reason.is_none()).map(|model| model.id).collect();
        assert_eq!(ready, ["lmstudio/newer:3b", "deepseek/deepseek-flash"]);
        assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0, "a copy of the login stayed behind");
        assert!(!repo.path().join(".cas").exists());
        assert!(git(&["status", "--porcelain", "--untracked-files=all"]).is_empty());

        let project_settings = serde_json::json!({"providers": {"local-qwen4": {"settings": {"baseURL": "http://127.0.0.1:5005/v1"}}}});
        std::fs::write(repo.path().join("opencode.json"), serde_json::json!([{"info": project_settings}]).to_string()).unwrap();
        assert_eq!(at.local_target("local-qwen4/qwen4-35b", None).unwrap().endpoint.port(), Some(5005));
        assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0, "a copy of the login stayed behind");
        assert!(!dirs::home_dir().unwrap().join(".cas/opencode").exists(), "a check kept its database");
    }

    /// Prowl's `opencode` serves one local profile and refuses every other
    /// provider, so doctor asked about Qwen4 and called its settings unreadable.
    #[cfg(unix)]
    #[test]
    fn opencode_readiness_follows_the_models_its_own_settings_have_loaded() {
        use crate::capability::{BinaryObservation, probe_harness};
        use cas_factory::{CapabilityAvailability, CapabilitySnapshot};
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let bin = env.home().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        env.set("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                respond(stream, r#"{"data":[{"id":"muse"}]}"#);
            }
        });
        let opencode = bin.join("opencode");
        let probe = |settings: serde_json::Value| {
            let script = r#"#!/bin/sh
case "$OPENCODE_CONFIG_CONTENT" in *provider.use*) echo "this profile permits only its own provider" >&2; exit 1 ;; esac
echo 'SETTINGS'
"#;
            std::fs::write(&opencode, script.replace("SETTINGS", &settings.to_string())).unwrap();
            std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
            let (_, evidence) = probe_harness(
                cas_pty::Harness::OpenCode,
                &cas_factory_ops::factory_preflight::harness_probe_model(cas_pty::Harness::OpenCode),
                None,
                &BinaryObservation::Observed("opencode v2.7.0".to_string()),
                None,
                CapabilitySnapshot::now_ms(),
                crate::bounded_process::Deadline::after(Duration::from_secs(6)),
            );
            (evidence.availability, evidence.reason.unwrap_or_default())
        };
        let settings = |address: &str, models: serde_json::Value| {
            serde_json::json!([{"info": {"providers": {"local-glimmer": {"settings": {"baseURL": address}, "models": models}}}}])
        };
        let muse = || serde_json::json!({"muse": {}});
        let (up, down, away) = (format!("http://127.0.0.1:{port}/v1"), "http://127.0.0.1:1/v1", "http://192.168.1.9:1/v1");
        let (ready, not_ready) = (CapabilityAvailability::Available, CapabilityAvailability::Unavailable);
        for (settings, availability, said) in [
            (settings(&up, muse()), ready, "local-glimmer/muse"),
            (settings(down, muse()), not_ready, "did not answer"),
            (settings(away, muse()), not_ready, "192.168.1.9"),
            // The settings need not name a model.
            (settings(down, serde_json::Value::Null), not_ready, "did not answer"),
            (settings(away, serde_json::Value::Null), not_ready, "192.168.1.9"),
            // What 2.7.0 lists when it can't read its settings file.
            (serde_json::json!([]), not_ready, "settings OpenCode could read"),
        ] {
            let (found, reason) = probe(settings);
            assert_eq!(found, availability, "{reason}");
            assert!(reason.contains(said), "{reason}");
        }
    }
}
