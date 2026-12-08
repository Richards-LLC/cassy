//! A theme's surface beyond colour: shape, type, density, depth, motion and
//! icon knobs, set globally (`surface`) and per named part (`parts`).
//!
//! `hub-web/surface-tokens.json` is the only list of knobs, bounds, font
//! presets and part names. Commander's `theme-surface.ts` reads the same file
//! and re-checks every value it is given, so [`check`] accepts and refuses
//! exactly what its `knobText` does; where the page's rule is a JavaScript
//! idiom (`trim`, `Math.round`) the same arithmetic is spelled out here. A
//! bound exists only to keep Commander usable. Taste is the theme's.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::marker::PhantomData;
use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;

use super::{Radius, Refusal, RefusalCode};

pub(super) const TABLE: &str = include_str!("../../../hub-web/surface-tokens.json");

/// A JSON object read in the order the table writes it, so the vocabulary
/// lists knobs, values and parts as the table does.
pub(super) struct Ordered<T>(pub(super) Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Entries<T> {
            type Value = Ordered<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered<T>, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, T>()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }

        deserializer.deserialize_map(Entries::<T>(PhantomData))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Int,
    Number,
    Weight,
    Enum,
    Font,
}

#[derive(Deserialize)]
struct Knob {
    group: String,
    kind: Kind,
    min: Option<f64>,
    max: Option<f64>,
    default: Value,
    unit: Option<String>,
    /// Whether a named part may set it.
    parts: bool,
    values: Option<Ordered<String>>,
    about: String,
}

#[derive(Deserialize)]
struct Fonts {
    max_names: usize,
    name: String,
    generics: Vec<String>,
    refused: String,
    refused_about: String,
    presets: Ordered<Vec<String>>,
}

#[derive(Deserialize)]
struct Part {
    about: String,
}

struct Table {
    knobs: Vec<(String, Knob)>,
    parts: Vec<(String, Part)>,
    fonts: Fonts,
    family: Regex,
    refused: Regex,
}

static SHIPPED: LazyLock<Table> =
    LazyLock::new(|| Table::parse(TABLE).expect("hub-web/surface-tokens.json is a valid surface token table"));

impl Table {
    fn parse(text: &str) -> Result<Table, String> {
        #[derive(Deserialize)]
        struct Raw {
            knobs: Ordered<Knob>,
            fonts: Fonts,
            parts: Ordered<Part>,
        }
        let raw: Raw = serde_json::from_str(text).map_err(|error| error.to_string())?;
        for (name, knob) in &raw.knobs.0 {
            let numeric = matches!(knob.kind, Kind::Int | Kind::Number | Kind::Weight);
            if numeric && (knob.min.is_none() || knob.max.is_none()) {
                return Err(format!("knob {name} needs min and max"));
            }
            if knob.kind == Kind::Enum && knob.values.is_none() {
                return Err(format!("knob {name} needs values"));
            }
        }
        // The page's patterns are ASCII: no Unicode classes, and case folding
        // that stays inside A-Z, as a JavaScript `i` flag without `u` does.
        let ascii = |pattern: &str, fold: bool| {
            RegexBuilder::new(pattern).unicode(false).case_insensitive(fold).build().map_err(|error| error.to_string())
        };
        Ok(Table {
            family: ascii(&raw.fonts.name, false)?,
            refused: ascii(&raw.fonts.refused, true)?,
            knobs: raw.knobs.0,
            parts: raw.parts.0,
            fonts: raw.fonts,
        })
    }

    fn knob(&self, name: &str) -> Option<&Knob> {
        self.knobs.iter().find(|(known, _)| known == name).map(|(_, knob)| knob)
    }

    fn part(&self, name: &str) -> Option<&Part> {
        self.parts.iter().find(|(known, _)| known == name).map(|(_, part)| part)
    }

    fn groups(&self) -> Vec<&str> {
        let mut groups: Vec<&str> = Vec::new();
        for (_, knob) in &self.knobs {
            if !groups.contains(&knob.group.as_str()) {
                groups.push(&knob.group);
            }
        }
        groups
    }

    /// Every knob, grouped as the table groups them.
    fn knob_names(&self, only_parts: bool) -> String {
        self.groups()
            .into_iter()
            .map(|group| {
                let names: Vec<&str> = self
                    .knobs
                    .iter()
                    .filter(|(_, knob)| knob.group == group && (knob.parts || !only_parts))
                    .map(|(name, _)| name.as_str())
                    .collect();
                format!("{group}: {}", names.join(", "))
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn part_names(&self) -> String {
        self.parts.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")
    }

    fn preset_names(&self) -> String {
        self.fonts.presets.0.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")
    }

    /// What a value of this knob looks like, as a phrase after "use". The
    /// vocabulary lists the font presets once, so it asks for the short form.
    fn form(&self, knob: &Knob, brief: bool) -> String {
        let unit = knob.unit.as_deref().unwrap_or("");
        let (min, max) = (knob.min.unwrap_or_default(), knob.max.unwrap_or_default());
        match knob.kind {
            Kind::Int => format!("a whole number {min} to {max}{unit}"),
            Kind::Number => format!("a number {min} to {max}{unit}, up to 3 decimals"),
            Kind::Weight => format!("a multiple of 100 from {min} to {max}"),
            Kind::Enum => format!(
                "one of {}",
                knob.values.iter().flat_map(|values| &values.0).map(|(key, _)| key.as_str()).collect::<Vec<_>>().join(", ")
            ),
            Kind::Font if brief => "a font, as under fonts below".to_owned(),
            Kind::Font => format!("a preset ({}) or up to {} family names", self.preset_names(), self.fonts.max_names),
        }
    }

    /// Why `value` is not an allowed setting of the knob, or `Ok`.
    fn judge(&self, name: &str, knob: &Knob, value: &Value) -> Result<(), String> {
        let wrong = || format!("{name} {} is not allowed: use {}", shown(value), self.form(knob, false));
        match knob.kind {
            Kind::Enum => match value {
                Value::String(text) if knob.values.iter().flat_map(|values| &values.0).any(|(key, _)| key == text) => Ok(()),
                _ => Err(wrong()),
            },
            Kind::Font => self.judge_font(name, knob, value).map_err(|why| why.unwrap_or_else(wrong)),
            Kind::Int | Kind::Number | Kind::Weight => {
                let Some(number) = value.as_f64().filter(|number| number.is_finite()) else {
                    return Err(wrong());
                };
                let (min, max) = (knob.min.unwrap_or(f64::MIN), knob.max.unwrap_or(f64::MAX));
                let unit = knob.unit.as_deref().unwrap_or("");
                let out = |side: &str, limit: f64| {
                    format!("{name} {} is {side} {limit}{unit} (allowed {min} to {max}{unit}). {}", shown(value), knob.about)
                };
                if number < min {
                    return Err(out("under", min));
                }
                if number > max {
                    return Err(out("over", max));
                }
                let whole = number.fract() == 0.0;
                let shaped = match knob.kind {
                    Kind::Number => ((number * 1000.0).round() - number * 1000.0).abs() <= 1e-6,
                    Kind::Weight => whole && number % 100.0 == 0.0,
                    _ => whole,
                };
                if shaped { Ok(()) } else { Err(wrong()) }
            }
        }
    }

    /// `Err(None)` means the value has the wrong shape altogether.
    fn judge_font(&self, name: &str, knob: &Knob, value: &Value) -> Result<(), Option<String>> {
        let Value::String(text) = value else { return Err(None) };
        let preset = self.fonts.presets.0.iter().find(|(key, _)| *key == js_trim(text).to_lowercase());
        let families: Vec<String> = match preset {
            Some((_, families)) => families.clone(),
            None => text.split(',').map(|family| collapse_spaces(js_trim(family))).collect(),
        };
        let max = self.fonts.max_names;
        if families.len() > max {
            return Err(Some(format!(
                "{name} {} names {} families; at most {max}. Use {}",
                shown(value),
                families.len(),
                self.form(knob, false)
            )));
        }
        for family in &families {
            if self.fonts.generics.contains(family) {
                continue;
            }
            let why = if !self.family.is_match(family) {
                format!("is not a family name (it must match {})", self.fonts.name)
            } else if self.refused.is_match(family) {
                format!("is refused. {}", self.fonts.refused_about)
            } else {
                continue;
            };
            return Err(Some(format!("{name} {} has family \"{family}\", which {why}", shown(value))));
        }
        Ok(())
    }

    fn judge_named(&self, name: &str, value: &Value, on_part: bool) -> Result<(), String> {
        let Some(knob) = self.knob(name) else {
            return Err(format!("unknown knob {name}; knobs are: {}", self.knob_names(on_part)));
        };
        if on_part && !knob.parts {
            return Err(format!("knob {name} cannot be set on a part; set it in surface. Knobs a part may set: {}", self.knob_names(true)));
        }
        self.judge(name, knob, value)
    }
}

/// What JavaScript's `String.prototype.trim` strips. It is not Rust's
/// `str::trim`: U+FEFF is whitespace there and U+0085 is not.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}')
}

/// `replace(/ +/g, " ")`: runs of U+0020 become one.
fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c != ' ' || !out.ends_with(' ') {
            out.push(c);
        }
    }
    out
}

/// A value as the agent wrote it, short enough to quote back.
fn shown(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 60 { format!("{}...", text.chars().take(57).collect::<String>()) } else { text }
}

fn refuse(message: String) -> Refusal {
    Refusal::new(RefusalCode::OutOfBounds, message)
}

/// Refuses a surface or a part's knobs that are not in the table, are out of
/// its bounds, or name a part or a knob a part may not set, and a part's skin
/// that is not what [`super::skin`] allows.
pub(crate) fn check(surface: &BTreeMap<String, Value>, parts: &BTreeMap<String, BTreeMap<String, Value>>) -> Result<(), Refusal> {
    let table = &*SHIPPED;
    for (name, value) in surface {
        table.judge_named(name, value, false).map_err(refuse)?;
    }
    for (part, knobs) in parts {
        if table.part(part).is_none() {
            return Err(refuse(format!("unknown part {part}; parts are: {}", table.part_names())));
        }
        for (name, value) in knobs.iter().filter(|(name, _)| name.as_str() != super::skin::KEY) {
            table.judge_named(name, value, true).map_err(|why| refuse(format!("part {part}: {why}")))?;
        }
    }
    super::skin::check(parts)
}

/// The legacy `radius` field is the three radius knobs, held to the same bounds.
pub(crate) fn check_radius(radius: &Radius) -> Result<(), Refusal> {
    let table = &*SHIPPED;
    for (name, px) in [("radius.container", radius.container), ("radius.control", radius.control), ("radius.tag", radius.tag)] {
        table.judge_named(name, &Value::from(px), false).map_err(refuse)?;
    }
    Ok(())
}

/// The surface vocabulary as plain text: every knob with its bounds, default
/// and one-line purpose, the parts, and the fonts. Generated from the table,
/// so it cannot disagree with what [`check`] refuses.
pub(crate) fn vocabulary() -> String {
    let table = &*SHIPPED;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "spec.surface is {{knob: value}} and spec.parts is {{part: {{knob: value}}}}; a part's value replaces the surface's on that part. \
         A value outside its range is refused (out_of_bounds), and a surface knob replaces the legacy radius or motion field that names the same thing. \
         Every knob can be set on a part unless it says surface only."
    );
    for group in table.groups() {
        let _ = writeln!(out, "{group}:");
        for (name, knob) in table.knobs.iter().filter(|(_, knob)| knob.group == group) {
            let default = match &knob.default {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let scope = if knob.parts { "" } else { ", surface only" };
            let _ = writeln!(out, "  {name}: {}; default {default}{scope}. {}", table.form(knob, true), knob.about);
        }
    }
    let _ = writeln!(
        out,
        "fonts (type.ui, type.mono, type.display): a preset ({}), or up to {} comma-separated family names, each a generic ({}) or matching {}. {}",
        table.preset_names(),
        table.fonts.max_names,
        table.fonts.generics.join(", "),
        table.fonts.name,
        table.fonts.refused_about,
    );
    let _ = writeln!(out, "parts:");
    for (name, part) in &table.parts {
        let _ = writeln!(out, "  {name}: {}", part.about);
    }
    out.push_str(&super::skin::vocabulary());
    out
}
