use std::borrow::Cow;

use serde::de::DeserializeOwned;

/// Deserialize one raw pull entity while retaining its wire identifier in any
/// error. Pull payloads are raw JSON specifically so one malformed row does
/// not abort the rest of a sync; without this boundary the resulting warning
/// was un-actionable because it named neither the row nor its entity type.
pub fn deserialize_pulled_entity<T: DeserializeOwned>(
    mut raw: serde_json::Value,
    entity_type: &str,
) -> Result<T, String> {
    if entity_type == "task" {
        normalize_legacy_task_nulls(&mut raw);
    }
    let id = pull_wire_id(&raw).into_owned();
    serde_json::from_value(raw)
        .map_err(|error| format!("{entity_type} deserialize error (id={id}): {error}"))
}

/// Legacy task rows used nullable JSON columns for fields that are now typed.
/// An explicit JSON `null` does not trigger serde's `#[serde(default)]`, so
/// normalize those old values at the wire boundary before deserialization.
/// `metadata` is retained as an empty object for newer task models that may
/// expose it; the current task model ignores this compatibility field.
fn normalize_legacy_task_nulls(raw: &mut serde_json::Value) {
    let Some(object) = raw.as_object_mut() else {
        return;
    };
    if object
        .get("metadata")
        .is_some_and(serde_json::Value::is_null)
    {
        object.insert("metadata".to_string(), serde_json::json!({}));
    }
    for field in ["depth", "deliverables"] {
        if object.get(field).is_some_and(serde_json::Value::is_null) {
            object.remove(field);
        }
    }
}

pub fn pull_wire_id(raw: &serde_json::Value) -> Cow<'_, str> {
    raw.get("id")
        .or_else(|| raw.get("entity_id"))
        .or_else(|| raw.get("commit_hash"))
        .and_then(|id| match id {
            serde_json::Value::String(id) => Some(Cow::Borrowed(id.as_str())),
            // Events are numbered.
            serde_json::Value::Number(id) => Some(Cow::Owned(id.to_string())),
            _ => None,
        })
        .unwrap_or(Cow::Borrowed("<missing-id>"))
}
