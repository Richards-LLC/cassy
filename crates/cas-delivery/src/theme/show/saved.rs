//! Named firework shows in the team library. Playback uses the local show log.

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::cloud::auth::CloudRequestExt;
use crate::theme::library::{ThemeLibrary, checked_name, decode_for};
use crate::theme::ops::{Themes, require_role};
use crate::theme::store::Author;

use super::{Refusal, RefusalCode, bad, resolve, validate};

const RELEASE: &str = "release";

#[derive(Deserialize, Serialize)]
struct SavedShow {
    name: String,
    description: String,
    #[serde(skip_deserializing)]
    builtin: bool,
}

#[derive(Deserialize)]
struct ShowList {
    shows: Vec<SavedShow>,
}

#[derive(Deserialize)]
struct ShowResponse<T> {
    show: T,
}

#[derive(Deserialize)]
struct ShowSpec {
    spec: Map<String, Value>,
}

fn mutable_name(name: &str) -> Result<&str, Refusal> {
    let name = checked_name(name, "show")?;
    if name == RELEASE {
        return Err(Refusal::new(
            RefusalCode::BuiltinShow,
            "the built-in release show is immutable",
        ));
    }
    Ok(name)
}

fn replay_input(mut show: Value) -> Value {
    // A checked custom shell stores its derived count. Recompute it from the
    // pairs on replay, where the authored format requires that field to be absent.
    if let Some(shells) = show.get_mut("shells").and_then(Value::as_array_mut) {
        for shell in shells {
            if let Some(fields) = shell.as_object_mut()
                && fields.get("shape").and_then(Value::as_str) == Some("custom")
            {
                fields.remove("sparks");
            }
        }
    }
    show
}

pub(crate) fn list_saved(cas_root: Option<&Path>) -> Value {
    let mut shows = vec![SavedShow {
        name: RELEASE.to_owned(),
        description: "The built-in release celebration.".to_owned(),
        builtin: true,
    }];
    let team = ThemeLibrary::for_shows(cas_root).and_then(|library| {
        decode_for::<ShowList>(
            library
                .request("GET", library.collection_url())
                .cloud_call(),
            "show",
        )
    });
    match team {
        Ok(team) => {
            shows.extend(team.shows.into_iter().filter(|entry| entry.name != RELEASE));
            json!({"shows": shows})
        }
        Err(error) => json!({"shows": shows, "library_error": error}),
    }
}

pub(crate) fn play_saved(
    themes: &Themes,
    cas_root: Option<&Path>,
    author: Author,
    name: &str,
) -> Result<Value, Refusal> {
    require_role(&author)?;
    let name = checked_name(name, "show")?;
    let show = if name == RELEASE {
        json!(RELEASE)
    } else {
        let library = ThemeLibrary::for_shows(cas_root)?;
        let response: ShowResponse<ShowSpec> = decode_for(
            library
                .request("GET", &library.entry_url(name))
                .cloud_call(),
            "show",
        )?;
        replay_input(Value::Object(response.show.spec))
    };
    themes.celebrate(author, show, Utc::now())
}

pub(crate) fn save(
    themes: &Themes,
    cas_root: &Path,
    name: &str,
    description: Option<&str>,
    raw: Option<Value>,
    seq: Option<u64>,
    machine: &str,
) -> Result<Value, Refusal> {
    let name = mutable_name(name)?;
    let show = match (raw, seq) {
        (Some(raw), None) => resolve(raw)?,
        (None, Some(seq)) => replay_input(themes.recent_show(seq)?),
        _ => return Err(bad("save_show", "give exactly one of show or show_seq")),
    };
    let mut spec = validate(show)?;
    spec["name"] = json!(name);
    let library = ThemeLibrary::for_shows(Some(cas_root))?;
    let response: ShowResponse<SavedShow> = decode_for(
        library
            .request("PUT", &library.entry_url(name))
            .cloud_send_json(json!({
                "spec": spec, "description": description.unwrap_or_default(), "machine": machine,
            })),
        "show",
    )?;
    Ok(json!({"show": response.show}))
}

pub(crate) fn rename_saved(cas_root: &Path, name: &str, new_name: &str) -> Result<Value, Refusal> {
    let (name, new_name) = (mutable_name(name)?, mutable_name(new_name)?);
    let library = ThemeLibrary::for_shows(Some(cas_root))?;
    let response: ShowResponse<SavedShow> = decode_for(
        library
            .request("PATCH", &library.entry_url(name))
            .cloud_send_json(json!({"name": new_name})),
        "show",
    )?;
    Ok(json!({"show": response.show}))
}

pub(crate) fn delete_saved(cas_root: &Path, name: &str) -> Result<Value, Refusal> {
    let name = mutable_name(name)?;
    let library = ThemeLibrary::for_shows(Some(cas_root))?;
    decode_for(
        library
            .request("DELETE", &library.entry_url(name))
            .cloud_call(),
        "show",
    )
}
