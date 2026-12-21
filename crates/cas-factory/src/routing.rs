//! Static provider and lane routing policy.
//!
//! The registry in `policy/lane-registry.toml` is deliberately limited to
//! shipped policy: route recipes, lane ordering, and protected suspensions.
//! Runtime availability and conformance evidence belong in
//! [`CapabilitySnapshot`] and are not inferred from this file.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use cas_mux::{Effort, SupervisorCli, WorkerSpec};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The embedded, operator-reviewed static routing policy.
pub const LANE_REGISTRY_TOML: &str = include_str!("../policy/lane-registry.toml");

/// Compatibility alias for callers that describe the artifact as a route
/// table rather than a lane registry.
pub const REGISTRY_TOML: &str = LANE_REGISTRY_TOML;

/// A complete serving route identity.
///
/// Harness, provider, endpoint, model, and account profile are all part of the
/// key. In particular, a Qwen Token Plan route and a DashScope route must not
/// share evidence merely because they use the same harness and model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RouteIdentity {
    pub harness: String,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub account_profile: String,
}

impl RouteIdentity {
    pub fn new(
        harness: impl Into<String>,
        provider: impl Into<String>,
        endpoint: impl Into<String>,
        model: impl Into<String>,
        account_profile: impl Into<String>,
    ) -> Self {
        Self {
            harness: harness.into(),
            provider: provider.into(),
            endpoint: endpoint.into(),
            model: model.into(),
            account_profile: account_profile.into(),
        }
    }

    /// Stable, secret-free display key for logs and evidence references.
    pub fn key(&self) -> String {
        [
            self.harness.as_str(),
            self.provider.as_str(),
            self.endpoint.as_str(),
            self.model.as_str(),
            self.account_profile.as_str(),
        ]
        .join("|")
    }
}

/// Tri-state capability fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum CapabilityAvailability {
    Available,
    Unavailable,
    Unknown,
}

impl CapabilityAvailability {
    pub const fn default_ttl_ms(self) -> u64 {
        match self {
            Self::Available => CAPABILITY_AVAILABLE_TTL_MS,
            Self::Unavailable => CAPABILITY_UNAVAILABLE_TTL_MS,
            Self::Unknown => CAPABILITY_UNKNOWN_TTL_MS,
        }
    }
}

/// Default freshness windows for runtime capability evidence.
pub const CAPABILITY_AVAILABLE_TTL_MS: u64 = 5 * 60 * 1_000;
pub const CAPABILITY_UNAVAILABLE_TTL_MS: u64 = 60 * 1_000;
pub const CAPABILITY_UNKNOWN_TTL_MS: u64 = 5 * 1_000;

/// One observation for one complete route identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEvidence {
    pub availability: CapabilityAvailability,
    pub observed_at_ms: u64,
    pub ttl_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

impl CapabilityEvidence {
    pub fn new(availability: CapabilityAvailability, observed_at_ms: u64) -> Self {
        Self {
            availability,
            observed_at_ms,
            ttl_ms: availability.default_ttl_ms(),
            reason: None,
            remediation: None,
        }
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = ttl_ms;
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn with_remediation(mut self, remediation: impl Into<String>) -> Self {
        self.remediation = Some(remediation.into());
        self
    }

    pub fn expires_at_ms(&self) -> u64 {
        self.observed_at_ms.saturating_add(self.ttl_ms)
    }

    pub fn is_stale_at(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms()
    }

    /// Expired evidence is explicitly Unknown. Callers must not route from a
    /// stale Available or Unavailable observation.
    pub fn availability_at(&self, now_ms: u64) -> CapabilityAvailability {
        if self.is_stale_at(now_ms) {
            CapabilityAvailability::Unknown
        } else {
            self.availability
        }
    }
}

/// The externally useful projection of a route observation at a point in
/// time. `stale` stays visible even though stale evidence is classified as
/// `Unknown`, so doctor/preflight can explain why a prior verdict was dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityStatus {
    pub availability: CapabilityAvailability,
    pub stale: bool,
    pub observed_at_ms: u64,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Runtime capability evidence keyed by the complete route identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitySnapshot {
    pub availability: BTreeMap<RouteIdentity, CapabilityEvidence>,
}

impl CapabilitySnapshot {
    pub fn record(&mut self, identity: RouteIdentity, evidence: CapabilityEvidence) {
        self.availability.insert(identity, evidence);
    }

    pub fn get(&self, identity: &RouteIdentity) -> Option<&CapabilityEvidence> {
        self.availability.get(identity)
    }

    pub fn status_at(&self, identity: &RouteIdentity, now_ms: u64) -> Option<CapabilityStatus> {
        let evidence = self.get(identity)?;
        let stale = evidence.is_stale_at(now_ms);
        Some(CapabilityStatus {
            availability: evidence.availability_at(now_ms),
            stale,
            observed_at_ms: evidence.observed_at_ms,
            expires_at_ms: evidence.expires_at_ms(),
            reason: evidence.reason.clone(),
            remediation: evidence.remediation.clone(),
        })
    }

    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as u64)
    }
}

/// Errors from parsing, validating, or using the static routing policy.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RoutingError {
    #[error("invalid lane registry: {0}")]
    Registry(String),

    #[error("unknown lane {0:?}")]
    UnknownLane(String),

    #[error("lane {lane:?} has no active recipe candidates{}", if .skipped.is_empty() { String::new() } else { format!(": {}", .skipped.join("; ")) })]
    NoActiveRecipe { lane: String, skipped: Vec<String> },

    #[error("lane {lane:?} references unknown recipe or lane {reference:?}")]
    UnknownReference { lane: String, reference: String },

    #[error("lane fallback cycle detected: {0}")]
    FallbackCycle(String),

    #[error("routing policy violation: {0}")]
    Policy(String),
}

/// Static route status. This is policy, not a mutable support claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecipeStatus {
    Active,
    Suspended,
}

/// A typed route recipe from the embedded registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteRecipe {
    pub harness: SupervisorCli,
    pub provider: String,
    pub model: String,
    /// The default effort used when this recipe is selected by a lane.
    /// `effort` is accepted as a compatibility alias for early registry
    /// drafts, while the typed API exposes the unambiguous name.
    #[serde(alias = "effort", alias = "default")]
    pub default_effort: Effort,
    pub allowed_efforts: Vec<Effort>,
    pub status: RecipeStatus,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub required_capability: Option<String>,
}

/// Public short name for callers that use “recipe” as the domain term.
pub type Recipe = RouteRecipe;

/// A lane's ordered static candidates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub candidates: Vec<String>,
    /// Optional explicit fallback references. `candidates` remains the
    /// canonical ordered list; these fields allow future policy revisions to
    /// name fallback edges without making the parser permissive.
    #[serde(default)]
    pub fallback: Option<String>,
    #[serde(default)]
    pub fallbacks: Vec<String>,
    /// A later capability-aware resolver must not substitute a candidate for
    /// this lane when this flag is set.
    #[serde(default)]
    pub no_fallback: bool,
}

/// Public alias for callers that use “lane definition” as the domain term.
pub type LaneDefinition = Lane;

/// Per-harness policy defaults. These retain the existing spawn defaults,
/// independently of the lane recipes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerDefaults {
    pub model: String,
    pub effort: Effort,
    /// Recipe IDs tried in order when an account cannot run `model` (a
    /// ChatGPT-account Codex catalogue that does not list it). Only a
    /// registry-chosen default falls back; an explicit model never does.
    #[serde(default)]
    pub fallbacks: Vec<String>,
}

/// The complete typed static registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneRegistry {
    pub schema_version: u32,
    #[serde(default)]
    pub defaults: BTreeMap<String, WorkerDefaults>,
    pub recipes: BTreeMap<String, RouteRecipe>,
    pub lanes: BTreeMap<String, Lane>,
}

/// Decision returned by [`resolve_lane`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingDecision {
    pub lane: String,
    pub recipe_id: String,
    pub spec: WorkerSpec,
    pub warnings: Vec<String>,
}

/// Resolve one registry lane for each requested worker slot.
///
/// Keeping the slot expansion here means MCP and direct CLI callers use the
/// same lane spelling, registry lookup, and capability-aware decision seam.
/// The returned decisions are intentionally independent values: later callers
/// may attach worker names and account directories without mutating the
/// registry result or another slot's decision.
pub fn resolve_lane_specs(
    lane: &str,
    slots: usize,
    snapshot: &CapabilitySnapshot,
) -> Result<Vec<RoutingDecision>, RoutingError> {
    let decision = resolve_lane(lane, snapshot)?;
    Ok((0..slots).map(|_| decision.clone()).collect())
}

/// Reject mixing registry lane mode with explicit recipe controls.
///
/// A lane is an operator-level request for the registry to choose the whole
/// route. Accepting one explicit control alongside it would create a hybrid
/// recipe whose fallback and warning semantics are ambiguous. This validator
/// is deliberately independent of capability facts so every request surface
/// fails closed before queueing or launching.
pub fn validate_lane_request(
    lane: &str,
    cli_explicit: bool,
    model_explicit: bool,
    effort_explicit: bool,
) -> Result<(), RoutingError> {
    if lane.trim().is_empty() {
        return Err(RoutingError::UnknownLane(lane.to_string()));
    }
    if cli_explicit || model_explicit || effort_explicit {
        let mut fields = Vec::new();
        if cli_explicit {
            fields.push("cli");
        }
        if model_explicit {
            fields.push("model");
        }
        if effort_explicit {
            fields.push("effort");
        }
        return Err(RoutingError::Policy(format!(
            "lane={:?} cannot be combined with explicit {} recipe field(s); choose lane= or an explicit cli/model/effort recipe",
            lane.trim(),
            fields.join(", ")
        )));
    }
    Ok(())
}

/// Parse and semantically validate a registry document.
pub fn parse_registry(source: &str) -> Result<LaneRegistry, RoutingError> {
    let registry: LaneRegistry = toml::from_str(source)
        .map_err(|error| RoutingError::Registry(format!("TOML parse failed: {error}")))?;
    validate_registry(&registry)?;
    Ok(registry)
}

/// Validate schema version, route recipes, lane references, and fallback
/// cycles. Unknown TOML fields are rejected by `deny_unknown_fields` during
/// [`parse_registry`].
pub fn validate_registry(registry: &LaneRegistry) -> Result<(), RoutingError> {
    if registry.schema_version != 1 {
        return Err(RoutingError::Registry(format!(
            "unsupported schema_version {}; expected 1",
            registry.schema_version
        )));
    }
    if registry.recipes.is_empty() {
        return Err(RoutingError::Registry(
            "registry must declare at least one recipe".to_string(),
        ));
    }
    if registry.lanes.is_empty() {
        return Err(RoutingError::Registry(
            "registry must declare at least one lane".to_string(),
        ));
    }

    if let Some(name) = registry
        .recipes
        .keys()
        .find(|name| registry.lanes.contains_key(*name))
    {
        return Err(RoutingError::Registry(format!(
            "route recipe and lane IDs must be unique; {name:?} is declared in both"
        )));
    }

    for (name, defaults) in &registry.defaults {
        let cli = parse_cli_key(name)
            .ok_or_else(|| RoutingError::Registry(format!("unknown defaults harness {name:?}")))?;
        if defaults.model.trim().is_empty() {
            return Err(RoutingError::Registry(format!(
                "defaults for {} has an empty model",
                cli.backend().name()
            )));
        }
        if is_haiku_model(&defaults.model) {
            return Err(RoutingError::Registry(format!(
                "defaults for {} selects disabled Haiku; use the light lane",
                cli.backend().name()
            )));
        }
        for id in &defaults.fallbacks {
            let usable = registry
                .recipes
                .get(id)
                .is_some_and(|recipe| recipe.harness == cli && recipe.status == RecipeStatus::Active);
            if !usable {
                return Err(RoutingError::Registry(format!(
                    "defaults for {} fall back to {id:?}, which is not an active {} recipe",
                    cli.backend().name(),
                    cli.backend().name()
                )));
            }
        }
    }

    for (name, recipe) in &registry.recipes {
        if name.trim().is_empty() || name.chars().any(char::is_whitespace) {
            return Err(RoutingError::Registry(format!(
                "recipe ID {name:?} must be non-empty and contain no whitespace"
            )));
        }
        if recipe.provider.trim().is_empty() {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} has an empty provider"
            )));
        }
        if recipe.model.trim().is_empty() {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} has an empty model"
            )));
        }
        if is_haiku_model(&recipe.model) {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} selects disabled Haiku; use the light lane"
            )));
        }
        if recipe.harness == SupervisorCli::Claude
            && let Err(reason) = validate_model_slug(SupervisorCli::Claude, &recipe.model)
        {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} has an unrecognized Claude model: {reason}"
            )));
        }
        if recipe.allowed_efforts.is_empty() {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} must declare at least one allowed effort"
            )));
        }
        let mut efforts = Vec::new();
        for effort in &recipe.allowed_efforts {
            if efforts.contains(effort) {
                return Err(RoutingError::Registry(format!(
                    "recipe {name:?} repeats allowed effort {effort}"
                )));
            }
            efforts.push(*effort);
        }
        if !efforts.contains(&recipe.default_effort) {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} default effort {} is not in allowed_efforts",
                recipe.default_effort
            )));
        }
        if recipe.status == RecipeStatus::Suspended
            && recipe
                .reason
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
        {
            return Err(RoutingError::Registry(format!(
                "suspended recipe {name:?} must include a non-empty reason"
            )));
        }
        if recipe
            .required_capability
            .as_deref()
            .is_some_and(|capability| capability.trim().is_empty())
        {
            return Err(RoutingError::Registry(format!(
                "recipe {name:?} has an empty required_capability"
            )));
        }
    }

    for (name, lane) in &registry.lanes {
        if name.trim().is_empty() || name.chars().any(char::is_whitespace) {
            return Err(RoutingError::Registry(format!(
                "lane ID {name:?} must be non-empty and contain no whitespace"
            )));
        }
        let references = lane_references(lane);
        if references.is_empty() {
            return Err(RoutingError::Registry(format!(
                "lane {name:?} must declare at least one candidate"
            )));
        }
        let mut seen = BTreeSet::new();
        for reference in references {
            if !seen.insert(reference.clone()) {
                return Err(RoutingError::Registry(format!(
                    "lane {name:?} repeats candidate {reference:?}"
                )));
            }
        }
    }

    for lane_name in registry.lanes.keys() {
        let mut stack = Vec::new();
        let mut active = BTreeSet::new();
        validate_lane_references(registry, lane_name, &mut stack, &mut active)?;
    }
    Ok(())
}

fn parse_cli_key(value: &str) -> Option<SupervisorCli> {
    value.parse().ok()
}

fn cli_key(cli: SupervisorCli) -> &'static str {
    match cli {
        SupervisorCli::Claude => "claude",
        SupervisorCli::Codex => "codex",
        SupervisorCli::Grok => "grok",
        SupervisorCli::OpenCode => "opencode",
        SupervisorCli::Agy => "agy",
    }
}

fn lane_references(lane: &Lane) -> Vec<String> {
    let mut references = lane.candidates.clone();
    if let Some(fallback) = &lane.fallback {
        references.push(fallback.clone());
    }
    references.extend(lane.fallbacks.iter().cloned());
    references
}

fn validate_lane_references(
    registry: &LaneRegistry,
    lane_name: &str,
    stack: &mut Vec<String>,
    active: &mut BTreeSet<String>,
) -> Result<(), RoutingError> {
    if !active.insert(lane_name.to_string()) {
        let start = stack
            .iter()
            .position(|name| name == lane_name)
            .unwrap_or_default();
        let mut cycle = stack[start..].to_vec();
        cycle.push(lane_name.to_string());
        return Err(RoutingError::FallbackCycle(cycle.join(" -> ")));
    }
    stack.push(lane_name.to_string());
    let lane = registry
        .lanes
        .get(lane_name)
        .expect("lane name came from registry map");
    for reference in lane_references(lane) {
        if registry.recipes.contains_key(&reference) {
            continue;
        }
        if registry.lanes.contains_key(&reference) {
            validate_lane_references(registry, &reference, stack, active)?;
            continue;
        }
        return Err(RoutingError::UnknownReference {
            lane: lane_name.to_string(),
            reference,
        });
    }
    stack.pop();
    active.remove(lane_name);
    Ok(())
}

fn flattened_candidates(registry: &LaneRegistry, lane_name: &str, output: &mut Vec<String>) {
    let lane = registry
        .lanes
        .get(lane_name)
        .expect("lane was semantically validated");
    for reference in lane_references(lane) {
        if registry.recipes.contains_key(&reference) {
            output.push(reference);
        } else {
            flattened_candidates(registry, &reference, output);
        }
    }
}

/// Access the embedded registry. Parsing occurs once per process; a malformed
/// shipped registry is therefore a fatal configuration error, not silently
/// ignored or reparsed differently by separate callers.
pub fn registry() -> Result<&'static LaneRegistry, RoutingError> {
    static REGISTRY: OnceLock<Result<LaneRegistry, RoutingError>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| parse_registry(LANE_REGISTRY_TOML))
        .as_ref()
        .map_err(Clone::clone)
}

/// Compatibility name for consumers that prefer an explicit embedded-registry
/// operation.
pub fn embedded_registry() -> Result<&'static LaneRegistry, RoutingError> {
    registry()
}

/// Return every harness represented by the embedded registry.
///
/// Defaults and recipes are both included because a harness may be present
/// before it has a lane recipe (Grok is currently in that state). Keeping this
/// catalog derived from the registry prevents doctor and preflight from
/// silently growing separate hard-coded harness lists.
pub fn registered_harnesses() -> Result<Vec<SupervisorCli>, RoutingError> {
    let registry = registry()?;
    let mut harnesses = BTreeSet::new();
    harnesses.extend(
        registry
            .defaults
            .keys()
            .filter_map(|key| parse_cli_key(key)),
    );
    harnesses.extend(registry.recipes.values().map(|recipe| recipe.harness));
    Ok(harnesses.into_iter().collect())
}

/// Build the canonical capability identity for a registry recipe.
///
/// The provider adapters live in `cas-cli`, while this crate owns the
/// registry and must remain usable by the MCP/CLI crates. Keep this mapping
/// here in lockstep with `cas_cli::capability::harness_route_identity` so the
/// snapshot lookup uses all route dimensions without making the factory crate
/// depend on a concrete probe implementation.
pub fn recipe_route_identity(recipe: &RouteRecipe, account_profile: &str) -> RouteIdentity {
    let (harness, endpoint) = match recipe.harness {
        SupervisorCli::Claude => ("claude", "https://api.anthropic.com"),
        SupervisorCli::Codex => ("codex", "https://api.openai.com"),
        SupervisorCli::Grok => ("grok", "https://api.x.ai"),
        SupervisorCli::OpenCode => (
            "opencode",
            "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        ),
        SupervisorCli::Agy => ("agy", "https://cloudcode-pa.googleapis.com"),
    };
    RouteIdentity::new(
        harness,
        recipe.provider.clone(),
        endpoint,
        recipe.model.clone(),
        account_profile,
    )
}

/// Frontier lanes whose multi-provider recipes (Claude, Codex, Antigravity)
/// balance automatically by live Home Gateway quota headroom when unpinned.
pub fn is_frontier_balanced_lane(lane: &str) -> bool {
    matches!(lane.trim(), "standard" | "heavy")
}

/// Distinct harnesses in `lane`, paired with every active recipe model for that
/// harness in static lane order.
pub fn lane_candidate_harnesses(lane: &str) -> Result<Vec<(SupervisorCli, Vec<String>)>, RoutingError> {
    let registry = registry()?;
    let lane_name = lane.trim();
    if !registry.lanes.contains_key(lane_name) {
        return Err(RoutingError::UnknownLane(lane.to_string()));
    }
    let mut candidates = Vec::new();
    flattened_candidates(registry, lane_name, &mut candidates);
    let mut harnesses: Vec<(SupervisorCli, Vec<String>)> = Vec::new();
    for recipe_id in candidates {
        let recipe = &registry.recipes[&recipe_id];
        if recipe.status != RecipeStatus::Active {
            continue;
        }
        if let Some((_, models)) = harnesses.iter_mut().find(|(cli, _)| *cli == recipe.harness) {
            if !models.iter().any(|model| model == &recipe.model) {
                models.push(recipe.model.clone());
            }
        } else {
            harnesses.push((recipe.harness, vec![recipe.model.clone()]));
        }
    }
    Ok(harnesses)
}

/// Resolve a lane from a caller-provided registry and capability snapshot.
///
/// This is the deep routing seam: callers provide immutable policy and live
/// evidence, while candidate ordering, suspension handling, tri-state
/// freshness, and warning text stay in one implementation. The embedded
/// [`resolve_lane`] wrapper below is the normal production entry point.
pub fn resolve_lane_from_registry(
    lane: &str,
    snapshot: &CapabilitySnapshot,
    registry: &LaneRegistry,
) -> Result<RoutingDecision, RoutingError> {
    resolve_lane_from_registry_with_preference(lane, snapshot, registry, &[], &[])
}

/// Resolve a lane from `registry`, optionally prioritizing harnesses in
/// `preferred_harnesses` and skipping harnesses in `excluded_harnesses`
/// (used for live Home Gateway quota-headroom balancing on frontier lanes).
pub fn resolve_lane_from_registry_with_preference(
    lane: &str,
    snapshot: &CapabilitySnapshot,
    registry: &LaneRegistry,
    preferred_harnesses: &[SupervisorCli],
    excluded_harnesses: &[(SupervisorCli, String)],
) -> Result<RoutingDecision, RoutingError> {
    let lane_name = lane.trim();
    let lane_definition = registry
        .lanes
        .get(lane_name)
        .ok_or_else(|| RoutingError::UnknownLane(lane.to_string()))?;
    let mut candidates = Vec::new();
    flattened_candidates(registry, lane_name, &mut candidates);
    let primary_recipe_id = candidates.first().cloned();
    let now_ms = CapabilitySnapshot::now_ms();
    let mut skipped = Vec::new();
    let mut primary_unavailable_reason = None;

    if !lane_definition.no_fallback
        && (!preferred_harnesses.is_empty() || !excluded_harnesses.is_empty())
    {
        let mut eligible = Vec::with_capacity(candidates.len());
        for (index, recipe_id) in candidates.into_iter().enumerate() {
            let recipe = &registry.recipes[&recipe_id];
            if let Some((_, reason)) = excluded_harnesses
                .iter()
                .find(|(cli, _)| *cli == recipe.harness)
            {
                skipped.push(format!("recipe {recipe_id:?} skipped by quota ({reason})"));
                if index == 0 {
                    primary_unavailable_reason = Some(reason.clone());
                }
                continue;
            }
            eligible.push(recipe_id);
        }
        if !preferred_harnesses.is_empty() {
            eligible.sort_by_key(|recipe_id| {
                let harness = registry.recipes[recipe_id].harness;
                preferred_harnesses
                    .iter()
                    .position(|cli| *cli == harness)
                    .unwrap_or(preferred_harnesses.len())
            });
        }
        candidates = eligible;
    }

    for (index, recipe_id) in candidates.into_iter().enumerate() {
        let recipe = &registry.recipes[&recipe_id];
        if recipe.status != RecipeStatus::Active {
            let reason = recipe
                .reason
                .as_deref()
                .unwrap_or("recipe is suspended")
                .trim();
            skipped.push(format!("recipe {recipe_id:?} is suspended ({reason})"));
            if index == 0 {
                primary_unavailable_reason = Some(reason.to_string());
            }
            if lane_definition.no_fallback {
                break;
            }
            continue;
        }

        let default_identity = recipe_route_identity(recipe, "default");
        // A retired/logged-out ~/.codex does not describe the registered
        // account homes. Accept only fresh evidence for this exact route.
        // This proves the recipe can run; account selection belongs to the
        // requester-aware spawn recommender, not this map's key ordering.
        let identity = if recipe.harness == SupervisorCli::Codex
            && !snapshot
                .status_at(&default_identity, now_ms)
                .is_some_and(|status| status.availability == CapabilityAvailability::Available)
        {
            snapshot
                .availability
                .keys()
                .find(|identity| {
                    identity.account_profile != "default"
                        && !identity.account_profile.trim().is_empty()
                        && identity.harness == default_identity.harness
                        && identity.provider == default_identity.provider
                        && identity.endpoint == default_identity.endpoint
                        && identity.model == default_identity.model
                        && snapshot.status_at(identity, now_ms).is_some_and(|status| {
                            status.availability == CapabilityAvailability::Available
                        })
                })
                .unwrap_or(&default_identity)
        } else {
            &default_identity
        };
        let status = snapshot.status_at(identity, now_ms);
        let availability = status
            .as_ref()
            .map_or(CapabilityAvailability::Unknown, |status| {
                status.availability
            });
        match availability {
            CapabilityAvailability::Available => {
                let warning = if skipped.is_empty() {
                    Vec::new()
                } else {
                    vec![format!(
                        "fallback: {recipe_id} (primary {} unavailable: {})",
                        primary_recipe_id.as_deref().unwrap_or("unknown"),
                        primary_unavailable_reason
                            .as_deref()
                            .unwrap_or("capability is unavailable")
                    )]
                };
                return Ok(routing_decision(lane_name, recipe_id, recipe, warning));
            }
            CapabilityAvailability::Unavailable => {
                let reason = status
                    .as_ref()
                    .and_then(|status| status.reason.as_deref())
                    .unwrap_or("capability is unavailable");
                skipped.push(format!("recipe {recipe_id:?} is unavailable ({reason})"));
                if index == 0 {
                    primary_unavailable_reason = Some(reason.to_string());
                }
                if lane_definition.no_fallback {
                    break;
                }
            }
            CapabilityAvailability::Unknown => {
                if index == 0 || lane_definition.no_fallback {
                    // An unknown primary is allowed only when no substitution
                    // is being attempted. Unknown evidence must never justify
                    // selecting a later fallback route.
                    return Ok(routing_decision(lane_name, recipe_id, recipe, Vec::new()));
                }
                return Err(RoutingError::Policy(format!(
                    "lane {lane_name:?} cannot select fallback recipe {recipe_id:?}: capability availability is Unknown; refusing fallback after {}",
                    skipped.join("; ")
                )));
            }
        }
    }

    Err(RoutingError::NoActiveRecipe {
        lane: lane_name.to_string(),
        skipped,
    })
}
fn routing_decision(
    lane: &str,
    recipe_id: String,
    recipe: &RouteRecipe,
    warnings: Vec<String>,
) -> RoutingDecision {
    let model = if recipe.harness == SupervisorCli::OpenCode && !recipe.model.contains('/') {
        format!("{}/{}", recipe.provider, recipe.model)
    } else {
        recipe.model.clone()
    };
    let spec = WorkerSpec {
        name: None,
        cli: recipe.harness,
        model: Some(model),
        effort: Some(recipe.default_effort),
        config_dir: None,
        requester_config_dir: None,
        requester_secure_storage_dir: None,
        ..Default::default()
    };
    RoutingDecision {
        lane: lane.to_string(),
        recipe_id,
        spec,
        warnings,
    }
}

/// Resolve a lane's ordered candidates against capability evidence.
pub fn resolve_lane(
    lane: &str,
    snapshot: &CapabilitySnapshot,
) -> Result<RoutingDecision, RoutingError> {
    let registry = registry()?;
    resolve_lane_from_registry(lane, snapshot, registry)
}

/// Resolve a lane against capability evidence and preferred/excluded harnesses.
pub fn resolve_lane_with_preference(
    lane: &str,
    snapshot: &CapabilitySnapshot,
    preferred_harnesses: &[SupervisorCli],
    excluded_harnesses: &[(SupervisorCli, String)],
) -> Result<RoutingDecision, RoutingError> {
    let registry = registry()?;
    resolve_lane_from_registry_with_preference(
        lane,
        snapshot,
        registry,
        preferred_harnesses,
        excluded_harnesses,
    )
}

/// Validate a resolved explicit worker recipe against static model, suspension,
/// and effort policy. Claude's CLI rejects family/version slugs such as
/// `opus-5`; reject those labels so a lane cannot look healthy in the registry
/// while dying during harness boot.
pub fn validate_explicit(
    spec: &WorkerSpec,
    _snapshot: &CapabilitySnapshot,
) -> Result<(), RoutingError> {
    let registry = registry()?;
    if let Some(model) = spec.model.as_deref() {
        if is_haiku_model(model) {
            return Err(RoutingError::Policy(format!(
                "Haiku is disabled by operator policy; use the light lane instead of {model:?}"
            )));
        }
        if let Err(reason) = validate_model_matches_cli(spec.cli, model) {
            return Err(RoutingError::Policy(policy_violation_with_alternatives(
                registry,
                reason,
                "harness model compatibility",
                Some(model),
            )));
        }
        if let Err(reason) = validate_model_slug(spec.cli, model) {
            return Err(RoutingError::Policy(policy_violation_with_alternatives(
                registry,
                reason,
                "harness model slug",
                Some(model),
            )));
        }
        if let Err(reason) = validate_model_is_active(model) {
            return Err(RoutingError::Policy(policy_violation_with_alternatives(
                registry,
                reason,
                "suspended recipe",
                Some(model),
            )));
        }
        if let Some((recipe_id, recipe)) = registry.recipes.iter().find(|(_, recipe)| {
            recipe.harness == spec.cli
                && (recipe.model.eq_ignore_ascii_case(model)
                    || format!("{}/{}", recipe.provider, recipe.model).eq_ignore_ascii_case(model))
        }) {
            if recipe.status != RecipeStatus::Active {
                return Err(RoutingError::Policy(policy_violation_with_alternatives(
                    registry,
                    format!(
                        "explicit recipe {recipe_id:?} is suspended ({})",
                        recipe.reason.as_deref().unwrap_or("no reason recorded")
                    ),
                    "recipe status",
                    Some(model),
                )));
            }
            if let Some(effort) = spec.effort
                && !recipe.allowed_efforts.contains(&effort)
            {
                let allowed = recipe
                    .allowed_efforts
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("|");
                return Err(RoutingError::Policy(policy_violation_with_alternatives(
                    registry,
                    format!(
                        "explicit recipe {recipe_id:?} rejects effort {effort}; allowed efforts are {allowed}"
                    ),
                    "recipe allowed efforts",
                    None,
                )));
            }
        }
    }
    Ok(())
}

fn is_haiku_model(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    model.starts_with("haiku") || model.starts_with("claude-haiku")
}

/// Return whether a model uses a Claude Code-recognized model shape.
///
/// Claude Code accepts the short family aliases and canonical IDs whose
/// family is followed by one or more numeric version components, optionally
/// followed by its `[1m]` context suffix. Keep this shape-based check open to
/// new releases instead of enumerating today's IDs in a list that will go
/// stale on the next Claude Code release.
pub fn is_claude_model_slug(model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    if matches!(normalized.as_str(), "opus" | "sonnet") {
        return true;
    }

    let canonical = normalized.strip_suffix("[1m]").unwrap_or(&normalized);
    let Some(versioned) = canonical.strip_prefix("claude-") else {
        return false;
    };
    let mut components = versioned.split('-');
    let Some(family) = components.next() else {
        return false;
    };
    if !matches!(family, "opus" | "sonnet" | "fable" | "mythos") {
        return false;
    }

    let version_components: Vec<_> = components.collect();
    !version_components.is_empty()
        && version_components.iter().all(|component| {
            !component.is_empty() && component.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Validate a model slug for its selected harness.
pub fn validate_model_slug(cli: SupervisorCli, model: &str) -> Result<(), String> {
    validate_model_slug_with(cli, model, is_claude_model_slug)
}

/// Validate a model slug against a harness-provided acceptance probe.
///
/// Production uses [`is_claude_model_slug`] as the forward-compatible Claude
/// Code acceptance rule. Tests and future capability checks can supply a stub
/// or refreshed acceptance set without changing the error/remediation
/// contract.
pub fn validate_model_slug_with(
    cli: SupervisorCli,
    model: &str,
    accepted: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if is_haiku_model(model) {
        return Err("Haiku is disabled by operator policy; use the light lane".to_string());
    }
    if cli != SupervisorCli::Claude {
        return Ok(());
    }
    if accepted(model.trim()) {
        return Ok(());
    }

    let canonical_hint = canonical_hint_for_rejected_claude_slug(model);
    Err(format!(
        "invalid Claude model slug {model:?}: Claude Code does not recognize this value; use {canonical_hint}"
    ))
}

fn canonical_hint_for_rejected_claude_slug(model: &str) -> String {
    let normalized = model.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "opus-5" => "claude-opus-5".to_string(),
        "sonnet-5" => "claude-sonnet-5".to_string(),
        _ if is_bare_claude_family_version(&normalized) => format!("claude-{normalized}"),
        _ => "a canonical claude-* model ID or the opus/sonnet alias".to_string(),
    }
}

fn is_bare_claude_family_version(model: &str) -> bool {
    let mut components = model.split('-');
    let Some(family) = components.next() else {
        return false;
    };
    if !matches!(family, "opus" | "sonnet" | "fable" | "mythos") {
        return false;
    }

    let version_components: Vec<_> = components.collect();
    !version_components.is_empty()
        && version_components.iter().all(|component| {
            !component.is_empty() && component.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Add the violated registry rule and copyable active recipe alternatives to a
/// policy rejection. The alternatives are derived from the embedded registry,
/// so a policy change updates every caller's remediation without maintaining a
/// second hand-written list in an MCP or CLI layer.
fn policy_violation_with_alternatives(
    registry: &LaneRegistry,
    reason: String,
    rule: &str,
    excluded_model: Option<&str>,
) -> String {
    let mut alternatives = Vec::new();
    for (recipe_id, recipe) in &registry.recipes {
        if recipe.status != RecipeStatus::Active
            || excluded_model.is_some_and(|model| recipe.model.eq_ignore_ascii_case(model))
        {
            continue;
        }
        alternatives.push(format!(
            "{recipe_id} (model={}, effort={})",
            recipe.model, recipe.default_effort
        ));
    }

    let alternatives = if alternatives.is_empty() {
        "none declared".to_string()
    } else {
        alternatives.join(", ")
    };
    format!(
        "{reason}; routing rule '{rule}' violated; available registry alternatives: {alternatives}"
    )
}

/// Reject the standing Terra suspension, retaining the byte-for-byte message
/// used by the MCP spawn path before this policy moved into cas-factory.
pub fn validate_model_is_active(model: &str) -> Result<(), String> {
    if model.trim().eq_ignore_ascii_case("gpt-5.6-terra") {
        return Err(
            "invalid spawn_workers model \"gpt-5.6-terra\": Terra is suspended as a routing target (2026-08-25; operator decision pending); use gpt-5.6-luna with effort=xhigh or another active tier".to_string(),
        );
    }
    Ok(())
}

/// Return the registry's stock model for a harness.
pub fn default_worker_model_for_cli(cli: SupervisorCli) -> &'static str {
    registry()
        .expect("embedded lane registry must be valid")
        .defaults
        .get(cli_key(cli))
        .map_or_else(
            || match cli {
                SupervisorCli::Claude => "claude-opus-5-6",
                SupervisorCli::Codex => "gpt-6.3-astra",
                SupervisorCli::Grok => "grok-4.5",
                SupervisorCli::OpenCode => "qwencloud/qwen3.8-max",
                SupervisorCli::Agy => "gemini-4-neon-xhigh",
            },
            |defaults| defaults.model.as_str(),
        )
}

/// Models of the registry's fallback recipes for a harness's stock model, in
/// the order to try them (see [`WorkerDefaults::fallbacks`]).
pub fn default_worker_fallback_models(cli: SupervisorCli) -> Vec<&'static str> {
    let registry = registry().expect("embedded lane registry must be valid");
    registry
        .defaults
        .get(cli_key(cli))
        .into_iter()
        .flat_map(|defaults| &defaults.fallbacks)
        .filter_map(|id| registry.recipes.get(id))
        .map(|recipe| recipe.model.as_str())
        .collect()
}

/// Return the registry's stock effort for a harness.
pub fn default_worker_effort_for_cli(cli: SupervisorCli) -> Effort {
    registry()
        .expect("embedded lane registry must be valid")
        .defaults
        .get(cli_key(cli))
        .map_or_else(
            || match cli {
                SupervisorCli::Codex | SupervisorCli::Grok => Effort::High,
                SupervisorCli::Agy => Effort::XHigh,
                SupervisorCli::Claude | SupervisorCli::OpenCode => Effort::Medium,
            },
            |defaults| defaults.effort,
        )
}

/// Return the backend that a recognizable model slug belongs to.
///
/// This intentionally classifies only obvious provider families. Unknown
/// slugs remain accepted so a newly released model is not rejected before the
/// registry learns about it; known cross-harness slugs fail closed.
pub fn model_harness(model: &str) -> Option<SupervisorCli> {
    let model = model.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }
    if model.starts_with("grok") {
        return Some(SupervisorCli::Grok);
    }
    if model.starts_with("claude")
        || model.starts_with("opus")
        || model.starts_with("sonnet")
        || model.starts_with("fable")
        || model.starts_with("mythos")
    {
        return Some(SupervisorCli::Claude);
    }
    if model.starts_with("gpt") || model.starts_with("codex") || model.starts_with("o3") {
        return Some(SupervisorCli::Codex);
    }
    if model.starts_with("gemini-") || model == "gemini" {
        return Some(SupervisorCli::Agy);
    }
    if model.contains('/') {
        return Some(SupervisorCli::OpenCode);
    }
    None
}

/// Reject a recognizable model slug that belongs to another harness.
pub fn validate_model_matches_cli(
    cli: SupervisorCli,
    model: &str,
) -> Result<(), String> {
    // Antigravity serves Gemini, Claude and open models under one login, so a
    // model slug never marks it as the wrong harness.
    if cli == SupervisorCli::Agy {
        return Ok(());
    }
    match model_harness(model) {
        Some(model_cli) if model_cli != cli => Err(format!(
            "model {model:?} is a {} model but cli={} was requested; pass cli={} to run it on its own harness, or choose a {} model (e.g. {})",
            model_cli.backend().name(),
            cli.backend().name(),
            model_cli.backend().name(),
            cli.backend().name(),
            default_worker_model_for_cli(cli),
        )),
        _ => Ok(()),
    }
}

/// Return the registry recipe's default effort for a known model.
pub fn default_effort_for_model(cli: SupervisorCli, model: &str) -> Option<Effort> {
    let registry = registry().ok()?;
    registry
        .recipes
        .values()
        .find(|recipe| {
            recipe.harness == cli
                && (recipe.model.eq_ignore_ascii_case(model)
                    || format!("{}/{}", recipe.provider, recipe.model)
                        .eq_ignore_ascii_case(model))
        })
        .map(|recipe| recipe.default_effort)
}

/// Reconcile inherited model/effort values after the selected harness is
/// known. The lane resolver may provide a Claude recipe before a CLI/config
/// override changes the harness; inherited cross-harness values are replaced
/// by the caller's harness recipe, while explicit cross-harness values fail
/// closed before any pane can launch.
pub fn normalize_spec_for_harness(
    spec: &mut WorkerSpec,
    default_spec: &WorkerSpec,
    model_explicit: bool,
    effort_explicit: bool,
) -> Result<(), RoutingError> {
    if spec.cli != default_spec.cli {
        return Err(RoutingError::Policy(format!(
            "internal routing error: default spec is for cli={}, selected cli={}",
            default_spec.cli.backend().name(),
            spec.cli.backend().name(),
        )));
    }

    let mut model_repaired = false;
    if let Some(model) = spec.model.as_deref()
        && let Some(model_cli) = model_harness(model)
        && model_cli != spec.cli
    {
        if model_explicit {
            // Fails closed on every harness but Agy, which serves other
            // providers' models, so an explicit model survives there.
            validate_model_matches_cli(spec.cli, model).map_err(RoutingError::Policy)?;
        } else {
            spec.model = default_spec.model.clone();
            model_repaired = true;
        }
    } else if !model_explicit && spec.model.is_none() && default_spec.model.is_some() {
        spec.model = default_spec.model.clone();
        model_repaired = true;
    }

    if !effort_explicit {
        if model_repaired {
            // A supervisor and a worker can share a model but use different efforts.
            spec.effort = default_spec.effort;
        } else if validate_explicit(spec, &CapabilitySnapshot::default()).is_err() {
            spec.effort = spec
                .model
                .as_deref()
                .and_then(|model| default_effort_for_model(spec.cli, model))
                .or(default_spec.effort);
        }
    }

    validate_explicit(spec, &CapabilitySnapshot::default())
}

const GENERATED_ROUTE_TABLE_START: &str =
    "<!-- BEGIN GENERATED ROUTE TABLE: cas-factory lane registry -->";
const GENERATED_ROUTE_TABLE_END: &str = "<!-- END GENERATED ROUTE TABLE -->";
const GENERATED_SPAWN_RECIPES_START: &str =
    "<!-- BEGIN GENERATED SPAWN RECIPES: cas-factory lane registry -->";
const GENERATED_SPAWN_RECIPES_END: &str = "<!-- END GENERATED SPAWN RECIPES -->";

/// Render the route table embedded in supervisor guidance.
///
/// The surrounding prose remains human-authored. This small generated block
/// is the one source of truth for lane, recipe, provider, harness, model, and
/// default-effort values shown in the supervisor-facing documentation.
pub fn render_route_table() -> Result<String, RoutingError> {
    let registry = registry()?;
    let mut output = String::from(GENERATED_ROUTE_TABLE_START);
    output.push_str(
        "\n| Lane | Recipe | Provider | CLI | Model | Effort | Status | Fallback | Notes |\n|---|---|---|---|---|---|---|---|---|\n",
    );

    let mut assigned_recipes = BTreeSet::new();

    for lane_name in ordered_lane_names(registry) {
        let decision = resolve_lane(lane_name, &CapabilitySnapshot::default())?;
        let mut lane_recipes = Vec::new();
        flattened_candidates(registry, lane_name, &mut lane_recipes);
        assigned_recipes.extend(lane_recipes);
        let recipe = &registry.recipes[&decision.recipe_id];
        let fallback = if registry.lanes[lane_name].no_fallback {
            "disabled".to_string()
        } else if !registry.lanes[lane_name].fallbacks.is_empty() {
            format!(
                "fallback: {}",
                registry.lanes[lane_name].fallbacks.join(", ")
            )
        } else {
            "ordered candidates".to_string()
        };
        output.push_str(&format!(
            "| `{lane_name}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` |  |\n",
            decision.recipe_id,
            recipe.provider,
            recipe.harness.backend().name(),
            recipe.model,
            recipe.default_effort,
            recipe_status_name(recipe.status),
            fallback,
        ));
    }

    for (recipe_id, recipe) in &registry.recipes {
        if assigned_recipes.contains(recipe_id) {
            continue;
        }
        output.push_str(&format!(
            "| `— (explicit only)` | `{recipe_id}` | `{}` | `{}` | `{}` | `{}` | `{}` | `not lane-routed` | {} |\n",
            recipe.provider,
            recipe.harness.backend().name(),
            recipe.model,
            recipe.default_effort,
            recipe_status_name(recipe.status),
            recipe.reason.as_deref().unwrap_or(""),
        ));
    }

    output.push_str(
        "\nLane request mode: call the `factory` tool's `spawn_workers` action with `lane=<lane>`. The registry resolves the ordered candidates; any fallback selection is reported loudly as `fallback: <recipe> (primary <recipe> unavailable: <reason>)` in the spawn receipt and launch summary. Lanes marked `disabled` fail closed when their primary is unavailable.\n",
    );

    output.push_str(GENERATED_ROUTE_TABLE_END);
    Ok(output)
}

/// Render copyable `spawn_workers` commands for every active registry lane.
///
/// `tool_prefix` is the harness-specific MCP namespace (`mcp__cas__`,
/// `mcp__cs__`, or `cas__`). The command's route fields always come from the
/// embedded registry, and every generated command pins all three controls.
pub fn render_spawn_recipes(tool_prefix: &str) -> Result<String, RoutingError> {
    let registry = registry()?;
    let mut output = String::from(GENERATED_SPAWN_RECIPES_START);
    output.push_str(
        "\nCopy-paste commands generated from the registry; every recipe pins `cli`, `model`, and `effort`:\n\n```text\n",
    );

    for lane_name in ordered_lane_names(registry) {
        let decision = resolve_lane(lane_name, &CapabilitySnapshot::default())?;
        let recipe = &registry.recipes[&decision.recipe_id];
        let fallback_note = if registry.lanes[lane_name].fallbacks.is_empty() {
            String::new()
        } else {
            format!(
                " (fallback: {})",
                registry.lanes[lane_name].fallbacks.join(", ")
            )
        };
        output.push_str(&format!(
            "# {lane_name} — recipe {}{fallback_note}\n{tool_prefix}factory action=spawn_workers count=1 isolate=true cli={} model={} effort={}\n\n",
            decision.recipe_id,
            recipe.harness.backend().name(),
            recipe.model,
            recipe.default_effort,
        ));
    }

    output.push_str("```");
    output.push('\n');
    output.push_str(GENERATED_SPAWN_RECIPES_END);
    Ok(output)
}

fn ordered_lane_names(registry: &LaneRegistry) -> Vec<&str> {
    let mut names: Vec<_> = registry.lanes.keys().map(String::as_str).collect();
    names.sort_by_key(|name| match *name {
        "light" => (0, *name),
        "standard" => (1, *name),
        "taste" => (2, *name),
        "heavy" => (3, *name),
        _ => (4, *name),
    });
    names
}

fn recipe_status_name(status: RecipeStatus) -> &'static str {
    match status {
        RecipeStatus::Active => "active",
        RecipeStatus::Suspended => "suspended",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_transition_repairs_inherited_model_and_effort() {
        let mut spec = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: Some("claude-fable-5-1".to_string()),
            effort: Some(Effort::Medium),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let default = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: Some("gpt-5.6-luna".to_string()),
            effort: Some(Effort::XHigh),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };

        normalize_spec_for_harness(&mut spec, &default, false, false)
            .expect("inherited cross-harness values should be repaired");
        assert_eq!(spec.model.as_deref(), Some("gpt-5.6-luna"));
        assert_eq!(spec.effort, Some(Effort::XHigh));
    }

    #[test]
    fn harness_transition_refuses_explicit_cross_harness_model() {
        let mut spec = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: Some("claude-fable-5-1".to_string()),
            effort: Some(Effort::Medium),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let default = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: Some("gpt-5.6-luna".to_string()),
            effort: Some(Effort::XHigh),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };

        let error = normalize_spec_for_harness(&mut spec, &default, true, true)
            .expect_err("explicit cross-harness values must fail closed")
            .to_string();
    }

    fn valid_registry() -> &'static str {
        r#"
schema_version = 1

[recipes.codex_luna]
harness = "codex"
provider = "openai"
model = "gpt-5.6-luna"
effort = "xhigh"
allowed_efforts = ["xhigh"]
status = "active"

[lanes.standard]
candidates = ["codex_luna"]
"#
    }

    #[test]
    fn embedded_registry_has_decided_lanes_and_recipes() {
        let registry = registry().expect("embedded registry validates");
        assert_eq!(registry.schema_version, 1);
        // Operator decisions #8070 (2026-12-15) & #4337064 (2026-12-18):
        // frontier lanes include Claude, Codex, and Antigravity (`agy_default`).
        for (lane, candidate, fallbacks) in [
            ("light", "codex_sol_6_2_medium", &["claude_fable_5_2_low"][..]),
            ("standard", "claude_opus_5_6", &["codex_astra_6_3_high", "codex_sol_6_2", "agy_default"]),
            ("taste", "claude_fable_5_2_high", &["claude_opus_5_6_xhigh"]),
            ("heavy", "claude_fable_5_2_high", &["claude_opus_5_6_max", "codex_astra_6_3_max", "agy_default"]),
            ("supervisor", "claude_opus_5_6_xhigh", &["claude_fable_5_2_medium"]),
        ] {
            assert_eq!(registry.lanes[lane].candidates, [candidate], "{lane}");
            assert_eq!(registry.lanes[lane].fallbacks, fallbacks, "{lane}");
            assert!(!registry.lanes[lane].no_fallback, "{lane}");
        }
        for (id, model, effort) in [
            ("codex_sol_6_2_medium", "gpt-6.2-sol", Effort::Medium),
            ("claude_fable_5_2_low", "claude-fable-5-2", Effort::Low),
            ("claude_fable_5_2_medium", "claude-fable-5-2", Effort::Medium),
            ("claude_opus_5_6_max", "claude-opus-5-6", Effort::Max),
            ("codex_astra_6_3_high", "gpt-6.3-astra", Effort::High),
            ("codex_astra_6_3_max", "gpt-6.3-astra", Effort::Max),
        ] {
            assert_eq!((registry.recipes[id].model.as_str(), registry.recipes[id].default_effort), (model, effort), "{id}");
            assert_eq!(registry.recipes[id].status, RecipeStatus::Active, "{id}");
        }
        // Manual selections must never enter lane or harness fallback chains.
        assert!(registry.defaults.values().all(|defaults| {
            !defaults.model.contains("sonnet")
                && defaults.fallbacks.iter().all(|id| !registry.recipes[id].model.contains("sonnet"))
        }));
        assert!(registry.lanes.keys().all(|lane| {
            let mut recipes = Vec::new();
            flattened_candidates(registry, lane, &mut recipes);
            recipes.iter().all(|id| !registry.recipes[id].model.contains("sonnet"))
        }));

        assert!(!registry.recipes.contains_key("claude_haiku"));
        assert_eq!(registry.recipes["codex_sol_6_1"].model, "gpt-6.1-sol");
        assert_eq!(
            registry.recipes["codex_sol_6_1"].default_effort,
            Effort::High
        );
        assert_eq!(
            registry.recipes["codex_sol_6_1"].allowed_efforts,
            [
                Effort::Low,
                Effort::Medium,
                Effort::High,
                Effort::XHigh,
                Effort::Max
            ]
        );
        for (id, effort) in [
            ("codex_sol_6_2", Effort::XHigh),
            ("codex_sol_6_2_high", Effort::High),
            ("codex_sol_6_2_low", Effort::Low),
        ] {
            assert_eq!(registry.recipes[id].model, "gpt-6.2-sol");
            assert_eq!(registry.recipes[id].default_effort, effort);
        }
        assert_eq!(registry.recipes["claude_fable_5_2_high"].model, "claude-fable-5-2");
        assert_eq!(registry.recipes["codex_sol_6"].model, "gpt-6-sol");
        assert_eq!(registry.recipes["codex_sol_6"].default_effort, Effort::Medium);
        assert_eq!(registry.recipes["codex_luna_6"].model, "gpt-6-luna");
        assert_eq!(registry.recipes["codex_luna_6"].default_effort, Effort::XHigh);
        assert_eq!(registry.recipes["claude_opus_5_5"].model, "claude-opus-5-5");
        assert_eq!(registry.recipes["claude_opus_5_5"].default_effort, Effort::High);
        assert_eq!(registry.recipes["claude_opus_5_5_low"].default_effort, Effort::Low);
        assert_eq!(registry.recipes["claude_opus"].model, "claude-opus-5");
        let fable = &registry.recipes["claude_fable"];
        assert_eq!(fable.harness, SupervisorCli::Claude);
        assert_eq!(fable.provider, "anthropic");
        assert_eq!(fable.model, "claude-fable-5-1");
        assert_eq!(fable.default_effort, Effort::Medium);
        assert_eq!(fable.required_capability.as_deref(), Some("claude-account"));
        assert!(registry.recipes.contains_key("codex_astra"));
        let astra_high = &registry.recipes["codex_astra_high"];
        assert_eq!(astra_high.model, "gpt-6-astra");
        assert_eq!(astra_high.default_effort, Effort::High);
        assert_eq!(astra_high.required_capability.as_deref(), Some("codex-account"));
        assert!(
            !lane_references(&registry.lanes["taste"])
                .iter()
                .any(|candidate| candidate == "codex_astra")
        );
        assert_eq!(
            registry.recipes["codex_terra"].status,
            RecipeStatus::Suspended
        );
        let qwen = &registry.recipes["qwencloud_qwen"];
        assert_eq!(qwen.harness, SupervisorCli::OpenCode);
        assert_eq!(qwen.provider, "qwencloud");
        assert_eq!(qwen.model, "qwen3.8-max");
        assert_eq!(qwen.default_effort, Effort::Medium);
        assert_eq!(
            qwen.allowed_efforts,
            [Effort::Low, Effort::Medium, Effort::XHigh]
        );
        assert_eq!(
            qwen.required_capability.as_deref(),
            Some("qwencloud-token-plan-key")
        );
        assert!(registry.lanes.values().all(|lane| {
            !lane_references(lane)
                .iter()
                .any(|candidate| candidate == "qwencloud_qwen")
        }));
        let agy = &registry.recipes["agy_default"];
        assert_eq!(agy.harness, SupervisorCli::Agy);
        assert_eq!(agy.model, "gemini-4-neon-xhigh");
        assert_eq!(agy.default_effort, Effort::XHigh);
        assert_eq!(default_worker_model_for_cli(SupervisorCli::Agy), agy.model);
        // The real launch builders turn the registry default into `--model` on
        // the agy argv, for a worker and a supervisor alike.
        let (model, effort) = (
            default_worker_model_for_cli(SupervisorCli::Agy),
            default_worker_effort_for_cli(SupervisorCli::Agy).to_string(),
        );
        let cwd = std::env::temp_dir();
        let backend = SupervisorCli::Agy.backend();
        let worker = backend.build_worker_config(cas_mux::WorkerLaunchConfig {
            name: "agy-worker",
            cwd: cwd.clone(),
            cas_root: None,
            supervisor_name: "supervisor",
            supervisor_cli: SupervisorCli::Claude,
            model: Some(model),
            effort: Some(effort.as_str()),
            config_dir: None,
            config_dir_source: None,
            secure_storage_dir: None,
            teams: None,
            active_workers: None,
        });
        let supervisor = backend.build_supervisor_config(cas_mux::SupervisorLaunchConfig {
            name: "agy-supervisor",
            cwd,
            cas_root: None,
            worker_cli: SupervisorCli::Agy,
            worker_names: &[],
            model: Some(model),
            effort: Some(effort.as_str()),
            teams: None,
        });
        for config in [worker, supervisor] {
            assert!(
                config.args.windows(2).any(|pair| pair == ["--model", "gemini-4-neon-xhigh"]),
                "{:?}",
                config.args
            );
        }
        for (lane_name, expected) in [
            ("standard", true),
            ("heavy", true),
            ("light", false),
            ("taste", false),
            ("supervisor", false),
        ] {
            assert_eq!(
                lane_references(&registry.lanes[lane_name])
                    .iter()
                    .any(|candidate| candidate == "agy_default"),
                expected,
                "{lane_name}"
            );
        }
    }

    #[test]
    fn taste_lane_resolves_fable_5_2_high_and_falls_back_to_opus_5_6_when_unavailable() {
        let registry = registry().unwrap();
        let recipe = &registry.recipes["claude_fable_5_2_high"];
        assert_eq!(recipe.harness, SupervisorCli::Claude);
        assert_eq!(recipe.provider, "anthropic");
        assert_eq!(recipe.model, "claude-fable-5-2");
        assert_eq!(recipe.default_effort, Effort::High);
        assert_eq!(
            recipe.required_capability.as_deref(),
            Some("claude-account")
        );
        let now = CapabilitySnapshot::now_ms();
        for availability in [
            CapabilityAvailability::Unknown,
            CapabilityAvailability::Available,
        ] {
            let mut snapshot = CapabilitySnapshot::default();
            snapshot.record(
                recipe_route_identity(recipe, "default"),
                CapabilityEvidence::new(availability, now),
            );
            for decision in resolve_lane_specs("taste", 2, &snapshot).unwrap() {
                assert_eq!(decision.recipe_id, "claude_fable_5_2_high");
                assert_eq!(decision.spec.cli, SupervisorCli::Claude);
                assert_eq!(decision.spec.model.as_deref(), Some("claude-fable-5-2"));
                assert_eq!(decision.spec.effort, Some(Effort::High));
                assert!(decision.warnings.is_empty());
                validate_explicit(&decision.spec, &snapshot).unwrap();
            }
        }
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            recipe_route_identity(recipe, "default"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("Claude Fable account unavailable"),
        );
        snapshot.record(
            recipe_route_identity(&registry.recipes["claude_opus_5_6_xhigh"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("taste", &snapshot).expect("Opus 5.6 fallback resolves");
        assert_eq!(decision.recipe_id, "claude_opus_5_6_xhigh");
        assert_eq!(decision.spec.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(decision.spec.effort, Some(Effort::XHigh));
        assert_eq!(decision.warnings.len(), 1);
    }

    #[test]
    fn supervisor_lane_resolves_opus_xhigh_and_falls_back_to_fable_5_2_medium_when_unavailable() {
        let registry = registry().unwrap();
        let recipe = &registry.recipes["claude_opus_5_6_xhigh"];
        let now = CapabilitySnapshot::now_ms();
        let mut available = CapabilitySnapshot::default();
        available.record(
            recipe_route_identity(recipe, "default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("supervisor", &available).unwrap();
        assert_eq!(decision.recipe_id, "claude_opus_5_6_xhigh");
        assert_eq!(decision.spec.cli, SupervisorCli::Claude);
        assert_eq!(decision.spec.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(decision.spec.effort, Some(Effort::XHigh));

        let mut unavailable = CapabilitySnapshot::default();
        unavailable.record(
            recipe_route_identity(recipe, "default"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("Claude Opus account unavailable"),
        );
        unavailable.record(
            recipe_route_identity(&registry.recipes["claude_fable_5_2_medium"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("supervisor", &unavailable).expect("Fable fallback resolves");
        assert_eq!(decision.recipe_id, "claude_fable_5_2_medium");
        assert_eq!(decision.spec.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(decision.spec.effort, Some(Effort::Medium));
        assert_eq!(
            decision.warnings,
            ["fallback: claude_fable_5_2_medium (primary claude_opus_5_6_xhigh unavailable: Claude Opus account unavailable)"],
        );
    }

    #[test]
    fn heavy_lane_resolves_fable_5_2_high_then_opus_max_then_astra_6_3_max() {
        let registry = registry().unwrap();
        let identity = |id: &str| recipe_route_identity(&registry.recipes[id], "default");
        let now = CapabilitySnapshot::now_ms();

        let decision = resolve_lane("heavy", &CapabilitySnapshot::default()).expect("Fable resolves");
        assert_eq!(decision.recipe_id, "claude_fable_5_2_high");
        assert_eq!(decision.spec.cli, SupervisorCli::Claude);
        assert_eq!(decision.spec.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(decision.spec.effort, Some(Effort::High));
        assert!(decision.warnings.is_empty());

        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            identity("claude_fable_5_2_high"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("Claude Fable account unavailable"),
        );
        snapshot.record(
            identity("claude_opus_5_6_max"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("heavy", &snapshot).expect("Opus max fallback resolves");
        assert_eq!(decision.recipe_id, "claude_opus_5_6_max");
        assert_eq!(decision.spec.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(decision.spec.effort, Some(Effort::Max));

        snapshot.record(
            identity("claude_opus_5_6_max"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("Claude Opus account unavailable"),
        );
        snapshot.record(
            identity("codex_astra_6_3_max"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("heavy", &snapshot).expect("Astra max fallback resolves");
        assert_eq!(decision.recipe_id, "codex_astra_6_3_max");
        assert_eq!(decision.spec.cli, SupervisorCli::Codex);
        assert_eq!(decision.spec.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(decision.spec.effort, Some(Effort::Max));

        snapshot.record(
            identity("codex_astra_6_3_max"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("Codex quota exhausted"),
        );
        snapshot.record(
            identity("agy_default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("heavy", &snapshot).expect("Agy fallback resolves");
        assert_eq!(decision.recipe_id, "agy_default");
        assert_eq!(decision.spec.cli, SupervisorCli::Agy);
        assert_eq!(decision.spec.model.as_deref(), Some("gemini-4-neon-xhigh"));
        assert_eq!(decision.spec.effort, Some(Effort::XHigh));
    }

    #[test]
    fn explicit_opencode_recipe_is_registry_validated_without_becoming_a_lane() {
        let valid = WorkerSpec {
            name: None,
            cli: SupervisorCli::OpenCode,
            model: Some("qwencloud/qwen3.8-max".to_string()),
            effort: Some(Effort::XHigh),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        validate_explicit(&valid, &CapabilitySnapshot::default())
            .expect("receipted recipe accepts every registry-declared effort");

        let mut invalid = valid;
        invalid.effort = Some(Effort::High);
        let error = validate_explicit(&invalid, &CapabilitySnapshot::default())
            .expect_err("undeclared OpenCode effort must fail registry policy")
            .to_string();
    }

    #[test]
    fn defaults_and_legacy_policy_messages_are_preserved() {
        assert_eq!(default_worker_model_for_cli(SupervisorCli::Claude), "claude-opus-5-6");
        assert_eq!(
            default_worker_model_for_cli(SupervisorCli::Codex),
            "gpt-6.3-astra"
        );
        assert_eq!(
            default_worker_fallback_models(SupervisorCli::Codex),
            vec!["gpt-6.2-sol", "gpt-6.1-sol", "gpt-6-sol", "gpt-5.6-sol"]
        );
        assert_eq!(
            default_worker_model_for_cli(SupervisorCli::Grok),
            "grok-4.5"
        );
        assert_eq!(
            default_worker_effort_for_cli(SupervisorCli::Codex),
            Effort::High
        );
        assert_eq!(
            default_worker_effort_for_cli(SupervisorCli::Claude),
            Effort::Medium
        );
        assert!(validate_model_is_active("gpt-5.6-terra").is_err());
    }

    #[test]
    fn sol_6_1_accepts_only_its_declared_efforts() {
        let mut spec = WorkerSpec::builtin_default();
        spec.cli = SupervisorCli::Codex;
        spec.model = Some("gpt-6.1-sol".to_string());
        for effort in [
            Effort::Low,
            Effort::Medium,
            Effort::High,
            Effort::XHigh,
            Effort::Max,
        ] {
            spec.effort = Some(effort);
            validate_explicit(&spec, &CapabilitySnapshot::default()).unwrap();
        }
        spec.effort = Some(Effort::Minimal);
        let error = validate_explicit(&spec, &CapabilitySnapshot::default())
            .expect_err("Sol 6.1 has no minimal reasoning mode")
            .to_string();
    }

    #[test]
    fn registered_harnesses_are_derived_from_the_embedded_registry() {
        assert_eq!(
            registered_harnesses().unwrap(),
            vec![
                SupervisorCli::Claude,
                SupervisorCli::Codex,
                SupervisorCli::Grok,
                SupervisorCli::OpenCode,
                SupervisorCli::Agy,
            ]
        );
    }

    #[test]
    fn parse_registry_rejects_unknown_nested_keys() {
        let source =
            valid_registry().replace("status = \"active\"", "status = \"active\"\nunknown = true");
        let error = parse_registry(&source).expect_err("unknown recipe keys are fatal");
    }

    #[test]
    fn parse_registry_rejects_unknown_references() {
        let source = valid_registry().replace(
            "[lanes.standard]\ncandidates = [\"codex_luna\"]",
            "[lanes.standard]\ncandidates = [\"missing\"]",
        );
        let error = parse_registry(&source).expect_err("unknown recipe references are fatal");
    }

    #[test]
    fn parse_registry_rejects_unrecognized_claude_model() {
        let source = r#"
schema_version = 1

[recipes.claude_bad]
harness = "claude"
provider = "anthropic"
model = "opus-5"
default_effort = "high"
allowed_efforts = ["high"]
status = "active"

[lanes.taste]
candidates = ["claude_bad"]
"#;
        let error = parse_registry(source).expect_err("invalid Claude IDs must fail registry load");
        assert!(error.to_string().contains("claude-opus-5"), "{error}");
    }

    #[test]
    fn parse_registry_rejects_haiku_recipe_and_default() {
        let base = valid_registry();
        let recipe = base.replace("gpt-5.6-luna", "claude-haiku-4-5-20251001")
            .replace("harness = \"codex\"", "harness = \"claude\"");
        let _ = parse_registry(&recipe).unwrap_err().to_string();

        let defaults = base.replace(
            "schema_version = 1",
            "schema_version = 1\n\n[defaults.claude]\nmodel = \"haiku\"\neffort = \"low\"",
        );
        let _ = parse_registry(&defaults).unwrap_err().to_string();
    }

    #[test]
    fn parse_registry_rejects_fallback_cycles() {
        let source = r#"
schema_version = 1

[recipes.codex_luna]
harness = "codex"
provider = "openai"
model = "gpt-5.6-luna"
effort = "xhigh"
allowed_efforts = ["xhigh"]
status = "active"

[lanes.first]
candidates = ["second"]

[lanes.second]
candidates = ["first"]
"#;
        let error = parse_registry(source).expect_err("fallback cycles are fatal");
    }

    #[test]
    fn resolve_lane_builds_typed_recipe_decision() {
        let decision = resolve_lane("light", &CapabilitySnapshot::default()).unwrap();
        assert_eq!(decision.recipe_id, "codex_sol_6_2_medium");
        assert_eq!(decision.spec.cli, SupervisorCli::Codex);
        assert_eq!(decision.spec.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(decision.spec.effort, Some(Effort::Medium));
        assert!(decision.warnings.is_empty());
    }

    #[test]
    fn light_lane_uses_the_declared_fallbacks() {
        let registry = registry().unwrap();
        let now = CapabilitySnapshot::now_ms();
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            recipe_route_identity(&registry.recipes["codex_sol_6_2_medium"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("primary unavailable"),
        );
        snapshot.record(
            recipe_route_identity(&registry.recipes["claude_fable_5_2_low"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane("light", &snapshot).unwrap();
        assert_eq!(decision.recipe_id, "claude_fable_5_2_low");
        assert_eq!(decision.spec.cli, SupervisorCli::Claude);
        assert_eq!(decision.spec.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(decision.spec.effort, Some(Effort::Low));
        assert_eq!(decision.warnings.len(), 1);
    }

    #[test]
    fn explicit_claude_model_validation_rejects_noncanonical_lane_slugs() {
        for (model, canonical) in [
            ("opus-5", "claude-opus-5"),
            ("sonnet-5", "claude-sonnet-5"),
        ] {
            let invalid = WorkerSpec {
                name: None,
                cli: SupervisorCli::Claude,
                model: Some(model.to_string()),
                effort: Some(Effort::High),
                config_dir: None,
                requester_config_dir: None,
                requester_secure_storage_dir: None,
                ..Default::default()
            };
            let error = validate_explicit(&invalid, &CapabilitySnapshot::default())
                .expect_err("Claude Code rejects the old lane slug")
                .to_string();
            assert!(
                error.contains(canonical),
                "{model} remediation must name {canonical}: {error}"
            );
        }

        for model in [
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-5",
            "claude-opus-4-5-20251101",
            "claude-sonnet-4-6",
            "claude-opus-4-8",
            "claude-fable-5",
            "claude-opus-5[1m]",
            "opus",
            "sonnet",
        ] {
            let valid = WorkerSpec {
                name: None,
                cli: SupervisorCli::Claude,
                model: Some(model.to_string()),
                effort: None,
                config_dir: None,
                requester_config_dir: None,
                requester_secure_storage_dir: None,
                ..Default::default()
            };
            validate_explicit(&valid, &CapabilitySnapshot::default()).unwrap_or_else(|error| {
                panic!("recognized Claude model {model} rejected: {error}")
            });
        }

        for model in [
            "opus-4-5",
            "fable-5",
            "mythos-5",
            "claude-opus",
            "claude-unknown-5",
            "claude-opus-4.5",
            "claude-opus-5[2m]",
        ] {
            let invalid = WorkerSpec {
                name: None,
                cli: SupervisorCli::Claude,
                model: Some(model.to_string()),
                effort: None,
                config_dir: None,
                requester_config_dir: None,
                requester_secure_storage_dir: None,
                ..Default::default()
            };
            assert!(validate_explicit(&invalid, &CapabilitySnapshot::default()).is_err());
        }
    }

    #[test]
    fn resolve_lane_specs_expands_one_registry_decision_per_slot() {
        let decisions = resolve_lane_specs("standard", 3, &CapabilitySnapshot::default())
            .expect("standard lane resolves");

        assert_eq!(decisions.len(), 3);
        assert!(decisions.iter().all(|decision| {
            decision.lane == "standard"
                && decision.recipe_id == "claude_opus_5_6"
                && decision.spec.model.as_deref() == Some("claude-opus-5-6")
                && decision.spec.effort == Some(Effort::Medium)
        }));
    }

    #[test]
    fn resolve_lane_selects_available_fallback_with_reasoned_warning() {
        let registry = parse_registry(
            r#"
schema_version = 1

[recipes.primary]
harness = "codex"
provider = "openai"
model = "primary"
effort = "high"
allowed_efforts = ["high"]
status = "active"

[recipes.fallback]
harness = "claude"
provider = "anthropic"
model = "claude-opus-5"
effort = "high"
allowed_efforts = ["high"]
status = "active"

[lanes.test]
candidates = ["primary", "fallback"]
"#,
        )
        .unwrap();
        let now = CapabilitySnapshot::now_ms();
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            recipe_route_identity(&registry.recipes["primary"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("Codex account is logged out"),
        );
        snapshot.record(
            recipe_route_identity(&registry.recipes["fallback"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );

        let decision = resolve_lane_from_registry("test", &snapshot, &registry).unwrap();
        assert_eq!(decision.recipe_id, "fallback");
        assert_eq!(decision.warnings.len(), 1);
        assert!(decision.warnings[0].contains("Codex account is logged out"));

        let account = recipe_route_identity(&registry.recipes["primary"], "/accounts/codex");
        for dimension in [
            "harness",
            "provider",
            "endpoint",
            "model",
            "stale",
            "unavailable",
            "unknown",
        ] {
            let mut identity = account.clone();
            let mut evidence = CapabilityEvidence::new(CapabilityAvailability::Available, now);
            match dimension {
                "harness" => identity.harness = "claude".into(),
                "provider" => identity.provider = "other".into(),
                "endpoint" => identity.endpoint = "https://other.example".into(),
                "model" => identity.model = "other".into(),
                "stale" => evidence.ttl_ms = 0,
                "unavailable" => evidence.availability = CapabilityAvailability::Unavailable,
                "unknown" => evidence.availability = CapabilityAvailability::Unknown,
                _ => unreachable!(),
            }
            let mut candidate = snapshot.clone();
            candidate.record(identity, evidence);
            assert_eq!(
                resolve_lane_from_registry("test", &candidate, &registry)
                    .unwrap()
                    .recipe_id,
                "fallback",
                "{dimension} account evidence cannot authorize this route"
            );
        }
        snapshot.record(
            account,
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );
        let decision = resolve_lane_from_registry("test", &snapshot, &registry).unwrap();
        assert_eq!(decision.recipe_id, "primary");
        assert!(decision.spec.config_dir.is_none(), "capability evidence must not choose the billed account");
        assert!(
            decision.warnings.is_empty(),
            "another account is still the primary recipe"
        );
    }

    /// Operator decision #8070: with Claude out, the standard lane crosses to
    /// Codex Astra 6.3/high, then Sol 6.2 when the account cannot run Astra.
    #[test]
    fn standard_lane_falls_back_to_astra_6_3_high_then_sol_6_2_when_claude_is_unavailable() {
        let registry = registry().unwrap();
        let identity = |id: &str| recipe_route_identity(&registry.recipes[id], "default");
        let now = CapabilitySnapshot::now_ms();
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            identity("claude_opus_5_6"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                .with_reason("every Claude account is at its weekly limit"),
        );
        for (id, cli, model, effort) in [
            ("codex_astra_6_3_high", SupervisorCli::Codex, "gpt-6.3-astra", Effort::High),
            ("codex_sol_6_2", SupervisorCli::Codex, "gpt-6.2-sol", Effort::XHigh),
            ("agy_default", SupervisorCli::Agy, "gemini-4-neon-xhigh", Effort::XHigh),
        ] {
            snapshot.record(identity(id), CapabilityEvidence::new(CapabilityAvailability::Available, now));
            let decision = resolve_lane("standard", &snapshot).expect("Standard fallback resolves");
            assert_eq!(decision.recipe_id, id);
            assert_eq!(decision.spec.cli, cli);
            assert_eq!(decision.spec.model.as_deref(), Some(model));
            assert_eq!(decision.spec.effort, Some(effort));
            assert_eq!(decision.warnings.len(), 1);
            validate_explicit(&decision.spec, &snapshot).unwrap();
            snapshot.record(
                identity(id),
                CapabilityEvidence::new(CapabilityAvailability::Unavailable, now)
                    .with_reason("the account catalogue does not list it"),
            );
        }
    }

    #[test]
    fn exhausted_lane_names_each_skipped_recipe_cas_cba9() {
        let mut registry = embedded_registry().unwrap().clone();
        for id in ["codex_astra_6_3_high", "codex_sol_6_2", "agy_default"] {
            registry.recipes.get_mut(id).unwrap().status = RecipeStatus::Suspended;
            registry.recipes.get_mut(id).unwrap().reason = Some("maintenance".into());
        }
        let logged_out = "Claude account is logged out";
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            recipe_route_identity(&registry.recipes["claude_opus_5_6"], "default"),
            CapabilityEvidence::new(
                CapabilityAvailability::Unavailable,
                CapabilitySnapshot::now_ms(),
            )
            .with_reason(logged_out),
        );
        let error = resolve_lane_from_registry("standard", &snapshot, &registry)
            .unwrap_err()
            .to_string();

        for detail in [
            "claude_opus_5_6",
            logged_out,
            "codex_astra_6_3_high",
            "codex_sol_6_2",
            "agy_default",
            "maintenance",
        ] {
            assert!(error.contains(detail), "missing {detail:?}: {error}");
        }
    }

    #[test]
    fn resolve_lane_refuses_unknown_fallback_availability() {
        let registry = parse_registry(
            r#"
schema_version = 1

[recipes.primary]
harness = "codex"
provider = "openai"
model = "primary"
effort = "high"
allowed_efforts = ["high"]
status = "active"

[recipes.fallback]
harness = "claude"
provider = "anthropic"
model = "claude-opus-5"
effort = "high"
allowed_efforts = ["high"]
status = "active"

[lanes.test]
candidates = ["primary", "fallback"]
"#,
        )
        .unwrap();
        let now = CapabilitySnapshot::now_ms();
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            recipe_route_identity(&registry.recipes["primary"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now),
        );

        let error = resolve_lane_from_registry("test", &snapshot, &registry)
            .expect_err("unknown fallback must fail closed")
            .to_string();
    }

    #[test]
    fn resolve_lane_respects_no_fallback_for_unavailable_primary() {
        let registry = parse_registry(
            r#"
schema_version = 1

[recipes.primary]
harness = "claude"
provider = "anthropic"
model = "claude-opus-5"
effort = "high"
allowed_efforts = ["high"]
status = "active"

[recipes.fallback]
harness = "codex"
provider = "openai"
model = "fallback"
effort = "high"
allowed_efforts = ["high"]
status = "active"

[lanes.test]
candidates = ["primary", "fallback"]
no_fallback = true
"#,
        )
        .unwrap();
        let now = CapabilitySnapshot::now_ms();
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            recipe_route_identity(&registry.recipes["primary"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Unavailable, now),
        );
        snapshot.record(
            recipe_route_identity(&registry.recipes["fallback"], "default"),
            CapabilityEvidence::new(CapabilityAvailability::Available, now),
        );

        let error = resolve_lane_from_registry("test", &snapshot, &registry)
            .expect_err("no-fallback lane must fail closed")
            .to_string();
    }

    #[test]
    fn lane_request_rejects_explicit_recipe_controls() {
        let error = validate_lane_request("heavy", false, true, false)
            .expect_err("lane and explicit model are ambiguous")
            .to_string();

    }

    #[test]
    fn lane_request_rejects_empty_lane() {
        let error = validate_lane_request("  ", false, false, false)
            .expect_err("empty lane is not a request")
            .to_string();

    }

    #[test]
    fn validate_explicit_preserves_static_rejections() {
        let mut spec = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: Some("gpt-5.6-luna".to_string()),
            effort: Some(Effort::High),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let snapshot = CapabilitySnapshot::default();
        assert!(validate_explicit(&spec, &snapshot).is_ok());
        spec.effort = Some(Effort::Minimal);
        assert!(matches!(
            validate_explicit(&spec, &snapshot),
            Err(RoutingError::Policy(_))
        ));
    }

    #[test]
    fn validate_explicit_reports_registry_alternatives_without_mutating_spec() {
        let terra = WorkerSpec {
            name: Some("terra".to_string()),
            cli: SupervisorCli::Codex,
            model: Some("gpt-5.6-terra".to_string()),
            effort: Some(Effort::XHigh),
            config_dir: Some("/accounts/codex".to_string()),
            requester_config_dir: Some("/accounts/requester".to_string()),
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let before = terra.clone();
        let error = validate_explicit(&terra, &CapabilitySnapshot::default())
            .expect_err("suspended Terra must fail closed")
            .to_string();

        assert_eq!(
            terra, before,
            "validation must not rewrite an explicit spec"
        );
    }

    #[test]
    fn max_effort_is_explicit_or_a_heavy_fallback_default() {
        let spec = |cli: SupervisorCli, model: &str| WorkerSpec {
            name: None,
            cli,
            model: Some(model.to_string()),
            effort: Some(Effort::Max),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        for (cli, model) in [
            (SupervisorCli::Codex, "gpt-6-astra"),
            (SupervisorCli::Codex, "gpt-6.2-sol"),
            (SupervisorCli::Codex, "gpt-6.1-sol"),
            (SupervisorCli::Codex, "gpt-6-sol"),
            (SupervisorCli::Codex, "gpt-6-luna"),
            (SupervisorCli::Codex, "gpt-5.6-sol"),
            (SupervisorCli::Codex, "gpt-5.6-luna"),
            (SupervisorCli::Claude, "claude-fable-5-2"),
            (SupervisorCli::Claude, "claude-fable-5-1"),
            (SupervisorCli::Codex, "gpt-6.3-astra"),
            (SupervisorCli::Claude, "claude-opus-5"),
            (SupervisorCli::Claude, "claude-opus-5-5"),
        ] {
            validate_explicit(&spec(cli, model), &CapabilitySnapshot::default())
                .unwrap_or_else(|error| panic!("{model} must accept effort=max: {error}"));
        }
        for model in ["haiku", "haiku-4.5", "claude-haiku-4-5-20251001"] {
            let haiku = validate_explicit(
                &spec(SupervisorCli::Claude, model),
                &CapabilitySnapshot::default(),
            )
            .expect_err("Haiku must be rejected at every effort")
            .to_string();
        }
        // Max is a heavy-lane fallback only (operator decision #8070): no
        // lane's primary defaults to it, and no lane but heavy reaches it.
        let registry = registry().unwrap();
        for name in registry.lanes.keys() {
            let mut recipes = Vec::new();
            flattened_candidates(registry, name, &mut recipes);
            assert_ne!(registry.recipes[&recipes[0]].default_effort, Effort::Max, "{name}");
            assert!(
                name == "heavy" || recipes.iter().all(|id| registry.recipes[id].default_effort != Effort::Max),
                "{name} reaches a max recipe"
            );
        }
    }

    #[test]
    fn generated_route_table_and_recipes_follow_embedded_registry() {
        let registry = registry().expect("embedded registry validates");
        let table = render_route_table().expect("route table renders");
        let recipes = render_spawn_recipes("mcp__cas__").expect("spawn recipes render");

        for lane_name in registry.lanes.keys() {
            let decision = resolve_lane(lane_name, &CapabilitySnapshot::default())
                .expect("decided lane has an active recipe");
            let recipe = &registry.recipes[&decision.recipe_id];
            assert!(table.contains(lane_name));
            assert!(table.contains(&format!("`{}`", recipe.model)));
            assert!(table.contains(&format!("`{}`", recipe.default_effort)));
            assert!(recipes.contains(lane_name) && recipes.contains(&decision.recipe_id));
            assert!(recipes.contains(recipe.harness.backend().name()) && recipes.contains(&recipe.model) && recipes.contains(&recipe.default_effort.to_string()));
        }

        assert!(!recipes.contains("gpt-5.6-terra"));

        assert!(table.contains("qwencloud_qwen"));
        assert!(table.contains("opencode-1.18.23-hosted-token-plan-2026-08-27"));
        assert!(!recipes.contains("qwencloud_qwen"));
    }
}
