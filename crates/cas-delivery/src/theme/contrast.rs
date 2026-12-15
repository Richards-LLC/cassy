//! The one pair list: the `$contrast` block of `hub-web/design-tokens.json`,
//! which `generate-tokens.mjs` also reads. The status colours come from the
//! same file because a theme cannot change them.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;

use super::color::Hex;
use super::{Role, Scheme};

const TOKENS: &str = include_str!("../../../../hub-web/design-tokens.json");

/// A pair side: a role the solver sets, or a status colour it cannot move.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Paint {
    Role(Role),
    Status(String),
}

impl Paint {
    fn parse(name: &str, status: &BTreeMap<String, Hex>) -> Result<Paint, String> {
        if let Some(role) = Role::from_name(name) {
            Ok(Paint::Role(role))
        } else if status.contains_key(name) {
            Ok(Paint::Status(name.to_owned()))
        } else {
            Err(format!("$contrast names unknown colour `{name}`"))
        }
    }

    pub(super) fn name(&self) -> &str {
        match self {
            Paint::Role(role) => role.name(),
            Paint::Status(name) => name,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Pair {
    pub fg: Paint,
    pub bg: Paint,
    pub floor: f64,
}

#[derive(Debug, Clone)]
pub(super) struct Wash {
    pub ink: String,
    pub percent: u32,
    pub field: Role,
    pub floor: f64,
}

/// Everything a theme must pass in one scheme.
#[derive(Debug, Clone)]
pub(super) struct SchemeTable {
    pub status: BTreeMap<String, Hex>,
    pub pairs: Vec<Pair>,
    pub washes: Vec<Wash>,
}

#[derive(Debug, Clone)]
pub(super) struct ContrastTable {
    pub light: SchemeTable,
    pub dark: SchemeTable,
}

impl ContrastTable {
    pub(super) fn scheme(&self, scheme: Scheme) -> &SchemeTable {
        match scheme {
            Scheme::Light => &self.light,
            Scheme::Dark => &self.dark,
        }
    }
}

struct Strata {
    colourways: Vec<String>,
    table: ContrastTable,
}

static STRATA: LazyLock<Strata> =
    LazyLock::new(|| parse(TOKENS).expect("hub-web/design-tokens.json is a valid Strata token file"));

/// The pair list shipped in `hub-web/design-tokens.json`.
pub(super) fn shipped() -> &'static ContrastTable {
    &STRATA.table
}

/// Built-in colourway keys, in Appearance order.
pub fn colourways() -> &'static [String] {
    &STRATA.colourways
}

/// The first colourway, which is Commander's default.
pub fn default_colourway() -> &'static str {
    &STRATA.colourways[0]
}

#[derive(Deserialize)]
struct File {
    colourway: Keys,
    status: StatusFile,
    #[serde(rename = "$contrast")]
    contrast: ContrastFile,
}

#[derive(Deserialize)]
struct StatusFile {
    light: BTreeMap<String, serde_json::Value>,
    dark: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct ContrastFile {
    floors: BTreeMap<String, f64>,
    pairs: Vec<PairFile>,
    washes: WashFile,
}

#[derive(Deserialize)]
struct PairFile {
    fg: String,
    on: Vec<String>,
    floor: String,
}

#[derive(Deserialize)]
struct WashFile {
    over: Vec<String>,
    floor: String,
    light: BTreeMap<String, u32>,
    dark: BTreeMap<String, u32>,
}

/// Object keys in file order, skipping `$`-prefixed metadata.
struct Keys(Vec<String>);

impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Keys;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Keys, A::Error> {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<serde::de::IgnoredAny>()?;
                    if !key.starts_with('$') {
                        keys.push(key);
                    }
                }
                Ok(Keys(keys))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

fn parse(tokens: &str) -> Result<Strata, String> {
    let file: File = serde_json::from_str(tokens).map_err(|error| error.to_string())?;
    if file.colourway.0.is_empty() {
        return Err("no colourways".into());
    }
    let contrast = &file.contrast;
    let floor = |name: &str| {
        contrast.floors.get(name).copied().ok_or_else(|| format!("$contrast has no floor `{name}`"))
    };
    let scheme = |scheme: Scheme| -> Result<SchemeTable, String> {
        let (raw_status, wash_percents) = match scheme {
            Scheme::Light => (&file.status.light, &contrast.washes.light),
            Scheme::Dark => (&file.status.dark, &contrast.washes.dark),
        };
        let status = raw_status
            .iter()
            .filter(|(name, _)| !name.starts_with('$'))
            .map(|(name, token)| {
                token["$value"]
                    .as_str()
                    .and_then(Hex::parse)
                    .map(|hex| (name.clone(), hex))
                    .ok_or_else(|| format!("status.{name} is not a #RRGGBB colour"))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let mut pairs = Vec::new();
        for pair in &contrast.pairs {
            let fg = Paint::parse(&pair.fg, &status)?;
            for bg in &pair.on {
                pairs.push(Pair { fg: fg.clone(), bg: Paint::parse(bg, &status)?, floor: floor(&pair.floor)? });
            }
        }
        let mut washes = Vec::new();
        for (ink, percent) in wash_percents {
            if !status.contains_key(ink) {
                return Err(format!("wash ink `{ink}` is not a status colour"));
            }
            for field in &contrast.washes.over {
                let field = Role::from_name(field).ok_or_else(|| format!("wash field `{field}` is not a role"))?;
                washes.push(Wash { ink: ink.clone(), percent: *percent, field, floor: floor(&contrast.washes.floor)? });
            }
        }
        Ok(SchemeTable { status, pairs, washes })
    };
    Ok(Strata {
        colourways: file.colourway.0,
        table: ContrastTable { light: scheme(Scheme::Light)?, dark: scheme(Scheme::Dark)? },
    })
}
