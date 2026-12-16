use anyhow::Context;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::{
    ClientPermissionRequired, HubState, ScopeDenied, authorize, internal_error, launch_error,
    origin, request_origin, unauthorized, unauthorized_for, with_cors,
};
use crate::hub::{AuthContext, AuthStore, HubAction, PairingExchange, PairingExchangeError, Scope, SessionReadModel};

pub(super) async fn pairing_exchange<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(mut exchange): Json<PairingExchange>,
) -> Response {
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    if origin(&headers).as_deref() != Some(exchange.controller_origin.as_str()) {
        return unauthorized();
    }
    let bound_origin = auth
        .pairing_exchange_matches(
            &exchange.token,
            &exchange.hub_id,
            &exchange.controller_origin,
        )
        .unwrap_or(false);
    exchange.source = exchange.controller_origin.clone();
    match auth.exchange_pairing(exchange, chrono::Utc::now()) {
        Ok(credential) => with_cors(Json(credential).into_response(), &headers),
        Err(PairingExchangeError::Conflict) if bound_origin => with_cors((StatusCode::CONFLICT, Json(serde_json::json!({"error":"installation_conflict"}))).into_response(), &headers),
        Err(PairingExchangeError::Throttled {
            retry_after_seconds,
        }) if bound_origin => with_cors(pairing_throttled(retry_after_seconds), &headers),
        Err(_) if bound_origin => with_cors(unauthorized(), &headers),
        Err(_) => unauthorized(),
    }
}

#[derive(Deserialize)]
pub(super) struct InstallationProtocolRequest { controller_origin: String, pairing_token_hash: String }

pub(super) async fn installation_protocol<R: SessionReadModel>(
    State(state): State<HubState<R>>, headers: HeaderMap, Json(request): Json<InstallationProtocolRequest>,
) -> Response {
    if origin(&headers).as_deref() != Some(request.controller_origin.as_str()) {
        return unauthorized();
    }
    if state.auth.as_ref().is_none_or(|auth| !auth.installation_protocol_matches(&request.pairing_token_hash, &request.controller_origin, chrono::Utc::now()).unwrap_or(false)) {
        return unauthorized();
    }
    with_cors(Json(serde_json::json!({"installation_protocol":1})).into_response(), &headers)
}

pub(super) async fn installation_commit<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(action): Json<crate::hub::auth::InstallationAction>,
) -> Response {
    installation_transition(state, headers, action, true)
}
pub(super) async fn installation_abort<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(action): Json<crate::hub::auth::InstallationAction>,
) -> Response {
    installation_transition(state, headers, action, false)
}
fn installation_transition<R: SessionReadModel>(
    state: HubState<R>,
    headers: HeaderMap,
    action: crate::hub::auth::InstallationAction,
    commit: bool,
) -> Response {
    if origin(&headers).as_deref() != Some(action.controller_origin.as_str()) {
        return unauthorized();
    }
    let Some(auth) = state.auth else {
        return unauthorized();
    };
    match auth.installation_action(action, commit, chrono::Utc::now()) {
        Ok(()) => with_cors(StatusCode::NO_CONTENT.into_response(), &headers),
        Err(_) => with_cors(
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error":"installation_conflict"})),
            )
                .into_response(),
            &headers,
        ),
    }
}
pub(super) async fn installation_inventory<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/auth/devices",
    ) {
        Ok(Some(context)) => context,
        _ => return with_cors(unauthorized(), &headers),
    };
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    match auth.list_devices() {
        Ok(devices) => with_cors(
            Json(
                devices
                    .into_iter()
                    .filter(|d| context.has(Scope::HubAdmin) || d.device_id == context.device_id)
                    .collect::<Vec<_>>(),
            )
            .into_response(),
            &headers,
        ),
        Err(error) => with_cors(internal_error(error), &headers),
    }
}
pub(super) async fn installation_revoke<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(device): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/auth/devices/{device}/revoke");
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::MachineRead,
        &headers,
        "POST",
        &uri,
    ) {
        Ok(Some(context)) => context,
        _ => return with_cors(unauthorized(), &headers),
    };
    if context.device_id != device && !context.has(Scope::HubAdmin) {
        return with_cors(unauthorized(), &headers);
    }
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    if auth
        .ensure_active_context(&context, chrono::Utc::now())
        .is_err()
    {
        return with_cors(unauthorized(), &headers);
    }
    match auth.revoke_installation(&context, &device, chrono::Utc::now()) {
        Ok(_) => with_cors(StatusCode::NO_CONTENT.into_response(), &headers),
        Err(error) => with_cors(internal_error(error), &headers),
    }
}

fn pairing_throttled(retry_after_seconds: u64) -> Response {
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({"error":"slow_down"})),
    )
        .into_response();
    response.headers_mut().insert(
        "retry-after",
        HeaderValue::from_str(&retry_after_seconds.to_string())
            .expect("a decimal retry delay is a valid header value"),
    );
    response.headers_mut().insert(
        "access-control-expose-headers",
        HeaderValue::from_static("Retry-After"),
    );
    response
}

pub(super) async fn refresh_credential<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    let Some(request_origin) = origin(&headers) else {
        return unauthorized();
    };
    let Some(authorization) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
    else {
        return unauthorized();
    };
    let Some(proof) = headers.get("dpop").and_then(|value| value.to_str().ok()) else {
        return unauthorized();
    };
    match auth.refresh_device_credential(
        authorization,
        proof,
        &request_origin,
        "POST",
        "/v1/auth/refresh",
        chrono::Utc::now(),
    ) {
        Ok(credential) => with_cors(Json(credential).into_response(), &headers),
        Err(error) => with_cors(unauthorized_for(&error), &headers),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SelfGrantRequest {
    add: Vec<String>,
}

pub(super) async fn grant_own_scopes<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<SelfGrantRequest>,
) -> Response {
    let Some(auth) = &state.auth else {
        return with_cors(unauthorized(), &headers);
    };
    let context = (|| -> anyhow::Result<AuthContext> {
        let origin = request_origin(&state, HubAction::Mutation, &headers, "POST")?;
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .context("authorization required")?;
        let proof = headers
            .get("dpop")
            .and_then(|value| value.to_str().ok())
            .context("proof required")?;
        auth.authenticate_dpop(
            authorization,
            proof,
            &origin,
            "POST",
            "/v1/auth/scopes",
            chrono::Utc::now(),
        )
    })();
    let context = match context {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    // cas-9b08: session launch and factory:operate are the only scopes a
    // device may add itself; factory:manage and hub:admin need an invitation.
    let scope = match request.add.as_slice() {
        [one] if one == "session-launch" => Scope::SessionLaunch,
        [one] if one == "factory-operate" => Scope::FactoryOperate,
        _ => {
            return with_cors((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"invalid_scope", "detail":"Only session-launch or factory-operate may be added"}))).into_response(), &headers);
        }
    };
    match auth.grant_own_scope(&context, scope, chrono::Utc::now()) {
        Ok(scopes) => with_cors(Json(serde_json::json!({"scopes":scopes})).into_response(), &headers),
        Err(error) if error.to_string() == "scope denied" => with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied", "detail": if scope == Scope::FactoryOperate { "Pair with a control invitation to allow managing workers" } else { "Pair with a control invitation to allow starting sessions" }}))).into_response(), &headers),
        Err(error) => {
            tracing::error!(%error, scope = scope.as_str(), "self-grant failed");
            with_cors((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"grant_failed"}))).into_response(), &headers)
        }
    }
}

/// DPoP-authenticate a mutation on `path` (the grant_own_scopes pattern).
fn authenticate_mutation<R: SessionReadModel>(
    state: &HubState<R>,
    auth: &AuthStore,
    headers: &HeaderMap,
    path: &str,
) -> anyhow::Result<AuthContext> {
    let origin = request_origin(state, HubAction::Mutation, headers, "POST")?;
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .context("authorization required")?;
    let proof = headers
        .get("dpop")
        .and_then(|value| value.to_str().ok())
        .context("proof required")?;
    let context = auth.authenticate_dpop(authorization, proof, &origin, "POST", path, chrono::Utc::now())?;
    // cas-93d1: a preview origin never mutates.
    if context.preview { return Err(ScopeDenied.into()); }
    Ok(context)
}

/// cas-4634: a one-use challenge for this device's account enrollment
/// assertion (contract §5.5). The device names it to the cloud, which signs
/// it into a `psc-op-enrollment+jwt` for this hub.
pub(super) async fn account_challenge<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let Some(auth) = &state.auth else {
        return with_cors(unauthorized(), &headers);
    };
    let context = match authenticate_mutation(&state, auth, &headers, "/v1/auth/account/challenge") {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match auth.issue_account_challenge(&context, chrono::Utc::now()) {
        Ok((challenge, expires_at)) => with_cors(
            Json(serde_json::json!({"hub_id": state.machine.id, "hub_challenge": challenge, "expires_at": expires_at})).into_response(),
            &headers,
        ),
        Err(error) => {
            tracing::error!(%error, "account challenge failed");
            with_cors((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"challenge_failed"}))).into_response(), &headers)
        }
    }
}

#[derive(Deserialize)]
pub(super) struct AccountEnrollmentRequest {
    assertion: String,
}

/// cas-4634: verify the cloud's enrollment assertion and bind this exact
/// installation to the asserted account device. Every refusal is a closed
/// code; the assertion itself is never logged.
pub(super) async fn account_enrollment<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<AccountEnrollmentRequest>,
) -> Response {
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let context = match authenticate_mutation(&state, &auth, &headers, "/v1/auth/account/enrollment") {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    if request.assertion.len() > 16 * 1024 {
        return with_cors((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"assertion_malformed"}))).into_response(), &headers);
    }
    let verifier = crate::hub::operator_inbox::assertion::HubVerifier::shared(auth.state_dir());
    let token = request.assertion;
    let outcome = tokio::task::spawn_blocking(move || {
        let now = chrono::Utc::now();
        let (assertion, account) = match verifier.verify(&token, now) {
            Ok(verified) => verified,
            Err(error) => return Ok(Err(error.code())),
        };
        auth.bind_account(&context, &assertion, Some(&account), now)
            .map(|bound| bound.map_err(|refusal| match refusal {
                crate::hub::auth::EnrollmentRefusal::ChallengeUnknown => "challenge_unknown",
                crate::hub::auth::EnrollmentRefusal::ChallengeExpired => "challenge_expired",
                crate::hub::auth::EnrollmentRefusal::WrongHub => "wrong_hub",
                crate::hub::auth::EnrollmentRefusal::AssertionExpired => "assertion_expired",
                crate::hub::auth::EnrollmentRefusal::InstallationMismatch => "installation_mismatch",
                crate::hub::auth::EnrollmentRefusal::OriginMismatch => "origin_mismatch",
                crate::hub::auth::EnrollmentRefusal::AccountMismatch => "account_mismatch",
                crate::hub::auth::EnrollmentRefusal::HubNotEnrolled => "hub_not_enrolled",
            }))
    })
    .await;
    match outcome {
        Ok(Ok(Ok(enrollment))) => with_cors(Json(serde_json::json!({"account_enrollment": enrollment})).into_response(), &headers),
        Ok(Ok(Err(code))) => {
            let status = match code {
                "issuer_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
                "hub_not_enrolled" => StatusCode::CONFLICT,
                _ => StatusCode::FORBIDDEN,
            };
            with_cors((status, Json(serde_json::json!({"error": code}))).into_response(), &headers)
        }
        Ok(Err(error)) => with_cors(unauthorized_for(&error), &headers),
        Err(_) => with_cors((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"enrollment_failed"}))).into_response(), &headers),
    }
}

#[derive(Deserialize)]
pub(super) struct TicketRequest {
    #[serde(default)]
    session: Option<String>,
}

pub(super) async fn websocket_ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<TicketRequest>,
) -> Response {
    let uri = "/v1/auth/websocket-ticket";
    let context = match authorize(
        &state,
        HubAction::PaneRead,
        Scope::PaneRead,
        &headers,
        "POST",
        uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let (session, endpoint) = match request.session {
        Some(session) => {
            let endpoint = format!("/v1/sessions/{session}/attach");
            (session, endpoint)
        }
        None => ("*".to_owned(), "/v1/attach".to_owned()),
    };
    match state.auth.as_ref().unwrap().issue_ws_ticket(
        &context,
        &session,
        &endpoint,
        chrono::Utc::now(),
    ) {
        Ok(ticket) => with_cors(
            Json(serde_json::json!({"ticket":ticket.ticket,"expires_at":ticket.expires_at}))
                .into_response(),
            &headers,
        ),
        Err(_) => unauthorized(),
    }
}

/// cas-b5c8: body of `POST /v1/operator/pairings`. The dialog names the scopes
/// the operator confirms; the hub mints exactly those or refuses.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OperatorPairingRequest {
    origin: String,
    scopes: Vec<String>,
}

/// cas-b5c8: the one operator-only action Commander may run in place of a
/// terminal: mint a read-only pairing invitation, like `cas hub pair` with its
/// default scopes. The attestation is the device credential: a DPoP-verified,
/// non-preview device holding `pane:input`. A session or agent holds none, and
/// `cas hub pair`'s own agent-context refusal (cas-3c26) is untouched. The link
/// is returned to that device only: it is never queued to the supervisor or
/// written to the conversation, where an agent could read it.
pub(super) async fn operator_pairing<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<OperatorPairingRequest>,
) -> Response {
    const ACTION: &str = "operator_pair";
    let scope = Scope::PaneInput;
    let context = match authorize(&state, HubAction::Mutation, scope, &headers, "POST", "/v1/operator/pairings") {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors(
                (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"error":"scope_denied", "required_scope":scope.as_str()})),
                )
                    .into_response(),
                &headers,
            );
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let refused = |code: &str, detail: &str| with_cors(launch_error(StatusCode::BAD_REQUEST, code, detail), &headers);
    let confirmed = request
        .scopes
        .iter()
        .map(|scope| Scope::parse(scope))
        .collect::<anyhow::Result<std::collections::BTreeSet<_>>>();
    if confirmed.ok() != Some(Scope::default_read_only()) {
        return refused("scope_not_allowed", "Commander can only create a read-only pairing link");
    }
    // The browser pairs with `location.origin`, so mint under that spelling.
    let Ok(origin) = crate::hub::auth::canonical_origin(request.origin.trim().trim_end_matches('/')) else {
        return refused("invalid_origin", "Enter the address the other device opens Commander at, such as https://machine.tailnet.ts.net");
    };
    let now = chrono::Utc::now();
    if auth.ensure_active_context(&context, now).is_err() {
        return with_cors(
            launch_error(StatusCode::UNAUTHORIZED, "revoked", "device credential is no longer active"),
            &headers,
        );
    }
    let subject = format!("origin={origin} scopes=machine:read,session:read,pane:read");
    if let Err(error) = auth.audit_operator_action(&context, "requested", ACTION, scope, subject.clone(), now) {
        return with_cors(
            launch_error(StatusCode::INTERNAL_SERVER_ERROR, "audit_unavailable", &error.to_string()),
            &headers,
        );
    }
    let prefill = crate::hub::PairingPrefill {
        hub_url: state.publication.lock().unwrap().metadata.transport.public_url.clone(),
        machine_label: hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty()),
    };
    let minted = auth
        .mint_pairing(&origin, Scope::default_read_only(), now)
        .map(|invitation| invitation.with_prefill(prefill));
    let (status, body, outcome) = match &minted {
        Ok(invitation) => {
            let mut body = serde_json::to_value(invitation).unwrap_or_default();
            body["origin"] = origin.clone().into();
            body["qr"] = qrcode::QrCode::new(invitation.url.as_bytes())
                .map(|code| {
                    let modules: String = code
                        .to_colors()
                        .into_iter()
                        .map(|color| if color == qrcode::Color::Dark { '1' } else { '0' })
                        .collect();
                    serde_json::json!({"size": code.width(), "modules": modules})
                })
                .unwrap_or_default();
            (StatusCode::OK, body, "allowed")
        }
        Err(error) => {
            tracing::warn!(%error, "cas-b5c8: Commander pairing could not be minted");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"error": "pairing_failed"}),
                "failed",
            )
        }
    };
    if let Err(error) = auth.audit_operator_action(&context, outcome, ACTION, scope, subject, chrono::Utc::now()) {
        tracing::warn!(%error, "cas-b5c8: Commander pairing outcome audit row could not be written");
    }
    let mut response = with_cors((status, Json(body)).into_response(), &headers);
    // The body carries a one-time credential.
    response.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

#[derive(Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub(super) enum LeaseRefusal {
    Unauthorized,
    #[serde(rename = "unauthorized")]
    UnauthorizedWithReason {
        reason: &'static str,
        retryable: bool,
        server_time: i64,
    },
    ScopeDenied { required_scope: &'static str, message: String },
    LeaseUnavailable,
    AuthStoreUnavailable {
        #[cfg_attr(test, schemars(extend("const" = crate::hub::AuthStoreUnavailable::CODE)))]
        reason: &'static str,
        #[cfg_attr(test, schemars(extend("const" = true)))]
        retryable: bool,
        server_time: i64,
    },
}

// gate-audit[force]: selector Chooses the HubAdmin takeover operation with its own required scope; does not bypass authentication or that scope.
pub(super) async fn acquire_lease<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(request): Json<LeaseRequest>,
) -> Response {
    let uri = format!("/v1/sessions/{session}/lease");
    let required_scope = if request.force {
        Scope::HubAdmin
    } else {
        Scope::PaneInput
    };
    let context = match authorize(
        &state,
        HubAction::Mutation,
        required_scope,
        &headers,
        "POST",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) if error.to_string() == "scope denied" && required_scope == Scope::PaneInput => {
            return with_cors((StatusCode::FORBIDDEN, Json(LeaseRefusal::ScopeDenied {
                required_scope: Scope::PaneInput.as_str(),
                message: ClientPermissionRequired::PaneInput.to_string(),
            })).into_response(), &headers);
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match state.auth.as_ref().unwrap().acquire_or_force_lease(
        &context,
        &session,
        chrono::Utc::now(),
        request.force,
    ) {
        Ok(_) => {
            state.events.controller_changed(&session);
            match state
                .auth
                .as_ref()
                .unwrap()
                .lease_status(&context, &session, chrono::Utc::now())
            {
                Ok(summary) => with_cors(Json(summary).into_response(), &headers),
                Err(_) => unauthorized(),
            }
        }
        Err(_) => with_cors(
            (
                StatusCode::CONFLICT,
                Json(LeaseRefusal::LeaseUnavailable),
            )
                .into_response(),
            &headers,
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct LeaseRequest {
    #[serde(default)]
    force: bool,
}

pub(super) async fn lease_status<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/lease");
    let context = match authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "GET",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match state
        .auth
        .as_ref()
        .unwrap()
        .lease_status(&context, &session, chrono::Utc::now())
    {
        Ok(summary) => with_cors(Json(summary).into_response(), &headers),
        Err(_) => unauthorized(),
    }
}

pub(super) async fn release_lease<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/lease");
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::PaneInput,
        &headers,
        "DELETE",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match state
        .auth
        .as_ref()
        .unwrap()
        .release_lease(&context, &session, chrono::Utc::now())
    {
        Ok(()) => {
            state.events.controller_changed(&session);
            with_cors(StatusCode::NO_CONTENT.into_response(), &headers)
        }
        Err(_) => unauthorized(),
    }
}
