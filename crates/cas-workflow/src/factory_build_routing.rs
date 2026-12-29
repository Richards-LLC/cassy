//! Build admission overflow uses the existing peer directory and mailbox.
use crate::cloud::peers::{PeerDiscovery, discover_peers};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use crate::host::Application;

pub struct RoutingSession {
    pub name: String,
    pub project_dir: Option<String>,
    pub workers: Vec<(String, Option<u32>)>,
}

pub trait BuildRoutingHooks {
    fn sessions(&self) -> Result<Vec<RoutingSession>, String>;
    fn worker_spec(&self, root: &Path, recipe: &Recipe) -> Result<String, String>;
}

pub const CAPACITY_META: &str = "build_capacity_v1";
pub const ROUTE_MARKER: &str = "BUILD_ROUTE: ";
const FRESH_SECS: i64 = 90;
/// A spawn that has not registered holds its worker slot for this long; a
/// request its daemon abandoned then frees it.
pub const SPAWN_IN_FLIGHT_MINUTES: i64 = 30;
pub const ROUTE_LIFETIME_SECS: i64 = 15 * 60;
pub const EXPIRED_MARKER: &str = "BUILD_ROUTE_EXPIRED: ";
const UNSTAFFED_CAUSE: &str = "unstaffed_delivery";
const DEPARTED_CAUSE: &str = "peer departed or capacity is stale";
const SPAWN_BRIEF_MARKER: &str = "📌 SPAWN BRIEF ";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildCapacity {
    pub observed_at: DateTime<Utc>,
    pub free_slots: usize,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub live_workers: Option<usize>,
    #[serde(default)]
    pub max_workers: Option<usize>,
    /// Live workers of this project's own clone (cas-2f10).
    #[serde(default)]
    pub project_workers: Option<usize>,
    /// When `project_workers` last fell to zero, as this daemon saw it.
    #[serde(default)]
    pub idle_since: Option<DateTime<Utc>>,
    /// Workers this project can still start here: the smaller of the
    /// machine's and the project's remaining worker limits (cas-2f10). Builder
    /// load is `free_slots`.
    #[serde(default)]
    pub worker_slots: Option<usize>,
    pub load_1m: Option<f64>,
    pub cpu_count: usize,
    pub cpu_psi_avg10: Option<f64>,
    pub memory_psi_avg10: Option<f64>,
    /// This store's newest Cloud pull: a routed task must be older.
    #[serde(default)]
    pub pulled_at: Option<DateTime<Utc>>,
}

/// Presence samples the existing guard; pressured hosts advertise no capacity.
pub fn publish_capacity(root: &Path, agent: &mut cas_types::Agent) {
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
            sample.project_workers = Some(workers.project_workers);
            sample.idle_since = idle_since(root, workers.project_workers == 0, sample.observed_at);
            sample.worker_slots = Some(workers.remaining(&config));
            sample.free_slots = sample.free_slots.min(workers.remaining(&config));
        }
        Err(_) => sample.free_slots = 0,
    }
    if let Ok(value) = serde_json::to_string(&sample) {
        agent.metadata.insert(CAPACITY_META.into(), value);
    }
}

/// cas-2f10: when this project's worker count last fell to zero, as this
/// process saw it. A restart starts a new idle episode.
fn idle_since(root: &Path, idle: bool, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    static SINCE: std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, DateTime<Utc>>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let mut since = SINCE.lock().unwrap_or_else(|error| error.into_inner());
    if !idle {
        since.remove(root);
        return None;
    }
    Some(*since.entry(root.to_path_buf()).or_insert(now))
}

/// Machine-wide live and starting workers, keyed by project so every surface that states
/// the limit can also say whose workers fill it. Workers whose only task awaits
/// a merge verdict are idle by design: they are counted apart and fill no slot.
#[derive(Debug, Default)]
pub struct LiveWorkers {
    by_project: std::collections::BTreeMap<String, usize>,
    project_workers: usize,
    pub parked: usize,
    /// Counted workers whose spawn is still queued or booting.
    starting: usize,
}

impl LiveWorkers {
    pub fn total(&self) -> usize {
        self.by_project.values().sum()
    }

    pub fn remaining(&self, config: &crate::config::Config) -> usize {
        config.machine_max_workers().saturating_sub(self.total()).min(
            config.project_max_workers().map_or(usize::MAX, |limit| limit.saturating_sub(self.project_workers)),
        )
    }

    pub fn refusal(&self, config: &crate::config::Config, requested: usize) -> Option<String> {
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
    pub fn render(&self, config: &crate::config::Config) -> String {
        let projects = self.by_project.iter()
            .map(|(project, count)| format!("{project} {count}"))
            .collect::<Vec<_>>();
        let breakdown = if projects.is_empty() { String::new() } else { format!(": {}", projects.join(", ")) };
        let project = config.project_max_workers().map(|limit| format!("; project {}/{limit}", self.project_workers))
            .unwrap_or_default();
        let parked = if self.parked == 0 { String::new() } else { format!("; {} parked awaiting merge", self.parked) };
        let starting = if self.starting == 0 { String::new() } else { format!("; {} of these still starting", self.starting) };
        format!("{}/{} live on this machine{breakdown}{project}{starting}{parked}", self.total(), config.machine_max_workers())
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
#[cfg(any(test, feature = "test-support"))]
pub fn live_worker_count(root: &Path) -> Result<usize, String> {
    live_workers(root).map(|workers| workers.total())
}

/// Queued and booting spawns hold their slot, so a second spawn cannot take it
/// before the first worker registers.
pub fn live_workers(root: &Path) -> Result<LiveWorkers, String> {
    worker_census(root, true)
}

fn worker_census(root: &Path, count_local_starting: bool) -> Result<LiveWorkers, String> {
    use std::collections::{HashMap, HashSet};
    let sessions = Application.sessions()?;
    let project_root = root.canonicalize().map_err(|error| error.to_string())?;
    let mut roots = HashSet::from([project_root.clone()]);
    let mut session_projects = HashMap::new();
    for session in &sessions {
        if let Some(project) = session.project_dir.as_deref()
            && let Ok(root) = crate::store::find_cas_root_ignoring_env(Path::new(project))
        {
            let root = root.canonicalize().map_err(|error| error.to_string())?;
            session_projects.insert(session.name.clone(), (project_label(&root), root == project_root, root.display().to_string()));
            roots.insert(root);
        }
    }
    let machine = cas_types::Agent::get_or_generate_machine_id();
    let mut workers = HashMap::new();
    let mut starting = 0;
    let since = Utc::now() - chrono::Duration::minutes(SPAWN_IN_FLIGHT_MINUTES);
    for root in roots {
        let agents = crate::store::open_agent_store(&root).map_err(|error| error.to_string())?;
        let tasks = crate::store::open_task_store_local(&root).ok();
        for agent in agents.list(None).map_err(|error| error.to_string())? {
            if agent.machine_id.as_deref().is_none_or(|id| id == machine)
                && cas_runtime::agent_liveness::is_live_factory_worker(&agent)
            {
                let parked = tasks.as_deref().is_some_and(|tasks| is_parked(tasks, &agent));
                workers.insert(
                    (agent.factory_session.unwrap_or_else(|| root.display().to_string()), agent.name),
                    (project_label(&root), root == project_root, parked),
                );
            }
        }
        // enqueue_ready_workers subtracts its own queue inside the write transaction.
        // Other projects' starting workers always reserve machine slots here.
        if count_local_starting || root != project_root {
            let queue = crate::store::open_spawn_queue_store(&root).map_err(|error| error.to_string())?;
            for (session, name) in queue.starting_workers(since).map_err(|error| error.to_string())? {
                let unscoped = (root.display().to_string(), name);
                if workers.contains_key(&unscoped) { continue; }
                let key = (session.unwrap_or(unscoped.0), unscoped.1);
                workers.entry(key).or_insert_with(|| {
                    starting += 1;
                    (project_label(&root), root == project_root, false)
                });
            }
        }
    }
    // A real pane process covers the registration gap; dead metadata names do not.
    for session in sessions {
        let (label, local, root) = session_projects.get(&session.name).cloned()
            .unwrap_or_else(|| (session.name.clone(), false, String::new()));
        for (name, pid) in session.workers {
            // A worker that registered without a session is already counted under its root.
            if pid.is_some_and(cas_runtime::process_liveness::pid_alive)
                && !workers.contains_key(&(root.clone(), name.clone()))
            {
                workers.entry((session.name.clone(), name)).or_insert_with(|| (label.clone(), local, false));
            }
        }
    }
    let mut live = LiveWorkers { starting, ..Default::default() };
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
pub struct Recipe {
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
    pub fn from_request(req: &cas_mcp::FactoryRequest) -> Self {
        Self { cli: req.cli.clone(), model: req.model.clone(), effort: req.effort.clone(), lane: req.lane.clone() }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The queued `WorkerSpec` for staffing this recipe locally; `None` for an
    /// empty recipe, which the session default already serves.
    fn worker_spec(&self, root: &Path) -> Result<Option<String>, String> {
        if self.is_empty() { return Ok(None); }
        Application.worker_spec(root, self).map(Some)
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
pub struct RoutePlan {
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
    pub recipe: Recipe,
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

pub fn has_route(task: &cas_types::Task) -> bool {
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
pub fn routed_from(task: &cas_types::Task) -> Option<String> {
    task.notes.lines().rev().find_map(|line| {
        serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
    }).map(|plan| plan.source_machine_id)
}

#[derive(Debug, PartialEq, Eq)]
pub struct RecipeMismatch {
    pub task_id: String,
    pub field: &'static str,
    pub slot: Option<usize>,
    pub routed: String,
    pub requested: String,
    recipe: Recipe,
}

impl RecipeMismatch {
    pub const CODE: &'static str = "routed_recipe_mismatch";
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

pub fn apply_route_recipe(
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
pub fn platform_prefix_warning(title: &str, risks: &[cas_types::TaskRisk]) -> Option<String> {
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

pub fn ensure_local_platform(task: &cas_types::Task) -> Result<(), String> {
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

/// A spawn reserves its tasks before registration. Bound worker queues keep
/// their reservations after the spawn request has been processed.
pub(crate) fn queued_tasks(root: &Path, handoff: Option<(&str, &str)>) -> anyhow::Result<std::collections::HashSet<String>> {
    crate::store::open_spawn_queue_store(root)?;
    cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(root)?;
    let conn = rusqlite::Connection::open(root.join("cas.db"))?;
    cas_store::shared_db::install_busy_handler(&conn)?;
    let mut query = conn.prepare(
        "WITH pending AS (
            SELECT id, task_id FROM spawn_queue WHERE action='spawn'
            AND (processed_at IS NULL OR COALESCE(spawn_state,'queued') IN ('queued','provisioning','launched'))
         )
         SELECT task_id FROM pending WHERE task_id IS NOT NULL
         UNION ALL SELECT j.value FROM pending p JOIN spawn_task_queues q ON q.request_id=p.id,
             json_each(q.task_ids) j
         UNION ALL SELECT json_extract(w.state,'$.current_task') FROM worker_task_queues w
             WHERE json_extract(w.state,'$.current_task') IS NOT NULL
             AND NOT (w.revision=1 AND COALESCE((
                 SELECT s.spawn_state FROM spawn_task_queues q JOIN spawn_queue s ON s.id=q.request_id
                 WHERE q.bound_worker=w.worker_name AND s.factory_session=w.factory_session
                   AND s.task_id=json_extract(w.state,'$.current_task')
                 ORDER BY s.id DESC LIMIT 1
             ),'queued') IN ('failed','stopped'))
         UNION ALL SELECT j.value FROM worker_task_queues w, json_each(w.state,'$.pending') j
             WHERE NOT (w.factory_session IS ?1 AND w.worker_name IS ?2 AND j.key=0)",
    )?;
    let params = [handoff.map(|q| q.0), handoff.map(|q| q.1)];
    Ok(query.query_map(params, |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Peer delivery needs current eligibility, but no free slot on the sender.
fn can_route(root: &Path, id: &String) -> Result<bool, String> {
    let plan = crate::start_advice::staffing_plan(root, std::slice::from_ref(id))
        .map_err(|error| error.to_string())?;
    Ok(!plan.start.is_empty() || plan.waits.iter().any(|(_, on, _)| on == "capacity"))
}

/// Revalidate unsent asks at mailbox duty, independently of another spawn.
pub fn reconcile_retry(root: &Path, sender: &str, key: &str, send_failed: bool) -> Result<bool, String> {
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
    let cause = if send_failed { "send_failed" }
        else if !enabled { "routing_disabled" }
        else if !platform_matches(required_platform(&expected), plan.recipient_platform.as_deref()) { "platform_mismatch" }
        else if expected.assignee.is_some() { "staffed_locally" }
        else if !can_route(root, &expected.id)? { "no_longer_ready" }
        else if recipient_departed(root, sender, &plan) { DEPARTED_CAUSE }
        else { return Ok(false) };
    let mut task = expected.clone();
    if !expire(root, &mut task, &plan, cause)? { return Ok(false); }
    tasks.update_if_current(&task, &expected).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Whether `plan`'s recipient is gone or its presence stale, the rule
/// [`route`] retires an accepted ask by. Without a directory answer the
/// route's own observation decides, and one older than [`FRESH_SECS`] is stale.
fn recipient_departed(root: &Path, sender: &str, plan: &RoutePlan) -> bool {
    let now = Utc::now();
    match discover_peers(root, Some(sender)) {
        Ok(PeerDiscovery::Found { peers, .. }) => peers.iter().find(|peer| peer.agent_id == plan.recipient_agent_id)
            .is_none_or(|peer| presence_stale(peer, now)),
        _ => plan.observed_at.is_none_or(|at| now.signed_duration_since(at).num_seconds() > FRESH_SECS),
    }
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

/// Slots before `enqueue_ready_workers` subtracts local reservations. Unknown is full.
fn free_worker_slots(root: &Path) -> usize {
    let config = crate::config::Config::load(root).unwrap_or_default();
    let guard = crate::factory_build_guard::inspect_capacity(root, &config.factory());
    if !guard.for_implementation().violations().is_empty() {
        return 0;
    }
    worker_census(root, false).map(|workers| workers.remaining(&config)).unwrap_or(0)
}

/// Settle an accepted ask nobody staffed, at its lifetime or on the
/// receiver's refusal (`refused_by` = refusing agent and the ask it answers).
/// Retire it, then re-route or queue a local worker; with no slot the task
/// waits for local admission. False: retry later (project hold).
pub fn reclaim(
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
    // Retirement ends peer ownership, not a dependency or hold added in flight.
    // A full local machine can still route eligible work to another host.
    if !can_route(root, &task.id)? {
        return Ok(true);
    }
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
    if crate::start_advice::local_plan(root, std::slice::from_ref(&task.id))
        .map_err(|error| error.to_string())?.start.is_empty() { return Ok(true); }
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
    let worker_ready = platform_matches(required, Some(std::env::consts::OS))
        && guard.violations().is_empty()
        && live_workers(root)?.remaining(&limits) > 0;
    // Prefer a ready peer as before, but a stale peer need not block local coding.
    let local_ready = worker_ready && !guard.builder_deferred;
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
        return ensure_local_platform(task).map(|()| None);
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
        // This host may still fit: local admission then names its own capacity reason.
        ensure_local_platform(task)?;
        if unsynced || worker_ready { return Ok(None); }
        // cas-25ad: a peer that is not live (no heartbeat within
        // PEER_LIVE_SECS, the peers card's test) is gone, not late: it is
        // skipped and local admission decides. Dec 16 three spawns were
        // refused for a peer last seen 1,131 to 11,595 s earlier.
        if let Some(peer) = peers
            .iter()
            .filter(|peer| remote(peer) && peer.live && presence_stale(peer, now))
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

pub fn route(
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
                            !cas_runtime::agent_liveness::has_live_assignee(&rows, assignee)))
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
                    expire(root, task, plan, DEPARTED_CAUSE)?;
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
}
