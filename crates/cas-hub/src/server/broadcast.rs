//! One operator message to all of the operator's own live supervisors
//! (GH #2931). Each hub answers for its own machine; Commander asks every
//! paired machine and joins the answers.
//!
//! On a machine enrolled in an account, sessions belong to that account: they
//! are the caller's only when the caller's device holds a verified enrollment
//! in the same one. A machine in no account has no owner to compare, so a
//! device it paired with `pane:input` counts as its local operator, and the
//! preview says so. Labels prove nothing and are never read.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::{
    HubState, ScopeDenied, authorize, dismissed_sessions, internal_error, launch_error,
    supervisor_sessions, unauthorized, unauthorized_for, verified_attribution, with_cors,
};
use crate::hub::operator_inbox::machine::PrincipalStore;
use crate::hub::{AuthContext, AuthStore, HubAction, HubSession, Scope, SessionReadModel};

const PATH: &str = "/v1/broadcast";
const ACTION: &str = "broadcast";
/// How long a retried `client_ref` gets its first answer, as fleet operations do.
const REPLAY_TTL: Duration = Duration::from_secs(10 * 60);
/// How long a send waits for the session daemons to confirm delivery. A busy
/// supervisor takes longer and is reported as queued.
const DELIVERY_WAIT: Duration = Duration::from_secs(2);
const DELIVERY_POLL: Duration = Duration::from_millis(100);

/// Finished broadcasts by (device, client_ref). Held for a whole send, so a
/// repeat that arrives meanwhile waits for the first answer.
pub(super) type Replays = Arc<tokio::sync::Mutex<HashMap<(String, String), (Instant, Vec<Recipient>)>>>;

#[derive(Serialize)]
struct Preview {
    machine_id: String,
    ownership: Ownership,
    count: usize,
    supervisors: Vec<Supervisor>,
}

/// Why this machine's supervisors are, or are not, the caller's.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Ownership {
    /// The device and the machine are enrolled in the same account.
    Account,
    /// The machine is in no account; the device is paired to it for input.
    LocalPairing,
    /// The machine is in an account this device is not verified into.
    None,
}

#[derive(Serialize)]
struct Supervisor {
    session: String,
    started_at: Option<String>,
    supervisor: String,
    project: String,
}

#[derive(Deserialize)]
pub(super) struct BroadcastRequest {
    client_ref: String,
    text: String,
    /// The previewed supervisors the operator confirmed.
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    session: String,
    started_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Delivered,
    /// Stored for the supervisor, which has not taken it yet.
    Queued,
    /// No longer live, so nothing was sent.
    Offline,
    Failed,
}

#[derive(Clone, Serialize)]
pub(super) struct Recipient {
    session: String,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notification_id: Option<i64>,
}

/// A broadcast is a message and input to several terminals' agents at once, so
/// it needs `pane:input` as well as the `message:send` a single message needs.
fn operator<R: SessionReadModel>(
    state: &HubState<R>,
    action: HubAction,
    method: &str,
    headers: &HeaderMap,
) -> Result<(AuthStore, AuthContext), Response> {
    let denied = |scope: Scope| {
        (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": "scope_denied", "required_scope": scope.as_str()})))
            .into_response()
    };
    match authorize(state, action, Scope::PaneInput, headers, method, PATH) {
        Ok(Some(context)) if !context.has(Scope::MessageSend) => Err(denied(Scope::MessageSend)),
        Ok(Some(context)) => Ok((state.auth.clone().ok_or_else(unauthorized)?, context)),
        Ok(None) => Err(unauthorized()),
        Err(error) if error.is::<ScopeDenied>() => Err(denied(Scope::PaneInput)),
        Err(error) => Err(unauthorized_for(&error)),
    }
}

/// The caller's own live supervisors on this machine; none at all when the
/// machine is not the caller's.
async fn own_supervisors<R: SessionReadModel>(
    state: &HubState<R>,
    auth: &AuthStore,
    context: &AuthContext,
) -> anyhow::Result<(Ownership, Vec<HubSession>)> {
    let ownership = match PrincipalStore::new(auth.state_dir()).load()? {
        None => Ownership::LocalPairing,
        Some(machine) if auth.enrolled_account(context)?.as_ref() == Some(&machine.account_id) => Ownership::Account,
        Some(_) => return Ok((Ownership::None, Vec::new())),
    };
    let mut sessions = supervisor_sessions(state.catalog.list().await?, false);
    let mut failure = None;
    sessions.retain(|session| {
        let dismissed = dismissed_sessions::is_dismissed(auth.root(), session)
            .unwrap_or_else(|error| { failure = Some(error); true });
        !session.dormant && !dismissed
    });
    failure.map_or(Ok((ownership, sessions)), Err)
}

pub(super) async fn preview<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let (auth, context) = match operator(&state, HubAction::SessionRead, "GET", &headers) {
        Ok(operator) => operator,
        Err(refusal) => return with_cors(refusal, &headers),
    };
    let response = match own_supervisors(&state, &auth, &context).await {
        Ok((ownership, sessions)) => {
            let supervisors: Vec<_> = sessions.into_iter().map(|session| Supervisor {
                project: project(&session),
                session: session.name,
                started_at: session.started_at,
                supervisor: session.supervisor,
            }).collect();
            Json(Preview { machine_id: state.machine.id, ownership, count: supervisors.len(), supervisors }).into_response()
        }
        Err(error) => internal_error(error),
    };
    with_cors(response, &headers)
}

fn project(session: &HubSession) -> String {
    let folder = || std::path::Path::new(session.project_dir.as_deref()?).file_name()?.to_str().map(str::to_owned);
    session.project_name.clone().or_else(folder).unwrap_or_else(|| session.name.clone())
}

pub(super) async fn send<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<BroadcastRequest>,
) -> Response {
    let (auth, context) = match operator(&state, HubAction::Mutation, "POST", &headers) {
        Ok(operator) => operator,
        Err(refusal) => return with_cors(refusal, &headers),
    };
    let client_ref = request.client_ref.trim();
    if client_ref.is_empty() || client_ref.len() > 128 || request.text.trim().is_empty() {
        return with_cors(
            launch_error(StatusCode::BAD_REQUEST, "invalid_broadcast", "A broadcast needs a message and a client_ref of 1-128 characters."),
            &headers,
        );
    }
    // Detached: a browser that hangs up must not leave a half-sent broadcast
    // with no remembered answer, which its retry would send twice.
    let response = match tokio::spawn(broadcast(state, auth, context, request)).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error.into()),
    };
    with_cors(response, &headers)
}

async fn broadcast<R: SessionReadModel>(
    state: HubState<R>,
    auth: AuthStore,
    context: AuthContext,
    request: BroadcastRequest,
) -> anyhow::Result<Response> {
    let client_ref = request.client_ref.trim().to_owned();
    let answer = |recipients: &[Recipient]| {
        Json(serde_json::json!({"client_ref": client_ref, "recipients": recipients})).into_response()
    };
    let mut replays = state.broadcasts.lock().await;
    replays.retain(|_, (at, _)| at.elapsed() < REPLAY_TTL);
    let key = (context.device_id.clone(), client_ref.clone());
    if let Some((_, recipients)) = replays.get(&key) {
        return Ok(answer(recipients));
    }
    if auth.ensure_active_context(&context, chrono::Utc::now()).is_err() {
        return Ok(launch_error(StatusCode::UNAUTHORIZED, "revoked", "device credential is no longer active"));
    }
    let (ownership, live) = own_supervisors(&state, &auth, &context).await?;
    if ownership == Ownership::None {
        auth.audit(Some(&context), "denied", ACTION, Some(Scope::PaneInput), None, chrono::Utc::now())?;
        return Ok(launch_error(StatusCode::CONFLICT, "not_owner", "This machine belongs to an account this device is not enrolled in."));
    }

    // Only what the operator confirmed, once each, and only the same session:
    // one that ended, or was replaced under its name, is offline.
    let targets: BTreeMap<_, _> = request.targets.into_iter().map(|target| (target.session, target.started_at)).collect();
    let mut recipients = Vec::new();
    let mut waiting = Vec::new();
    for (name, started_at) in targets {
        let session = live.iter().find(|session| session.name == name && session.started_at == started_at);
        let cas_dir = session.and_then(|session| Some(PathBuf::from(session.project_dir.as_deref()?).join(".cas")));
        let (status, detail, notification_id) = match (session, cas_dir) {
            (None, _) => (Status::Offline, None, None),
            (Some(_), None) => (Status::Failed, Some("This session has no project folder.".to_owned()), None),
            (Some(_), Some(cas_dir)) => match deliver(&auth, &context, &cas_dir, &name, &request.text, &client_ref).await {
                Ok(id) => {
                    waiting.push((recipients.len(), cas_dir, id));
                    (Status::Queued, None, Some(id))
                }
                Err(error) => {
                    tracing::warn!(%error, session = %name, "broadcast not queued");
                    (Status::Failed, Some("The message could not be saved for this supervisor.".to_owned()), None)
                }
            },
        };
        recipients.push(Recipient { session: name, status, detail, notification_id });
    }
    confirm_delivery(waiting, &mut recipients).await;

    for recipient in &recipients {
        let outcome = match recipient.status {
            Status::Delivered => "delivered",
            Status::Queued => "queued",
            Status::Offline => "offline",
            Status::Failed => "failed",
        };
        let detail = match recipient.notification_id {
            Some(id) => format!("client_ref={client_ref} notification_id={id}"),
            None => format!("client_ref={client_ref}"),
        };
        if let Err(error) = auth.audit_operation(&context, outcome, ACTION, Scope::PaneInput, &recipient.session, Some(detail), chrono::Utc::now()) {
            tracing::warn!(%error, session = %recipient.session, "broadcast outcome audit row could not be written");
        }
    }
    let response = answer(&recipients);
    replays.insert(key, (Instant::now(), recipients));
    Ok(response)
}

/// Queue one supervisor's copy as a verified operator turn in its own
/// conversation. Nothing is sent unless the request is on the audit log first.
async fn deliver(
    auth: &AuthStore,
    context: &AuthContext,
    cas_dir: &std::path::Path,
    session: &str,
    text: &str,
    client_ref: &str,
) -> anyhow::Result<i64> {
    auth.audit_operation(
        context, "requested", ACTION, Scope::PaneInput, session,
        Some(format!("client_ref={client_ref}")), chrono::Utc::now(),
    )?;
    let attribution = verified_attribution(context);
    let (cas_dir, session, text, client_ref) = (cas_dir.to_owned(), session.to_owned(), text.to_owned(), client_ref.to_owned());
    tokio::task::spawn_blocking(move || {
        let outcome = cas_sessions::commander_message::enqueue_commander_message_with_client_ref(
            &cas_dir, &session, "supervisor", &text, Some("Broadcast to all your supervisors"),
            false, None, Some(&client_ref), &attribution,
        )?;
        cas_runtime::factory_session::wake_daemon_after_enqueue(&cas_dir);
        Ok(outcome.id())
    })
    .await?
}

/// Turn `Queued` into `Delivered` for each message its daemon hands over
/// within [`DELIVERY_WAIT`]. An unreadable report stays queued, which is true.
async fn confirm_delivery(mut waiting: Vec<(usize, PathBuf, i64)>, recipients: &mut [Recipient]) {
    let deadline = Instant::now() + DELIVERY_WAIT;
    while !waiting.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(DELIVERY_POLL).await;
        let checked = tokio::task::spawn_blocking(move || {
            waiting.into_iter().map(|(index, cas_dir, id)| {
                let delivered = crate::store::open_prompt_queue_store(&cas_dir).ok()
                    .and_then(|queue| queue.message_delivery_report(id).ok().flatten())
                    .is_some_and(|report| report.delivered_at.is_some());
                (delivered, (index, cas_dir, id))
            }).collect::<Vec<_>>()
        }).await;
        let Ok(checked) = checked else { return };
        waiting = Vec::new();
        for (delivered, entry) in checked {
            if delivered { recipients[entry.0].status = Status::Delivered } else { waiting.push(entry) }
        }
    }
}
