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
    let error = match T::deserialize(&raw) {
        Ok(entity) => return Ok(entity),
        Err(error) => error,
    };
    if entity_type == "task" && drop_unreadable_task_nulls(&mut raw) {
        return deserialize_pulled_entity(raw, entity_type);
    }
    Err(format!("{entity_type} deserialize error (id={}): {error}", pull_wire_id(&raw)))
}

/// Older clients send null for task fields that are not optional, and Cloud
/// stores and echoes them. Serde's defaults cover an absent field, not a null
/// one, so drop each null `Task` cannot read. Reports whether any was dropped.
pub fn drop_unreadable_task_nulls(raw: &mut serde_json::Value) -> bool {
    let Some(object) = raw.as_object_mut() else {
        return false;
    };
    let Ok(defaults) = serde_json::to_value(cas_types::Task::new("cas-probe".into(), "probe".into())) else {
        return false;
    };
    let before = object.len();
    object.retain(|key, value| {
        !value.is_null() || {
            let mut probe = defaults.clone();
            probe[key.as_str()] = serde_json::Value::Null;
            serde_json::from_value::<cas_types::Task>(probe).is_ok()
        }
    });
    object.len() < before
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
