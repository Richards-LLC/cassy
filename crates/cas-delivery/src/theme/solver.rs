//! Deterministic, lightness-only contrast solver.
//!
//! Each role keeps its hue and chroma (lowered only to stay in sRGB) and may
//! move only in OKLCH lightness, on a 0.001 grid. Pairs against status colours
//! narrow each role first; pairs between two roles are then
//! made arc-consistent; finally roles are fixed in [`ORDER`] (fields, then the
//! foregrounds on them), each at the passing lightness nearest its start.

use super::color::{Hex, Oklch, ratio};
use super::contrast::{self, ContrastTable, Paint, SchemeTable};
use super::{
    Adjustment, Background, ContrastReport, PairCheck, PairKind, PerScheme, Refusal, RefusalCode, Role,
    SOLVER_VERSION, Scheme, Solved, SolvedTheme, ThemeSpec,
};

const GRID: u32 = 1000;
const TONE_STEP: f64 = 0.02;
const NEUTRAL_CHROMA: f64 = 0.05;
/// Amber means "needs you": an accent this chromatic may not use these hues.
const RESERVED_HUES: std::ops::RangeInclusive<f64> = 45.0..=100.0;
const RESERVED_CHROMA: f64 = 0.05;

/// Fields first, then the foregrounds on them.
const ORDER: [Role; 15] = [
    Role::Canvas,
    Role::Mark,
    Role::Surface,
    Role::Sunken,
    Role::Select,
    Role::You,
    Role::Action,
    Role::Line,
    Role::Edge,
    Role::Ink,
    Role::Ink2,
    Role::Off,
    Role::Link,
    Role::OnAction,
    Role::OnYou,
];

/// Slate's measured OKLCH lightness of canvas, then each neutral's offset
/// from canvas, as (role, light, dark).
const SLATE_CANVAS: (f64, f64) = (0.933, 0.216);
const NEUTRAL_OFFSETS: [(Role, f64, f64); 9] = [
    (Role::Mark, -0.031, 0.030),
    (Role::Surface, 0.051, 0.071),
    (Role::Sunken, -0.022, -0.035),
    (Role::Line, -0.075, 0.141),
    (Role::Edge, -0.364, 0.460),
    (Role::Ink, -0.691, 0.728),
    (Role::Ink2, -0.487, 0.550),
    (Role::Off, -0.384, 0.485),
    (Role::OnYou, -0.691, 0.728),
];

/// Adjacent field tones as (upper, lower): in light, surface is above canvas
/// and mark and sunken below; in dark, surface over mark over canvas, sunken lowest.
fn tone_steps(scheme: Scheme) -> [(Role, Role); 3] {
    match scheme {
        Scheme::Light => [(Role::Surface, Role::Canvas), (Role::Canvas, Role::Mark), (Role::Canvas, Role::Sunken)],
        Scheme::Dark => [(Role::Surface, Role::Mark), (Role::Mark, Role::Canvas), (Role::Canvas, Role::Sunken)],
    }
}

/// Solves `spec` against the pair list shipped in `hub-web/design-tokens.json`.
pub fn solve(spec: &ThemeSpec) -> Result<Solved, Refusal> {
    solve_with(spec, contrast::shipped())
}

pub(super) fn solve_with_background(
    spec: &ThemeSpec,
    background: Option<PerScheme<Background>>,
) -> Result<Solved, Refusal> {
    if background.is_some() && spec.css.is_none() {
        return Err(background_needs_css());
    }
    let mut solved = solve(spec)?;
    solved.theme.background = background;
    Ok(solved)
}

pub(super) fn solve_with(spec: &ThemeSpec, table: &ContrastTable) -> Result<Solved, Refusal> {
    let seeds = validate(spec)?;
    let mut report = ContrastReport::default();
    let mut solved = [std::collections::BTreeMap::new(), std::collections::BTreeMap::new()];
    for (slot, scheme) in Scheme::ALL.into_iter().enumerate() {
        let starts = starts(&seeds, scheme);
        let (values, adjusted, pairs) = solve_scheme(scheme, table.scheme(scheme), &starts)?;
        solved[slot] = Role::ALL.into_iter().map(|role| (role, values[role as usize].hex.to_string())).collect();
        report.adjusted.extend(adjusted);
        report.pairs.extend(pairs);
    }
    let [light, dark] = solved;
    super::skin::check_readable(&spec.parts, &light, &dark, table)?;
    Ok(Solved {
        theme: SolvedTheme {
            solver: SOLVER_VERSION,
            name: spec.name.clone(),
            light,
            dark,
            radius: spec.radius,
            shadow: spec.shadow,
            motion: spec.motion.clone(),
            css: spec.css.clone(),
            background: None,
            surface: spec.surface.clone(),
            parts: spec.parts.clone(),
            scene: spec.scene.clone(),
            scene_assets: Default::default(),
        },
        report,
    })
}

struct SeedColours {
    canvas: (Hex, Oklch),
    accent: (Hex, Oklch),
    overrides: [Vec<(Role, Hex)>; 2],
}

fn out_of_bounds(message: String) -> Refusal {
    Refusal::new(RefusalCode::OutOfBounds, message)
}

fn reserved_hue(colour: Oklch) -> bool {
    colour.c >= RESERVED_CHROMA && RESERVED_HUES.contains(&colour.h)
}

fn background_needs_css() -> Refusal {
    out_of_bounds("background_image needs css to show it, such as `:root .conversation-shell { background: var(--theme-background-image) center / cover no-repeat; }`".into())
}

fn validate(spec: &ThemeSpec) -> Result<SeedColours, Refusal> {
    super::assets::require_resolved(spec)?;
    let length = spec.name.chars().count();
    if !(1..=40).contains(&length) || spec.name.chars().any(char::is_control) {
        return Err(out_of_bounds("name must be 1 to 40 characters on one line".into()));
    }
    if let Some(scene) = &spec.scene
        && (scene.trim().is_empty() || scene.len() > super::MAX_SCENE_BYTES)
    {
        return Err(out_of_bounds(format!("scene must be an HTML document of 1 to {} bytes", super::MAX_SCENE_BYTES)));
    }
    match (&spec.css, &spec.background_image) {
        (Some(css), _) => super::css::check(css)?,
        (None, Some(_)) => return Err(background_needs_css()),
        (None, None) => {}
    }
    let hex = |field: &str, value: &str| {
        Hex::parse(value).ok_or_else(|| out_of_bounds(format!("{field} must be #RRGGBB, not `{value}`")))
    };
    let canvas = hex("seeds.canvas", spec.seeds.canvas.as_str())?;
    let accent = hex("seeds.accent", spec.seeds.accent.as_str())?;
    if reserved_hue(accent.oklch()) {
        return Err(Refusal::new(
            RefusalCode::AccentReservedHue,
            format!("accent {} is amber or orange, which means \"needs you\"; pick a hue outside 45° to 100°", spec.seeds.accent),
        ));
    }
    let mut overrides = [Vec::new(), Vec::new()];
    for (slot, (scheme, roles)) in [("light", &spec.roles.light), ("dark", &spec.roles.dark)].into_iter().enumerate() {
        for (role, value) in roles {
            let colour = hex(&format!("roles.{scheme}.{}", role.name()), value.as_str())?;
            let accent_role = matches!(role, Role::Action | Role::Link | Role::Select | Role::You);
            if accent_role && reserved_hue(colour.oklch()) {
                return Err(Refusal::new(
                    RefusalCode::AccentReservedHue,
                    format!("roles.{scheme}.{} {value} is amber or orange, which means \"needs you\"", role.name()),
                ));
            }
            overrides[slot].push((*role, colour));
        }
    }
    super::surface::check_radius(&spec.radius)?;
    super::surface::check(&spec.surface, &spec.parts)?;
    Ok(SeedColours { canvas: (canvas, canvas.oklch()), accent: (accent, accent.oklch()), overrides })
}

/// Where a role starts and the hue and chroma it keeps while it moves.
#[derive(Clone, Copy)]
struct Start {
    hex: Hex,
    path: Oklch,
}

impl Start {
    fn exact(hex: Hex) -> Start {
        Start { hex, path: hex.oklch() }
    }

    fn derived(colour: Oklch) -> Start {
        let hex = colour.to_hex();
        Start { hex, path: Oklch { l: hex.oklch().l, ..colour } }
    }
}

fn starts(seeds: &SeedColours, scheme: Scheme) -> [Start; 15] {
    let (canvas_hex, canvas) = seeds.canvas;
    let (accent_hex, accent) = seeds.accent;
    let light = scheme == Scheme::Light;
    // The canvas seed anchors the scheme its lightness belongs to; the other
    // scheme takes Slate's canvas lightness with the same hue.
    let anchored = (canvas.l >= 0.5) == light;
    let base = if anchored { canvas.l } else if light { SLATE_CANVAS.0 } else { SLATE_CANVAS.1 };
    let neutral = |l: f64| Start::derived(Oklch { l, c: canvas.c.min(NEUTRAL_CHROMA), h: canvas.h });
    let mut out = [Start::exact(Hex([0, 0, 0])); 15];
    out[Role::Canvas as usize] = if anchored && canvas.c <= NEUTRAL_CHROMA { Start::exact(canvas_hex) } else { neutral(base) };
    for (role, light_offset, dark_offset) in NEUTRAL_OFFSETS {
        out[role as usize] = neutral(base + if light { light_offset } else { dark_offset });
    }
    out[Role::Action as usize] = Start::exact(accent_hex);
    out[Role::Link as usize] = Start::exact(accent_hex);
    let tint = Start::derived(Oklch {
        l: base + if light { -0.027 } else { 0.112 },
        c: accent.c.min(if light { 0.04 } else { 0.07 }),
        h: accent.h,
    });
    out[Role::Select as usize] = tint;
    out[Role::You as usize] = tint;
    out[Role::OnAction as usize] = if light {
        Start::exact(Hex([255, 255, 255]))
    } else {
        Start::derived(Oklch { l: base + 0.021, c: accent.c.min(0.08), h: accent.h })
    };
    for (role, colour) in &seeds.overrides[if light { 0 } else { 1 }] {
        out[*role as usize] = Start::exact(*colour);
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct Cand {
    hex: Hex,
    y: f64,
    l: f64,
}

impl Cand {
    fn of(hex: Hex) -> Cand {
        Cand { hex, y: hex.luminance(), l: hex.oklch().l }
    }
}

#[derive(Clone, Copy)]
enum Side {
    Role(Role),
    Fixed(Hex),
}

enum Rule {
    Contrast { fg: Side, bg: Side, floor: f64, fg_name: String, bg_name: String },
    Wash { ink: Hex, ink_name: String, percent: u32, field: Role, floor: f64 },
    Tone { upper: Role, lower: Role },
}

impl Rule {
    fn roles(&self) -> Vec<Role> {
        match self {
            Rule::Contrast { fg, bg, .. } => [fg, bg]
                .into_iter()
                .filter_map(|side| match side {
                    Side::Role(role) => Some(*role),
                    Side::Fixed(_) => None,
                })
                .collect(),
            Rule::Wash { field, .. } => vec![*field],
            Rule::Tone { upper, lower } => vec![*upper, *lower],
        }
    }

    /// Measures this rule with each role's value from `value`.
    fn measure(&self, scheme: Scheme, value: &dyn Fn(Role) -> Cand) -> PairCheck {
        let luminance = |side: &Side| match side {
            Side::Role(role) => value(*role).y,
            Side::Fixed(hex) => hex.luminance(),
        };
        let floor_2dp = |r: f64| (r * 100.0).floor() / 100.0;
        match self {
            Rule::Contrast { fg, bg, floor, fg_name, bg_name } => {
                let measured = ratio(luminance(fg), luminance(bg));
                PairCheck {
                    kind: PairKind::Contrast,
                    fg: fg_name.clone(),
                    bg: bg_name.clone(),
                    scheme,
                    ratio: floor_2dp(measured),
                    floor: *floor,
                    pass: measured >= *floor,
                }
            }
            Rule::Wash { ink, ink_name, percent, field, floor } => {
                let measured = ratio(ink.luminance(), ink.mix(value(*field).hex, *percent).luminance());
                PairCheck {
                    kind: PairKind::Contrast,
                    fg: ink_name.clone(),
                    bg: format!("{ink_name} {percent}% wash over {}", field.name()),
                    scheme,
                    ratio: floor_2dp(measured),
                    floor: *floor,
                    pass: measured >= *floor,
                }
            }
            Rule::Tone { upper, lower } => {
                let gap = value(*upper).l - value(*lower).l;
                PairCheck {
                    kind: PairKind::ToneStep,
                    fg: upper.name().to_owned(),
                    bg: lower.name().to_owned(),
                    scheme,
                    ratio: (gap * 1000.0).floor() / 1000.0,
                    floor: TONE_STEP,
                    pass: gap >= TONE_STEP - 1e-9,
                }
            }
        }
    }
}

fn rules(scheme: Scheme, table: &SchemeTable) -> Vec<Rule> {
    let side = |paint: &Paint| match paint {
        Paint::Role(role) => Side::Role(*role),
        Paint::Status(name) => Side::Fixed(table.status[name]),
    };
    let mut rules: Vec<Rule> = table
        .pairs
        .iter()
        .map(|pair| Rule::Contrast {
            fg: side(&pair.fg),
            bg: side(&pair.bg),
            floor: pair.floor,
            fg_name: pair.fg.name().to_owned(),
            bg_name: pair.bg.name().to_owned(),
        })
        .collect();
    rules.extend(table.washes.iter().map(|wash| Rule::Wash {
        ink: table.status[&wash.ink],
        ink_name: wash.ink.clone(),
        percent: wash.percent,
        field: wash.field,
        floor: wash.floor,
    }));
    rules.extend(tone_steps(scheme).into_iter().map(|(upper, lower)| Rule::Tone { upper, lower }));
    rules
}

/// The extreme values left in a role's domain: any witness for a pair is one of these.
#[derive(Clone, Copy)]
struct Extremes {
    min_y: Cand,
    max_y: Cand,
    min_l: Cand,
    max_l: Cand,
}

fn extremes(grid: &[Cand], domain: &[usize]) -> Extremes {
    let pick = |better: fn(&Cand, &Cand) -> bool| {
        domain.iter().map(|index| grid[*index]).reduce(|a, b| if better(&b, &a) { b } else { a }).expect("non-empty domain")
    };
    Extremes {
        min_y: pick(|a, b| a.y < b.y),
        max_y: pick(|a, b| a.y > b.y),
        min_l: pick(|a, b| a.l < b.l),
        max_l: pick(|a, b| a.l > b.l),
    }
}

enum Partner {
    Value(Cand),
    Range(Extremes),
}

/// Measures `rule` with `me` at `cand` and its other role at `partner`, choosing
/// the most favourable extreme when the partner is not fixed yet.
fn evaluate(rule: &Rule, scheme: Scheme, me: Role, cand: Cand, partner: Option<Partner>) -> PairCheck {
    let other = match partner {
        None => cand,
        Some(Partner::Value(value)) => value,
        Some(Partner::Range(range)) => match rule {
            Rule::Tone { upper, .. } => if *upper == me { range.min_l } else { range.max_l },
            _ => {
                if ratio(cand.y, range.min_y.y) >= ratio(cand.y, range.max_y.y) { range.min_y } else { range.max_y }
            }
        },
    };
    rule.measure(scheme, &|role: Role| if role == me { cand } else { other })
}

fn unsolvable(scheme: Scheme, role: Role, pairs: Vec<PairCheck>) -> Refusal {
    let names: Vec<String> = pairs.iter().map(|pair| format!("{} on {}", pair.fg, pair.bg)).collect();
    Refusal {
        pairs,
        ..Refusal::new(
            RefusalCode::ContrastUnsolvable,
            format!("no {scheme:?} lightness of {} passes {}", role.name(), names.join(", ")).to_lowercase(),
        )
    }
}

type SchemeResult = ([Cand; 15], Vec<Adjustment>, Vec<PairCheck>);

fn solve_scheme(scheme: Scheme, table: &SchemeTable, starts: &[Start; 15]) -> Result<SchemeResult, Refusal> {
    let rules = rules(scheme, table);
    let start_values: Vec<Cand> = starts.iter().map(|start| Cand::of(start.hex)).collect();
    let at_start = |role: Role| start_values[role as usize];

    // A pair between two fixed colours cannot be helped by any theme.
    let fixed: Vec<PairCheck> = rules
        .iter()
        .filter(|rule| rule.roles().is_empty())
        .map(|rule| rule.measure(scheme, &at_start))
        .filter(|check| !check.pass)
        .collect();
    if !fixed.is_empty() {
        return Err(Refusal { pairs: fixed, ..Refusal::new(RefusalCode::ContrastUnsolvable, "a status pair fails on its own") });
    }

    let grid: Vec<Vec<Cand>> = starts
        .iter()
        .map(|start| {
            (0..=GRID)
                .map(|step| Cand::of(Oklch { l: f64::from(step) / f64::from(GRID), ..start.path }.to_hex()))
                .collect()
        })
        .collect();
    let rules_of = |role: Role| rules.iter().filter(move |rule| rule.roles().contains(&role));

    // Pairs against colours no theme moves.
    let mut domain: Vec<Vec<usize>> = Vec::with_capacity(15);
    for role in Role::ALL {
        let unary: Vec<&Rule> = rules_of(role).filter(|rule| rule.roles().len() == 1).collect();
        let failures = |index: usize| -> Vec<PairCheck> {
            unary.iter().map(|rule| evaluate(rule, scheme, role, grid[role as usize][index], None)).filter(|c| !c.pass).collect()
        };
        let passing: Vec<usize> = (0..grid[role as usize].len()).filter(|index| failures(*index).is_empty()).collect();
        if passing.is_empty() {
            let closest = (0..grid[role as usize].len()).min_by_key(|index| failures(*index).len()).expect("grid");
            return Err(unsolvable(scheme, role, failures(closest)));
        }
        domain.push(passing);
    }

    // Pairs between two roles: keep only values some partner value can satisfy.
    let binary: Vec<&Rule> = rules.iter().filter(|rule| rule.roles().len() == 2).collect();
    for _ in 0..64 {
        let mut changed = false;
        for rule in &binary {
            let roles = rule.roles();
            for (me, other) in [(roles[0], roles[1]), (roles[1], roles[0])] {
                let range = extremes(&grid[other as usize], &domain[other as usize]);
                let before = domain[me as usize].len();
                let mine = &grid[me as usize];
                domain[me as usize].retain(|index| evaluate(rule, scheme, me, mine[*index], Some(Partner::Range(range))).pass);
                if domain[me as usize].is_empty() {
                    let check = rule.measure(scheme, &at_start);
                    return Err(unsolvable(scheme, me, vec![check]));
                }
                changed |= domain[me as usize].len() != before;
            }
        }
        if !changed {
            break;
        }
    }

    // Fix each role at the passing lightness nearest its start.
    let ranges: Vec<Extremes> = Role::ALL.into_iter().map(|role| extremes(&grid[role as usize], &domain[role as usize])).collect();
    let mut chosen: [Option<Cand>; 15] = [None; 15];
    let mut adjusted = Vec::new();
    for role in ORDER {
        let checks = |cand: Cand, chosen: &[Option<Cand>; 15]| -> Vec<PairCheck> {
            rules_of(role)
                .map(|rule| {
                    let partner = rule.roles().into_iter().find(|other| *other != role).map(|other| match chosen[other as usize] {
                        Some(value) => Partner::Value(value),
                        None => Partner::Range(ranges[other as usize]),
                    });
                    evaluate(rule, scheme, role, cand, partner)
                })
                .collect()
        };
        let start = start_values[role as usize];
        let start_failures: Vec<PairCheck> = checks(start, &chosen).into_iter().filter(|check| !check.pass).collect();
        let value = if start_failures.is_empty() {
            start
        } else {
            let distance = |cand: &Cand| ((cand.l - start.l).abs() * 1e6).round() as i64;
            let best = domain[role as usize]
                .iter()
                .map(|index| grid[role as usize][*index])
                .filter(|cand| checks(*cand, &chosen).iter().all(|check| check.pass))
                .min_by_key(distance);
            let Some(best) = best else {
                return Err(unsolvable(scheme, role, start_failures));
            };
            let first = &start_failures[0];
            adjusted.push(Adjustment {
                role,
                scheme,
                from: start.hex.to_string(),
                to: best.hex.to_string(),
                because: format!("{} on {}", first.fg, first.bg),
            });
            best
        };
        chosen[role as usize] = Some(value);
    }
    let values = chosen.map(|value| value.expect("every role is solved"));
    let pairs = rules.iter().map(|rule| rule.measure(scheme, &|role: Role| values[role as usize])).collect();
    Ok((values, adjusted, pairs))
}
