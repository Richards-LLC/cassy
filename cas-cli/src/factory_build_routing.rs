//! Build admission overflow uses the existing peer directory and mailbox.
use crate::cloud::peers::{PeerDiscovery, discover_peers};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const CAPACITY_META: &str = "build_capacity_v1";
const ROUTE_MARKER: &str = "BUILD_ROUTE: ";
const FRESH_SECS: i64 = 90;
pub(crate) const ROUTE_LIFETIME_SECS: i64 = 15 * 60;
const EXPIRED_MARKER: &str = "BUILD_ROUTE_EXPIRED: ";
const UNSTAFFED_CAUSE: &str = "unstaffed_delivery";
const SPAWN_BRIEF_MARKER: &str = "📌 SPAWN BRIEF ";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BuildCapacity {
    pub observed_at: DateTime<Utc>,
    pub free_slots: usize,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub live_workers: Option<usize>,
    #[serde(default)]
    pub max_workers: Option<usize>,
    pub load_1m: Option<f64>,
    pub cpu_count: usize,
    pub cpu_psi_avg10: Option<f64>,
    pub memory_psi_avg10: Option<f64>,
    /// This store's newest Cloud pull: a routed task must be older.
    #[serde(default)]
    pub pulled_at: Option<DateTime<Utc>>,
}

/// Presence samples the existing guard; pressured hosts advertise no capacity.
pub(crate) fn publish_capacity(root: &Path, agent: &mut cas_types::Agent) {
    if agent.role != cas_types::AgentRole::Supervisor {
        agent.metadata.remove(CAPACITY_META);
        return;
    }
    let config = crate::config::Config::load(root).unwrap_or_default();
    let guard = crate::factory_build_guard::inspect_capacity(root, &config.factory());
    let mut sample = guard.build_capacity(Utc::now());
    sample.max_workers = Some(config.machine_max_workers());
    sample.pulled_at = crate::cloud::SyncQueue::open_read_only(root).ok().and_then(|queue| {
        let team = crate::cloud::CloudConfig::load_from_cas_dir(root).ok().and_then(|cloud| cloud.active_team_id());
        let project = crate::cloud::resolve_canonical_id_for_sync(root).ok();
        queue.newest_pull_at(team.as_deref(), project.as_deref())
    });
    match live_workers(root) {
        Ok(workers) => {
            sample.live_workers = Some(workers.total());
            sample.free_slots = sample.free_slots.min(workers.remaining(&config));
        }
        Err(_) => sample.free_slots = 0,
    }
    if let Ok(value) = serde_json::to_string(&sample) {
        agent.metadata.insert(CAPACITY_META.into(), value);
    }
}

/// Machine-wide live workers, keyed by project so every surface that states
/// the limit can also say whose workers fill it. Workers whose only task awaits
/// a merge verdict are idle by design: they are counted apart and fill no slot.
#[derive(Debug, Default)]
pub(crate) struct LiveWorkers {
    by_project: std::collections::BTreeMap<String, usize>,
    project_workers: usize,
    parked: usize,
}

impl LiveWorkers {
    pub(crate) fn total(&self) -> usize {
        self.by_project.values().sum()
    }

    pub(crate) fn remaining(&self, config: &crate::config::Config) -> usize {
        config.machine_max_workers().saturating_sub(self.total()).min(
            config.project_max_workers().map_or(usize::MAX, |limit| limit.saturating_sub(self.project_workers)),
        )
    }

    pub(crate) fn refusal(&self, config: &crate::config::Config, requested: usize) -> Option<String> {
        if requested <= self.remaining(config) { return None; }
        let (scope, source) = if self.total().saturating_add(requested) > config.machine_max_workers() {
            ("machine", if config.user_max_workers.is_some() { "user" } else { "default" })
        } else { ("project", "project") };
        Some(format!(
            "Worker capacity: {}; {requested} requested; {scope} limit reached (factory.max_workers source: {source})",
            self.render(config),
        ))
    }

    /// Show the machine census and any explicit project cap separately.
    pub(crate) fn render(&self, config: &crate::config::Config) -> String {
        let projects = self.by_project.iter()
            .map(|(project, count)| format!("{project} {count}"))
            .collect::<Vec<_>>();
        let breakdown = if projects.is_empty() { String::new() } else { format!(": {}", projects.join(", ")) };
        let project = config.project_max_workers().map(|limit| format!("; project {}/{limit}", self.project_workers))
            .unwrap_or_default();
        let parked = if self.parked == 0 { String::new() } else { format!("; {} parked awaiting merge", self.parked) };
        format!("{}/{} live on this machine{breakdown}{project}{parked}", self.total(), config.machine_max_workers())
    }
}

/// Idle until a verdict: a delivery awaits merge and no other task is assigned.
/// A bounced task is `InProgress` again, so the worker counts from that moment.
fn is_parked(tasks: &dyn cas_store::TaskStore, agent: &cas_types::Agent) -> bool {
    use cas_types::TaskStatus::{AwaitingMerge, Blocked, InProgress, Open};
    let owners = [agent.name.as_str(), agent.id.as_str()];
    let assigned = |statuses: &[cas_types::TaskStatus]| tasks.ids_by_assignees_and_statuses(&owners, statuses);
    assigned(&[Open, InProgress, Blocked]).is_ok_and(|ids| ids.is_empty())
        && assigned(&[AwaitingMerge]).is_ok_and(|ids| !ids.is_empty())
}

/// A store's project is the directory holding its `.cas`.
fn project_label(root: &Path) -> String {
    let project = if root.file_name().is_some_and(|name| name == ".cas") { root.parent() } else { Some(root) };
    project.and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string())
}

/// Use the roster's native heartbeat/process rule across local project stores.
/// Registry aliases and same-name re-registrations consume only one slot.
#[cfg(test)]
fn live_worker_count(root: &Path) -> Result<usize, String> {
    live_workers(root).map(|workers| workers.total())
}

pub(crate) fn live_workers(root: &Path) -> Result<LiveWorkers, String> {
    use std::collections::{HashMap, HashSet};
    let sessions = crate::ui::factory::SessionManager::new()
        .list_sessions_read_only().map_err(|error| error.to_string())?;
    let project_root = root.canonicalize().map_err(|error| error.to_string())?;
    let mut roots = HashSet::from([project_root.clone()]);
    let mut session_projects = HashMap::new();
    for session in &sessions {
        if let Some(project) = session.metadata.project_dir.as_deref()
            && let Ok(root) = crate::store::find_cas_root_ignoring_env(Path::new(project))
        {
            let root = root.canonicalize().map_err(|error| error.to_string())?;
            session_projects.insert(session.name.clone(), (project_label(&root), root == project_root));
            roots.insert(root);
        }
    }
    let machine = cas_types::Agent::get_or_generate_machine_id();
    let mut workers = HashMap::new();
    for root in roots {
        let agents = crate::store::open_agent_store(&root).map_err(|error| error.to_string())?;
        let tasks = crate::store::open_task_store_local(&root).ok();
        for agent in agents.list(None).map_err(|error| error.to_string())? {
            if agent.machine_id.as_deref().is_none_or(|id| id == machine)
                && crate::mcp::tools::service::agent_liveness::is_live_factory_worker(&agent)
            {
                let parked = tasks.as_deref().is_some_and(|tasks| is_parked(tasks, &agent));
                workers.insert(
                    (agent.factory_session.unwrap_or_else(|| root.display().to_string()), agent.name),
                    (project_label(&root), root == project_root, parked),
                );
            }
        }
    }
    // A real pane process covers the registration gap; dead metadata names do not.
    for session in sessions {
        let (label, local) = session_projects.get(&session.name).cloned()
            .unwrap_or_else(|| (session.name.clone(), false));
        for worker in session.metadata.workers {
            if worker.pid.is_some_and(crate::mcp::daemon::pid_alive) {
                workers.entry((session.name.clone(), worker.name)).or_insert_with(|| (label.clone(), local, false));
            }
        }
    }
    let mut live = LiveWorkers::default();
    for (project, local, parked) in workers.into_values() {
        if parked {
            live.parked += 1;
            continue;
        }
        *live.by_project.entry(project).or_default() += 1;
        live.project_workers += usize::from(local);
    }
    Ok(live)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Recipe {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
}

impl Recipe {
    pub(crate) fn from_request(req: &cas_mcp::FactoryRequest) -> Self {
        Self { cli: req.cli.clone(), model: req.model.clone(), effort: req.effort.clone(), lane: req.lane.clone() }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The queued `WorkerSpec` for staffing this recipe locally; `None` for an
    /// empty recipe, which the session default already serves.
    fn worker_spec(&self, root: &Path) -> Result<Option<String>, String> {
        use crate::mcp::tools::service::factory_ops;
        if self.is_empty() { return Ok(None); }
        let spec = match self.lane.as_deref() {
            Some(lane) => {
                let snapshot = crate::factory_preflight::collect_live_capability_snapshot();
                let mut specs = factory_ops::build_lane_spawn_specs(1, lane, None, None, &snapshot)?.0;
                serde_json::to_string(&specs.remove(0)).map_err(|error| error.to_string())?
            }
            None => factory_ops::build_spawn_spec_json_with_project_config(
                self.cli.as_deref(), self.model.as_deref(), self.effort.as_deref(), Some(root.join("config.toml")),
            )?,
        };
        Ok(Some(spec))
    }

    fn render(&self) -> String {
        [("cli", &self.cli), ("model", &self.model), ("effort", &self.effort), ("lane", &self.lane)]
            .into_iter()
            .filter_map(|(name, value)| value.as_ref().map(|value| format!("{name}={value}")))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RoutePlan {
    key: String,
    source_machine_id: String,
    sender_agent_id: String,
    recipient_agent_id: String,
    recipient: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient_platform: Option<String>,
    free_slots: usize,
    load_per_cpu: Option<f64>,
    #[serde(default)]
    created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    observed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    live_workers: Option<usize>,
    #[serde(default)]
    max_workers: Option<usize>,
    #[serde(default, skip_serializing_if = "Recipe::is_empty")]
    recipe: Recipe,
}

impl RoutePlan {
    fn receipt(&self) -> String {
        let load = self
            .load_per_cpu
            .map(|load| format!("{load:.2}"))
            .unwrap_or_else(|| "unknown".into());
        let observation = self.observed_at.map(|at| format!(
            "; observed {} ({}s ago), workers {}/{}",
            at.to_rfc3339(), (Utc::now() - at).num_seconds().max(0),
            self.live_workers.map(|n| n.to_string()).unwrap_or_else(|| "unknown".into()),
            self.max_workers.map(|n| n.to_string()).unwrap_or_else(|| "unknown".into()),
        )).unwrap_or_else(|| "; original observation unavailable".into());
        format!(
            "routed to {}: {} free slots, load/CPU {load}{observation}",
            self.recipient, self.free_slots
        )
    }

    /// The existing outbox makes retries/crash recovery the same logical ask.
    fn send(
        &self,
        root: &Path,
        task: &cas_types::Task,
    ) -> Result<String, crate::cloud::peer_mailbox::PeerSendError> {
        let project_id = crate::cloud::resolve_canonical_id(root)
            .ok_or_else(|| send_error("build routing needs a canonical repository identity"))?;
        let body = format!(
            "{}\n{}",
            crate::cloud::peer_mailbox::build_routes::ask_tag(&self.key, &task.id),
            route_brief(task, &self.recipe),
        );
        let body = crate::cloud::peer_mailbox::attach_message_intent(&body, Some("ask"), false).map_err(send_error)?;
        let message = crate::cloud::peer_mailbox::PeerSend {
            project_id,
            sender_agent_id: self.sender_agent_id.clone(),
            recipient_agent_id: self.recipient_agent_id.clone(),
            body,
            summary: Some(format!("Staff build task {}", task.id)),
            in_reply_to: None,
            dedupe_key: self.key.clone(),
            scope: crate::cloud::peer_mailbox::PeerScope::Project,
            recipient_project_id: None,
        };
        let receipt = crate::cloud::peer_mailbox::send_build_route(root, message, &self.recipient)?;
        if receipt.status == "duplicate"
            && let Some(owned) = crate::cloud::peer_mailbox::build_route_ownership(root, &self.key).map_err(send_error)?
            && owned.delivery == receipt.id
        {
            return Ok(reused_receipt(&self.receipt(), &owned.delivery, owned.created_at));
        }
        Ok(self.receipt())
    }
}

/// Character budgets for the routed ask. The peer shares the project and
/// reads the full task by id; the whole task can exceed Cloud's body cap.
const BRIEF_CHARS: usize = 12_000;
const DESCRIPTION_CHARS: usize = 12_000;
const CRITERIA_CHARS: usize = 6_000;

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}… (clipped; read the full task)", &text[..end]),
        None => text.to_string(),
    }
}

/// A bounded staffing ask: identity, target, the supervisor's spawn brief,
/// and clipped description and acceptance criteria.
fn route_brief(task: &cas_types::Task, recipe: &Recipe) -> String {
    let spawn_brief = task.notes.rfind(SPAWN_BRIEF_MARKER).map(|start| {
        let rest = &task.notes[start + SPAWN_BRIEF_MARKER.len()..];
        rest.split(&format!("\n{ROUTE_MARKER}")).next().unwrap_or(rest)
    });
    let target = task
        .deliverables
        .work_target
        .as_ref()
        .map(|target| target.target_branch.as_str())
        .unwrap_or("unset");
    let mut brief = format!(
        "Build capacity overflow: please staff task {id} locally, or wait for local admission. \
         Retain its BUILD_ROUTE note; never auto-route it again. Read the full task with \
         `task action=show id={id}`.\n\nTask: {id} — {title}\nType: {kind} {priority}; target: {target}\n",
        id = task.id,
        title = task.title,
        kind = task.task_type,
        priority = task.priority,
    );
    if let Some(platform) = required_platform(task) {
        brief.push_str(&format!(
            "\nPlatform: its title prefix pins it to platform={platform}. Keep it local on this machine; never route it \
             to another platform.\n",
        ));
    }
    if !recipe.is_empty() {
        brief.push_str(&format!(
            "\nWorker recipe: {}\nSpawn exactly this recipe. Never substitute another; if it cannot be \
             spawned here, refuse back to the requester with the reason.\n",
            recipe.render(),
        ));
    }
    for (label, text, max) in [
        ("Supervisor brief", spawn_brief.unwrap_or(""), BRIEF_CHARS),
        ("Description", task.description.as_str(), DESCRIPTION_CHARS),
        ("Acceptance criteria", task.acceptance_criteria.as_str(), CRITERIA_CHARS),
    ] {
        if !text.trim().is_empty() {
            brief.push_str(&format!("\n{label}:\n{}\n", clip(text, max)));
        }
    }
    brief
}

fn machine_id(sender: &cas_types::Agent) -> String {
    sender
        .machine_id
        .clone()
        .unwrap_or_else(cas_types::Agent::get_or_generate_machine_id)
}

fn has_route(task: &cas_types::Task) -> bool {
    task.notes.lines().rev().find(|line| {
        line.starts_with(ROUTE_MARKER)
            || line.starts_with(EXPIRED_MARKER)
            || line.starts_with("build-route:")
    }).is_some_and(|line| {
        !(line.starts_with(EXPIRED_MARKER)
            && line.rsplit_once(" cause=").is_some_and(|(_, cause)| cause == UNSTAFFED_CAUSE))
    })
}

/// The machine a live build route came from (cas-e571).
pub(crate) fn routed_from(task: &cas_types::Task) -> Option<String> {
    task.notes.lines().rev().find_map(|line| {
        serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
    }).map(|plan| plan.source_machine_id)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RecipeMismatch {
    pub task_id: String,
    pub field: &'static str,
    pub slot: Option<usize>,
    pub routed: String,
    pub requested: String,
    recipe: Recipe,
}

impl RecipeMismatch {
    pub(crate) const CODE: &'static str = "routed_recipe_mismatch";
}

impl std::fmt::Display for RecipeMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Routed recipe mismatch for {}: the requester asked for {}={}, this spawn has {}={}. \
             Nothing was queued. Spawn with the routed recipe ({}) or refuse back to the requester; \
             never substitute.",
            self.task_id, self.field, self.routed, self.field, self.requested, self.recipe.render(),
        )
    }
}

pub(crate) fn apply_route_recipe(
    task: &cas_types::Task,
    request: &mut Recipe,
    workers: Option<&str>,
) -> Result<(), RecipeMismatch> {
    let local = cas_types::Agent::get_or_generate_machine_id();
    let Some(plan) = task.notes.lines().rev().find_map(|line| {
        serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
    }).filter(|plan| plan.source_machine_id != local) else { return Ok(()) };
    let routed = plan.recipe;
    let mismatch = |field, slot, wanted: &str, asked: &str| RecipeMismatch {
        task_id: task.id.clone(), field, slot, routed: wanted.to_string(), requested: asked.to_string(),
        recipe: routed.clone(),
    };
    let slots: Vec<serde_json::Value> = workers.and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default();
    for (slot, entry) in slots.iter().enumerate() {
        for (field, wanted) in [("cli", &routed.cli), ("model", &routed.model), ("effort", &routed.effort)] {
            if let (Some(wanted), Some(asked)) = (wanted, entry.get(field).and_then(|value| value.as_str()))
                && wanted != asked
            {
                return Err(mismatch(field, Some(slot), wanted, asked));
            }
        }
    }
    for (field, wanted, asked) in [
        ("cli", &routed.cli, &mut request.cli),
        ("model", &routed.model, &mut request.model),
        ("effort", &routed.effort, &mut request.effort),
        ("lane", &routed.lane, &mut request.lane),
    ] {
        match (wanted, asked.as_ref()) {
            (Some(wanted), Some(asked)) if wanted != asked => return Err(mismatch(field, None, wanted, asked)),
            (Some(wanted), None) => *asked = Some(wanted.clone()),
            _ => {}
        }
    }
    Ok(())
}

fn send_error(error: impl ToString) -> crate::cloud::peer_mailbox::PeerSendError {
    crate::cloud::peer_mailbox::PeerSendError::Failed {
        cause: error.to_string(),
        retry: String::new(),
    }
}

/// The "macOS:" / "Linux:" title prefix is the only way a task names its
/// required platform; `risk=platform` carries no platform value.
fn title_platform(title: &str) -> Option<&'static str> {
    let (prefix, _) = title.split_once(':')?;
    match prefix.trim().to_ascii_lowercase().as_str() {
        "macos" | "macos-only" => Some("macos"),
        "linux" | "linux-only" => Some("linux"),
        _ => None,
    }
}

fn required_platform(task: &cas_types::Task) -> Option<&'static str> {
    title_platform(&task.title)
}

/// Create/update warning: `risk=platform` without a recognised title prefix
/// does not pin the task, so a spawn may still route it to another platform.
pub(crate) fn platform_prefix_warning(title: &str, risks: &[cas_types::TaskRisk]) -> Option<String> {
    (risks.contains(&cas_types::TaskRisk::Platform) && title_platform(title).is_none()).then(|| {
        "⚠️ risk=platform does not choose a host: only a \"macOS:\" or \"Linux:\" title prefix pins a task \
         to that platform. This title has none, so spawn_workers may route the task to a peer on another \
         platform. Retitle it (for example \"macOS: ...\") to keep it on that platform."
            .to_string()
    })
}

fn platform_matches(required: Option<&str>, advertised: Option<&str>) -> bool {
    required.is_none_or(|required| advertised == Some(required))
}

fn platform_refusal(task: &cas_types::Task, required: &str) -> String {
    let platform = if required == "macos" { "macOS" } else { "Linux" };
    format!("Task {} requires {platform} and no eligible host is available for this spawn. Retry from a {platform} supervisor with free capacity.", task.id)
}

pub(crate) fn ensure_local_platform(task: &cas_types::Task) -> Result<(), String> {
    if let Some(required) = required_platform(task)
        && !platform_matches(Some(required), Some(std::env::consts::OS))
    {
        return Err(platform_refusal(task, required));
    }
    Ok(())
}

fn fresh_capacity(peer: &crate::cloud::peers::Peer, now: DateTime<Utc>) -> Option<BuildCapacity> {
    let fresh = |at: DateTime<Utc>| at <= now && now - at <= chrono::Duration::seconds(FRESH_SECS);
    if peer.own != Some(true)
        || !peer.live
        || !fresh(peer.last_heartbeat)
        || peer
            .session
            .as_deref()
            .is_none_or(|session| session.trim().is_empty())
    {
        return None;
    }
    let mut capacity: BuildCapacity = serde_json::from_value(peer.build_capacity.clone()?).ok()?;
    let remaining = capacity.max_workers?.saturating_sub(capacity.live_workers?);
    capacity.free_slots = capacity.free_slots.min(remaining);
    (fresh(capacity.observed_at) && capacity.cpu_count > 0).then_some(capacity)
}

fn presence_stale(peer: &crate::cloud::peers::Peer, now: DateTime<Utc>) -> bool {
    !peer.live
        || now.signed_duration_since(peer.last_heartbeat).num_seconds() > FRESH_SECS
        || peer.build_capacity.clone().and_then(|value| serde_json::from_value::<BuildCapacity>(value).ok())
            .is_some_and(|capacity| now.signed_duration_since(capacity.observed_at).num_seconds() > FRESH_SECS)
}

/// Refusal naming a receiver that is no longer live. The age is the oldest
/// presence observation known for it: the directory row's heartbeat and
/// capacity sample, else the route's own sample.
fn stale_receiver_refusal(
    recipient: &str,
    route_observed: Option<DateTime<Utc>>,
    peer: Option<&crate::cloud::peers::Peer>,
    now: DateTime<Utc>,
    outcome: &str,
) -> String {
    let observed = match peer {
        Some(peer) => [
            Some(peer.last_heartbeat),
            peer.build_capacity.clone()
                .and_then(|value| serde_json::from_value::<BuildCapacity>(value).ok())
                .map(|capacity| capacity.observed_at),
        ],
        None => [route_observed, None],
    };
    let age = observed.into_iter().flatten()
        .map(|at| (now - at).num_seconds().max(0)).max()
        .map_or_else(|| "an unknown time".into(), |secs| format!("{secs}s"));
    format!(
        "Build route to {recipient} refused: no live receiver; its last observed presence is {age} old \
         (live means a heartbeat and capacity sample within {FRESH_SECS}s). {outcome}",
    )
}

fn live_capacity(peer: &crate::cloud::peers::Peer, now: DateTime<Utc>) -> Option<BuildCapacity> {
    fresh_capacity(peer, now).filter(|capacity| capacity.free_slots > 0)
}

fn expire(
    root: &Path,
    task: &mut cas_types::Task,
    plan: &RoutePlan,
    cause: &str,
) -> Result<bool, String> {
    if !crate::cloud::peer_mailbox::cancel_build_route(root, &plan.sender_agent_id, &plan.key, None)? {
        return Ok(false);
    }
    mark_expired(task, &plan.key, &plan.recipient, cause);
    Ok(true)
}

fn mark_expired(task: &mut cas_types::Task, key: &str, recipient: &str, cause: &str) {
    task.notes = task.notes.lines().filter(|line| !line.starts_with(ROUTE_MARKER))
        .collect::<Vec<_>>().join("\n");
    task.notes.push_str(&format!(
        "\n{EXPIRED_MARKER}{key} peer={recipient} expired_at={} cause={cause}", Utc::now().to_rfc3339(),
    ));
}

fn reused_receipt(route: &str, delivery: &str, created_at: i64) -> String {
    let age = Utc::now().timestamp().saturating_sub(created_at).max(0);
    format!("{route}; existing delivery {delivery} ({age}s old)")
}

/// Revalidate unsent asks at mailbox duty, independently of another spawn.
pub(crate) fn reconcile_retry(root: &Path, sender: &str, key: &str, send_failed: bool) -> Result<bool, String> {
    let task_id = key.rsplit(':').next().ok_or("build route has no task id")?;
    let tasks = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let expected = match tasks.get(task_id) {
        Ok(task) => task,
        Err(crate::store::StoreError::TaskNotFound(_) | crate::store::StoreError::NotFound(_)) => {
            crate::cloud::peer_mailbox::cancel_build_route(root, sender, key, None)?;
            return Ok(true);
        }
        Err(error) => return Err(error.to_string()),
    };
    let plan = expected.notes.lines().find_map(|line| {
        serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
            .filter(|plan| plan.key == key && plan.sender_agent_id == sender)
    });
    let Some(plan) = plan else {
        crate::cloud::peer_mailbox::cancel_build_route(root, sender, key, None)?;
        return Ok(true);
    };
    let enabled = crate::config::Config::load(root).map_err(|error| error.to_string())?.factory().auto_route_builds;
    let conn = rusqlite::Connection::open(root.join("cas.db")).map_err(|error| error.to_string())?;
    cas_store::shared_db::install_busy_handler(&conn).map_err(|error| error.to_string())?;
    // Batch spawns reserve a task before a worker has an assignee. Bound
    // backlogs retain that reservation after the spawn request is processed.
    let queued: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM spawn_queue s LEFT JOIN spawn_task_queues q ON q.request_id=s.id
         WHERE s.action='spawn' AND (s.processed_at IS NULL OR s.spawn_state IN ('queued','provisioning','launched'))
         AND (s.task_id=?1 OR EXISTS(SELECT 1 FROM json_each(q.task_ids) WHERE value=?1)))
         OR EXISTS(SELECT 1 FROM worker_task_queues w WHERE json_extract(w.state,'$.current_task')=?1
         OR EXISTS(SELECT 1 FROM json_each(w.state,'$.pending') WHERE value=?1))",
        [task_id], |row| row.get(0),
    ).map_err(|error| error.to_string())?;
    let cause = if send_failed { "send_failed" }
        else if !enabled { "routing_disabled" }
        else if !platform_matches(required_platform(&expected), plan.recipient_platform.as_deref()) { "platform_mismatch" }
        else if expected.assignee.is_some() || expected.status != cas_types::TaskStatus::Open || queued { "staffed_locally" }
        else { return Ok(false) };
    let mut task = expected.clone();
    if !expire(root, &mut task, &plan, cause)? { return Ok(false); }
    tasks.update_if_current(&task, &expected).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Retire an accepted ask whose task is still Open, unassigned and unleased.
/// False: it is staffed, or another retirement won the race.
fn retire_unstaffed(
    root: &Path,
    tasks: &dyn crate::store::TaskStore,
    task: &mut cas_types::Task,
    key: &str,
    owned: &crate::cloud::peer_mailbox::BuildRouteOwnership,
) -> Result<bool, String> {
    if task.status != cas_types::TaskStatus::Open || task.assignee.is_some() { return Ok(false); }
    let agents = crate::store::open_agent_store(root).map_err(|error| error.to_string())?;
    if agents.get_lease(&task.id).map_err(|error| error.to_string())?.is_some_and(|lease| lease.is_valid())
        || !crate::cloud::peer_mailbox::cancel_build_route(root, &owned.sender_agent_id, key, Some(owned.row_id))?
    {
        return Ok(false);
    }
    let before = task.clone();
    mark_expired(task, key, &owned.recipient, UNSTAFFED_CAUSE);
    task.updated_at = tasks.update_if_current(task, &before).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Worker slots a new spawn may take now: the same machine/project limit and
/// host-pressure guard `spawn_workers` admits against. Unknown is full.
pub(crate) fn free_worker_slots(root: &Path) -> usize {
    let config = crate::config::Config::load(root).unwrap_or_default();
    if !crate::factory_build_guard::inspect_capacity(root, &config.factory()).violations().is_empty() {
        return 0;
    }
    live_workers(root).map(|workers| workers.remaining(&config)).unwrap_or(0)
}

/// Settle an accepted ask nobody staffed, at its lifetime or on the
/// receiver's refusal (`refused_by` = refusing agent and the ask it answers).
/// Retire it, then re-route or queue a local worker; with no slot the task
/// waits for local admission. False: retry later (project hold).
pub(crate) fn reclaim(
    root: &Path,
    session: &str,
    key: &str,
    refused_by: Option<(&str, Option<&str>)>,
) -> Result<bool, String> {
    if cas_store::project_hold::is_held(root) { return Ok(false); }
    let task_id = key.rsplit(':').next().unwrap_or_default();
    let Some(owned) = crate::cloud::peer_mailbox::build_route_ownership(root, key)? else { return Ok(true) };
    if refused_by.is_some_and(|(agent, ask)| owned.recipient_agent_id != agent || ask != Some(owned.delivery.as_str())) {
        return Ok(true);
    }
    let tasks = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let mut task = match tasks.get(task_id) {
        Ok(task) => task,
        Err(crate::store::StoreError::TaskNotFound(_) | crate::store::StoreError::NotFound(_)) => return Ok(true),
        Err(error) => return Err(error.to_string()),
    };
    // Retirement drops the ROUTE line; keep its recipe for the next route.
    let recipe = task.notes.lines().find_map(|line| {
        serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok().filter(|plan| plan.key == key)
    }).map(|plan| plan.recipe).unwrap_or_default();
    if !retire_unstaffed(root, tasks.as_ref(), &mut task, key, &owned)? { return Ok(true); }
    let agents = crate::store::open_agent_store(root).map_err(|error| error.to_string())?;
    let sender = agents.list(None).map_err(|error| error.to_string())?.into_iter()
        .find(|agent| agent.role == cas_types::AgentRole::Supervisor
            && agent.factory_session.as_deref() == Some(session)
            && matches!(agent.status, cas_types::AgentStatus::Active | cas_types::AgentStatus::Idle))
        .or_else(|| agents.get(&owned.sender_agent_id).ok());
    let config = crate::config::Config::load(root).map_err(|error| error.to_string())?.factory();
    let guard = crate::factory_build_guard::inspect_capacity(root, &config);
    match sender.map(|sender| route(root, &sender, task_id, None, &recipe, &config, &guard)) {
        Some(Ok(Some(_))) => return Ok(true),
        Some(Err(error)) => tracing::warn!(task = task_id, %error, "build re-route refused"),
        _ => {}
    }
    // A retained route (send queued for retry) still owns the task.
    let task = tasks.get(task_id).map_err(|error| error.to_string())?;
    if task.status == cas_types::TaskStatus::Open && task.assignee.is_none()
        && !task.notes.lines().any(|line| line.starts_with(ROUTE_MARKER))
    {
        // Staff the routed recipe or nothing; never the session default.
        match ensure_local_platform(&task).and_then(|()| recipe.worker_spec(root)) {
            Ok(spec) => {
                crate::store::open_spawn_queue_store(root).map_err(|error| error.to_string())?
                    .enqueue_ready_workers(&[task.id], free_worker_slots(root), Some(session), spec.as_deref())
                    .map_err(|error| error.to_string())?;
            }
            Err(error) => tracing::warn!(task = task_id, %error, "not staffing routed task locally"),
        }
    }
    Ok(true)
}

fn prepare(
    root: &Path,
    sender: &cas_types::Agent,
    task: &mut cas_types::Task,
    brief: Option<&str>,
    recipe: &Recipe,
    config: &crate::config::FactoryConfig,
    guard: &crate::factory_build_guard::BuildGuardSnapshot,
) -> Result<Option<RoutePlan>, String> {
    if sender.role != cas_types::AgentRole::Supervisor
        || task.status != cas_types::TaskStatus::Open
        || task.assignee.is_some()
        || matches!(
            task.task_type,
            cas_types::TaskType::Epic | cas_types::TaskType::Gate
        )
    {
        return Ok(None);
    }
    let agents = crate::store::open_agent_store(root).map_err(|error| error.to_string())?;
    if agents
        .get_lease(&task.id)
        .map_err(|error| error.to_string())?
        .is_some_and(|lease| lease.is_valid())
    {
        return Ok(None);
    }
    let limits = crate::config::Config::load(root).map_err(|error| error.to_string())?;
    let required = required_platform(task);
    let local_ready = platform_matches(required, Some(std::env::consts::OS))
        && guard.violations().is_empty()
        && live_workers(root)?.remaining(&limits) > 0;
    // Only unsent routes reach this point. Recheck local capacity before discovery.
    if has_route(task) {
        let plan = task.notes.lines().find_map(|line| {
            serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
        });
        let Some(mut plan) = plan.filter(|plan| plan.source_machine_id == machine_id(sender)) else {
            return Ok(None);
        };
        if local_ready {
            return if expire(root, task, &plan, "local capacity recovered")? {
                Ok(None)
            } else { Ok(Some(plan)) };
        }
        let now = Utc::now();
        let in_window = plan.created_at.is_some_and(|created| {
            created <= now && now - created < chrono::Duration::seconds(ROUTE_LIFETIME_SECS)
        });
        let capacity = (config.auto_route_builds && in_window)
            .then(|| discover_peers(root, Some(&sender.id)).ok()).flatten()
                .and_then(|discovery| {
                    let PeerDiscovery::Found { peers, .. } = discovery else {
                        return None;
                    };
                    peers.iter().find_map(|peer| {
                        (peer.agent_id == plan.recipient_agent_id)
                            .then(|| live_capacity(peer, now)).flatten()
                            .filter(|capacity| platform_matches(required, capacity.platform.as_deref()))
                    })
                });
        if let Some(capacity) = capacity {
            plan.recipient_platform = capacity.platform;
            plan.free_slots = capacity.free_slots;
            plan.observed_at = Some(capacity.observed_at);
            plan.live_workers = capacity.live_workers;
            plan.max_workers = capacity.max_workers;
            plan.load_per_cpu = capacity.load_1m
                .filter(|load| load.is_finite() && *load >= 0.0)
                .map(|load| load / capacity.cpu_count as f64);
            let json = serde_json::to_string(&plan).map_err(|error| error.to_string())?;
            task.notes = task.notes.lines().map(|line| {
                if line.starts_with(ROUTE_MARKER) { format!("{ROUTE_MARKER}{json}") }
                else { line.to_string() }
            }).collect::<Vec<_>>().join("\n");
            return Ok(Some(plan));
        }
        let cancelled = expire(
            root,
            task,
            &plan,
            if !config.auto_route_builds {
                "automatic routing disabled"
            } else if !in_window {
                "route reached its 15-minute lifetime"
            } else if required.is_some() {
                "matching peer capacity is no longer available"
            } else {
                "peer or capacity is no longer fresh"
            },
        )?;
        return Ok((!cancelled).then_some(plan));
    }
    if !config.auto_route_builds || local_ready {
        return Ok(None);
    }
    // Discovery outages retain the caller's existing local admission behaviour.
    let Ok(PeerDiscovery::Found {
        canonical_id,
        peers,
        ..
    }) = discover_peers(root, Some(&sender.id))
    else {
        return required.map_or(Ok(None), |required| Err(platform_refusal(task, required)));
    };
    let now = Utc::now();
    let recent =
        crate::cloud::peer_mailbox::build_route_recent_peers(root, now.timestamp() - FRESH_SECS)?;
    let local_machine = machine_id(sender);
    let remote = |peer: &crate::cloud::peers::Peer| {
        peer.own == Some(true)
            && peer.machine_id.as_deref().is_some_and(|id| id != local_machine)
    };
    // A receiver can staff only a task its store holds: route only to a peer
    // whose newest pull follows Cloud's acceptance of this task.
    let accepted = crate::cloud::SyncQueue::open_read_only(root).ok()
        .and_then(|queue| queue.revision_observed_at(crate::cloud::EntityType::Task, &task.id).ok().flatten());
    let mut unsynced = false;
    crate::efficiency_facts::capped_capacity(
        root,
        &task.id,
        now,
        serde_json::json!({
            "local": local_machine,
            "peers": peers.iter().filter(|peer| remote(peer)).map(|peer| {
                let capacity = fresh_capacity(peer, now);
                serde_json::json!({
                    "machine": peer.machine,
                    "free_slots": capacity.as_ref().map(|capacity| capacity.free_slots),
                    "live_workers": capacity.as_ref().and_then(|capacity| capacity.live_workers),
                    "max_workers": capacity.as_ref().and_then(|capacity| capacity.max_workers),
                })
            }).collect::<Vec<_>>(),
        }),
    );
    let mut candidates = peers
        .iter()
        .filter_map(|peer| {
            if !remote(peer) || recent.contains(&peer.agent_id) {
                return None;
            }
            let capacity = live_capacity(peer, now)?;
            if !platform_matches(required, capacity.platform.as_deref()) {
                return None;
            }
            if capacity.pulled_at.zip(accepted).is_none_or(|(pulled, accepted)| pulled < accepted) {
                unsynced = true;
                return None;
            }
            let ratio = capacity
                .load_1m
                .filter(|load| load.is_finite() && *load >= 0.0)
                .map(|load| load / capacity.cpu_count as f64);
            Some((peer, capacity, ratio))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        b.1.free_slots
            .cmp(&a.1.free_slots)
            .then_with(|| {
                a.2.unwrap_or(f64::INFINITY)
                    .total_cmp(&b.2.unwrap_or(f64::INFINITY))
            })
            .then_with(|| a.0.agent_id.cmp(&b.0.agent_id))
    });
    let Some((peer, capacity, ratio)) = candidates.into_iter().next() else {
        if let Some(required) = required {
            return Err(platform_refusal(task, required));
        }
        if unsynced { return Ok(None); }
        if let Some(peer) = peers
            .iter()
            .filter(|peer| remote(peer) && presence_stale(peer, now))
            .max_by(|a, b| {
                a.last_heartbeat
                    .cmp(&b.last_heartbeat)
                    .then_with(|| b.agent_id.cmp(&a.agent_id))
            })
        {
            return Err(stale_receiver_refusal(
                &format!("{}@{}", peer.name, peer.machine),
                None,
                Some(peer),
                now,
                "Local builder capacity is also exhausted; wait for a worker to finish or for a peer to heartbeat.",
            ));
        }
        return Ok(None);
    };
    let plan = RoutePlan {
        key: format!("build-route:{canonical_id}:{}", task.id),
        source_machine_id: local_machine,
        sender_agent_id: sender.id.clone(),
        recipient_agent_id: peer.agent_id.clone(),
        recipient: format!("{}@{}", peer.name, peer.machine),
        recipient_platform: capacity.platform,
        free_slots: capacity.free_slots,
        load_per_cpu: ratio,
        created_at: Some(now),
        observed_at: Some(capacity.observed_at),
        live_workers: capacity.live_workers,
        max_workers: capacity.max_workers,
        recipe: recipe.clone(),
    };
    if let Some(brief) = brief {
        task.notes.push_str(&format!("\n{SPAWN_BRIEF_MARKER}{brief}\n"));
    }
    task.notes.push_str(&format!(
        "\n{ROUTE_MARKER}{}\n",
        serde_json::to_string(&plan).map_err(|error| error.to_string())?
    ));
    Ok(Some(plan))
}

pub(crate) fn route(
    root: &Path,
    sender: &cas_types::Agent,
    task_id: &str,
    brief: Option<&str>,
    recipe: &Recipe,
    config: &crate::config::FactoryConfig,
    guard: &crate::factory_build_guard::BuildGuardSnapshot,
) -> Result<Option<String>, String> {
    let tasks = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let mut expected = tasks.get(task_id).map_err(|error| error.to_string())?;
    let existing_receipt = |task: &mut cas_types::Task| -> Result<Option<String>, String> {
        if sender.role != cas_types::AgentRole::Supervisor { return Ok(None); }
        let Some(project) = crate::cloud::resolve_canonical_id(root) else { return Ok(None) };
        let key = format!("build-route:{project}:{task_id}");
        let Some(owned) = crate::cloud::peer_mailbox::build_route_ownership(root, &key)? else {
            return Ok(None);
        };
        if Utc::now().timestamp().saturating_sub(owned.created_at) >= ROUTE_LIFETIME_SECS
            && retire_unstaffed(root, tasks.as_ref(), task, &key, &owned)?
        {
            return Ok(None);
        }
        let mut original = task.notes.lines().find_map(|line| {
            serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
                .filter(|plan| plan.key == key)
        });
        if let Some(required) = required_platform(task)
            && !platform_matches(Some(required), original.as_ref().and_then(|plan| plan.recipient_platform.as_deref()))
        {
            return Err(platform_refusal(task, required));
        }
        if let Some(plan) = original.as_mut()
            && let Ok(PeerDiscovery::Found { peers, .. }) = discover_peers(root, Some(&sender.id))
        {
            let now = Utc::now();
            let peer = peers.iter().find(|peer| peer.agent_id == plan.recipient_agent_id);
            let departed_or_stale = peer.is_none_or(|peer| presence_stale(peer, now));
            if let Some(capacity) = peer.and_then(|peer| fresh_capacity(peer, now)) {
                plan.observed_at = Some(capacity.observed_at);
                plan.free_slots = capacity.free_slots;
                plan.live_workers = capacity.live_workers;
                plan.max_workers = capacity.max_workers;
                plan.load_per_cpu = capacity.load_1m.filter(|load| load.is_finite() && *load >= 0.0)
                    .map(|load| load / capacity.cpu_count as f64);
            } else if departed_or_stale {
                let unclaimed = if task.status == cas_types::TaskStatus::Open {
                    let agents = crate::store::open_agent_store(root).map_err(|error| error.to_string())?;
                    agents.get_lease(task_id).map_err(|error| error.to_string())?.is_none_or(|lease| !lease.is_valid())
                        && task.assignee.as_deref().map_or(Ok(true), |assignee| agents.list(None).map(|rows|
                            !crate::mcp::tools::service::agent_liveness::has_live_agent_named(&rows, assignee)))
                            .map_err(|error| error.to_string())?
                } else {
                    false
                };
                if !unclaimed {
                    // A staffed or parked task keeps its route; the sender hears that nobody is receiving it.
                    return Err(stale_receiver_refusal(
                        &plan.recipient,
                        plan.observed_at,
                        peer,
                        now,
                        "The task is already staffed or parked, so its route was kept; reset the task to take it back.",
                    ));
                }
                if crate::cloud::peer_mailbox::retire_build_route(root, &key, &plan.recipient_agent_id)? {
                    let before = task.clone();
                    expire(root, task, plan, "peer departed or capacity is stale")?;
                    task.updated_at = tasks.update_if_current(task, &before).map_err(|error| error.to_string())?;
                    return Ok(None);
                }
            }
        }
        let route = original.map(|plan| plan.receipt()).unwrap_or_else(|| format!("already routed to {}", owned.recipient));
        Ok(Some(reused_receipt(&route, &owned.delivery, owned.created_at)))
    };
    // Preserve accepted ownership during a discovery outage or transport send;
    // an observed departure on an unclaimed task restores local admission.
    if let Some(receipt) = existing_receipt(&mut expected)? { return Ok(Some(receipt)); }
    let mut task = expected.clone();
    let plan = prepare(root, sender, &mut task, brief, recipe, config, guard)?;
    if task.notes != expected.notes {
        task.updated_at = tasks
            .update_if_current(&task, &expected)
            .map_err(|error| error.to_string())?;
    }
    let Some(plan) = plan else { return Ok(None) };
    if let Some(receipt) = existing_receipt(&mut task)? { return Ok(Some(receipt)); }
    match plan.send(root, &task) {
        Ok(receipt) => Ok(Some(receipt)),
        Err(crate::cloud::peer_mailbox::PeerSendError::BuildRouteCooldown(_)) => {
            let expected = task.clone();
            expire(root, &mut task, &plan, "peer routing cooldown")?;
            tasks
                .update_if_current(&task, &expected)
                .map_err(|error| error.to_string())?;
            Ok(None)
        }
        Err(error) => {
            let current = tasks.get(task_id).map_err(|error| error.to_string())?;
            if !current.notes.lines().any(|line| line.starts_with(ROUTE_MARKER)) {
                return Ok(None);
            }
            Err(format!("Build route to {} retained; local dispatch withheld: {error}", plan.recipient))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const REPO: &str = "github.com/acme/widgets";

    fn sonnet_high() -> Recipe {
        Recipe {
            cli: Some("claude".into()),
            model: Some("claude-sonnet-5-5".into()),
            effort: Some("high".into()),
            lane: None,
        }
    }

    #[test]
    fn routed_recipe_is_applied_or_refused_never_substituted_gh_2419() {
        let routed = |source: &str| {
            let mut task = cas_types::Task::new("cas-recipe".into(), "Routed".into());
            task.notes = format!("{ROUTE_MARKER}{}", serde_json::json!({
                "key": "build-route:r:cas-recipe", "source_machine_id": source,
                "sender_agent_id": "s", "recipient_agent_id": "r", "recipient": "r@m",
                "free_slots": 1, "load_per_cpu": null, "recipe": sonnet_high(),
            }));
            task
        };
        let task = routed("another-machine");
        let mut omitted = Recipe::default();
        apply_route_recipe(&task, &mut omitted, None).unwrap();
        assert_eq!(omitted, sonnet_high());
        let mut wrong = Recipe { model: Some("claude-opus-4-8".into()), ..Default::default() };
        let refusal = apply_route_recipe(&task, &mut wrong, None).unwrap_err();
        assert_eq!(
            (refusal.field, refusal.routed.as_str(), refusal.requested.as_str()),
            ("model", "claude-sonnet-5-5", "claude-opus-4-8"),
        );
        assert_eq!(refusal.slot, None);
        let slot_override = r#"[{"name":"a"},{"effort":"low"}]"#;
        let refusal = apply_route_recipe(&task, &mut Recipe::default(), Some(slot_override)).unwrap_err();
        assert_eq!(
            (refusal.field, refusal.slot, refusal.routed.as_str(), refusal.requested.as_str()),
            ("effort", Some(1), "high", "low"),
        );
        apply_route_recipe(&task, &mut Recipe::default(), Some(r#"[{"model":"claude-sonnet-5-5"}]"#)).unwrap();
        let mut local = Recipe::default();
        apply_route_recipe(&routed(&cas_types::Agent::get_or_generate_machine_id()), &mut local, Some(r#"[{"cli":"codex"}]"#)).unwrap();
        assert!(local.is_empty());
    }

    #[test]
    fn routed_ask_tells_the_receiver_to_keep_a_prefixed_task_local_gh_2314() {
        let ask = |title: &str| route_brief(&cas_types::Task::new("cas-plat".into(), title.into()), &Recipe::default());
        let plain = ask("Repair gear rotation");
        for (title, platform) in [("macOS: repair gear rotation", "macos"), ("Linux: repair gear rotation", "linux")] {
            let pinned = ask(title);
            assert_ne!(pinned, plain);
            assert!(pinned.contains(platform), "{pinned}");
        }
        assert!(!plain.contains("macos") && !plain.contains("linux"), "{plain}");
    }

    fn peer(id: &str, slots: usize, load: f64, age: i64) -> serde_json::Value {
        peer_on_platform(id, slots, load, age, None)
    }

    fn peer_on_platform(id: &str, slots: usize, load: f64, age: i64, platform: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": id, "name": id, "agent_type": "primary", "status": "active",
            "last_heartbeat": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
            "active_tasks": 0, "machine_id": format!("machine-{id}"),
            "user_id": "operator-owner",
            "metadata": {
                "role": "supervisor", "canonical_id": REPO,
                "factory_session": "peer-factory", "hostname": id,
                "build_capacity_v1": serde_json::json!({
                    "observed_at": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
                    "free_slots": slots, "load_1m": load, "cpu_count": 8, "platform": platform,
                    "live_workers": 0, "max_workers": 8,
                    "cpu_psi_avg10": null, "memory_psi_avg10": null,
                    "pulled_at": (Utc::now() - Duration::seconds(age)).to_rfc3339()
                }).to_string()
            }
        })
    }

    /// Cloud accepted the task an hour ago.
    fn synced(root: &Path, id: &str) {
        let queue = crate::cloud::SyncQueue::open(root).unwrap();
        queue.init().unwrap();
        queue.record_revision(crate::cloud::EntityType::Task, id, 1).unwrap();
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
            "UPDATE sync_revisions SET updated_at=?2 WHERE entity_id=?1",
            rusqlite::params![id, (Utc::now() - Duration::hours(1)).to_rfc3339()],
        ).unwrap();
    }

    fn directory(mut peers: Vec<serde_json::Value>) -> serde_json::Value {
        peers.push(peer("local-sup", 0, 0.0, 0));
        serde_json::json!({"agents": peers})
    }

    async fn failed_route_fixture(server: &MockServer, project: &Path) -> (std::path::PathBuf, cas_types::Agent) {
        let root = crate::store::init_cas_dir(project).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
        }.save_to_cas_dir(&root).unwrap();
        let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
        sender.role = cas_types::AgentRole::Supervisor;
        sender.factory_session = Some("local".into());
        crate::store::open_agent_store(&root).unwrap().register(&sender).unwrap();
        crate::store::open_task_store(&root).unwrap().add(&cas_types::Task::new(
            "cas-retry".into(), "Failed build route".into(),
        )).unwrap();
        synced(&root, "cas-retry");
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 3, 4.0, 0)])))
            .mount(server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(503)).mount(server).await;
        (root, sender)
    }

    async fn retry_route(root: &Path, sender: &cas_types::Agent) -> Result<Option<String>, String> {
        let (root, sender) = (root.to_path_buf(), sender.clone());
        tokio::task::spawn_blocking(move || route(
            &root, &sender, "cas-retry", None, &Recipe::default(), &Default::default(),
            &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
        )).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fresh_peer_at_worker_cap_is_not_routed_cas_a92f() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let (root, mut sender) = failed_route_fixture(&server, &project).await;
        server.reset().await;
        let mut full = peer("best", 1, 17.64, 0);
        let capacity = full["metadata"][CAPACITY_META].as_str().unwrap();
        let mut capacity: serde_json::Value = serde_json::from_str(capacity).unwrap();
        capacity["live_workers"] = 8.into(); capacity["max_workers"] = 8.into();
        full["metadata"][CAPACITY_META] = capacity.to_string().into();
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![full]))).mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"sent","status":"queued"}))).mount(&server).await;
        assert!(retry_route(&root, &sender).await.unwrap().is_none());
        assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 0);

        // Fresh local publication counts quiet live harnesses, excluding dead registry rows.
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut worker = cas_types::Agent::new("quiet-worker".into(), "quiet-worker".into());
        worker.role = cas_types::AgentRole::Worker;
        worker.last_heartbeat = Utc::now() - Duration::hours(1);
        worker.pid = Some(std::process::id()); agents.register(&worker).unwrap();
        worker.id = "dead-row".into(); worker.name = "dead-row".into(); worker.pid = None;
        agents.register(&worker).unwrap();
        worker.id = "foreign-row".into(); worker.name = "foreign-row".into();
        worker.pid = Some(std::process::id()); worker.machine_id = Some("other-machine".into());
        agents.register(&worker).unwrap();
        let user = env.home().join(".cas");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("config.toml"), "[factory]\nmax_workers = 20\n").unwrap();
        let mut config = crate::config::Config::load(&root).unwrap();
        config.factory.get_or_insert_with(Default::default).max_workers = Some(2);
        config.save(&root).unwrap();
        publish_capacity(&root, &mut sender);
        let sample: serde_json::Value = serde_json::from_str(&sender.metadata[CAPACITY_META]).unwrap();
        assert_eq!(sample["live_workers"], 1);
        assert_eq!(sample["max_workers"], 20);
        assert_eq!(sample["free_slots"], 1);
        worker.id = "last-local-slot".into(); worker.name = "last-local-slot".into();
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        agents.register(&worker).unwrap();
        publish_capacity(&root, &mut sender);
        let sample: serde_json::Value = serde_json::from_str(&sender.metadata[CAPACITY_META]).unwrap();
        assert_eq!(sample["free_slots"], 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recovered_local_slot_cancels_unsent_route_cas_a92f() {
        let server = MockServer::start().await;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        let agents = crate::store::open_agent_store(&root).unwrap();
        for index in 0..8 {
            let mut worker = cas_types::Agent::new(format!("worker-{index}"), format!("worker-{index}"));
            worker.role = cas_types::AgentRole::Worker;
            agents.register(&worker).unwrap();
        }
        assert_eq!(live_worker_count(&root).unwrap(), 8);
        assert!(retry_route(&root, &sender).await.is_err());
        let mut freed = agents.get("worker-7").unwrap();
        freed.status = cas_types::AgentStatus::Shutdown;
        agents.update(&freed).unwrap();
        assert_eq!(live_worker_count(&root).unwrap(), 7);
        let routed_root = root.clone();
        let result = tokio::task::spawn_blocking(move || route(
            &routed_root, &sender, "cas-retry", None, &Recipe::default(), &Default::default(),
            &crate::factory_build_guard::evaluate(8, Some(1.0), 0, 1, 5),
        )).await.unwrap().unwrap();
        assert!(result.is_none());
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let state: String = conn.query_row("SELECT state FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "abandoned");
        assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 1);
    }

    #[test]
    fn workers_parked_awaiting_merge_free_their_slot_until_the_task_bounces_cas_d4c8() {
        use cas_types::TaskStatus::{AwaitingMerge, InProgress, Open};
        let env = crate::test_support::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let assign = |id: &str, owner: &str, status: cas_types::TaskStatus| {
            let mut task = cas_types::Task::new(id.into(), id.into());
            (task.assignee, task.status) = (Some(owner.into()), status);
            tasks.add(&task).unwrap();
        };
        for (name, work) in [("parked", vec![AwaitingMerge]), ("queued", vec![AwaitingMerge, Open])] {
            let mut worker = cas_types::Agent::new(name.into(), name.into());
            worker.role = cas_types::AgentRole::Worker;
            agents.register(&worker).unwrap();
            for (index, status) in work.into_iter().enumerate() { assign(&format!("{name}-{index}"), name, status); }
        }
        let mut config = crate::config::Config::load(&root).unwrap();
        config.user_max_workers = Some(2);

        // Cap 2, one worker holding real work: the parked one frees its slot.
        let live = live_workers(&root).unwrap();
        assert_eq!((live.total(), live.parked), (1, 1));
        assert!(live.refusal(&config, 1).is_none());

        // The parked task bounces: its worker counts again and the next spawn is refused.
        let mut bounced = tasks.get("parked-0").unwrap();
        bounced.status = InProgress;
        tasks.update(&bounced).unwrap();
        let live = live_workers(&root).unwrap();
        assert_eq!((live.total(), live.parked), (2, 0));
        assert!(live.refusal(&config, 1).is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delivered_task_route_is_reused_without_peer_lookup_or_send_cas_a92f() {
        let server = MockServer::start().await;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)]))).mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"delivered-task-route","status":"queued"}))).mount(&server).await;
        assert!(retry_route(&root, &sender).await.unwrap().is_some());
        server.reset().await; // Directory is unavailable after the original ask was accepted.
        assert!(retry_route(&root, &sender).await.unwrap().is_some());
        assert!(server.received_requests().await.unwrap().iter().all(|request| request.method == "GET"));
        server.reset().await;
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
        // A missing task note cannot create another route.
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = tasks.get("cas-retry").unwrap();
        task.notes.clear(); tasks.update(&task).unwrap();
        // A send holding its transport lease also cannot be recalled into a local duplicate.
        conn.execute("UPDATE peer_message_outbox SET cloud_id=NULL,state='retrying',last_error=NULL,next_attempt_at=?1", [Utc::now().timestamp() + 120]).unwrap();
        assert!(retry_route(&root, &sender).await.unwrap().is_some());
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stale_unstaffed_delivery_is_replaced_without_rededuping_cas_8731() {
        let server = MockServer::start().await;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
            .mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"original-42950a15","status":"queued"})))
            .mount(&server).await;
        assert!(retry_route(&root, &sender).await.unwrap().is_some());
        let original = server.received_requests().await.unwrap().into_iter()
            .find(|request| request.method == "POST").unwrap();
        let original: crate::cloud::peer_mailbox::PeerSend = serde_json::from_slice(&original.body).unwrap();

        let age = Duration::hours(17).num_seconds();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute("UPDATE peer_message_outbox SET created_at=?1", [Utc::now().timestamp() - age]).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = tasks.get("cas-retry").unwrap();
        task.assignee = Some("staffed-worker".into());
        tasks.update(&task).unwrap();
        let reused = retry_route(&root, &sender).await.unwrap().unwrap();
        assert!(reused.contains("original-42950a15"), "{reused}");
        assert!(reused.split(|character: char| !character.is_ascii_digit())
            .filter_map(|value| value.parse::<i64>().ok()).any(|value| (age..age + 60).contains(&value)), "{reused}");
        assert_eq!(server.received_requests().await.unwrap().iter().filter(|request| request.method == "POST").count(), 1);

        task.assignee = None;
        tasks.update(&task).unwrap();
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
            .mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"replacement-ask","status":"queued"})))
            .mount(&server).await;
        assert!(retry_route(&root, &sender).await.unwrap().is_some());
        assert!(retry_route(&root, &sender).await.unwrap().unwrap().contains("replacement-ask"));
        let posts: Vec<_> = server.received_requests().await.unwrap().into_iter()
            .filter(|request| request.method == "POST").collect();
        assert_eq!(posts.len(), 1);
        let replacement: crate::cloud::peer_mailbox::PeerSend = serde_json::from_slice(&posts[0].body).unwrap();
        assert_eq!(replacement.recipient_agent_id, original.recipient_agent_id);
        assert_ne!(replacement.dedupe_key, original.dedupe_key);
        let previous: String = conn.query_row("SELECT state FROM peer_message_outbox WHERE cloud_id='original-42950a15'", [], |row| row.get(0)).unwrap();
        assert_eq!(previous, "abandoned");
    }

    async fn accept_route(
        server: &MockServer, root: &Path, sender: &cas_types::Agent, id: &str, recipe: Recipe,
    ) -> crate::cloud::peer_mailbox::PeerSend {
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
            .mount(server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": id, "status": "queued"})))
            .mount(server).await;
        let (route_root, route_sender) = (root.to_path_buf(), sender.clone());
        assert!(tokio::task::spawn_blocking(move || route(
            &route_root, &route_sender, "cas-retry", None, &recipe, &Default::default(),
            &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
        )).await.unwrap().unwrap().is_some());
        let post = server.received_requests().await.unwrap().into_iter()
            .find(|request| request.method == "POST").unwrap();
        serde_json::from_slice(&post.body).unwrap()
    }

    fn spawn_session(root: &Path, task: &str) -> Option<String> {
        use rusqlite::OptionalExtension;
        rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .query_row("SELECT factory_session FROM spawn_queue WHERE task_id=?1", [task], |row| row.get(0))
            .optional().unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn daemon_reroutes_then_staffs_an_unstaffed_route_at_its_lifetime() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        let original = accept_route(&server, &root, &sender, "original-42950a15", Recipe::default()).await;
        let agents = crate::store::open_agent_store(&root).unwrap();
        for index in 0..8 {
            let mut worker = cas_types::Agent::new(format!("worker-{index}"), format!("worker-{index}"));
            worker.role = cas_types::AgentRole::Worker;
            agents.register(&worker).unwrap();
        }
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let age = |conn: &rusqlite::Connection| conn.execute("UPDATE peer_message_outbox SET created_at=?1 WHERE state='sent'",
            [Utc::now().timestamp() - Duration::hours(17).num_seconds()]).unwrap();
        age(&conn);
        let tick = |root: std::path::PathBuf| tokio::task::spawn_blocking(move || {
            crate::cloud::peer_mailbox::PeerMailboxRuntime::start(&root, "local").unwrap().tick_blocking();
        });

        // Local capacity is full: the daemon retires the ask and re-routes it.
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
            .mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "replacement-ask", "status": "queued"})))
            .mount(&server).await;
        tick(root.clone()).await.unwrap();
        let state: String = conn.query_row("SELECT state FROM peer_message_outbox WHERE cloud_id='original-42950a15'", [], |row| row.get(0)).unwrap();
        assert_eq!(state, "abandoned");
        let posts: Vec<_> = server.received_requests().await.unwrap().into_iter()
            .filter(|request| request.method == "POST" && request.url.path() == "/api/peer-messages").collect();
        assert_eq!(posts.len(), 1);
        let replacement: crate::cloud::peer_mailbox::PeerSend = serde_json::from_slice(&posts[0].body).unwrap();
        assert_eq!(replacement.recipient_agent_id, original.recipient_agent_id);
        assert_eq!(spawn_session(&root, "cas-retry"), None);

        // A slot frees up: the next expired ask is staffed locally instead.
        for index in 0..8 {
            let mut worker = agents.get(&format!("worker-{index}")).unwrap();
            worker.status = cas_types::AgentStatus::Shutdown;
            agents.update(&worker).unwrap();
        }
        age(&conn);
        tick(root.clone()).await.unwrap();
        let state: String = conn.query_row("SELECT state FROM peer_message_outbox WHERE cloud_id='replacement-ask'", [], |row| row.get(0)).unwrap();
        assert_eq!(state, "abandoned");
        assert_eq!(spawn_session(&root, "cas-retry").as_deref(), Some("local"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn receiver_that_cannot_staff_refuses_and_sender_staffs_the_routed_recipe_locally() {
        use crate::cloud::peer_mailbox::{PeerAckOutcome, PeerSend, PeerScope, ClaimedPeerMessage, build_routes};
        for case in ["unsynced", "spawn_refused", "provision_failed"] {
            let server = MockServer::start().await;
            let mut env = crate::test_support::TestEnvGuard::temp_home();
            env.set("CAS_FACTORY_BUILD_GUARD", "off");
            let project = env.home().join("sender");
            std::fs::create_dir_all(&project).unwrap();
            let (root, mut sender) = failed_route_fixture(&server, &project).await;
            sender.machine_id = Some("sender-machine".into());
            let ask = accept_route(&server, &root, &sender, "original-42950a15", sonnet_high()).await;

            let receiver_project = env.home().join("receiver");
            std::fs::create_dir_all(&receiver_project).unwrap();
            let receiver_root = crate::store::init_cas_dir(&receiver_project).unwrap();
            let mut receiver = cas_types::Agent::new("best".into(), "best".into());
            receiver.role = cas_types::AgentRole::Supervisor;
            crate::store::open_agent_store(&receiver_root).unwrap().register(&receiver).unwrap();
            let claimed = |body: String, sender: &str, in_reply_to: Option<&str>| ClaimedPeerMessage {
                id: "original-42950a15".into(), project_id: REPO.into(), recipient_agent_id: String::new(),
                sender_agent_id: sender.into(), sender_name: sender.into(), sender_machine_id: None, sender_session: None,
                body, summary: None, in_reply_to: in_reply_to.map(Into::into), created_at: Utc::now().to_rfc3339(),
                attempts: 0, sender_label: None, sender_user: None, sender_own: None, scope: PeerScope::Project,
            };
            if case != "unsynced" {
                // The receiver holds the task, but staffing it fails here.
                let task = crate::store::open_task_store(&root).unwrap().get("cas-retry").unwrap();
                crate::store::open_task_store(&receiver_root).unwrap().add(&task).unwrap();
                crate::store::open_prompt_queue_store(&receiver_root).unwrap().enqueue_idempotent(
                    "peer:local-sup@sender-machine", "best",
                    &crate::cloud::peer_mailbox::render_prompt(&claimed(ask.body.clone(), &sender.id, None)),
                    Some("receiver-factory"), None, None, "peer:original-42950a15",
                    Some(&cas_store::QueueOrigin::Daemon),
                ).unwrap();
            }
            if case == "provision_failed" {
                // The daemon accepted the spawn, then provisioning failed.
                let request = crate::store::open_spawn_queue_store(&receiver_root).unwrap()
                    .enqueue_spawn(1, &[], true, None, Some("receiver-factory"), Some("cas-retry")).unwrap();
                crate::ui::factory::daemon::runtime::queue_and_events::report_provision_failure(
                    &receiver_root, "receiver-factory", "best", Some(request), "quiet-otter-7", None, "worktree base missing",
                );
            } else if case == "spawn_refused" {
                // The spawn itself fails on the routed recipe.
                let core = crate::mcp::CasCore::with_daemon(receiver_root.clone(), None, None);
                #[cfg(feature = "mcp-proxy")]
                let service = crate::mcp::CasService::new(core, None);
                #[cfg(not(feature = "mcp-proxy"))]
                let service = crate::mcp::CasService::new(core);
                let request = serde_json::json!({"action":"spawn_workers", "task_id":"cas-retry", "model":"claude-opus-4-8"});
                let error = service.factory_spawn_workers_in(
                    &crate::ops::fleet::FleetContext::operator("receiver-factory"),
                    serde_json::from_value(request).unwrap(),
                ).await.unwrap_err();
                assert_eq!(error.data.unwrap()["code"], RecipeMismatch::CODE);
            } else {
                // The receiver has not synced the task: it refuses at ingest.
                let outcome = build_routes::ingest(&receiver_root, "receiver", &receiver, &claimed(ask.body.clone(), &sender.id, None)).unwrap();
                assert_eq!(outcome, Some(PeerAckOutcome::Rejected));
            }
            let refusal: String = rusqlite::Connection::open(receiver_root.join("cas.db")).unwrap()
                .query_row("SELECT payload FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
            let refusal: PeerSend = serde_json::from_str(&refusal).unwrap();
            assert_eq!(
                (refusal.recipient_agent_id.as_str(), refusal.in_reply_to.as_deref()),
                (sender.id.as_str(), Some("original-42950a15")),
                "{case}",
            );

            // A refusal from anyone but the routed peer is ignored.
            let ingest = |from: &str| build_routes::ingest(
                &root, "local", &sender, &claimed(refusal.body.clone(), from, refusal.in_reply_to.as_deref())).unwrap();
            assert_eq!(ingest("impostor"), Some(PeerAckOutcome::Delivered));
            assert_eq!(spawn_session(&root, "cas-retry"), None);
            assert!(crate::cloud::peer_mailbox::build_route_ownership(&root, &ask.dedupe_key).unwrap().is_some());
            // The sender settles the routed peer's refusal mechanically, with
            // the routed recipe rather than the session default.
            assert_eq!(ingest("best"), Some(PeerAckOutcome::Delivered));
            assert!(crate::cloud::peer_mailbox::build_route_ownership(&root, &ask.dedupe_key).unwrap().is_none());
            assert_eq!(spawn_session(&root, "cas-retry").as_deref(), Some("local"));
            let spec: String = rusqlite::Connection::open(root.join("cas.db")).unwrap()
                .query_row("SELECT worker_spec FROM spawn_queue WHERE task_id='cas-retry'", [], |row| row.get(0)).unwrap();
            let spec: cas_mux::WorkerSpec = serde_json::from_str(&spec).unwrap();
            assert_eq!((spec.model.as_deref(), spec.effort), (Some("claude-sonnet-5-5"), Some(cas_mux::Effort::High)));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn accepted_route_releases_local_dispatch_when_peer_departs() {
        for (peers, in_flight, retained, assignee) in [
            (vec![], false, false, None),
            (vec![peer("best", 1, 4.0, 1372)], false, false, None),
            (vec![peer("best", 0, 4.0, 0)], false, true, None),
            (vec![], true, true, None),
            (vec![], false, false, Some("clever-eagle-88")),
        ] {
            let server = MockServer::start().await;
            let env = crate::test_support::TestEnvGuard::temp_home();
            let (root, sender) = failed_route_fixture(&server, env.home()).await;
            server.reset().await;
            Mock::given(method("GET")).and(path("/api/agents"))
                .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)]))).mount(&server).await;
            Mock::given(method("POST")).and(path("/api/peer-messages"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"accepted-route","status":"queued"}))).mount(&server).await;
            assert!(retry_route(&root, &sender).await.unwrap().is_some());
            if in_flight {
                let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
                conn.execute("UPDATE peer_message_outbox SET cloud_id=NULL,state='retrying',last_error=NULL,next_attempt_at=?1", [Utc::now().timestamp() + 120]).unwrap();
            }
            if let Some(assignee) = assignee {
                let tasks = crate::store::open_task_store(&root).unwrap();
                let mut task = tasks.get("cas-retry").unwrap();
                task.assignee = Some(assignee.into());
                tasks.update(&task).unwrap();
            }
            server.reset().await;
            Mock::given(method("GET")).and(path("/api/agents"))
                .respond_with(ResponseTemplate::new(200).set_body_json(directory(peers))).mount(&server).await;
            assert_eq!(retry_route(&root, &sender).await.unwrap().is_some(), retained);
            assert_eq!(retry_route(&root, &sender).await.unwrap().is_some(), retained);
            assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 0);
        }
    }

    /// cas-db5c: a parked task whose accepted route points at a receiver last seen days ago.
    /// The spawn must refuse naming that receiver and its age, not echo the old route as live.
    #[tokio::test(flavor = "multi_thread")]
    async fn spawn_on_parked_task_refuses_a_route_whose_receiver_is_gone_cas_db5c() {
        let server = MockServer::start().await;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        server.reset().await;
        let receiver = peer("best", 1, 4.0, 0);
        let candidate = format!("{}@{}", receiver["name"].as_str().unwrap(), receiver["metadata"]["hostname"].as_str().unwrap());
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![receiver]))).mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"accepted-route","status":"queued"}))).mount(&server).await;
        assert!(retry_route(&root, &sender).await.unwrap().is_some());

        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = tasks.get("cas-retry").unwrap();
        let observed = (Utc::now() - Duration::seconds(453_531)).to_rfc3339();
        task.notes = task.notes.lines().map(|line| match line.strip_prefix(ROUTE_MARKER) {
            Some(plan) => {
                let mut plan: serde_json::Value = serde_json::from_str(plan).unwrap();
                plan["observed_at"] = observed.clone().into();
                format!("{ROUTE_MARKER}{plan}")
            }
            None => line.to_string(),
        }).collect::<Vec<_>>().join("\n");
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some("clever-eagle-88".into());
        tasks.update(&task).unwrap();

        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![]))).mount(&server).await;
        let refusal = retry_route(&root, &sender).await.expect_err("no live receiver must refuse");
        assert!(refusal.contains(&candidate), "{refusal}");
        let age = refusal.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<i64>().ok()).max().unwrap();
        assert!((453_531..453_531 + 60).contains(&age), "{refusal}");

        // The refusal changes nothing: the route stays owned and nothing is resent.
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let state: String = conn.query_row("SELECT state FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        assert_ne!(state, "abandoned");
        let task = tasks.get("cas-retry").unwrap();
        assert!(task.notes.lines().any(|line| line.starts_with(ROUTE_MARKER)));
        assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_656d_persistent_send_failure_expires_and_restores_local_fallback() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        for attempt in 1..=3 {
            conn.execute("UPDATE peer_message_outbox SET next_attempt_at=0", []).unwrap();
            let result = retry_route(&root, &sender).await;
            if attempt < 3 {
                assert!(result.is_err(), "transient failure {attempt}: {result:?}");
            } else {
                assert!(matches!(result, Ok(None)), "persistent send failure must release local admission: {result:?}");
            }
        }
        let task = crate::store::open_task_store(&root).unwrap().get("cas-retry").unwrap();
        assert!(task.notes.contains("BUILD_ROUTE_EXPIRED:") && task.notes.contains("cause=send_failed"), "{}", task.notes);
        let status = crate::cloud::peer_mailbox::outbox_status_text(&root, "peer-outbox:1").unwrap().unwrap();
        assert!(status.contains("abandoned") && status.contains("attempts: 3"), "{status}");
        assert!(retry_route(&root, &sender).await.unwrap().is_none(), "expired routes must not replay");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_656d_mailbox_cancels_obsolete_routes_before_the_retry_is_due() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        for case in ["revalidation-error", "due-revalidation-error", "disabled", "assigned", "batch", "interrupted-cancel", "platform-pinned"] {
            server.reset().await;
            let project = env.home().join(case);
            std::fs::create_dir_all(&project).unwrap();
            let (root, sender) = failed_route_fixture(&server, &project).await;
            assert!(retry_route(&root, &sender).await.is_err());
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            conn.execute("UPDATE peer_message_outbox SET next_attempt_at=?1", [Utc::now().timestamp() + 3600]).unwrap();
            match case {
                "disabled" => {
                    let mut config = crate::config::Config::load(&root).unwrap();
                    config.set("factory.auto_route_builds", "false").unwrap();
                    config.save(&root).unwrap();
                }
                "assigned" | "interrupted-cancel" => {
                    let tasks = crate::store::open_task_store(&root).unwrap();
                    let mut task = tasks.get("cas-retry").unwrap();
                    task.assignee = Some("local-worker".into());
                    tasks.update(&task).unwrap();
                    if case == "interrupted-cancel" {
                        crate::cloud::peer_mailbox::cancel_build_route(&root, &sender.id, &format!("build-route:{REPO}:cas-retry"), None).unwrap();
                    }
                }
                "platform-pinned" => {
                    let tasks = crate::store::open_task_store(&root).unwrap();
                    let mut task = tasks.get("cas-retry").unwrap();
                    task.title = format!("macOS: {}", task.title);
                    tasks.update(&task).unwrap();
                }
                "revalidation-error" | "due-revalidation-error" => {
                    let send_root = root.clone();
                    assert!(tokio::task::spawn_blocking(move || crate::cloud::peer_mailbox::send_raw(
                        &send_root, "local-sup", "best", "ordinary peer retry", None, None, "best@best",
                    )).await.unwrap().is_err());
                    conn.execute("UPDATE peer_message_outbox SET next_attempt_at=0 WHERE id=2", []).unwrap();
                    // Keep the route JSON valid/selectable, but make its typed
                    // payload unreadable; the unrelated send behind it is due.
                    conn.execute("UPDATE peer_message_outbox SET payload=json_remove(payload,'$.project_id') WHERE id=1", []).unwrap();
                    if case == "due-revalidation-error" {
                        conn.execute("UPDATE peer_message_outbox SET next_attempt_at=0 WHERE id=1", []).unwrap();
                    }
                    server.reset().await;
                    Mock::given(method("POST")).and(path("/api/peer-messages"))
                        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"ordinary-sent", "status":"queued"})))
                        .mount(&server).await;
                }
                _ => {
                    crate::store::open_spawn_queue_store(&root).unwrap().enqueue_spawn_with_task_queue(
                        1, &[], true, None, Some("local"), None, None, None, &["cas-retry".into()],
                    ).unwrap();
                }
            }
            let runtime = crate::cloud::peer_mailbox::PeerMailboxRuntime::start(&root, "local").unwrap();
            tokio::task::spawn_blocking(move || runtime.tick_blocking()).await.unwrap();
            let status = crate::cloud::peer_mailbox::outbox_status_text(&root, "peer-outbox:1").unwrap().unwrap();
            if case.ends_with("revalidation-error") {
                let ordinary = crate::cloud::peer_mailbox::outbox_status_text(&root, "peer-outbox:2").unwrap().unwrap();
                assert!(ordinary.contains(": sent"), "one bad route must not block ordinary peer retries: {ordinary}");
                assert!(status.contains("retrying") && status.contains("attempts: 1"), "bad route must remain pending: {status}");
                assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages").count(), 1);
                continue;
            }
            assert!(status.contains("abandoned"), "{case}: cancel eagerly without another spawn or due retry: {status}");
            let notes = crate::store::open_task_store(&root).unwrap().get("cas-retry").unwrap().notes;
            assert!(notes.contains(EXPIRED_MARKER), "{case}");
            if case == "interrupted-cancel" { assert!(notes.contains("cause=staffed_locally"), "{notes}"); }
            assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages").count(), 1, "{case}: no obsolete retry may send");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_d1fe_routes_admission_overflow_once_and_preserves_local_fallbacks() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        let root = crate::store::init_cas_dir(env.home()).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
        let cloud = crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("synthetic-test-token".into()),
            ..Default::default()
        };
        cloud.save_to_cas_dir(&root).unwrap();
        let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
        sender.role = cas_types::AgentRole::Supervisor;
        sender.factory_session = Some("local-factory".into());
        sender.metadata.insert("hostname".into(), "local".into());
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&sender)
            .unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let sample_only = |age| {
            let mut row = peer("best", 3, 4.0, age);
            row["last_heartbeat"] = Utc::now().to_rfc3339().into();
            row
        };
        let mut teammate = peer("best", 3, 4.0, 0);
        teammate["user_id"] = "other-owner".into();
        let mut unknown_owner = peer("best", 3, 4.0, 0);
        unknown_owner.as_object_mut().unwrap().remove("user_id");
        // The peer's newest pull predates Cloud's acceptance of the task.
        let mut behind = peer("lagging", 3, 4.0, 0);
        let mut capacity: serde_json::Value =
            serde_json::from_str(behind["metadata"][CAPACITY_META].as_str().unwrap()).unwrap();
        capacity["pulled_at"] = (Utc::now() - Duration::hours(2)).to_rfc3339().into();
        behind["metadata"][CAPACITY_META] = capacity.to_string().into();
        // cas-23a6: the routed task's notes alone exceed Cloud's body cap.
        let long_notes = "qa impact row\n".repeat(5_000);
        for (case, peers, off, note, expect_route) in [
            (
                "fresh",
                vec![
                    peer("few", 1, 1.0, 0),
                    peer("busy", 3, 8.0, 0),
                    peer("best", 3, 4.0, 0),
                ],
                false,
                long_notes.as_str(),
                true,
            ),
            ("absent", vec![], false, "", false),
            ("stale", vec![peer("best", 3, 4.0, 91)], false, "", false),
            ("future", vec![peer("best", 3, 4.0, -30)], false, "", false),
            ("old-sample", vec![sample_only(91)], false, "", false),
            ("future-sample", vec![sample_only(-30)], false, "", false),
            ("saturated", vec![peer("best", 0, 4.0, 0)], false, "", false),
            (
                "saturated-and-stale",
                vec![peer("busy", 0, 4.0, 0), peer("best", 3, 4.0, 91)],
                false,
                "",
                false,
            ),
            ("healthy", vec![peer("best", 3, 4.0, 0)], false, "", false),
            ("off", vec![peer("best", 3, 4.0, 0)], true, "", false),
            ("teammate", vec![teammate], false, "", false),
            ("unknown-owner", vec![unknown_owner], false, "", false),
            ("behind", vec![behind], false, "", false),
            ("unpushed", vec![peer("caught-up", 3, 4.0, 0)], false, "", false),
            (
                "pingpong",
                vec![peer("best", 3, 4.0, 0)],
                false,
                "build-route:github.com/acme/widgets:cas-pingpong from another-machine",
                false,
            ),
        ] {
            server.reset().await;
            Mock::given(method("GET"))
                .and(path("/api/agents"))
                .respond_with(ResponseTemplate::new(200).set_body_json(directory(peers)))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/api/peer-messages"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"id": format!("message-{case}"), "status": "queued"}),
                ))
                .mount(&server)
                .await;
            let mut task = cas_types::Task::new(format!("cas-{case}"), "Compile change".into());
            task.description = "Full task description".into();
            task.notes = note.into();
            tasks.add(&task).unwrap();
            if case != "unpushed" { synced(&root, &task.id); }
            let config: crate::config::Config =
                toml::from_str(&format!("[factory]\nauto_route_builds = {}\n", !off)).unwrap();
            let config = config.factory();
            let guard = if case == "healthy" {
                crate::factory_build_guard::evaluate(8, Some(1.0), 0, 1, 5)
            } else {
                crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5)
            };
            let (root_copy, sender_copy, id) = (root.clone(), sender.clone(), task.id.clone());
            let outcome = tokio::task::spawn_blocking(move || {
                route(
                    &root_copy,
                    &sender_copy,
                    &id,
                    Some("Supervisor full brief"),
                    &sonnet_high(),
                    &config,
                    &guard,
                )
            })
            .await
            .unwrap();
            let expect_stale_refusal =
                matches!(case, "stale" | "old-sample" | "saturated-and-stale");
            assert_eq!(outcome.is_err(), expect_stale_refusal, "{case}: {outcome:?}");
            if let Err(refusal) = &outcome {
                let candidate = format!("{0}@{0}", "best");
                assert!(refusal.contains(&candidate), "{refusal}");
                let age = refusal.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<i64>().ok()).max().unwrap();
                assert!((91..91 + 60).contains(&age), "{refusal}");
            }
            let outcome = outcome.unwrap_or(None);
            assert_eq!(outcome.is_some(), expect_route, "{case}: {outcome:?}");
            if let Some(receipt) = outcome {
                assert!(
                    receipt.contains("best")
                        && receipt.contains("3 free slots")
                        && receipt.contains("0.50"),
                    "{receipt}"
                );
                let updated = tasks.get(&task.id).unwrap();
                assert!(updated.assignee.is_none());
                assert!(updated.notes.contains("build-route:") && updated.notes.contains("best"));
                let noted = updated.notes.lines().find_map(|line| {
                    serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
                }).unwrap();
                assert_eq!(noted.recipe, sonnet_high(), "{case}: BUILD_ROUTE note carries the recipe");
                let (root_copy, sender_copy, id) = (root.clone(), sender.clone(), task.id.clone());
                tokio::task::spawn_blocking(move || {
                    route(
                        &root_copy,
                        &sender_copy,
                        &id,
                        None,
                        &Recipe::default(),
                        &Default::default(),
                        &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
                    )
                })
                .await
                .unwrap()
                .unwrap();
            }
            let sends = server
                .received_requests()
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages")
                .collect::<Vec<_>>();
            assert_eq!(
                sends.len(),
                usize::from(expect_route),
                "{case}: no duplicate route"
            );
            if expect_route {
                let body: serde_json::Value = serde_json::from_slice(&sends[0].body).unwrap();
                assert_eq!(body["recipient_agent_id"], "best");
                let text = body["body"].as_str().unwrap();
                assert!(text.chars().count() <= crate::cloud::peer_mailbox::CLOUD_BODY_MAX_CHARS);
                assert!(text.contains(&task.id));
                assert!(
                    body["body"]
                        .as_str()
                        .unwrap()
                        .contains("Full task description")
                );
                assert!(
                    body["body"]
                        .as_str()
                        .unwrap()
                        .contains("Supervisor full brief")
                );
                assert!(body["body"].as_str().unwrap().contains("ask"));
                for value in ["claude", "claude-sonnet-5-5", "high"] {
                    assert!(text.contains(value), "{case}: route brief carries {value}");
                }
                assert_eq!(
                    body["dedupe_key"],
                    format!("build-route:{REPO}:{}", task.id)
                );
            } else {
                assert_eq!(tasks.get(&task.id).unwrap().notes, note);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_d1fe_only_spawn_routes_and_receiver_preserves_spawn_recipe_gh_2419() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        if std::env::var_os("ROUTED_RECIPE_CHILD").is_none() {
            let bin = tempfile::tempdir().unwrap();
            let claude = bin.path().join("claude");
            std::fs::write(&claude, "#!/bin/sh\nprintf '%s\\n' '{\"loggedIn\":true}'\n").unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            let paths = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
            let name = "factory_build_routing::tests::cas_d1fe_only_spawn_routes_and_receiver_preserves_spawn_recipe_gh_2419";
            let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env("PATH", paths).env("ROUTED_RECIPE_CHILD", "1").output().unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr));
            crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), name);
            return;
        }
        use crate::mcp::tools::{TaskCreateRequest, TaskUpdateRequest};
        use crate::mcp::{CasCore, CasService};
        use cas_mcp::FactoryRequest;
        use rmcp::handler::server::wrapper::Parameters;
        use rmcp::model::ErrorCode;
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        env.set("CAS_FACTORY_BUILD_GUARD", "on");
        env.set("CAS_FACTORY_MODE", "1");
        let repo = env.home().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--initial-branch=main"]);
        git(&["config", "user.name", "Routing fixture"]);
        git(&["config", "user.email", "routing@example.test"]);
        std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        git(&["add", "tracked.txt"]);
        git(&["commit", "-m", "base"]);
        git(&["branch", "factory/idle"]);
        std::fs::write(repo.join("tracked.txt"), "new main\n").unwrap();
        git(&["commit", "-am", "advance target"]);
        git(&["checkout", "factory/idle"]);
        let root = crate::store::init_cas_dir(&repo).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
        let mut config = crate::config::Config::load(&root).unwrap();
        config.set("factory.max_concurrent_builders", "1").unwrap();
        config.set("factory.stale_threshold_commits", "1").unwrap();
        config.save(&root).unwrap();
        let slots = root.join("worker-check-slots");
        std::fs::create_dir_all(&slots).unwrap();
        let occupied = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(slots.join("slot-0.lock"))
            .unwrap();
        fs2::FileExt::lock_exclusive(&occupied).unwrap();
        crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("synthetic-test-token".into()),
            ..Default::default()
        }
        .save_to_cas_dir(&root)
        .unwrap();
        let linux = peer_on_platform("best", 3, 4.0, 0, Some("linux"));
        let unknown = peer("unknown", 2, 3.0, 0);
        let mac_available = Arc::new(AtomicBool::new(false));
        let directory_has_mac = mac_available.clone();
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(move |_: &wiremock::Request| {
                let mut peers = vec![linux.clone(), unknown.clone()];
                if directory_has_mac.load(Ordering::Relaxed) {
                    peers.push(peer_on_platform("mac", 1, 6.0, 0, Some("macos")));
                }
                ResponseTemplate::new(200).set_body_json(directory(peers))
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id":"route-receipt", "status":"queued"})),
            )
            .mount(&server)
            .await;
        let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
        sender.role = cas_types::AgentRole::Supervisor;
        sender.factory_session = Some("local-factory".into());
        sender.machine_id = Some("sender-machine".into());
        let mut worker = cas_types::Agent::new("idle-worker".into(), "idle".into());
        worker.role = cas_types::AgentRole::Worker;
        worker.status = cas_types::AgentStatus::Idle;
        worker.factory_session = sender.factory_session.clone();
        worker
            .metadata
            .insert("clone_path".into(), repo.to_string_lossy().into_owned());
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.register(&sender).unwrap();
        agents.register(&worker).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing(sender.id.clone());
        let tasks = core.open_task_store().unwrap();
        for action in ["update", "create", "mac-unavailable", "wrong-local", "mac-peer", "spawn"] {
            mac_available.store(action == "mac-peer", Ordering::Relaxed);
            let id = format!("cas-{action}");
            let title = match action {
                "mac-unavailable" | "mac-peer" => "macOS: peer mailbox test fails (/var vs /private/var)".to_string(),
                "wrong-local" if cfg!(target_os = "macos") => "Linux-only: worker spawn".to_string(),
                "wrong-local" => "macOS-only: worker spawn".to_string(),
                _ => format!("Overflow {action}"),
            };
            if action != "create" {
                let mut task = cas_types::Task::new(id.clone(), title.clone());
                task.risk = vec![cas_types::TaskRisk::Platform];
                task.deliverables.work_target = Some(cas_types::WorkTarget {
                    repo_selector: format!("project:{REPO}"),
                    target_branch: "main".into(),
                });
                tasks.add(&task).unwrap();
                synced(&root, &id);
            }
            let result = match action {
                "update" => {
                    let req: TaskUpdateRequest =
                        serde_json::from_value(serde_json::json!({"id":id, "assignee":"idle"}))
                            .unwrap();
                    core.cas_task_update(Parameters(req)).await
                }
                "create" => {
                    // Public create has no explicit target; use a current
                    // checkout. The update row exercises the stale idle
                    // worker with its declared main target unchanged.
                    git(&["checkout", "main"]);
                    let req: TaskCreateRequest = serde_json::from_value(serde_json::json!({"title":"Overflow create", "assignee":"idle", "risk":"none"})).unwrap();
                    core.cas_task_create(Parameters(req)).await
                }
                _ => {
                    #[cfg(feature = "mcp-proxy")]
                    let service = CasService::new(core.clone(), None);
                    #[cfg(not(feature = "mcp-proxy"))]
                    let service = CasService::new(core.clone());
                    let ctx = crate::ops::fleet::FleetContext {
                        factory_session: sender.factory_session.clone(),
                        owned_workers: None,
                        supervisor_authorized: true,
                        requester_from_env: true,
                    };
                    let req: FactoryRequest = serde_json::from_value(
                        serde_json::json!({"action":"spawn_workers", "task_id":id,
                            "force":action == "wrong-local",
                            "cli":"claude", "model":"claude-sonnet-5-5", "effort":"high"}),
                    )
                    .unwrap();
                    service.factory_spawn_workers_in(&ctx, req).await
                }
            };
            if matches!(action, "mac-unavailable" | "wrong-local") {
                assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_REQUEST, "{action}");
                let refused = tasks.get(&id).unwrap();
                assert!(refused.assignee.is_none() && !has_route(&refused), "{action}");
                tasks.delete(&id).unwrap();
                continue;
            }
            if action == "mac-peer" {
                result.unwrap();
                assert!(tasks.get(&id).unwrap().assignee.is_none());
                tasks.delete(&id).unwrap();
                continue;
            }
            result.unwrap();
            let routed = tasks
                .list(None)
                .unwrap()
                .into_iter()
                .find(|task| task.title == title)
                .unwrap();
            assert_eq!(
                routed.assignee.as_deref(),
                if action == "spawn" {
                    None
                } else {
                    Some("idle")
                },
                "{action}"
            );
            assert_eq!(has_route(&routed), action == "spawn");
            if action == "spawn" {
                let plan = routed.notes.lines().find_map(|line| {
                    serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
                }).unwrap();
                assert_eq!(plan.recipe, sonnet_high());
                env.set("CAS_FACTORY_BUILD_GUARD", "off");
                let receiver_repo = env.home().join("receiver");
                std::fs::create_dir_all(&receiver_repo).unwrap();
                let receiver_root = crate::store::init_cas_dir(&receiver_repo).unwrap();
                let mut config = crate::config::Config::load(&receiver_root).unwrap();
                config.set("llm.worker.harness", "claude").unwrap();
                config.set("llm.worker.model", "claude-opus-4-8").unwrap();
                config.save(&receiver_root).unwrap();
                crate::store::open_task_store(&receiver_root).unwrap().add(&routed).unwrap();
                let receiver = CasCore::with_daemon(receiver_root.clone(), None, None);
                #[cfg(feature = "mcp-proxy")]
                let service = CasService::new(receiver, None);
                #[cfg(not(feature = "mcp-proxy"))]
                let service = CasService::new(receiver);
                let ctx = crate::ops::fleet::FleetContext::operator("receiver-factory");
                let queue = crate::store::open_spawn_queue_store(&receiver_root).unwrap();
                for overrides in [serde_json::json!({"model":"claude-opus-4-8"}),
                    serde_json::json!({"workers":r#"[{"effort":"low"}]"#})] {
                    let mut request = serde_json::json!({"action":"spawn_workers", "task_id":id});
                    request.as_object_mut().unwrap().extend(overrides.as_object().unwrap().clone());
                    let error = service.factory_spawn_workers_in(&ctx,
                        serde_json::from_value(request).unwrap()).await.unwrap_err();
                    assert_eq!(error.data.unwrap()["code"], RecipeMismatch::CODE);
                    assert_eq!(queue.pending_count().unwrap(), 0);
                }
                service.factory_spawn_workers_in(&ctx, serde_json::from_value(
                    serde_json::json!({"action":"spawn_workers", "task_id":id})).unwrap()).await.unwrap();
                let rows = queue.peek(10).unwrap();
                assert_eq!(rows.len(), 1);
                let spec: cas_mux::WorkerSpec = serde_json::from_str(
                    rows[0].worker_spec.as_deref().unwrap()).unwrap();
                assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
                assert_eq!(spec.model.as_deref(), Some("claude-sonnet-5-5"));
                assert_eq!(spec.effort, Some(cas_mux::Effort::High));
                assert_eq!(rows[0].task_id.as_deref(), Some(id.as_str()));
            }
            tasks.delete(&routed.id).unwrap();
        }
        assert_eq!(
            crate::store::open_spawn_queue_store(&root)
                .unwrap()
                .pending_count()
                .unwrap(),
            0
        );
        let sends = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages")
            .map(|r| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["recipient_agent_id"].clone())
            .collect::<Vec<_>>();
        assert_eq!(sends, ["mac", "best"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_d1fe_expired_and_disabled_routes_release_local_admission() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        for case in [
            "absent",
            "stale-sample",
            "old-route",
            "disabled",
        ] {
            server.reset().await;
            let project = env.home().join(case);
            std::fs::create_dir_all(&project).unwrap();
            let root = crate::store::init_cas_dir(&project).unwrap();
            crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
            crate::cloud::CloudConfig {
                endpoint: server.uri(),
                token: Some("test-token".into()),
                ..Default::default()
            }
            .save_to_cas_dir(&root)
            .unwrap();
            let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
            sender.role = cas_types::AgentRole::Supervisor;
            sender.factory_session = Some("local".into());
            crate::store::open_agent_store(&root)
                .unwrap()
                .register(&sender)
                .unwrap();
            Mock::given(method("GET"))
                .and(path("/api/agents"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(directory(vec![peer("best", 3, 4.0, 0)])),
                )
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/api/peer-messages"))
                .respond_with(
                    ResponseTemplate::new(503)
                        .set_body_json(serde_json::json!({"id": "sent", "status": "queued"})),
                )
                .mount(&server)
                .await;
            let tasks = crate::store::open_task_store(&root).unwrap();
            tasks
                .add(&cas_types::Task::new(
                    "cas-release".into(),
                    "Release expired route".into(),
                ))
                .unwrap();
            synced(&root, "cas-release");
            let invoke = |root: std::path::PathBuf, sender: cas_types::Agent, off: bool| {
                tokio::task::spawn_blocking(move || {
                    let config = crate::config::FactoryConfig {
                        auto_route_builds: !off,
                        ..Default::default()
                    };
                    route(
                        &root,
                        &sender,
                        "cas-release",
                        None,
                        &Recipe::default(),
                        &config,
                        &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
                    )
                })
            };
            let initial = invoke(root.clone(), sender.clone(), false).await.unwrap();
            assert!(initial.is_err());
            if case == "old-route" {
                let mut task = tasks.get("cas-release").unwrap();
                task.notes = task
                    .notes
                    .lines()
                    .map(|line| {
                        if let Some(json) = line.strip_prefix(ROUTE_MARKER) {
                            let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
                            value["created_at"] =
                                (Utc::now() - Duration::minutes(16)).to_rfc3339().into();
                            format!("{ROUTE_MARKER}{value}")
                        } else {
                            line.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                tasks.update(&task).unwrap();
            }
            server.reset().await;
            let mut remote = peer("best", 3, 4.0, if case == "stale-sample" { 91 } else { 0 });
            remote["last_heartbeat"] = Utc::now().to_rfc3339().into();
            let peers = if case == "absent" {
                vec![]
            } else {
                vec![remote]
            };
            Mock::given(method("GET"))
                .and(path("/api/agents"))
                .respond_with(ResponseTemplate::new(200).set_body_json(directory(peers)))
                .mount(&server)
                .await;
            let result = invoke(root.clone(), sender, case.ends_with("disabled"))
                .await
                .unwrap()
                .unwrap();
            assert!(
                result.is_none(),
                "{case}: route must release instead of replay: {result:?}"
            );
            let updated = tasks.get("cas-release").unwrap();
            assert!(updated.notes.lines().any(|line| line.starts_with(EXPIRED_MARKER)), "{case}");
            assert!(updated.assignee.is_none());
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            let state: String = conn.query_row("SELECT state FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
            assert_eq!(state, "abandoned", "{case}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_d1fe_bursts_route_to_each_peer_at_most_once_per_window() {
        let server = MockServer::start().await;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        let root = crate::store::init_cas_dir(env.home()).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
        crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        }
        .save_to_cas_dir(&root)
        .unwrap();
        let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
        sender.role = cas_types::AgentRole::Supervisor;
        sender.factory_session = Some("local".into());
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&sender)
            .unwrap();
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![
                peer("best", 3, 4.0, 0),
                peer("other", 2, 1.0, 0),
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id": "sent", "status": "queued"})),
            )
            .mount(&server)
            .await;
        for (id, recipient) in [
            ("cas-first", Some("best@best")),
            ("cas-second", Some("other@other")),
            ("cas-third", None),
        ] {
            crate::store::open_task_store(&root)
                .unwrap()
                .add(&cas_types::Task::new(id.into(), "Burst task".into()))
                .unwrap();
            synced(&root, id);
            let (root, sender) = (root.clone(), sender.clone());
            let result = tokio::task::spawn_blocking(move || {
                route(
                    &root,
                    &sender,
                    id,
                    None,
                    &Recipe::default(),
                    &Default::default(),
                    &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
                )
            })
            .await
            .unwrap()
            .unwrap();
            match recipient {
                Some(recipient) => assert!(
                    result
                        .as_deref()
                        .is_some_and(|text| text.contains(recipient)),
                    "{id}: {result:?}"
                ),
                None => assert!(result.is_none(), "{id}: {result:?}"),
            }
        }
        // A caller that passed selection before another spawn committed must
        // still lose at the durable outbox's atomic cooldown check.
        let sent = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .find(|request| request.method == "POST" && request.url.path() == "/api/peer-messages")
            .unwrap();
        let mut raced: crate::cloud::peer_mailbox::PeerSend =
            serde_json::from_slice(&sent.body).unwrap();
        raced.dedupe_key = format!("build-route:{REPO}:cas-raced");
        let error = tokio::task::spawn_blocking(move || {
            crate::cloud::peer_mailbox::send_build_route(&root, raced, "best@best")
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(
                error,
                crate::cloud::peer_mailbox::PeerSendError::BuildRouteCooldown(_)
            ),
            "{error}"
        );
    }
}
