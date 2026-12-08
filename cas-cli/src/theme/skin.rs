//! A part's skin: colours, a fill, sprites and motion that one named part of
//! Commander carries beyond the knobs, as `parts.<part>.skin`.
//!
//! `hub-web/surface-tokens.json` (`skin`, and each part's `moments`) is the only
//! list of roles, fills, sprite slots, moments and bounds. Commander's
//! `theme-skin.ts` reads the same file and re-checks every value, so [`check`]
//! accepts and refuses what its `parseSkin` does. A bound is there to keep
//! Commander usable and safe, never to rule on taste: sprites are `data:` images
//! the theme carries (nothing is fetched), motion is opacity and transform, and
//! text stays readable on whatever the skin paints behind it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::color::{Hex, ratio};
use super::contrast::{ContrastTable, Paint};
use super::surface::{Ordered, TABLE};
use super::{PairCheck, PairKind, Refusal, RefusalCode, Role, Scheme};

/// The key of a part's skin among its knobs.
pub(super) const KEY: &str = "skin";

/// Ink on every field a skin paints behind it reads at this ratio or better.
const TEXT_FLOOR: f64 = 4.5;

#[derive(Deserialize)]
struct Range {
    min: u32,
    max: u32,
}

#[derive(Deserialize)]
struct Gradients {
    kinds: Vec<String>,
    stops: [usize; 2],
}

#[derive(Deserialize)]
struct Slot {
    about: String,
}

#[derive(Deserialize)]
struct Sprites {
    max_bytes: usize,
    max_total_bytes: usize,
    address: String,
    slots: Ordered<Slot>,
}

#[derive(Deserialize)]
struct Prop {
    min: f64,
    max: f64,
    step: Option<f64>,
    about: String,
}

#[derive(Deserialize)]
struct Durations {
    min: u32,
    max: u32,
    loop_min: u32,
    loop_max: u32,
}

#[derive(Deserialize)]
struct Repeat {
    max: u32,
}

#[derive(Deserialize)]
struct Moment {
    /// Present for a moment every part has; absent for one a part must name a selector for.
    trigger: Option<String>,
    #[serde(rename = "loop", default)]
    looping: bool,
    about: String,
}

#[derive(Deserialize)]
struct Motion {
    keyframes: Range,
    props: Ordered<Prop>,
    duration: Durations,
    repeat: Repeat,
    moments: Ordered<Moment>,
}

#[derive(Deserialize)]
struct Section {
    colors: Ordered<Vec<String>>,
    gradients: Gradients,
    patterns: Ordered<String>,
    pattern_size: Range,
    sprites: Sprites,
    motion: Motion,
}

#[derive(Deserialize)]
struct PartMoments {
    #[serde(default)]
    moments: BTreeMap<String, String>,
    /// The fixture view that shows the part, when the theme specimen does not.
    view: Option<String>,
}

struct Table {
    section: Section,
    parts: BTreeMap<String, PartMoments>,
    easings: Vec<String>,
    address: Regex,
}

static SKINS: LazyLock<Table> = LazyLock::new(|| Table::parse(TABLE).expect("hub-web/surface-tokens.json is a valid surface token table"));

impl Table {
    fn parse(text: &str) -> Result<Table, String> {
        #[derive(Deserialize)]
        struct Raw {
            skin: Section,
            parts: BTreeMap<String, PartMoments>,
            easings: BTreeMap<String, Value>,
        }
        let raw: Raw = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let address = Regex::new(&raw.skin.sprites.address).map_err(|error| error.to_string())?;
        Ok(Table { section: raw.skin, parts: raw.parts, easings: raw.easings.into_keys().collect(), address })
    }

    fn names<T>(list: &Ordered<T>) -> String {
        list.0.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// A colour with the alpha the theme gave it, in one scheme.
#[derive(Clone, Copy)]
struct Rgba {
    hex: Hex,
    alpha: u8,
}

impl Rgba {
    /// The colour as it reads over `base`.
    fn over(self, base: Hex) -> Hex {
        self.hex.mix(base, (u32::from(self.alpha) * 100 + 127) / 255)
    }
}

/// What one part's skin holds that the solver's pair list and the size budget need.
#[derive(Default)]
struct Parsed {
    /// A role the skin sets, as (light, dark).
    colors: Vec<(Role, [Hex; 2])>,
    /// Every colour painted behind the part's content, as (light, dark).
    backdrops: Vec<[Rgba; 2]>,
    sprite_bytes: usize,
}

fn bounds(message: String) -> Refusal {
    Refusal::new(RefusalCode::OutOfBounds, message)
}

fn image(message: String) -> Refusal {
    Refusal::new(RefusalCode::ImageRefused, message)
}

fn shown(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 60 { format!("{}...", text.chars().take(57).collect::<String>()) } else { text }
}

fn colour_one(text: &str, alpha: bool) -> Option<Rgba> {
    let digits = text.strip_prefix('#')?;
    if !(digits.len() == 6 || (alpha && digits.len() == 8)) || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let hex = Hex::parse(&format!("#{}", &digits[..6]))?;
    let alpha = if digits.len() == 8 { u8::from_str_radix(&digits[6..8], 16).ok()? } else { 255 };
    Some(Rgba { hex, alpha })
}

/// `#RRGGBB` (with `AA` too when `alpha`) for both schemes, or `[light, dark]`.
fn colour(value: &Value, alpha: bool, what: &str) -> Result<[Rgba; 2], String> {
    let form = if alpha { "#RRGGBB or #RRGGBBAA" } else { "#RRGGBB" };
    let wrong = || format!("{what} {} is not allowed: use {form}, or [light, dark] of two", shown(value));
    match value {
        Value::String(text) => colour_one(text, alpha).map(|one| [one, one]).ok_or_else(wrong),
        Value::Array(pair) if pair.len() == 2 => {
            let one = |item: &Value| item.as_str().and_then(|text| colour_one(text, alpha)).ok_or_else(wrong);
            Ok([one(&pair[0])?, one(&pair[1])?])
        }
        _ => Err(wrong()),
    }
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    value.as_object().ok_or_else(|| format!("{what} must be an object, not {}", shown(value)))
}

/// An integer (or, when `step` allows, a stepped number) of `value` within `min..=max`.
fn number(value: &Value, min: f64, max: f64, step: f64, what: &str) -> Result<f64, String> {
    let wrong = || format!("{what} {} is not allowed: use a multiple of {step} from {min} to {max}", shown(value));
    let Some(n) = value.as_f64().filter(|n| n.is_finite()) else { return Err(wrong()) };
    if n < min || n > max || ((n / step).round() * step - n).abs() > 1e-6 {
        return Err(wrong());
    }
    Ok(n)
}

fn only(map: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), String> {
    match map.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(format!("{what} has unknown key {key}; keys are: {}", allowed.join(", "))),
        None => Ok(()),
    }
}

fn judge_colors(table: &Table, colors: &Value, what: &str, out: &mut Parsed) -> Result<(), String> {
    for (role, value) in object(colors, what)? {
        let known = table.section.colors.0.iter().any(|(name, _)| name == role);
        let Some(role_name) = Role::from_name(role).filter(|_| known) else {
            return Err(format!("{what} names unknown role {role}; roles are: {}", Table::names(&table.section.colors)));
        };
        let pair = colour(value, false, &format!("{what}.{role}"))?;
        out.colors.push((role_name, [pair[0].hex, pair[1].hex]));
    }
    Ok(())
}

fn judge_fill(table: &Table, fill: &Value, what: &str, out: &mut Parsed) -> Result<(), String> {
    let fill = object(fill, what)?;
    only(fill, &["gradient", "pattern"], what)?;
    if let Some(gradient) = fill.get("gradient") {
        let what = format!("{what}.gradient");
        let gradient = object(gradient, &what)?;
        only(gradient, &["kind", "angle", "stops"], &what)?;
        match gradient.get("kind").and_then(Value::as_str) {
            Some(kind) if table.section.gradients.kinds.iter().any(|known| known == kind) => {}
            _ => return Err(format!("{what}.kind must be one of {}", table.section.gradients.kinds.join(", "))),
        }
        if let Some(angle) = gradient.get("angle") {
            number(angle, 0.0, 360.0, 1.0, &format!("{what}.angle"))?;
        }
        let [least, most] = table.section.gradients.stops;
        let Some(stops) = gradient.get("stops").and_then(Value::as_array).filter(|stops| (least..=most).contains(&stops.len())) else {
            return Err(format!("{what}.stops must be a list of {least} to {most} stops, each {{at, color}}"));
        };
        let mut last = 0.0;
        for (index, stop) in stops.iter().enumerate() {
            let what = format!("{what}.stops[{index}]");
            let stop = object(stop, &what)?;
            only(stop, &["at", "color"], &what)?;
            let at = number(stop.get("at").unwrap_or(&Value::Null), 0.0, 100.0, 1.0, &format!("{what}.at"))?;
            if at < last {
                return Err(format!("{what}.at {at} comes before the stop above it; stops run from 0 to 100"));
            }
            last = at;
            out.backdrops.push(colour(stop.get("color").unwrap_or(&Value::Null), true, &format!("{what}.color"))?);
        }
    }
    if let Some(pattern) = fill.get("pattern") {
        let what = format!("{what}.pattern");
        let pattern = object(pattern, &what)?;
        only(pattern, &["name", "color", "size"], &what)?;
        match pattern.get("name").and_then(Value::as_str) {
            Some(name) if table.section.patterns.0.iter().any(|(known, _)| known == name) => {}
            _ => return Err(format!("{what}.name must be one of {}", Table::names(&table.section.patterns))),
        }
        let size = &table.section.pattern_size;
        number(pattern.get("size").unwrap_or(&Value::Null), f64::from(size.min), f64::from(size.max), 1.0, &format!("{what}.size"))?;
        out.backdrops.push(colour(pattern.get("color").unwrap_or(&Value::Null), true, &format!("{what}.color"))?);
    }
    Ok(())
}

fn judge_sprites(table: &Table, sprites: &Value, what: &str, out: &mut Parsed) -> Result<(), Refusal> {
    let sprites_table = &table.section.sprites;
    for (slot, value) in object(sprites, what).map_err(bounds)? {
        if !sprites_table.slots.0.iter().any(|(known, _)| known == slot) {
            return Err(bounds(format!("{what} names unknown slot {slot}; slots are: {}", Table::names(&sprites_table.slots))));
        }
        let address = value.as_str().filter(|address| table.address.is_match(address)).ok_or_else(|| {
            image(format!(
                "{what}.{slot} is not a data: image the theme carries ({}); an address on the network or a file path is never fetched",
                shown(value)
            ))
        })?;
        let bytes = super::css::data_image(&address[5..], &format!("in {what}.{slot}"))?;
        if bytes > sprites_table.max_bytes {
            return Err(image(format!("{what}.{slot} is {bytes} bytes; a sprite holds at most {}", sprites_table.max_bytes)));
        }
        out.sprite_bytes += bytes;
    }
    Ok(())
}

fn judge_motion(table: &Table, part: &str, motion: &Value, what: &str) -> Result<(), String> {
    let motion_table = &table.section.motion;
    for (moment, spec) in object(motion, what)? {
        let what = format!("{what}.{moment}");
        let named = table.parts.get(part).is_some_and(|known| known.moments.contains_key(moment));
        let Some((_, definition)) = motion_table.moments.0.iter().find(|(known, _)| known == moment) else {
            return Err(format!("{what}: unknown moment; moments are: {}", Table::names(&motion_table.moments)));
        };
        if definition.trigger.is_none() && !named {
            return Err(format!("{what}: this part has no {moment} moment; it names one only where something happens (the others: enter, idle, hover, press)"));
        }
        let spec = object(spec, &what)?;
        only(spec, &["keyframes", "duration", "easing", "repeat"], &what)?;
        let frames = spec.get("keyframes").and_then(Value::as_array).filter(|frames| {
            (motion_table.keyframes.min as usize..=motion_table.keyframes.max as usize).contains(&frames.len())
        });
        let Some(frames) = frames else {
            return Err(format!("{what}.keyframes must be a list of {} to {} frames", motion_table.keyframes.min, motion_table.keyframes.max));
        };
        let mut last = -1.0;
        for (index, frame) in frames.iter().enumerate() {
            let at_what = format!("{what}.keyframes[{index}]");
            let frame = object(frame, &at_what)?;
            let allowed: Vec<&str> = ["at"].into_iter().chain(motion_table.props.0.iter().map(|(name, _)| name.as_str())).collect();
            only(frame, &allowed, &at_what)?;
            let at = number(frame.get("at").unwrap_or(&Value::Null), 0.0, 100.0, 1.0, &format!("{at_what}.at"))?;
            if at <= last || (index == 0 && at != 0.0) || (index + 1 == frames.len() && at != 100.0) {
                return Err(format!("{at_what}.at {at}: frames rise from 0 at the first to 100 at the last"));
            }
            last = at;
            for (name, prop) in &motion_table.props.0 {
                if let Some(value) = frame.get(name) {
                    number(value, prop.min, prop.max, prop.step.unwrap_or(1.0), &format!("{at_what}.{name}"))?;
                }
            }
        }
        let (min, max) = if definition.looping {
            (motion_table.duration.loop_min, motion_table.duration.loop_max)
        } else {
            (motion_table.duration.min, motion_table.duration.max)
        };
        number(spec.get("duration").unwrap_or(&Value::Null), f64::from(min), f64::from(max), 1.0, &format!("{what}.duration"))?;
        if let Some(easing) = spec.get("easing")
            && !easing.as_str().is_some_and(|name| table.easings.iter().any(|known| known == name))
        {
            return Err(format!("{what}.easing {} is not allowed: use one of {}", shown(easing), table.easings.join(", ")));
        }
        if let Some(repeat) = spec.get("repeat") {
            if definition.looping {
                return Err(format!("{what}.repeat is not allowed: {moment} loops by itself"));
            }
            number(repeat, 1.0, f64::from(motion_table.repeat.max), 1.0, &format!("{what}.repeat"))?;
        }
    }
    Ok(())
}

fn parse(table: &Table, part: &str, skin: &Value) -> Result<Parsed, Refusal> {
    let what = format!("part {part}: skin");
    let skin = object(skin, &what).map_err(bounds)?;
    only(skin, &["colors", "fill", "sprites", "motion"], &what).map_err(bounds)?;
    let mut parsed = Parsed::default();
    if let Some(colors) = skin.get("colors") {
        judge_colors(table, colors, &format!("{what}.colors"), &mut parsed).map_err(bounds)?;
    }
    if let Some(fill) = skin.get("fill") {
        judge_fill(table, fill, &format!("{what}.fill"), &mut parsed).map_err(bounds)?;
    }
    if let Some(sprites) = skin.get("sprites") {
        judge_sprites(table, sprites, &format!("{what}.sprites"), &mut parsed)?;
    }
    if let Some(motion) = skin.get("motion") {
        judge_motion(table, part, motion, &format!("{what}.motion")).map_err(bounds)?;
    }
    Ok(parsed)
}

/// Whether any part carries a skin.
pub(super) fn any(parts: &BTreeMap<String, BTreeMap<String, Value>>) -> bool {
    parts.values().any(|knobs| knobs.contains_key(KEY))
}

/// The views, beyond the specimen, that show a part whose skin carries a
/// sprite. A sprite is a picture behind the part's text and only a render can
/// say the text still reads, so preview measures each of these views too.
pub(super) fn sprite_views(parts: &BTreeMap<String, BTreeMap<String, Value>>) -> Vec<String> {
    let views: BTreeSet<&String> = parts
        .iter()
        .filter(|(_, knobs)| knobs.get(KEY).and_then(|skin| skin.get("sprites")).and_then(Value::as_object).is_some_and(|sprites| !sprites.is_empty()))
        .filter_map(|(part, _)| SKINS.parts.get(part)?.view.as_ref())
        .collect();
    views.into_iter().cloned().collect()
}

/// Refuses a skin whose colours, fill, sprites or motion are not in the table or
/// are out of its bounds, and sprites that together weigh more than the table allows.
pub(super) fn check(parts: &BTreeMap<String, BTreeMap<String, Value>>) -> Result<(), Refusal> {
    let table = &*SKINS;
    let mut total = 0;
    for (part, knobs) in parts {
        if let Some(skin) = knobs.get(KEY) {
            total += parse(table, part, skin)?.sprite_bytes;
        }
    }
    let most = table.section.sprites.max_total_bytes;
    if total > most {
        return Err(image(format!("the theme's sprites weigh {total} bytes together; at most {most}")));
    }
    Ok(())
}

/// Refuses a theme whose skins leave text unreadable: every pair of the shipped
/// list that a part's colours touch holds with them, and ink reads on every
/// colour the skin paints behind the part, in both schemes. A picture behind
/// the text is measured by the preview's captures instead, on every view that
/// shows the part ([`sprite_views`]).
pub(super) fn check_readable(
    parts: &BTreeMap<String, BTreeMap<String, Value>>,
    light: &BTreeMap<Role, String>,
    dark: &BTreeMap<Role, String>,
    contrast: &ContrastTable,
) -> Result<(), Refusal> {
    let table = &*SKINS;
    let floor_2dp = |r: f64| (r * 100.0).floor() / 100.0;
    for (part, knobs) in parts {
        let Some(skin) = knobs.get(KEY) else { continue };
        let parsed = parse(table, part, skin)?;
        let mut failures = Vec::new();
        for (slot, scheme) in Scheme::ALL.into_iter().enumerate() {
            let solved = if scheme == Scheme::Light { light } else { dark };
            let moved = |role: Role| parsed.colors.iter().find(|(set, _)| *set == role).map(|(_, pair)| pair[slot]);
            let effective = |role: Role| moved(role).or_else(|| solved.get(&role).and_then(|text| Hex::parse(text))).unwrap_or(Hex([0, 0, 0]));
            let side = |paint: &Paint| match paint {
                Paint::Role(role) => effective(*role),
                Paint::Status(name) => contrast.scheme(scheme).status.get(name).copied().unwrap_or(Hex([0, 0, 0])),
            };
            let mut measure = |fg: &str, bg: &str, measured: f64, floor: f64| {
                if measured < floor {
                    failures.push(PairCheck {
                        kind: PairKind::Contrast,
                        fg: format!("{part} {fg}"),
                        bg: format!("{part} {bg}"),
                        scheme,
                        ratio: floor_2dp(measured),
                        floor,
                        pass: false,
                    });
                }
            };
            for pair in &contrast.scheme(scheme).pairs {
                let touched = [&pair.fg, &pair.bg].into_iter().any(|paint| matches!(paint, Paint::Role(role) if moved(*role).is_some()));
                if touched {
                    measure(pair.fg.name(), pair.bg.name(), ratio(side(&pair.fg).luminance(), side(&pair.bg).luminance()), pair.floor);
                }
            }
            for wash in &contrast.scheme(scheme).washes {
                if moved(wash.field).is_some() {
                    let ink = contrast.scheme(scheme).status.get(&wash.ink).copied().unwrap_or(Hex([0, 0, 0]));
                    let under = ink.mix(effective(wash.field), wash.percent);
                    measure(&wash.ink, &format!("{}% wash over {}", wash.percent, wash.field.name()), ratio(ink.luminance(), under.luminance()), wash.floor);
                }
            }
            for backdrop in &parsed.backdrops {
                let behind = backdrop[slot].over(effective(Role::Surface));
                for ink in [Role::Ink, Role::Ink2] {
                    measure(ink.name(), "its fill", ratio(effective(ink).luminance(), behind.luminance()), TEXT_FLOOR);
                }
            }
        }
        if !failures.is_empty() {
            let names: Vec<String> = failures.iter().map(|pair| format!("{} on {} in {:?} at {}:1 (needs {}:1)", pair.fg, pair.bg, pair.scheme, pair.ratio, pair.floor)).collect();
            return Err(Refusal {
                pairs: failures,
                ..Refusal::new(RefusalCode::ContrastUnsolvable, format!("part {part}: the skin leaves text unreadable: {}; change its colours or its fill", names.join("; ")).to_lowercase())
            });
        }
    }
    Ok(())
}

/// The skin vocabulary as plain text, generated from the table.
pub(super) fn vocabulary() -> String {
    let table = &*SKINS;
    let section = &table.section;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "skin: any part in `parts` may also carry `skin`: {{colors, fill, sprites, motion}}, each optional. It is checked as strictly as a knob and refused with out_of_bounds, \
         image_refused or contrast_unsolvable. A skin changes no layout, loads no file, and costs nothing under forced colours."
    );
    let _ = writeln!(
        out,
        "  colors: {{role: \"#RRGGBB\" or [\"#light\", \"#dark\"]}} rebinds that role's tokens on the part alone. Roles: {}. Ink must still read on the fields: the shipped contrast pairs hold with these colours, in both schemes.",
        Table::names(&section.colors)
    );
    let _ = writeln!(
        out,
        "  fill: {{gradient: {{kind: {}, angle: 0 to 360, stops: [{{at: 0 to 100, color}}, ...] ({} to {} stops)}}, pattern: {{name, color, size: {} to {}px}}}}; a colour is #RRGGBB or #RRGGBBAA or [light, dark]. Ink must read on every stop and on the pattern colour. Patterns: {}.",
        section.gradients.kinds.join(" | "),
        section.gradients.stops[0],
        section.gradients.stops[1],
        section.pattern_size.min,
        section.pattern_size.max,
        section.patterns.0.iter().map(|(name, about)| format!("{name} ({about})")).collect::<Vec<_>>().join(" "),
    );
    let _ = writeln!(
        out,
        "  sprites: {{slot: \"data:image/png;base64,...\"}}: a still PNG, JPEG, WebP or SVG the theme carries, at most {} bytes each and {} together across the theme; an address on the network or a path is refused (image_refused). A sprite sits behind the part's text, so preview photographs the part and refuses render_unreadable where the text no longer reads. Slots: {}.",
        section.sprites.max_bytes,
        section.sprites.max_total_bytes,
        section.sprites.slots.0.iter().map(|(name, slot)| format!("{name} ({})", slot.about)).collect::<Vec<_>>().join(" "),
    );
    let _ = writeln!(
        out,
        "  motion: {{moment: {{keyframes: [{{at: 0 .. at: 100, <props>}}] ({} to {} frames), duration, easing, repeat}}}}. Props, all optional per frame: {}. Duration {} to {} ms ({} to {} ms for a loop); easing is one of {}; repeat 1 to {} (not for a loop). It moves only when reduced motion and the device's calm switch both allow, and under either the enter moment becomes a fade. Moments: {}. A moment marked \"named\" exists only on parts that name it: {}.",
        section.motion.keyframes.min,
        section.motion.keyframes.max,
        section.motion.props.0.iter().map(|(name, prop)| format!("{name} {} to {} ({})", prop.min, prop.max, prop.about)).collect::<Vec<_>>().join("; "),
        section.motion.duration.min,
        section.motion.duration.max,
        section.motion.duration.loop_min,
        section.motion.duration.loop_max,
        table.easings.join(", "),
        section.motion.repeat.max,
        section
            .motion
            .moments
            .0
            .iter()
            .map(|(name, moment)| format!("{name}{} ({})", if moment.trigger.is_none() { " [named]" } else { "" }, moment.about))
            .collect::<Vec<_>>()
            .join(" "),
        table
            .parts
            .iter()
            .filter(|(_, part)| !part.moments.is_empty())
            .map(|(name, part)| format!("{name}: {}", part.moments.keys().cloned().collect::<Vec<_>>().join(", ")))
            .collect::<Vec<_>>()
            .join("; "),
    );
    out
}
