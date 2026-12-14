//! Serializable terminal theme settings.

use serde::{Deserialize, Serialize};

/// Theme mode selection
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    HighContrast,
}

/// Theme variant selection (cosmetic flavor)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeVariant {
    #[default]
    Default,
    Minions,
    TokyoNight,
}

impl std::fmt::Display for ThemeVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThemeVariant::Default => write!(f, "default"),
            ThemeVariant::Minions => write!(f, "minions"),
            ThemeVariant::TokyoNight => write!(f, "tokyo_night"),
        }
    }
}

impl std::str::FromStr for ThemeVariant {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "default" => Ok(ThemeVariant::Default),
            "minions" => Ok(ThemeVariant::Minions),
            "tokyo_night" | "tokyonight" | "tokyo-night" => Ok(ThemeVariant::TokyoNight),
            _ => Err(format!("Unknown theme variant: {s}")),
        }
    }
}

impl std::fmt::Display for ThemeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThemeMode::Dark => write!(f, "dark"),
            ThemeMode::Light => write!(f, "light"),
            ThemeMode::HighContrast => write!(f, "high_contrast"),
        }
    }
}

impl std::str::FromStr for ThemeMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "dark" => Ok(ThemeMode::Dark),
            "light" => Ok(ThemeMode::Light),
            "high_contrast" | "highcontrast" | "high-contrast" => Ok(ThemeMode::HighContrast),
            _ => Err(format!("Unknown theme mode: {s}")),
        }
    }
}

/// Theme configuration stored in .cas/config.toml
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThemeConfig {
    /// Theme mode: dark, light, or high_contrast
    #[serde(default)]
    pub mode: ThemeMode,

    /// Theme variant: default or minions
    #[serde(default)]
    pub variant: ThemeVariant,
}

#[cfg(test)]
mod tests {
    use super::{ThemeConfig, ThemeMode, ThemeVariant};

    #[test]
    fn theme_config_round_trips_json() {
        let json = serde_json::json!({"mode": "high_contrast", "variant": "tokyo_night"});

        let config: ThemeConfig = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(config.mode, ThemeMode::HighContrast);
        assert_eq!(config.variant, ThemeVariant::TokyoNight);
        assert_eq!(serde_json::to_value(config).unwrap(), json);
    }
}
