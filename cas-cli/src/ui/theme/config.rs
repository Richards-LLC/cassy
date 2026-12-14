//! Theme configuration and active theme management

pub use cas_types::{ThemeConfig, ThemeMode, ThemeVariant};

use crate::ui::theme::colors::ColorPalette;
use crate::ui::theme::palette::Palette;
use crate::ui::theme::styles::Styles;

/// Active theme instance with computed styles
#[derive(Debug, Clone)]
pub struct ActiveTheme {
    pub mode: ThemeMode,
    pub variant: ThemeVariant,
    pub is_dark: bool,
    pub palette: Palette,
    pub styles: Styles,
}

impl ActiveTheme {
    /// Create theme from configuration
    pub fn from_config(config: &ThemeConfig) -> Self {
        Self::from_mode_and_variant(config.mode, config.variant)
    }

    /// Create theme from mode (default variant)
    pub fn from_mode(mode: ThemeMode) -> Self {
        Self::from_mode_and_variant(mode, ThemeVariant::Default)
    }

    /// Create theme from mode and variant
    pub fn from_mode_and_variant(mode: ThemeMode, variant: ThemeVariant) -> Self {
        let (base_colors, is_dark) = match mode {
            ThemeMode::Dark => (ColorPalette::dark(), true),
            ThemeMode::Light => (ColorPalette::light(), false),
            ThemeMode::HighContrast => (ColorPalette::high_contrast(), true),
        };

        let colors = match variant {
            ThemeVariant::Default => base_colors,
            ThemeVariant::Minions => ColorPalette::minions(is_dark),
            ThemeVariant::TokyoNight => ColorPalette::tokyo_night(is_dark),
        };

        let palette = Palette::from_colors(colors, is_dark);
        let styles = Styles::from_palette(&palette);

        Self {
            mode,
            variant,
            is_dark,
            palette,
            styles,
        }
    }

    /// Create default dark theme
    pub fn default_dark() -> Self {
        Self::from_mode(ThemeMode::Dark)
    }

    /// Create default light theme
    pub fn default_light() -> Self {
        Self::from_mode(ThemeMode::Light)
    }

    /// Create high contrast theme
    pub fn high_contrast() -> Self {
        Self::from_mode(ThemeMode::HighContrast)
    }

    /// Auto-detect the terminal background and create the appropriate theme.
    ///
    /// Uses OSC 11 terminal query, COLORFGBG env var, or defaults to dark.
    pub fn detect() -> Self {
        let mode = super::detect::detect_background_theme();
        Self::from_mode(mode)
    }

    /// Resolve the theme from optional config, falling back to auto-detection.
    ///
    /// When config is `Some`, the explicit mode is used (no detection).
    /// When config is `None`, auto-detection runs (OSC 11 → COLORFGBG → dark).
    pub fn resolve(config: Option<&ThemeConfig>) -> Self {
        match config {
            Some(cfg) => Self::from_config(cfg),
            None => Self::detect(),
        }
    }

    /// Check if the minions variant is active
    pub fn is_minions(&self) -> bool {
        self.variant == ThemeVariant::Minions
    }

    /// Check if the tokyo night variant is active
    pub fn is_tokyo_night(&self) -> bool {
        self.variant == ThemeVariant::TokyoNight
    }
}

impl Default for ActiveTheme {
    fn default() -> Self {
        Self::detect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_variant_default_is_default() {
        assert_eq!(ThemeVariant::default(), ThemeVariant::Default);
    }

    #[test]
    fn theme_variant_display() {
        assert_eq!(ThemeVariant::Default.to_string(), "default");
        assert_eq!(ThemeVariant::Minions.to_string(), "minions");
        assert_eq!(ThemeVariant::TokyoNight.to_string(), "tokyo_night");
    }

    #[test]
    fn theme_variant_from_str() {
        assert_eq!("default".parse::<ThemeVariant>().unwrap(), ThemeVariant::Default);
        assert_eq!("minions".parse::<ThemeVariant>().unwrap(), ThemeVariant::Minions);
        assert_eq!("MINIONS".parse::<ThemeVariant>().unwrap(), ThemeVariant::Minions);
        assert_eq!("tokyo_night".parse::<ThemeVariant>().unwrap(), ThemeVariant::TokyoNight);
        assert_eq!("tokyonight".parse::<ThemeVariant>().unwrap(), ThemeVariant::TokyoNight);
        assert_eq!("tokyo-night".parse::<ThemeVariant>().unwrap(), ThemeVariant::TokyoNight);
        assert_eq!("TOKYO_NIGHT".parse::<ThemeVariant>().unwrap(), ThemeVariant::TokyoNight);
        assert!("banana".parse::<ThemeVariant>().is_err());
    }

    #[test]
    fn theme_variant_serde_round_trip() {
        let json = serde_json::to_string(&ThemeVariant::Minions).unwrap();
        assert_eq!(json, "\"minions\"");
        let parsed: ThemeVariant = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ThemeVariant::Minions);
    }

    #[test]
    fn theme_variant_tokyo_night_serde_round_trip() {
        let json = serde_json::to_string(&ThemeVariant::TokyoNight).unwrap();
        assert_eq!(json, "\"tokyo_night\"");
        let parsed: ThemeVariant = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ThemeVariant::TokyoNight);
    }

    #[test]
    fn active_theme_tokyo_night_variant() {
        let config = ThemeConfig {
            mode: ThemeMode::Dark,
            variant: ThemeVariant::TokyoNight,
        };
        let theme = ActiveTheme::from_config(&config);
        assert!(theme.is_tokyo_night());
        assert_eq!(theme.variant, ThemeVariant::TokyoNight);
    }

    #[test]
    fn active_theme_default_is_not_tokyo_night() {
        let theme = ActiveTheme::from_mode(ThemeMode::Dark);
        assert!(!theme.is_tokyo_night());
    }

    #[test]
    fn active_theme_minions_variant() {
        let config = ThemeConfig {
            mode: ThemeMode::Dark,
            variant: ThemeVariant::Minions,
        };
        let theme = ActiveTheme::from_config(&config);
        assert!(theme.is_minions());
        assert_eq!(theme.variant, ThemeVariant::Minions);
    }

    #[test]
    fn active_theme_default_is_not_minions() {
        let theme = ActiveTheme::from_mode(ThemeMode::Dark);
        assert!(!theme.is_minions());
    }
}
