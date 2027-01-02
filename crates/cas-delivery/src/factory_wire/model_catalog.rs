use chrono::{DateTime, Utc};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelSpeed {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    #[serde(skip)]
    pub group: String,
    pub efforts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    pub speeds: Vec<ModelSpeed>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelList {
    pub models: Vec<ModelOption>,
    pub source: &'static str,
    pub read_at: DateTime<Utc>,
    pub stale: bool,
}
