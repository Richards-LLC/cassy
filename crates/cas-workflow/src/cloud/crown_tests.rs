use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, TimeZone, Utc};

use super::crown::*;
use crate::error::CasError;
use crate::types::{ClaimResult, LeaseStatus, TaskLease};

struct Lock {
    agent: String,
    account: String,
    reason: String,
    epoch: u64,
    renewal_count: u32,
    renewed_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

struct World {
    now: DateTime<Utc>,
    crown: Option<Lock>,
    epochs: u64,
    online: Vec<Supervisor>,
}

#[derive(Clone)]
struct FakeCloud {
    world: Arc<Mutex<World>>,
    account: String,
}

impl FakeCloud {
    fn new() -> Self {
        Self {
            world: Arc::new(Mutex::new(World {
                now: Utc.with_ymd_and_hms(2026, 12, 4, 18, 0, 0).unwrap(),
                crown: None,
                epochs: 0,
                online: Vec::new(),
            })),
            account: "team".to_string(),
        }
    }

    fn account(&self, account: &str) -> Self {
        Self { world: self.world.clone(), account: account.to_string() }
    }

    fn pass(&self, minutes: i64) {
        self.world.lock().unwrap().now += Duration::minutes(minutes);
    }

    fn online(&self, id: &str, name: &str) {
        self.world.lock().unwrap().online.push(Supervisor {
            agent_id: id.to_string(),
            name: name.to_string(),
            machine: "box".to_string(),
        });
    }
}

fn lease(lock: &Lock) -> TaskLease {
    TaskLease {
        task_id: "crown".to_string(),
        agent_id: lock.agent.clone(),
        status: LeaseStatus::Active,
        acquired_at: lock.renewed_at,
        expires_at: lock.expires_at,
        renewed_at: lock.renewed_at,
        renewal_count: lock.renewal_count,
        epoch: lock.epoch,
        claim_reason: Some(lock.reason.clone()),
    }
}

fn grant(
    slot: &mut Option<Lock>,
    epochs: &mut u64,
    now: DateTime<Utc>,
    secs: i64,
    account: &str,
    agent: &str,
    reason: &str,
) -> ClaimResult {
    if let Some(lock) = slot.as_ref().filter(|lock| lock.expires_at > now) {
        return if lock.agent == agent {
            ClaimResult::Success(lease(lock))
        } else {
            ClaimResult::AlreadyClaimed {
                task_id: "crown".to_string(),
                held_by: lock.agent.clone(),
                user_id: None,
                expires_at: lock.expires_at,
            }
        };
    }
    *epochs += 1;
    let lock = Lock {
        agent: agent.to_string(),
        account: account.to_string(),
        reason: reason.to_string(),
        epoch: *epochs,
        renewal_count: 0,
        renewed_at: now,
        expires_at: now + Duration::seconds(secs),
    };
    let granted = lease(&lock);
    *slot = Some(lock);
    ClaimResult::Success(granted)
}

impl CrownCloud for FakeCloud {
    fn claim(&self, agent: &str, reason: &str) -> Result<ClaimResult, CasError> {
        let mut world = self.world.lock().unwrap();
        let now = world.now;
        let World { crown, epochs, .. } = &mut *world;
        Ok(grant(crown, epochs, now, CROWN_SECS.into(), &self.account, agent, reason))
    }

    fn renew(&self, agent: &str) -> Result<TaskLease, CasError> {
        let mut world = self.world.lock().unwrap();
        let now = world.now;
        match world.crown.as_mut().filter(|lock| lock.agent == agent && lock.expires_at > now) {
            Some(lock) => {
                lock.renewed_at = now;
                lock.expires_at = now + Duration::seconds(CROWN_SECS.into());
                lock.renewal_count += 1;
                Ok(lease(lock))
            }
            None => Err(CasError::Other("not the holder".to_string())),
        }
    }

    fn lock(&self, _reader: &str) -> Result<Option<(TaskLease, bool)>, CasError> {
        let world = self.world.lock().unwrap();
        Ok(world
            .crown
            .as_ref()
            .filter(|lock| lock.expires_at > world.now)
            .map(|lock| (lease(lock), lock.account != self.account)))
    }

    fn release_expecting(&self, agent: &str, epoch: u64, renewal_count: u32) -> Result<bool, CasError> {
        let mut world = self.world.lock().unwrap();
        let Some(lock) = world.crown.as_ref().filter(|lock| lock.agent == agent) else {
            return Ok(false);
        };
        if lock.account != self.account {
            return Err(CasError::Other("only the owning account can release".to_string()));
        }
        if lock.epoch != epoch || lock.renewal_count != renewal_count {
            return Ok(false);
        }
        world.crown = None;
        Ok(true)
    }

    fn live_supervisors(&self) -> Result<Vec<Supervisor>, CasError> {
        Ok(self.world.lock().unwrap().online.clone())
    }
}

fn me(id: &str, name: &str) -> Me {
    Me { id: id.to_string(), name: name.to_string(), machine: "box".to_string(), project: "github.com/o/r".to_string() }
}

fn holder_name(standing: &Standing) -> &str {
    &standing.holder().name
}

#[test]
fn first_supervisor_holds_and_a_silent_holder_loses_it_after_fifteen_minutes() {
    let cloud = FakeCloud::new();
    let (soundwave, prowl) = (me("a1", "soundwave"), me("b1", "prowl"));

    assert!(matches!(tick(&cloud, &soundwave).unwrap(), Standing::Held(_)));
    let second = tick(&cloud, &prowl).unwrap();
    assert!(matches!(second, Standing::Other(_)));
    assert_eq!(holder_name(&second), "soundwave");

    cloud.pass(14);
    assert!(matches!(tick(&cloud, &prowl).unwrap(), Standing::Other(_)));

    cloud.pass(1);
    assert!(matches!(tick(&cloud, &prowl).unwrap(), Standing::Held(_)));
    let returned = tick(&cloud, &soundwave).unwrap();
    assert!(matches!(returned, Standing::Other(_)));
    assert_eq!(holder_name(&returned), "prowl");
}

#[test]
fn a_renewing_holder_keeps_the_crown_past_fifteen_minutes() {
    let cloud = FakeCloud::new();
    let (soundwave, prowl) = (me("a1", "soundwave"), me("b1", "prowl"));
    tick(&cloud, &soundwave).unwrap();
    for _ in 0..4 {
        cloud.pass(5);
        assert!(matches!(tick(&cloud, &soundwave).unwrap(), Standing::Held(_)));
    }
    assert!(matches!(tick(&cloud, &prowl).unwrap(), Standing::Other(_)));
}

#[test]
fn two_supervisors_starting_together_yield_one_holder() {
    for _ in 0..20 {
        let cloud = FakeCloud::new();
        let standings: Vec<Standing> = [me("a1", "soundwave"), me("b1", "prowl")]
            .into_iter()
            .map(|me| {
                let cloud = cloud.clone();
                std::thread::spawn(move || tick(&cloud, &me).unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(standings.iter().filter(|standing| matches!(standing, Standing::Held(_))).count(), 1);
        assert_eq!(standings[0].holder().agent_id, standings[1].holder().agent_id);
    }
}

#[test]
fn only_the_non_holder_is_refused_and_the_refusal_names_the_holder() {
    let cloud = FakeCloud::new();
    let held = tick(&cloud, &me("a1", "soundwave")).unwrap();
    let other = tick(&cloud, &me("b1", "prowl")).unwrap();

    assert_eq!(refusal_from(Ok(held), "worktree_merge"), None);
    let refused = refusal_from(Ok(other), "worktree_merge").unwrap();
    assert_eq!(crate::gates::codes_in(&refused), ["G-177"]);
    assert!(refused.contains("soundwave"));
}

#[test]
fn a_supervisor_that_cannot_reach_cloud_is_refused() {
    let refused = refusal_from(Err(CasError::Other("timeout".to_string()).into()), "release cut").unwrap();
    assert_eq!(crate::gates::codes_in(&refused), ["G-177"]);
}

/// A Cloud whose claim route either answers with `answer` or fails the call.
struct ClaimOnly(Option<ClaimResult>);

impl CrownCloud for ClaimOnly {
    fn claim(&self, _agent: &str, _reason: &str) -> Result<ClaimResult, CasError> {
        self.0.clone().ok_or_else(|| CasError::Other("Network error: timed out".to_string()))
    }
    fn renew(&self, _agent: &str) -> Result<TaskLease, CasError> {
        Err(CasError::Other("unused".to_string()))
    }
    fn lock(&self, _reader: &str) -> Result<Option<(TaskLease, bool)>, CasError> {
        Err(CasError::Other("unused".to_string()))
    }
    fn release_expecting(&self, _agent: &str, _epoch: u64, _renewal_count: u32) -> Result<bool, CasError> {
        Err(CasError::Other("unused".to_string()))
    }
    fn live_supervisors(&self) -> Result<Vec<Supervisor>, CasError> {
        Err(CasError::Other("unused".to_string()))
    }
}

#[test]
fn a_cloud_answer_that_declines_the_claim_is_not_a_failed_call() {
    let me = me("a1", "soundwave");
    let declined = tick(&ClaimOnly(Some(ClaimResult::TaskNotFound("crown".to_string()))), &me).unwrap_err();
    assert!(matches!(declined, Unverified::Declined(ClaimResult::TaskNotFound(_))));
    let failed = tick(&ClaimOnly(None), &me).unwrap_err();
    assert!(matches!(failed, Unverified::CallFailed(_)));
    let refused = refusal_from(Err(declined), "release cut").unwrap();
    assert_eq!(crate::gates::codes_in(&refused), ["G-177"]);
}

/// The wire client against a Cloud that has never seen the project: the first
/// supervisor's claim needs no row for the crown key, and a supervisor Cloud
/// has no registration for is refused with a reason that is not "unreachable".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_projects_first_supervisor_is_granted_the_crown_over_the_wire() {
    use wiremock::matchers::{body_partial_json, method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    for id in ["first", "stranger"] {
        agents
            .register(&crate::types::Agent::new_with_role(
                id.into(),
                id.into(),
                crate::types::AgentRole::Supervisor,
            ))
            .unwrap();
    }
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='github.com/acme/fresh'\n").unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig { endpoint: server.uri(), token: Some("token".into()), ..Default::default() }
        .save_to_cas_dir(&root)
        .unwrap();
    let claim_or_renew = || Mock::given(method("POST")).and(path_regex(r"^/api/agents/tasks/crown~[0-9a-f]{8}/(claim|renew)$"));
    claim_or_renew()
        .and(body_partial_json(serde_json::json!({"agent_id": "stranger"})))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({"error": "Agent not found"})))
        .mount(&server)
        .await;
    let now = Utc::now();
    claim_or_renew()
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success", "result": "claimed", "error": null,
            "lock": {
                "id": "lock", "user_id": "account", "task_id": "crown", "agent_id": "first",
                "status": "active", "epoch": 1, "renewal_count": 0, "claim_reason": null,
                "renewed_at": now.to_rfc3339(),
                "expires_at": (now + Duration::minutes(15)).to_rfc3339()
            }
        })))
        .mount(&server)
        .await;
    test_cloud::use_wire(&root);

    assert_eq!(lead_only_refusal(&root, Some("first"), "worktree_merge"), None);
    let refused = lead_only_refusal(&root, Some("stranger"), "worktree_merge").unwrap();
    assert_eq!(crate::gates::codes_in(&refused), ["G-177"]);
}

#[test]
fn a_restarted_supervisor_takes_back_its_own_crown_under_a_new_agent_id() {
    let cloud = FakeCloud::new();
    tick(&cloud, &me("a1", "soundwave")).unwrap();
    let restarted = tick(&cloud, &me("a2", "soundwave")).unwrap();
    assert!(matches!(&restarted, Standing::Held(holder) if holder.agent_id == "a2"));
    assert!(matches!(tick(&cloud, &me("b1", "prowl")).unwrap(), Standing::Other(_)));
}

#[test]
fn bestow_moves_the_crown_to_an_online_supervisor_and_refuses_an_offline_one() {
    let cloud = FakeCloud::new();
    cloud.online("a1", "soundwave");
    cloud.online("b1", "prowl");
    tick(&cloud, &me("a1", "soundwave")).unwrap();

    assert_eq!(
        bestow(&cloud, "github.com/o/r", "c1", "gone").unwrap_err(),
        BestowError::Offline { name: "gone".to_string() }
    );
    assert!(matches!(tick(&cloud, &me("b1", "prowl")).unwrap(), Standing::Other(_)));

    let moved = bestow(&cloud, "github.com/o/r", "b1", "prowl").unwrap();
    assert!(matches!(&moved, Bestowed::Moved(holder) if holder.agent_id == "b1"));
    assert!(matches!(tick(&cloud, &me("a1", "soundwave")).unwrap(), Standing::Other(_)));
    assert!(matches!(tick(&cloud, &me("b1", "prowl")).unwrap(), Standing::Held(_)));
    assert!(matches!(
        bestow(&cloud, "github.com/o/r", "b1", "prowl").unwrap(),
        Bestowed::Unchanged(_)
    ));
}

#[test]
fn bestow_leaves_a_crown_another_account_owns_where_it_is() {
    let cloud = FakeCloud::new();
    cloud.online("a1", "soundwave");
    cloud.online("b1", "prowl");
    tick(&cloud.account("alice"), &me("a1", "soundwave")).unwrap();

    let refused = bestow(&cloud.account("bob"), "github.com/o/r", "b1", "prowl");
    assert_eq!(refused.unwrap_err(), BestowError::OtherAccount { holder: "soundwave".to_string() });
    assert_eq!(cloud.lock("b1").unwrap().unwrap().0.agent_id, "a1");
}

#[test]
fn the_crown_view_names_the_holder_and_when_a_silent_crown_passes() {
    let cloud = FakeCloud::new();
    let held = tick(&cloud, &me("a1", "soundwave")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let observed = cloud.world.lock().unwrap().now;
    record(dir.path(), "github.com/o/r", held.holder(), observed).unwrap();

    let other = view(dir.path(), Some("b1")).unwrap();
    assert!(!other.mine);
    assert_eq!(other.holder.name, "soundwave");
    assert_eq!(other.silent_for(observed), None);
    assert!(view(dir.path(), Some("a1")).unwrap().mine);

    let later = observed + Duration::minutes(6);
    assert_eq!(other.silent_for(later), Some(Duration::minutes(6)));
    assert_eq!(other.passes_in_minutes(later), Some(9));
}
