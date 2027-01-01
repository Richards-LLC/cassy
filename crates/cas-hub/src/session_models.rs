//! The models a Commander picker offers one session (cas-3786): the
//! supervisor's own harness and account, read from that harness's own list.
//! Reading only; sending the pick stays behind `pane:input` and the input lease.
use super::*;
use crate::hub::factory_hooks::factory_host;
use crate::hub::factory_wire::{ModelList, ModelOption};
use cas_pty::LocalModel;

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
    /// Why there is nothing to pick from.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// The models loaded on this machine now. A running session never moves to a
/// hosted one, so those are not offered.
fn opencode_list(read: Option<Result<Vec<LocalModel>, String>>) -> (Option<ModelList>, Option<String>) {
    let models = match read {
        Some(Ok(models)) => models,
        Some(Err(reason)) => return (None, Some(reason)),
        None => return (None, Some("OpenCode was not found on this machine.".to_owned())),
    };
    let (ready, unready): (Vec<_>, Vec<_>) = models.into_iter().filter(|model| model.local).partition(|model| model.problem.is_none());
    let reason = ready.is_empty().then(|| {
        let why: Vec<_> = unready.into_iter().filter_map(|model| Some(format!("{}: {}.", model.selector, model.problem?.trim_end_matches('.')))).collect();
        if why.is_empty() { "No local model is loaded. Load one, then refresh.".to_owned() } else { why.join(" ") }
    });
    let models = ready.into_iter().map(|model| ModelOption {
        label: model.selector.clone(), id: model.selector, group: String::new(), efforts: model.variants, default_effort: model.default_variant, speeds: Vec::new(),
    }).collect();
    (Some(ModelList { models, source: "the local model servers OpenCode uses", read_at: chrono::Utc::now(), stale: false }), reason)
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
    let (list, reason) = if cli == cas_mux::SupervisorCli::OpenCode {
        opencode_list(launch::with_opencode(row.project_dir.as_deref().map(std::path::PathBuf::from), cas_pty::OpenCodeAt::local_models))
    } else {
        (factory_host().model_list(cli, dir.as_deref(), gateway_root.as_deref()), None)
    };
    Some(Models {
        session: row.name,
        harness: cli.backend().name().to_owned(),
        current: Current { model: row.model, effort: row.effort },
        pick_scope: list.as_ref().map(|_| if crate::account_selection::pick_is_session_only(cli) { "session" } else { "default" }),
        source: list.as_ref().map(|list| list.source),
        read_at: list.as_ref().map(|list| list.read_at),
        stale: list.as_ref().is_some_and(|list| list.stale),
        reason,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_opencode_session_is_offered_only_the_local_models_loaded_now() {
        let model = |id: &str, local, reason: Option<&str>| LocalModel { selector: id.into(), local, problem: reason.map(str::to_owned), variants: vec![], default_variant: None };
        let ids = |read| {
            let (list, reason) = opencode_list(read);
            (list.map(|list| list.models.into_iter().map(|model| model.id).collect::<Vec<_>>()), reason)
        };
        let variants = LocalModel { variants: vec!["low".into(), "medium".into()], default_variant: Some("medium".into()), ..model("local/one", true, None) };
        let (list, _) = opencode_list(Some(Ok(vec![variants, model("local/two", true, None)])));
        let models = list.unwrap().models;
        assert_eq!(models[0].efforts, ["low", "medium"]);
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert!(models[1].efforts.is_empty() && models[1].default_effort.is_none());
        let unloaded = model("local-b/two", true, Some("the server did not answer."));
        assert_eq!(ids(Some(Ok(vec![model("local-a/org/one", true, None), model("local-c/elsewhere", false, None), unloaded.clone()]))),
            (Some(vec!["local-a/org/one".to_owned()]), None));
        assert_eq!(ids(Some(Ok(vec![unloaded]))), (Some(vec![]), Some("local-b/two: the server did not answer.".to_owned())));
        assert_eq!(ids(Some(Err("no answer".into()))), (None, Some("no answer".to_owned())));
    }
}
