//! The models a Commander picker offers one session (cas-3786): the
//! supervisor's own harness and account, read from that harness's own list.
//! Reading only; sending the pick stays behind `pane:input` and the input lease.
use super::*;
use crate::hub::factory_hooks::factory_host;
use crate::hub::factory_wire::ModelOption;

#[derive(Serialize)]
struct Current {
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

#[derive(Serialize)]
struct Group {
    /// The model family; absent when the harness's list has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    models: Vec<ModelOption>,
}

#[derive(Serialize)]
struct Models {
    session: String,
    harness: String,
    current: Current,
    /// `session`: the pick ends with the session. `default`: it also becomes
    /// the account's default for new sessions. Absent for an unmeasured harness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pick_scope: Option<&'static str>,
    /// Empty for a harness nobody has measured.
    groups: Vec<Group>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
    /// When the list was last read. A list that could not be read again keeps
    /// its earlier time and says `stale`.
    #[serde(skip_serializing_if = "Option::is_none")]
    read_at: Option<chrono::DateTime<chrono::Utc>>,
    stale: bool,
}

fn groups(models: Vec<ModelOption>) -> Vec<Group> {
    let mut groups: Vec<(String, Vec<ModelOption>)> = Vec::new();
    for model in models {
        match groups.iter_mut().find(|(family, _)| *family == model.group) {
            Some((_, members)) => members.push(model),
            None => groups.push((model.group.clone(), vec![model])),
        }
    }
    groups.into_iter().map(|(family, models)| Group { label: Some(family).filter(|family| !family.is_empty()), models }).collect()
}

fn read(row: HubSession) -> Option<Models> {
    let cli = crate::harness_policy::parse_harness(row.harness.as_deref()?)?;
    let home = dirs::home_dir()?;
    let dir = row.account.as_deref().and_then(|key| crate::hub::session_account::dir(&home, key));
    let gateway_root = match (cli, row.supervisor_route.as_deref(), row.project_dir.as_deref()) {
        (cas_mux::SupervisorCli::Claude, Some("gateway"), Some(project)) =>
            crate::store::project_cas_root(std::path::Path::new(project)),
        _ => None,
    };
    let list = factory_host().model_list(cli, dir.as_deref(), gateway_root.as_deref());
    Some(Models {
        session: row.name,
        harness: cli.backend().name().to_owned(),
        current: Current { model: row.model, effort: row.effort },
        pick_scope: list.as_ref().map(|_| if crate::account_selection::pick_is_session_only(cli) { "session" } else { "default" }),
        source: list.as_ref().map(|list| list.source),
        read_at: list.as_ref().map(|list| list.read_at),
        stale: list.as_ref().is_some_and(|list| list.stale),
        groups: list.map(|list| groups(list.models)).unwrap_or_default(),
    })
}

pub(super) async fn models<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/models");
    if let Err(error) = authorize(&state, HubAction::SessionRead, Scope::PaneRead, &headers, "GET", &uri) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    if !valid_session_name(&session) {
        return with_cors(generic_not_found(), &headers);
    }
    let row = match state.catalog.list().await {
        Ok(sessions) => sessions.into_iter().find(|row| row.name == session),
        Err(error) => return with_cors(internal_error(error), &headers),
    };
    let Some(row) = row else { return with_cors(generic_not_found(), &headers) };
    match tokio::task::spawn_blocking(move || read(row)).await {
        Ok(Some(models)) => with_cors(Json(models).into_response(), &headers),
        Ok(None) => with_cors(generic_not_found(), &headers),
        Err(error) => with_cors(internal_error(error.into()), &headers),
    }
}
