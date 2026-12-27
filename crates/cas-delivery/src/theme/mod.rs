//! Agent-authored Commander themes (docs/design/hub-web/agent-themes.md).
//!
//! A [`ThemeSpec`] is what an agent or the Appearance sheet sends; [`solve`]
//! turns it into a [`SolvedTheme`] whose every `$contrast` pair passes in both
//! schemes, or a [`Refusal`]. A theme may also carry its own CSS and a
//! background image: [`css`] refuses CSS that loads a file or an image that
//! moves, and [`render`] measures the text on the page the CSS produced.
//! [`store::ThemeStore`] keeps the machine hub's
//! current choice, history and mood settings. The hub routes, the MCP `theme`
//! tool and `cas theme` all call this module and nothing else.

mod assets;
pub mod capture;
mod color;
mod contrast;
pub mod css;
pub mod library;
pub mod ops;
mod render;
pub mod show;
mod skin;
mod solver;
pub mod store;
mod surface;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use contrast::{colourways, default_colourway};
pub use solver::solve;

/// Version of the solver that produced a [`SolvedTheme`].
pub const SOLVER_VERSION: u32 = 1;

/// The most bytes of HTML a theme's scene may hold.
pub const MAX_SCENE_BYTES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    Light,
    Dark,
}

impl Scheme {
    pub const ALL: [Scheme; 2] = [Scheme::Light, Scheme::Dark];
}

/// One value for both schemes, or one for each: `x` or `{"light": x, "dark": x}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, expecting = "background_image is one path, or {\"light\": path, \"dark\": path} with both")]
pub enum PerScheme<T> {
    Both(T),
    Each(SchemePair<T>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemePair<T> {
    pub light: T,
    pub dark: T,
}

impl<T> PerScheme<T> {
    pub fn get(&self, scheme: Scheme) -> &T {
        match (self, scheme) {
            (Self::Both(value), _) => value,
            (Self::Each(pair), Scheme::Light) => &pair.light,
            (Self::Each(pair), Scheme::Dark) => &pair.dark,
        }
    }

    /// The one value, or the light one and then the dark one.
    pub fn values(&self) -> impl Iterator<Item = &T> {
        let (first, second) = match self {
            Self::Both(value) => (value, None),
            Self::Each(pair) => (&pair.light, Some(&pair.dark)),
        };
        std::iter::once(first).chain(second)
    }

    pub fn try_map<U, E>(&self, mut f: impl FnMut(&T) -> Result<U, E>) -> Result<PerScheme<U>, E> {
        Ok(match self {
            Self::Both(value) => PerScheme::Both(f(value)?),
            Self::Each(pair) => PerScheme::Each(SchemePair { light: f(&pair.light)?, dark: f(&pair.dark)? }),
        })
    }
}

/// The fifteen colourway roles a theme sets, in each scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Canvas,
    Mark,
    Surface,
    Sunken,
    Line,
    Edge,
    Ink,
    Ink2,
    Off,
    Action,
    OnAction,
    Link,
    Select,
    You,
    OnYou,
}

impl Role {
    pub const ALL: [Role; 15] = [
        Role::Canvas,
        Role::Mark,
        Role::Surface,
        Role::Sunken,
        Role::Line,
        Role::Edge,
        Role::Ink,
        Role::Ink2,
        Role::Off,
        Role::Action,
        Role::OnAction,
        Role::Link,
        Role::Select,
        Role::You,
        Role::OnYou,
    ];

    /// The token name, as in `hub-web/design-tokens.json`.
    pub fn name(self) -> &'static str {
        match self {
            Role::Canvas => "canvas",
            Role::Mark => "mark",
            Role::Surface => "surface",
            Role::Sunken => "sunken",
            Role::Line => "line",
            Role::Edge => "edge",
            Role::Ink => "ink",
            Role::Ink2 => "ink2",
            Role::Off => "off",
            Role::Action => "action",
            Role::OnAction => "on-action",
            Role::Link => "link",
            Role::Select => "select",
            Role::You => "you",
            Role::OnYou => "on-you",
        }
    }

    fn from_name(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.name() == name)
    }
}

/// Seeds every derived role comes from. Both are `#RRGGBB`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seeds {
    pub canvas: String,
    pub accent: String,
}

/// Per-scheme role overrides, `#RRGGBB` each. Each is re-solved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleOverrides {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub light: BTreeMap<Role, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dark: BTreeMap<Role, String>,
}

/// Whole-pixel radii, held to the bounds of the `radius.container`,
/// `radius.control` and `radius.tag` knobs in `hub-web/surface-tokens.json`.
/// The pill is a `surface` knob (`radius.pill`), and a surface knob replaces
/// the field of the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Radius {
    pub container: u32,
    pub control: u32,
    pub tag: u32,
}

impl Default for Radius {
    fn default() -> Self {
        Self { container: 16, control: 10, tag: 6 }
    }
}

/// Overlay shadow preset; sets `--shadow-overlay` and `--overlay-backdrop`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shadow {
    None,
    Soft,
    #[default]
    Standard,
    Firm,
}

/// chrome/reveal durations: still 0/0 ms, brisk 80/140 ms, standard 120/200 ms.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pace {
    Still,
    Brisk,
    #[default]
    Standard,
}

/// The curves in `easings` of `hub-web/surface-tokens.json`: standard = cubic-bezier(0.2, 0, 0, 1),
/// gentle = (0.4, 0, 0.2, 1), snappy, springy (overshoots) and linear.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    #[default]
    Standard,
    Gentle,
    Snappy,
    Springy,
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Crossfade,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Motion {
    pub pace: Pace,
    pub easing: Easing,
    pub effects: BTreeSet<Effect>,
}

/// What an agent or the Appearance sheet asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeSpec {
    /// 1 to 40 characters, no control characters.
    pub name: String,
    pub seeds: Seeds,
    #[serde(default)]
    pub roles: RoleOverrides,
    #[serde(default)]
    pub radius: Radius,
    #[serde(default)]
    pub shadow: Shadow,
    #[serde(default)]
    pub motion: Motion,
    /// The theme's own CSS, applied after Commander's: up to 100,000
    /// characters, and it may not load a file ([`css::check`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    /// Absolute path on this machine of a still PNG, JPEG or WebP of up to
    /// 16 MB, which the CSS shows as `var(--theme-background-image)`, or one
    /// such path for each scheme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_image: Option<PerScheme<String>>,
    /// Shape, type, density, depth, motion and icon knobs by name, each held
    /// to the bounds in `hub-web/surface-tokens.json`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub surface: BTreeMap<String, serde_json::Value>,
    /// The same knobs set on one named part of Commander, and under the key
    /// `skin` that part's colours, fill, sprites and motion ([`skin`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parts: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    /// One offline HTML document of up to [`MAX_SCENE_BYTES`] bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    /// Local alternative to `scene`. Only the local preview reads this path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_file: Option<String>,
    /// Flat names mapped to local paths, consumed by preview before solving.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scene_assets: BTreeMap<String, String>,
}

/// Verified content kept under `theme/assets/<id>` outside the scene source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneAsset {
    /// The first 16 hex characters of the file's SHA-256.
    pub id: String,
    pub media_type: String,
    pub bytes: usize,
}

/// A theme's background image, kept by the hub under `theme/images/<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Background {
    /// The first 16 hex characters of the image's SHA-256.
    pub id: String,
    pub media_type: String,
}

/// What gets stored and applied: hex, whole px and enums, the checked surface
/// knobs and parts, plus the checked CSS and image of a theme that has them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SolvedTheme {
    pub solver: u32,
    pub name: String,
    /// All fifteen roles, `#RRGGBB`.
    pub light: BTreeMap<Role, String>,
    pub dark: BTreeMap<Role, String>,
    pub radius: Radius,
    pub shadow: Shadow,
    pub motion: Motion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<PerScheme<Background>>,
    /// The spec's surface knobs, as sent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub surface: BTreeMap<String, serde_json::Value>,
    /// The spec's part knobs, as sent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parts: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scene_assets: BTreeMap<String, SceneAsset>,
}

impl SolvedTheme {
    /// Whether the theme changes the page beyond its solved tokens, so only a
    /// capture can say whether its text still reads.
    pub fn paints_freely(&self) -> bool {
        self.css.is_some() || self.background.is_some() || self.scene.is_some() || skin::any(&self.parts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairKind {
    /// WCAG contrast ratio; `floor` is 4.5 for text, 3 for marks.
    Contrast,
    /// OKLCH lightness gap between adjacent field tones; `floor` is 0.02.
    ToneStep,
}

/// One measured pair. `fg` and `bg` are role or status names; a wash is named
/// in `bg`. In a `render_unreadable` refusal `fg` is
/// a line of text on the captured page and `bg` the capture it was read in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairCheck {
    pub kind: PairKind,
    pub fg: String,
    pub bg: String,
    pub scheme: Scheme,
    /// Rounded down to two decimals (three for a tone step).
    pub ratio: f64,
    pub floor: f64,
    pub pass: bool,
}

/// A role the solver moved from where the spec or derivation put it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Adjustment {
    pub role: Role,
    pub scheme: Scheme,
    pub from: String,
    pub to: String,
    /// `<fg> on <bg>`: the first pair the starting colour failed.
    pub because: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContrastReport {
    /// Every `$contrast` pair, in both schemes, on the solved colours.
    pub pairs: Vec<PairCheck>,
    pub adjusted: Vec<Adjustment>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Solved {
    pub theme: SolvedTheme,
    pub report: ContrastReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    ContrastUnsolvable,
    AccentReservedHue,
    OutOfBounds,
    MoodThemesOff,
    OperatorHoldsTheme,
    MoodRateLimited,
    HubStateUnwritable,
    /// `set` was given a spec, or a preview this machine has no record of.
    PreviewRequired,
    /// The preview is older than 30 minutes.
    PreviewExpired,
    /// Only supervisors and interactive sessions may change the theme.
    RoleRefused,
    /// The theme's CSS could load a file: `@import`, `image-set()`, `src()`,
    /// or a `url()` that is neither `#id` nor a `data:` image.
    CssLoadsFile,
    /// The background image, or a `data:` image in the CSS, is not a still
    /// PNG, JPEG or WebP (or a still SVG, in the CSS) within the size bound.
    ImageRefused,
    /// Text on the captured page reads worse than its floor because of the
    /// theme's CSS or image; `pairs` names the lines.
    RenderUnreadable,
    /// Cloud could not complete a team theme library request.
    LibraryUnavailable,
    /// No entry with this name in the team's library.
    LibraryNotFound,
    /// Cloud refused the library spec's size.
    LibrarySpecTooLarge,
    /// A library entry already has the requested name.
    LibraryNameTaken,
    /// Built-in shows cannot be overwritten, renamed or deleted.
    BuiltinShow,
    /// A firework show was fired within the last few seconds; `retry_at` says when the next may be.
    ShowRateLimited,
}

/// Why nothing was solved or saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub code: RefusalCode,
    pub message: String,
    /// For `contrast_unsolvable`: the pairs no lightness could satisfy. For
    /// `render_unreadable`: the lines of text that do not read, worst first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<PairCheck>,
    /// For `mood_rate_limited` and `show_rate_limited`: when the next one is allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<DateTime<Utc>>,
}

impl Refusal {
    pub fn new(code: RefusalCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), pairs: Vec::new(), retry_at: None }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}
