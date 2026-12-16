//! A Commander browser tells the hub how long a launch kept its dialog open
//! (cas-64fb9). Only the browser sees the click and the close; the hub lines
//! those two times up with its own launch marks so `cas timings` shows the
//! whole wait. Numbers and the session's name only; nothing else is accepted.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LaunchTimingReport {
    session: String,
    click_to_accepted_ms: u32,
    click_to_close_ms: u32,
}

/// The device that started the launch reports it, so the launch scope is the gate.
pub(super) async fn report<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(report): Json<LaunchTimingReport>,
) -> Response {
    if let Err(error) = authorize(&state, HubAction::Mutation, Scope::SessionLaunch, &headers, "POST", "/v1/launch/timings") {
        return with_cors(unauthorized_for(&error), &headers);
    }
    let times = crate::timings::DialogTimes {
        click_to_accepted_ms: report.click_to_accepted_ms,
        click_to_close_ms: report.click_to_close_ms,
    };
    if !valid_session_name(&report.session) || !times.in_bounds() {
        return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_timing", "a launched session's name and two times under ten minutes"), &headers);
    }
    let recorded = tokio::task::spawn_blocking(move || crate::timings::dialog_report(&report.session, times))
        .await
        .unwrap_or(false);
    with_cors(Json(serde_json::json!({"recorded": recorded})).into_response(), &headers)
}
