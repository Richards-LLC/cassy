//! The factory's mailbox duty, including startup recovery and visible health.
use super::*;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::oneshot;
use std::time::{Duration, Instant};
use crate::factory_daemon_health::HealthWriteCadence;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct MailboxHealth {
    written_at: chrono::DateTime<chrono::Utc>,
    receiving: bool,
    cause: String,
    #[serde(default)]
    next_retry_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    warnings: Vec<String>,
}

fn health_path(root: &Path, session: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    root.join("factory-daemon").join(format!(
        "{:x}.peer-mailbox.json",
        Sha256::digest(session.as_bytes())
    ))
}

/// State reported by the real polling duty, rather than inferred from login.
pub fn mailbox_status_section(root: &Path, session: Option<&str>) -> String {
    let Some(session) = session.filter(|s| !s.is_empty()) else {
        return "Peer mailbox: not receiving: no factory daemon session.\n".into();
    };
    match std::fs::read(health_path(root, session))
        .ok()
        .and_then(|b| serde_json::from_slice::<MailboxHealth>(&b).ok())
    {
        Some(health)
            if chrono::Utc::now()
                .signed_duration_since(health.written_at)
                .num_seconds()
                <= 90
                || health.next_retry_at.is_some_and(|at| {
                    let cap = health.written_at
                        + chrono::Duration::seconds(
                            super::super::rate_limit::MAX_RETRY_AFTER.as_secs() as i64,
                        );
                    at.min(cap) > chrono::Utc::now()
                }) =>
        {
            if health.receiving {
                let mut text = "Peer mailbox: receiving.\n".to_string();
                for warning in health.warnings {
                    text.push_str(&format!("Warning: {warning}\n"));
                }
                text
            } else {
                let retry = health
                    .next_retry_at
                    .map(|at| format!("automatic at {}", at.to_rfc3339()))
                    .unwrap_or_else(|| "automatic with backoff, at most 30s".into());
                format!(
                    "Peer mailbox: not receiving: {}\nRetry: {retry}.\n",
                    health.cause
                )
            }
        }
        Some(_) => "Peer mailbox: not receiving: daemon mailbox status is stale.\n".into(),
        None => "Peer mailbox: not receiving: daemon has not reported a mailbox poll.\n".into(),
    }
}

/// Allocated even before login; credentials, canonical id and aliases reload
/// on every tick, so login, token replacement and identity repair recover.
pub struct PeerMailboxRuntime {
    hooks: &'static MailboxHooks,
    cas_dir: PathBuf,
    factory_session: String,
    consumer_id: String,
    health_cadence: std::sync::Mutex<HealthWriteCadence<MailboxHealth>>,
}

struct LocalRecipients {
    agents: Vec<crate::types::Agent>,
    history: RecipientHistory,
    owner: Option<String>,
}

impl LocalRecipients {
    fn workers<'a>(&'a self, root: &'a Path) -> Option<(&'a Path, &'a str)> {
        self.owner.as_deref().map(|owner| (root, owner))
    }
}

impl PeerMailboxRuntime {
    /// Always returns a runtime. Unavailable prerequisites are a retry state.
    pub fn start(cas_dir: &Path, factory_session: &str) -> Option<Self> {
        Some(Self::with_hooks(
            cas_dir,
            factory_session,
            &MailboxHooks::APPLICATION,
        ))
    }

    pub fn with_hooks(
        cas_dir: &Path,
        factory_session: &str,
        hooks: &'static MailboxHooks,
    ) -> Self {
        let runtime = Self {
            hooks,
            health_cadence: std::sync::Mutex::new(HealthWriteCadence::default()),
            cas_dir: cas_dir.to_path_buf(),
            factory_session: factory_session.to_string(),
            consumer_id: format!(
                "{}:{factory_session}",
                cas_types::Agent::get_or_generate_machine_id()
            )
            .chars()
            .take(200)
            .collect(),
        };
        runtime.record_health(false, "waiting for first mailbox poll", &[], None);
        runtime
    }

    fn record_health(
        &self,
        receiving: bool,
        cause: &str,
        warnings: &[String],
        retry_after: Option<Duration>,
    ) {
        let health = MailboxHealth {
            written_at: chrono::Utc::now(),
            receiving,
            cause: cause.into(),
            next_retry_at: retry_after
                .map(|delay| delay.min(super::super::rate_limit::MAX_RETRY_AFTER))
                .and_then(|delay| chrono::Duration::from_std(delay).ok())
                .and_then(|delay| chrono::Utc::now().checked_add_signed(delay)),
            warnings: warnings.to_vec(),
        };
        if let Err(error) = self.persist_health(&health) {
            tracing::warn!(%error,"could not persist peer mailbox health");
        }
    }

    fn persist_health(&self, health: &MailboxHealth) -> anyhow::Result<()> {
        let mut key = health.clone();
        key.written_at = chrono::DateTime::UNIX_EPOCH;
        let mut cadence = self.health_cadence.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cadence.write_if_due(key, Instant::now(), || {
            let bytes = serde_json::to_vec(health).map_err(std::io::Error::other)?;
            let path = health_path(&self.cas_dir, &self.factory_session);
            std::fs::create_dir_all(path.parent().expect("health path has parent"))?;
            let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &path)
        })?;
        Ok(())
    }

    pub fn tick_blocking(&self) -> DeliveryReport {
        let (mut report, _) = self.receive(None);
        report.errors.extend(self.maintain());
        self.record_health(
            report.errors.is_empty(),
            &report.errors.join("; "),
            &report.warnings,
            report.retry_after,
        );
        report
    }

    fn local_recipients(&self, agents: &dyn AgentStore) -> Result<LocalRecipients, String> {
        let history = retired_recipients(&self.cas_dir, &self.factory_session)
            .unwrap_or_else(|error| RecipientHistory {
                warning: Some(format!("retired peer identity lookup failed: {error}")),
                ..Default::default()
            });
        let agents = agents.list(None).map_err(|error| error.to_string())?;
        let mut session = agents.iter()
            .filter(|a| a.factory_session.as_deref() == Some(self.factory_session.as_str()));
        let owner = session.clone().find(|a| live_supervisor(a, self.hooks))
            .or_else(|| session.find(|a| a.role == AgentRole::Worker
                && a.metadata.contains_key("train_owner")))
            .map(|a| a.id.clone());
        Ok(LocalRecipients { agents, history, owner })
    }

    fn receive(&self, stop: Option<&AtomicBool>) -> (DeliveryReport, bool) {
        let mut report = DeliveryReport::default();
        let mut wait_supported = false;
        let mut run = || -> Result<(), String> {
            let config = crate::cloud::CloudConfig::load_from_cas_dir(&self.cas_dir)
                .map_err(|error| format!("could not load cloud config: {error}"))?;
            let token = config.token.as_deref().filter(|token| !token.is_empty())
                .ok_or("not logged in to Cassy Cloud (`cas login`)")?;
            let mailbox = HttpPeerMailbox::new(&config.endpoint, token).for_project(&self.cas_dir);
            let canonical_id = crate::cloud::resolve_canonical_id(&self.cas_dir)
                .ok_or("project has no canonical id")?;
            let aliases = crate::cloud::project_aliases_from_config_toml(&self.cas_dir);
            let queue = crate::store::open_prompt_queue_store(&self.cas_dir)
                .map_err(|e| format!("could not open prompt queue: {e}"))?;
            let agents = crate::store::open_agent_store(&self.cas_dir)
                .map_err(|e| format!("could not open agent store: {e}"))?;
            let local = self.local_recipients(agents.as_ref())?;
            let Some(routing) = claim_routing(
                self.hooks, &local.agents, &self.factory_session, &local.history,
                local.workers(&self.cas_dir), &mut report,
            ) else {
                return Ok(());
            };
            let projects = claim_projects(&canonical_id, &aliases);
            let recipients = routing.recipient_ids();
            let batch = match stop {
                Some(stop) if stop.load(Ordering::Relaxed) => return Ok(()),
                Some(_) => mailbox.claim_waiting(&projects, &recipients, &self.consumer_id),
                None => mailbox.claim_report(&projects, &recipients, &self.consumer_id)?,
            };
            wait_supported = batch.wait_supported;
            let mut claimed = report.record_claim(batch);
            report.retry_after = mailbox.retry_after();
            if claimed.is_empty() || stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Ok(());
            }

            let (refreshed, fresh_aliases);
            let (local, routing, aliases) = if stop.is_some() {
                // A held lease was acquired against an earlier recipient snapshot.
                // Use current local authority and leave departed recipients unacked.
                let current = crate::cloud::CloudConfig::load_from_cas_dir(&self.cas_dir)
                    .map_err(|error| format!("could not reload cloud config: {error}"))?;
                if current.endpoint != config.endpoint || current.token != config.token
                    || crate::cloud::resolve_canonical_id(&self.cas_dir).as_deref() != Some(canonical_id.as_str())
                {
                    return Err("mailbox configuration changed during claim".into());
                }
                fresh_aliases = crate::cloud::project_aliases_from_config_toml(&self.cas_dir);
                refreshed = self.local_recipients(agents.as_ref())?;
                let Some(mut fresh) = claim_routing(
                    self.hooks, &refreshed.agents, &self.factory_session, &refreshed.history,
                    refreshed.workers(&self.cas_dir), &mut report,
                ) else {
                    return Ok(());
                };
                fresh.routes.retain(|id, _| routing.contains(id));
                fresh.inspections.retain(|id, _| routing.contains(id));
                claimed.retain(|message| {
                    let id = &message.recipient_agent_id;
                    !routing.contains(id) || fresh.contains(id)
                });
                (&refreshed, fresh, &fresh_aliases)
            } else {
                (&local, routing, &aliases)
            };
            if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Ok(());
            }
            let cas_dir = self.cas_dir.clone();
            let has_owner = local.owner.is_some();
            report = admit_claim(
                self.hooks, &mailbox, queue.as_ref(), &canonical_id, aliases,
                &self.factory_session, &self.consumer_id,
                local.workers(&self.cas_dir), routing, claimed,
                &|recipient, message| match train_parks::queue_key(message) {
                    Some(key) => Ok(Some(key)),
                    None => crate::cloud::epic_split::expiry_notice_key(&self.cas_dir, recipient, message),
                },
                &|recipient, message| {
                    if (self.hooks.legacy_approval)(message) {
                        return Ok(Some(PeerAckOutcome::Rejected));
                    }
                    let outcome = if let Some(outcome) = train_parks::ingest(&self.cas_dir, recipient, message)? { Some(outcome) }
                    else if let Some(outcome) = verification_answers::ingest(&self.cas_dir, recipient, message)? { Some(outcome) }
                    else if let Some(outcome) = build_routes::ingest(&self.cas_dir, &self.factory_session, recipient, message)? { Some(outcome) }
                    else { transcript::serve(self.hooks, &self.cas_dir, &mailbox, recipient, message)? };
                    if matches!(outcome, Some(PeerAckOutcome::Delivered)) {
                        crate::efficiency_facts::peer_admitted(&self.cas_dir, message, chrono::Utc::now());
                    }
                    Ok(outcome)
                },
                &move |recipient, message| {
                    if !has_owner { crate::efficiency_facts::peer_admitted(&cas_dir, message, chrono::Utc::now()); }
                    match crate::cloud::epic_split::ingest(&cas_dir, recipient, message)? {
                        crate::cloud::epic_split::Ingested::Ignored(why) => {
                            tracing::info!(message = %message.id, %why, "epic split message ignored");
                        }
                        crate::cloud::epic_split::Ingested::NotASplit => {}
                        recorded => {
                            tracing::info!(message = %message.id, ?recorded, "epic split recorded")
                        }
                    }
                    outbox::record_reply(&cas_dir, message)?;
                    Ok(PeerAckOutcome::Delivered)
                },
                std::mem::take(&mut report),
            );
            report.retry_after = mailbox.retry_after();
            Ok(())
        };
        if let Err(error) = run() {
            report.errors.push(error);
        }
        (report, wait_supported)
    }

    fn maintain(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Err(error) = outbox::tick(&self.cas_dir, &self.factory_session) {
            errors.push(format!("peer outbox: {error}"));
        }
        if let Err(error) = crate::cloud::epic_split::reconcile(
            &self.cas_dir, &self.factory_session, chrono::Utc::now(),
        ) {
            errors.push(format!("epic split reconciliation: {error}"));
        }
        errors
    }
}

/// One inbound claim at a time, with independent outbox and split maintenance.
pub struct PeerMailboxPoller {
    runtime: Arc<PeerMailboxRuntime>,
    stop: Arc<AtomicBool>,
    next_poll: Instant,
    task: Option<(Instant, oneshot::Receiver<(DeliveryReport, bool)>)>,
    next_maintenance: Instant,
    maintenance: Option<tokio::task::JoinHandle<()>>,
    failures: u32,
    last_error: String,
    last_warning: String,
}

impl PeerMailboxPoller {
    pub fn new(root: &Path, session: &str) -> Self {
        let now = Instant::now();
        Self {
            runtime: Arc::new(PeerMailboxRuntime::start(root, session).expect("runtime always exists")),
            stop: Arc::new(AtomicBool::new(false)),
            next_poll: now,
            task: None,
            next_maintenance: now,
            maintenance: None,
            failures: 0,
            last_error: String::new(),
            last_warning: String::new(),
        }
    }

    pub fn poll(&mut self, now: Instant) -> Option<DeliveryReport> {
        if now >= self.next_maintenance
            && self.maintenance.as_ref().is_none_or(tokio::task::JoinHandle::is_finished)
        {
            let runtime = Arc::clone(&self.runtime);
            self.maintenance = Some(tokio::task::spawn_blocking(move || {
                for error in runtime.maintain() {
                    tracing::warn!(%error, "peer mailbox maintenance will retry");
                }
            }));
            self.next_maintenance = now + POLL_INTERVAL;
        }
        if let Some((started, result)) = self.task.as_mut() {
            use oneshot::error::TryRecvError;
            let (report, supported) = match result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Closed) => (DeliveryReport {
                    errors: vec!["mailbox poll thread stopped before reporting".into()],
                    ..Default::default()
                }, false),
            };
            let started = *started;
            self.task = None;
            return Some(self.finish(now, started, report, supported));
        }
        if now < self.next_poll {
            return None;
        }
        let runtime = Arc::clone(&self.runtime);
        let stop = Arc::clone(&self.stop);
        let (send, receive) = oneshot::channel();
        // The synchronous HTTP request may outlast this daemon. Tokio joins
        // its blocking pool on shutdown, so put the bounded wait on its own
        // thread and check the stop flag before consuming returned leases.
        match std::thread::Builder::new().name("peer-mailbox-claim".into()).spawn(move || {
            let _ = send.send(runtime.receive(Some(&stop)));
        }) {
            Ok(_) => self.task = Some((now, receive)),
            Err(error) => return Some(self.finish(now, now, DeliveryReport {
                errors: vec![format!("could not start mailbox poll thread: {error}")],
                ..Default::default()
            }, false)),
        }
        None
    }

    fn finish(
        &mut self,
        now: Instant,
        started: Instant,
        report: DeliveryReport,
        supported: bool,
    ) -> DeliveryReport {
        let error = report.errors.join("; ");
        let delay = if error.is_empty() {
            self.failures = 0;
            if !supported {
                POLL_INTERVAL
            } else if report.delivered + report.duplicates + report.rejected > 0 {
                Duration::ZERO
            } else {
                // A normal 25s empty wait can rearm immediately. Even a server
                // that returns supported empty claims instantly gets at most
                // the old idle request rate.
                POLL_INTERVAL.saturating_sub(now.saturating_duration_since(started))
            }
        } else {
            self.failures = self.failures.saturating_add(1);
            Duration::from_secs((5u64 << self.failures.saturating_sub(1).min(3)).min(30))
        };
        let delay = delay
            .max(report.retry_after.unwrap_or_default())
            .min(super::super::rate_limit::MAX_RETRY_AFTER);
        if error != self.last_error {
            if error.is_empty() {
                tracing::info!("peer mailbox receiving");
            } else {
                tracing::warn!(cause=%error,"peer mailbox not receiving; retrying with backoff");
            }
            self.last_error = error.clone();
        }
        let warning = report.warnings.join("; ");
        if warning != self.last_warning {
            if !warning.is_empty() {
                tracing::warn!(cause=%warning, "peer mailbox receiving with recovery warning");
            }
            self.last_warning = warning;
        }
        self.runtime.record_health(
            error.is_empty(), &error, &report.warnings, (!error.is_empty()).then_some(delay),
        );
        self.next_poll = now + delay;
        report
    }
}

impl Drop for PeerMailboxPoller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;

    #[test]
    fn cas_4ac8_waiting_rate_limit_health_does_not_become_stale_before_retry() {
        let temp = tempfile::tempdir().unwrap();
        let file = health_path(temp.path(), "retry-session");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            file,
            serde_json::to_vec(&serde_json::json!({
                "written_at": chrono::Utc::now() - chrono::Duration::minutes(2),
                "receiving": false,
                "cause": "peer message ack: rate limited (429)",
                "next_retry_at": chrono::Utc::now() + chrono::Duration::minutes(5),
            }))
            .unwrap(),
        )
        .unwrap();
        let status = mailbox_status_section(temp.path(), Some("retry-session"));
        assert!(status.contains("rate limited"), "{status}");
        assert!(!status.contains("stale"), "{status}");
    }
}

#[cfg(test)]
mod bounded_health_tests {
    use super::*;

    #[test]
    fn cas_4ac8_persisted_huge_cooldown_cannot_keep_dead_daemon_fresh() {
        let temp = tempfile::tempdir().unwrap();
        let file = health_path(temp.path(), "huge-delay");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            file,
            serde_json::to_vec(&serde_json::json!({
                "written_at": chrono::Utc::now() - chrono::Duration::minutes(20),
                "receiving": false,
                "cause": "rate limited (429)",
                "next_retry_at": chrono::DateTime::<chrono::Utc>::MAX_UTC,
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(mailbox_status_section(temp.path(), Some("huge-delay")).contains("stale"));
        let runtime = PeerMailboxRuntime::start(temp.path(), "new-delay").unwrap();
        runtime.record_health(false, "rate limited (429)", &[], Some(Duration::MAX));
        let health: MailboxHealth =
            serde_json::from_slice(&std::fs::read(health_path(temp.path(), "new-delay")).unwrap())
                .unwrap();
        let delay = health.next_retry_at.unwrap() - health.written_at;
        assert!(delay >= chrono::Duration::seconds(899) && delay <= chrono::Duration::seconds(901));
    }
}
