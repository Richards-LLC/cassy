use serde::{Deserialize, Serialize};

pub const DEFAULT_PATH: &str = "docs/qa/journeys.yaml";

/// Registry upkeep rollout; strict only expands G2 to modified files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryEnforcement {
    Off,
    Observe,
    #[default]
    Enforce,
    Strict,
}
impl std::fmt::Display for RegistryEnforcement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Observe => "observe",
            Self::Enforce => "enforce",
            Self::Strict => "strict",
        })
    }
}
impl std::str::FromStr for RegistryEnforcement {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "off" => Ok(Self::Off),
            "observe" => Ok(Self::Observe),
            "enforce" => Ok(Self::Enforce),
            "strict" => Ok(Self::Strict),
            _ => Err("qa.registry.enforce must be off, observe, enforce or strict"),
        }
    }
}

/// Journey registry settings at `[qa.registry]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaRegistryConfig {
    #[serde(default)]
    pub enforce: RegistryEnforcement,
    #[serde(default = "default_registry_path")]
    pub path: String,
}

fn default_registry_path() -> String {
    DEFAULT_PATH.to_owned()
}

impl Default for QaRegistryConfig {
    fn default() -> Self {
        Self {
            path: default_registry_path(),
            enforce: RegistryEnforcement::default(),
        }
    }
}
