//! Project crown (cas-4139): one supervisor leads a project at a time.
//!
//! The crown is a Cloud task claim on a project-scoped opaque key, renewed by
//! its holder's heartbeat. Cloud grants it to one claimant at a time and
//! frees it when the holder stops renewing for [`CROWN_SECS`], so the next
//! supervisor online takes it and a returning holder finds it taken.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::CloudConfig;
use crate::error::CasError;
use crate::types::{AgentRole, AgentStatus, ClaimResult, TaskLease};

use transport::{Reason, holder_of};
pub use transport::HttpCrown;

pub const CROWN_SECS: u32 = 900;
const CROWN_KEY: &str = "crown";
const CACHE_FILE: &str = "crown.json";
const SILENT_AFTER_SECS: i64 = 240;

/// The supervisor holding the crown, as Cloud's lock records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub agent_id: String,
    pub name: String,
    pub machine: String,
    pub renewed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub epoch: u64,
    pub renewal_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    Held(Holder),
    Other(Holder),
}

impl Standing {
    pub fn holder(&self) -> &Holder {
        match self {
            Self::Held(holder) | Self::Other(holder) => holder,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Me {
    pub id: String,
    pub name: String,
    pub machine: String,
    pub project: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Supervisor {
    pub agent_id: String,
    pub name: String,
    pub machine: String,
}

/// The Cloud calls the crown makes; the fake in the tests keeps its own clock.
pub trait CrownCloud {
    fn claim(&self, agent: &str, reason: &str) -> Result<ClaimResult, CasError>;
    fn renew(&self, agent: &str) -> Result<TaskLease, CasError>;
    /// The live crown lock; the flag is true when another Cloud account holds it.
    fn lock(&self, reader: &str) -> Result<Option<(TaskLease, bool)>, CasError>;
    fn release_expecting(&self, agent: &str, epoch: u64, renewal_count: u32) -> Result<bool, CasError>;
    fn live_supervisors(&self) -> Result<Vec<Supervisor>, CasError>;
}

fn held(cloud: &dyn CrownCloud, agent: &str) -> Result<Standing, CasError> {
    cloud.renew(agent).map(|lease| Standing::Held(holder_of(&lease)))
}

/// Why the crown could not be checked.
#[derive(Debug)]
pub enum Unverified {
    /// The Cloud call itself failed: no connection, a timeout or an HTTP error.
    CallFailed(CasError),
    /// Cloud answered the claim with something other than granted or held. A
    /// 404 means Cloud has no registration for this supervisor yet; the crown
    /// key itself needs no row, so a fresh project's first claim is granted.
    Declined(ClaimResult),
    /// The holder changed on each of the retries.
    Moving,
}

impl From<CasError> for Unverified {
    fn from(error: CasError) -> Self {
        Self::CallFailed(error)
    }
}

impl std::fmt::Display for Unverified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CallFailed(error) => write!(f, "Cloud call failed: {error}"),
            Self::Declined(ClaimResult::TaskNotFound(_)) => {
                write!(f, "Cloud has no registration for this supervisor yet; it registers on the next heartbeat")
            }
            Self::Declined(other) => write!(f, "Cloud declined the crown claim: {other:?}"),
            Self::Moving => write!(f, "the crown changed hands during the check; try again"),
        }
    }
}

/// Claim the crown if it is free, renew it if it is mine, else name its holder.
/// A holder of my own name on my own machine under an older agent id is my
/// previous session: it hands the crown to me.
pub fn tick(cloud: &dyn CrownCloud, me: &Me) -> Result<Standing, Unverified> {
    let reason = Reason::json(&me.name, &me.machine, &me.project);
    for _ in 0..3 {
        match cloud.claim(&me.id, &reason)? {
            ClaimResult::Success(_) => return Ok(held(cloud, &me.id)?),
            ClaimResult::AlreadyClaimed { held_by, .. } if held_by == me.id => {
                return Ok(held(cloud, &me.id)?);
            }
            ClaimResult::AlreadyClaimed { .. } => {
                let Some((lease, _)) = cloud.lock(&me.id)? else { continue };
                let holder = holder_of(&lease);
                if holder.agent_id == me.id {
                    return Ok(held(cloud, &me.id)?);
                }
                let previous_session = holder.name == me.name && holder.machine == me.machine;
                if previous_session
                    && cloud.release_expecting(&holder.agent_id, holder.epoch, holder.renewal_count)?
                {
                    continue;
                }
                return Ok(Standing::Other(holder));
            }
            other => return Err(Unverified::Declined(other)),
        }
    }
    Err(Unverified::Moving)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bestowed {
    Moved(Holder),
    Unchanged(Holder),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BestowError {
    Offline { name: String },
    /// Cloud lets only the owning account release a lock, so a crown held on
    /// another account moves only when its holder releases it.
    OtherAccount { holder: String },
    Lost,
    Unavailable(String),
}

impl std::fmt::Display for BestowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline { name } => write!(f, "{name} is not online, so the crown cannot go to it"),
            Self::OtherAccount { holder } => {
                write!(f, "crown held by {holder} on another Cloud account; that holder must release it")
            }
            Self::Lost => write!(f, "the crown changed hands while moving it; try again"),
            Self::Unavailable(cause) => write!(f, "the crown could not be moved: {cause}"),
        }
    }
}

impl From<CasError> for BestowError {
    fn from(error: CasError) -> Self {
        Self::Unavailable(error.to_string())
    }
}

/// Move the crown to the live supervisor `target_id`. The holder's lock is
/// released only at the epoch and renewal count read here, so a renewal or
/// takeover in between leaves the crown where it is.
pub fn bestow(
    cloud: &dyn CrownCloud,
    project: &str,
    target_id: &str,
    target_name: &str,
) -> Result<Bestowed, BestowError> {
    let target = cloud
        .live_supervisors()?
        .into_iter()
        .find(|supervisor| supervisor.agent_id == target_id)
        .ok_or_else(|| BestowError::Offline { name: target_name.to_string() })?;
    let reason = Reason::json(&target.name, &target.machine, project);
    let current = cloud.lock(target_id)?;
    if let Some((lease, foreign)) = &current {
        let holder = holder_of(lease);
        if holder.agent_id == target_id {
            return Ok(Bestowed::Unchanged(holder));
        }
        if *foreign {
            return Err(BestowError::OtherAccount { holder: holder.name });
        }
        if !cloud.release_expecting(&holder.agent_id, holder.epoch, holder.renewal_count)? {
            return Err(BestowError::Lost);
        }
    }
    match cloud.claim(target_id, &reason)? {
        ClaimResult::Success(_) => Ok(Bestowed::Moved(held(cloud, target_id)?.holder().clone())),
        _ => {
            if let Some((lease, _)) = current {
                let former = holder_of(&lease);
                let restore = lease.claim_reason.unwrap_or_default();
                let _ = cloud.claim(&former.agent_id, &restore);
            }
            Err(BestowError::Lost)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub v: u8,
    pub project: String,
    pub observed_at: DateTime<Utc>,
    pub holder: Holder,
}

pub fn snapshot(cas_root: &Path) -> Option<Snapshot> {
    serde_json::from_slice(&std::fs::read(cas_root.join(CACHE_FILE)).ok()?).ok()
}

pub fn record(cas_root: &Path, project: &str, holder: &Holder, now: DateTime<Utc>) -> std::io::Result<()> {
    use std::io::Write;
    let snapshot = Snapshot { v: 1, project: project.to_string(), observed_at: now, holder: holder.clone() };
    let mut staging = tempfile::NamedTempFile::new_in(cas_root)?;
    staging.write_all(&serde_json::to_vec_pretty(&snapshot)?)?;
    staging.persist(cas_root.join(CACHE_FILE)).map(|_| ()).map_err(|error| error.error)
}

/// The crown as the last observation recorded it, from one viewer's side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub holder: Holder,
    pub mine: bool,
}

impl View {
    pub fn silent_for(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        let silent = now - self.holder.renewed_at;
        (silent.num_seconds() > SILENT_AFTER_SECS).then_some(silent)
    }

    pub fn passes_in_minutes(&self, now: DateTime<Utc>) -> Option<i64> {
        self.silent_for(now)
            .map(|_| ((self.holder.expires_at - now).num_seconds().max(0) + 59) / 60)
    }
}

fn view_of(snapshot: Snapshot, viewer: Option<&str>) -> View {
    View { mine: viewer == Some(snapshot.holder.agent_id.as_str()), holder: snapshot.holder }
}

/// The crown for `viewer`, from the last observation; never the network.
pub fn view(cas_root: &Path, viewer: Option<&str>) -> Option<View> {
    snapshot(cas_root).map(|snapshot| view_of(snapshot, viewer))
}

/// The crown from the side of the supervisor of `factory_session`.
pub fn session_view(cas_root: &Path, factory_session: &str) -> Option<View> {
    let snapshot = snapshot(cas_root)?;
    let supervisor = session_supervisor(cas_root, factory_session);
    Some(view_of(snapshot, supervisor.as_deref()))
}

pub fn session_supervisor(cas_root: &Path, factory_session: &str) -> Option<String> {
    crate::store::open_agent_store(cas_root)
        .ok()?
        .list(None)
        .ok()?
        .into_iter()
        .filter(|agent| {
            agent.role == AgentRole::Supervisor
                && agent.factory_session.as_deref() == Some(factory_session)
                && agent.status != AgentStatus::Shutdown
        })
        .max_by_key(|agent| agent.last_heartbeat)
        .map(|agent| agent.id)
}

mod transport {
    //! Cloud crown claims and the holder identity carried in claim reasons.

    use std::time::Duration;

    use chrono::Utc;
    use serde::{Deserialize, Serialize};

    use super::{CROWN_KEY, CROWN_SECS, CrownCloud, Holder, Supervisor};
    use crate::cloud::coordinator::{CloudCoordinator, lock_info_to_lease};
    use crate::cloud::{CloudConfig, peer_claims::claim_key, peers::repo_peers};
    use crate::error::CasError;
    use crate::types::{ClaimResult, TaskLease};

    const CLOUD_TIMEOUT: Duration = Duration::from_secs(5);

    #[derive(Serialize, Deserialize)]
    pub(super) struct Reason {
        v: u8,
        kind: String,
        name: String,
        machine: String,
        project: String,
    }

    impl Reason {
        pub(super) fn json(name: &str, machine: &str, project: &str) -> String {
            let reason = Self {
                v: 1,
                kind: CROWN_KEY.to_string(),
                name: name.to_string(),
                machine: machine.to_string(),
                project: project.to_string(),
            };
            serde_json::to_string(&reason).unwrap_or_default()
        }
    }

    pub(super) fn holder_of(lease: &TaskLease) -> Holder {
        let reason: Option<Reason> =
            lease.claim_reason.as_deref().and_then(|reason| serde_json::from_str(reason).ok());
        Holder {
            agent_id: lease.agent_id.clone(),
            name: reason.as_ref().map_or_else(|| lease.agent_id.clone(), |reason| reason.name.clone()),
            machine: reason.map_or_else(|| "unknown".to_string(), |reason| reason.machine),
            renewed_at: lease.renewed_at,
            expires_at: lease.expires_at,
            epoch: lease.epoch,
            renewal_count: lease.renewal_count,
        }
    }

    pub struct HttpCrown {
        config: CloudConfig,
        project: String,
        aliases: Vec<String>,
    }

    impl HttpCrown {
        pub(super) fn new(config: CloudConfig, project: String, aliases: Vec<String>) -> Self {
            Self { config, project, aliases }
        }

        fn coordinator(&self, agent: &str) -> Result<CloudCoordinator, CasError> {
            Ok(CloudCoordinator::new(self.config.clone())?
                .with_timeout(CLOUD_TIMEOUT)
                .with_agent_id(agent)
                .with_canonical_id(Some(self.project.clone())))
        }

        fn key(&self) -> String {
            claim_key(&self.project, CROWN_KEY)
        }
    }

    impl CrownCloud for HttpCrown {
        fn claim(&self, agent: &str, reason: &str) -> Result<ClaimResult, CasError> {
            self.coordinator(agent)?.claim(&self.key(), CROWN_SECS, Some(reason))
        }

        fn renew(&self, agent: &str) -> Result<TaskLease, CasError> {
            self.coordinator(agent)?.renew(&self.key(), CROWN_SECS)
        }

        fn lock(&self, reader: &str) -> Result<Option<(TaskLease, bool)>, CasError> {
            Ok(self
                .coordinator(reader)?
                .get_visible_lock(&self.key())?
                .map(|(info, foreign)| (lock_info_to_lease(&info), foreign))
                .filter(|(lease, _)| !lease.is_expired()))
        }

        fn release_expecting(&self, agent: &str, epoch: u64, renewal_count: u32) -> Result<bool, CasError> {
            self.coordinator(agent)?.release_expecting(&self.key(), epoch, renewal_count)
        }

        fn live_supervisors(&self) -> Result<Vec<Supervisor>, CasError> {
            let agents = self.coordinator("crown")?.list_agent_infos()?;
            Ok(repo_peers(&agents, &self.project, &self.aliases, None, Utc::now())
                .into_iter()
                .filter(|peer| peer.live)
                .map(|peer| Supervisor { agent_id: peer.agent_id, name: peer.name, machine: peer.machine })
                .collect())
        }
    }
}

fn http(cas_root: &Path) -> Option<HttpCrown> {
    let config = CloudConfig::load_from_cas_dir(cas_root).ok()?;
    if !config.is_logged_in() {
        return None;
    }
    let project = super::resolve_canonical_id(cas_root)?;
    let aliases = super::project_aliases_from_config_toml(cas_root)
        .into_iter()
        .chain(std::iter::once(project.clone()))
        .collect();
    Some(HttpCrown::new(config, project, aliases))
}

/// The Cloud the crown asks for `cas_root`. In a unit-test process a linked
/// project talks to [`test_cloud::Granting`] unless the test asks for the wire.
fn crown_cloud(cas_root: &Path) -> Option<Box<dyn CrownCloud>> {
    let wire = http(cas_root)?;
    #[cfg(any(test, feature = "test-support"))]
    {
        if cas_runtime::in_unit_test_process() {
            if let Some(holder) = test_cloud::occupant(cas_root) {
                return Some(Box::new(test_cloud::Occupied(holder)));
            }
            if !test_cloud::wire_asked_for(cas_root) {
                return Some(Box::new(test_cloud::Granting));
            }
        }
    }
    Some(Box::new(wire))
}

fn local_supervisor(cas_root: &Path, agent_id: &str) -> Option<Me> {
    let agent = crate::store::open_agent_store(cas_root).ok()?.get(agent_id).ok()?;
    (agent.role == AgentRole::Supervisor).then(|| Me {
        id: agent.id,
        name: agent.name,
        machine: super::peers::machine_label_for(cas_root),
        project: super::resolve_canonical_id(cas_root).unwrap_or_default(),
    })
}

fn check(cas_root: &Path, agent_id: &str) -> Option<Result<Standing, Unverified>> {
    let me = local_supervisor(cas_root, agent_id)?;
    let cloud = crown_cloud(cas_root)?;
    let outcome = tick(cloud.as_ref(), &me);
    if let Ok(standing) = &outcome
        && let Err(error) = record(cas_root, &me.project, standing.holder(), Utc::now())
    {
        tracing::warn!(%error, "crown observation could not be recorded");
    }
    Some(outcome)
}

/// One daemon heartbeat: take or renew the crown for a registered supervisor.
pub fn observe(cas_root: &Path, agent_id: &str) -> Option<Standing> {
    match check(cas_root, agent_id)? {
        Ok(standing) => Some(standing),
        Err(error) => {
            tracing::warn!(%error, "crown check failed");
            None
        }
    }
}

/// The refusal a lead-only `action` earns `agent_id`, or `None` when it may go
/// ahead: the agent holds the crown (a free crown is taken here) or no crown
/// applies to it (not a supervisor, or a project that does not reach Cloud).
pub fn lead_only_refusal(cas_root: &Path, agent_id: Option<&str>, action: &str) -> Option<String> {
    refusal_from(check(cas_root, agent_id?)?, action)
}

/// The supervisor that holds the crown, when `agent_id` is a supervisor here
/// that does not: the one a lead-only action belongs to instead.
pub fn other_holder(cas_root: &Path, agent_id: &str) -> Option<Holder> {
    match check(cas_root, agent_id)?.ok()? {
        Standing::Other(holder) => Some(holder),
        Standing::Held(_) => None,
    }
}

pub fn refusal_from(outcome: Result<Standing, Unverified>, action: &str) -> Option<String> {
    let cause = match outcome {
        Ok(Standing::Held(_)) => return None,
        Ok(Standing::Other(holder)) => format!(
            "{} on {} holds the project crown. Ask them to do it, or have the operator bestow the crown to you from Commander.",
            holder.name, holder.machine
        ),
        Err(error) => format!("crown unverifiable ({error})"),
    };
    // gate[G-177 crown]: Lead-only action refused for a supervisor that does not hold the project crown
    Some(crate::gates::tag("G-177", format!("{action} is lead-only: {cause}")))
}

/// Move the crown to the local supervisor `target_id` on behalf of the operator.
pub fn bestow_local(cas_root: &Path, target_id: &str) -> Result<Bestowed, BestowError> {
    let target = local_supervisor(cas_root, target_id)
        .ok_or_else(|| BestowError::Offline { name: target_id.to_string() })?;
    let cloud = crown_cloud(cas_root).ok_or_else(|| BestowError::Unavailable("not logged in to Cassy Cloud".into()))?;
    let bestowed = bestow(cloud.as_ref(), &target.project, &target.id, &target.name)?;
    let (Bestowed::Moved(holder) | Bestowed::Unchanged(holder)) = &bestowed;
    if let Err(error) = record(cas_root, &target.project, holder, Utc::now()) {
        tracing::warn!(%error, "crown observation could not be recorded");
    }
    Ok(bestowed)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_cloud {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use chrono::{Duration, Utc};

    use super::{CROWN_KEY, CROWN_SECS, CrownCloud, Reason, Supervisor};
    use crate::error::CasError;
    use crate::types::{ClaimResult, LeaseStatus, TaskLease};

    static WIRE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Make the crown of the project at `cas_root` talk to its configured endpoint.
    pub fn use_wire(cas_root: &Path) {
        WIRE.lock().unwrap().push(cas_root.to_path_buf());
    }

    pub(super) fn wire_asked_for(cas_root: &Path) -> bool {
        WIRE.lock().unwrap().iter().any(|root| root == cas_root)
    }

    static OCCUPIED: Mutex<Vec<(PathBuf, Supervisor)>> = Mutex::new(Vec::new());

    /// Give the crown of the project at `cas_root` to `holder`, a supervisor on another machine.
    pub fn occupy(cas_root: &Path, holder: Supervisor) {
        OCCUPIED.lock().unwrap().push((cas_root.to_path_buf(), holder));
    }

    pub(super) fn occupant(cas_root: &Path) -> Option<Supervisor> {
        OCCUPIED.lock().unwrap().iter().find(|(root, _)| root == cas_root).map(|(_, holder)| holder.clone())
    }

    /// The Cloud of a project whose crown another supervisor holds.
    pub(super) struct Occupied(pub(super) Supervisor);

    /// The Cloud every Cloud-linked test project has by default: it grants the
    /// crown to whoever claims it, so a lead-only action is never refused for
    /// want of a crown a test did not set up.
    pub(super) struct Granting;

    fn lease(agent: &str, reason: &str) -> TaskLease {
        let now = Utc::now();
        TaskLease {
            task_id: CROWN_KEY.to_string(),
            agent_id: agent.to_string(),
            status: LeaseStatus::Active,
            acquired_at: now,
            expires_at: now + Duration::seconds(CROWN_SECS.into()),
            renewed_at: now,
            renewal_count: 0,
            epoch: 1,
            claim_reason: Some(reason.to_string()),
        }
    }

    impl CrownCloud for Granting {
        fn claim(&self, agent: &str, reason: &str) -> Result<ClaimResult, CasError> {
            Ok(ClaimResult::Success(lease(agent, reason)))
        }
        fn renew(&self, agent: &str) -> Result<TaskLease, CasError> {
            Ok(lease(agent, ""))
        }
        fn lock(&self, _reader: &str) -> Result<Option<(TaskLease, bool)>, CasError> {
            Ok(None)
        }
        fn release_expecting(&self, _agent: &str, _epoch: u64, _renewal_count: u32) -> Result<bool, CasError> {
            Ok(true)
        }
        fn live_supervisors(&self) -> Result<Vec<Supervisor>, CasError> {
            Ok(Vec::new())
        }
    }

    impl Occupied {
        fn lease(&self) -> TaskLease {
            lease(&self.0.agent_id, &Reason::json(&self.0.name, &self.0.machine, "fixture"))
        }
    }

    impl CrownCloud for Occupied {
        fn claim(&self, _agent: &str, _reason: &str) -> Result<ClaimResult, CasError> {
            let lease = self.lease();
            Ok(ClaimResult::AlreadyClaimed {
                task_id: CROWN_KEY.to_string(),
                held_by: lease.agent_id,
                user_id: None,
                expires_at: lease.expires_at,
            })
        }
        fn renew(&self, _agent: &str) -> Result<TaskLease, CasError> {
            Err(CasError::Other("only the holder renews the crown".to_string()))
        }
        fn lock(&self, _reader: &str) -> Result<Option<(TaskLease, bool)>, CasError> {
            Ok(Some((self.lease(), false)))
        }
        fn release_expecting(&self, _agent: &str, _epoch: u64, _renewal_count: u32) -> Result<bool, CasError> {
            Ok(false)
        }
        fn live_supervisors(&self) -> Result<Vec<Supervisor>, CasError> {
            Ok(Vec::new())
        }
    }
}
