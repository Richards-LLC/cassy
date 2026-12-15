use std::collections::BTreeMap;

use chrono::{Duration, TimeZone, Utc};
use serde_json::{Value, json};

use super::color::{Hex, ratio};
use super::store::{Author, Intent, Owner, RevertTo, ThemeChoice, ThemeStore};
use super::*;

fn spec(canvas: &str, accent: &str) -> ThemeSpec {
    ThemeSpec {
        name: "Harbour".into(),
        seeds: Seeds { canvas: canvas.into(), accent: accent.into() },
        roles: RoleOverrides::default(),
        radius: Radius::default(),
        shadow: Shadow::default(),
        motion: Motion::default(),
        css: None,
        background_image: None,
        surface: Default::default(),
        parts: Default::default(),
        scene: None,
    }
}

/// A dark-blue link override reads as nothing on dark fields; the solver
/// lightens it until every pair passes, and says it did.
#[test]
fn failing_override_is_re_solved() {
    let mut spec = spec("#F4F5F7", "#3B5BDB");
    spec.roles.dark.insert(Role::Link, "#1E3A8A".into());
    let solved = solve(&spec).expect("solvable");
    assert_eq!(solve(&spec), Ok(solved.clone()), "the solver is deterministic");
    let link = solved.report.adjusted.iter().find(|a| a.role == Role::Link && a.scheme == Scheme::Dark).expect("link moved");
    assert_eq!(link.from, "#1E3A8A");
    assert_ne!(solved.theme.dark[&Role::Link], "#1E3A8A");
    let failing: Vec<_> = solved.report.pairs.iter().filter(|pair| !pair.pass).collect();
    assert!(failing.is_empty(), "{failing:?}");
    assert!(solved.report.pairs.iter().any(|pair| pair.scheme == Scheme::Dark && pair.fg == "link" && pair.bg == "canvas"));
}

/// No lightness can reach a 22:1 floor, so the refusal names the pair.
#[test]
fn infeasible_spec_is_refused_naming_the_pair() {
    let mut table = contrast::shipped().clone();
    for scheme in [&mut table.light, &mut table.dark] {
        let pair = scheme.pairs.iter_mut().find(|pair| pair.fg.name() == "ink" && pair.bg.name() == "canvas").unwrap();
        pair.floor = 22.0;
    }
    let refusal = solver::solve_with(&spec("#F4F5F7", "#3B5BDB"), &table).unwrap_err();
    assert_eq!(refusal.code, RefusalCode::ContrastUnsolvable);
    assert!(refusal.pairs.iter().any(|pair| pair.fg == "ink" && pair.bg == "canvas" && !pair.pass), "{refusal:?}");
}

fn lowest_action_ratio(theme: &SolvedTheme) -> f64 {
    let luminance = |scheme: &std::collections::BTreeMap<Role, String>, role: Role| Hex::parse(&scheme[&role]).unwrap().luminance();
    [&theme.light, &theme.dark]
        .into_iter()
        .flat_map(|scheme| {
            let action = luminance(scheme, Role::Action);
            [Role::Canvas, Role::Mark, Role::Surface, Role::Sunken, Role::Select].map(|field| ratio(action, luminance(scheme, field)))
        })
        .fold(f64::INFINITY, f64::min)
}

#[test]
fn action_colour_is_held_at_the_text_floor() {
    for (canvas, accent) in [("#F6E8EC", "#C2416B"), ("#14201A", "#5FBF8A"), ("#F4F5F7", "#3B5BDB"), ("#2A1630", "#C77DFF")] {
        let lowest = lowest_action_ratio(&solve(&spec(canvas, accent)).expect("solvable").theme);
        assert!(lowest >= 4.5, "{canvas} {accent}: {lowest:.2}");
    }

    let mut table = contrast::shipped().clone();
    for scheme in [&mut table.light, &mut table.dark] {
        for pair in scheme.pairs.iter_mut().filter(|pair| pair.fg.name() == "action") {
            pair.floor = 3.0;
        }
    }
    let at_mark_floor = solver::solve_with(&spec("#F6E8EC", "#C2416B"), &table).expect("solvable");
    let lowest = lowest_action_ratio(&at_mark_floor.theme);
    assert!(lowest < 4.5, "{lowest:.2}");
}

/// Amber means "needs you", so neither the accent seed nor an accent role may use it.
#[test]
fn amber_accent_is_refused() {
    assert_eq!(solve(&spec("#F4F5F7", "#F4B740")).unwrap_err().code, RefusalCode::AccentReservedHue);
    let mut spec = spec("#F4F5F7", "#3B5BDB");
    spec.roles.light.insert(Role::Action, "#E8A33D".into());
    assert_eq!(solve(&spec).unwrap_err().code, RefusalCode::AccentReservedHue);
}

/// A scene is one bounded HTML document; it travels into the solved theme,
/// and a theme that carries one paints freely, so only a captured preview can set it.
#[test]
fn a_scene_is_bounded_and_kept() {
    let scene = |html: &str| ThemeSpec { scene: Some(html.into()), ..spec("#F4F5F7", "#3B5BDB") };
    let kept = solve(&scene("<!doctype html><svg></svg>")).expect("a small scene solves").theme;
    assert_eq!(kept.scene.as_deref(), Some("<!doctype html><svg></svg>"));
    assert!(kept.paints_freely());
    assert!(solve(&spec("#F4F5F7", "#3B5BDB")).unwrap().theme.scene.is_none());
    let huge = "a".repeat(MAX_SCENE_BYTES + 1);
    for refused in ["", "  \n", huge.as_str()] {
        assert_eq!(solve(&scene(refused)).unwrap_err().code, RefusalCode::OutOfBounds, "{}", refused.len());
    }
    assert!(solve(&scene(&"a".repeat(MAX_SCENE_BYTES))).is_ok());
}

/// Mood sets need the operator's opt-in, wait while the operator holds the
/// theme, and come at most once every five minutes.
#[test]
fn mood_is_refused_when_off_held_or_limited() {
    let temp = tempfile::tempdir().unwrap();
    let store = ThemeStore::new(temp.path());
    let agent = || Author { name: "agile-hawk-33".into(), role: "supervisor".into() };
    let mood = |key: &str, at| store.set(ThemeChoice::Colourway(key.into()), agent(), Intent::Mood, at);
    let t0 = Utc.with_ymd_and_hms(2026, 12, 6, 16, 0, 0).unwrap();

    assert_eq!(mood("moss", t0).unwrap_err().code, RefusalCode::MoodThemesOff);
    store.set_mood_themes(true).unwrap();
    store.set(ThemeChoice::Colourway("petrol".into()), Author::operator(), Intent::Manual, t0).unwrap();
    assert_eq!(mood("moss", t0).unwrap_err().code, RefusalCode::OperatorHoldsTheme);
    assert_eq!(store.hand_back().unwrap().owner, Owner::Open);
    mood("moss", t0).unwrap();
    let limited = mood("graphite", t0 + Duration::minutes(1)).unwrap_err();
    assert_eq!(limited.code, RefusalCode::MoodRateLimited);
    assert_eq!(limited.retry_at, Some(t0 + Duration::minutes(5)));
    let state = mood("graphite", t0 + Duration::minutes(5)).unwrap();
    assert_eq!(state.history.len(), 3);

    // An agent's revert leaves mood sets open; the operator's, either target, holds the theme.
    let at = t0 + Duration::minutes(10);
    assert_eq!(store.revert(RevertTo::Previous, agent(), at).unwrap().owner, Owner::Open);
    for (to, step) in [(RevertTo::Previous, 11), (RevertTo::Default, 20)] {
        store.hand_back().unwrap();
        let reverted = store.revert(to, Author::operator(), t0 + Duration::minutes(step)).unwrap();
        assert_eq!(reverted.owner, Owner::Operator);
        assert_eq!(reverted.revision, store.read().unwrap().revision);
        assert_eq!(mood("moss", t0 + Duration::minutes(step + 6)).unwrap_err().code, RefusalCode::OperatorHoldsTheme);
    }
    assert_eq!(store.read().unwrap().current.unwrap().choice, ThemeChoice::Colourway(default_colourway().to_owned()));
}

/// Harbour with `patch`'s fields (`surface`, `parts`, `radius`) added to its wire form.
fn patched(patch: Value) -> ThemeSpec {
    let mut wire = json!({"name": "Harbour", "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"}});
    wire.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
    serde_json::from_value(wire).unwrap()
}

/// The far edge of every bound still solves; the solved theme and the store
/// keep the surface and the parts exactly as they were sent.
#[test]
fn surface_and_parts_ride_the_solved_theme_and_the_store() {
    let wire = json!({
        "surface": {
            "radius.container": 32, "radius.control": 24, "radius.tag": 16, "radius.pill": 0, "border.width": 4, "border.rule": 6,
            "border.style": "double", "focus.width": 6, "type.scale": 1.5, "type.leading": 2, "type.tracking": -0.02,
            "type.weight.regular": 300, "type.weight.semibold": 900, "type.ui": "typewriter", "type.mono": "Fira Code, monospace",
            "density": 0.8, "shadow.raised": "hard", "shadow.control": "firm", "motion.chrome": 400, "motion.reveal": 800, "icon.weight": 2,
        },
        "parts": {"badge.unread": {"radius.tag": 4}, "composer": {"density": 1.2, "type.scale": 0.92}},
    });
    let theme = solve(&patched(wire.clone())).expect("every bound's edge is legal").theme;
    let solved = json!(theme);
    assert_eq!((&solved["surface"], &solved["parts"]), (&wire["surface"], &wire["parts"]));

    let temp = tempfile::tempdir().unwrap();
    let at = Utc.with_ymd_and_hms(2026, 12, 6, 16, 0, 0).unwrap();
    ThemeStore::new(temp.path()).set(ThemeChoice::Custom(theme.clone()), Author::operator(), Intent::Manual, at).unwrap();
    let kept = ThemeStore::new(temp.path()).read().unwrap().current.unwrap().choice;
    assert_eq!(kept, ThemeChoice::Custom(theme));

    // A theme without them stores neither field, so existing theme ids do not move.
    let plain = json!(solve(&spec("#F4F5F7", "#3B5BDB")).unwrap().theme);
    assert!(plain.get("surface").is_none() && plain.get("parts").is_none());
}

/// Each guardrail refuses with `out_of_bounds` and names the knob (or part) to fix.
#[test]
fn guardrails_refuse_what_would_break_commander() {
    let rows = [
        (json!({"surface": {"type.scale": 0.5}}), "type.scale"),
        (json!({"surface": {"type.scale": 2}}), "type.scale"),
        (json!({"surface": {"type.scale": 1.2345}}), "type.scale"),
        (json!({"surface": {"density": 0.5}}), "density"),
        (json!({"surface": {"border.width": 0}}), "border.width"),
        (json!({"surface": {"border.width": 9}}), "border.width"),
        (json!({"surface": {"border.width": 2.5}}), "border.width"),
        (json!({"surface": {"focus.width": 1}}), "focus.width"),
        (json!({"surface": {"type.weight.regular": 150}}), "type.weight.regular"),
        (json!({"surface": {"type.ui": "Wingdings"}}), "type.ui"),
        (json!({"surface": {"type.ui": "Noto Color EMOJI"}}), "type.ui"),
        (json!({"surface": {"type.ui": "Arial\"; } body { display: none"}}), "type.ui"),
        (json!({"surface": {"type.mono": "A, B, C, D, E, F, G"}}), "type.mono"),
        (json!({"surface": {"type.size": 1}}), "type.size"),
        (json!({"surface": {"border.style": "wavy"}}), "border.style"),
        (json!({"surface": {"type.scale": "1.2"}}), "type.scale"),
        (json!({"surface": {"border.width": true}}), "border.width"),
        (json!({"surface": {"type.ui": 3}}), "type.ui"),
        (json!({"parts": {"nowhere": {"density": 1}}}), "nowhere"),
        (json!({"parts": {"button": {"motion.chrome": 100}}}), "motion.chrome"),
        (json!({"parts": {"button": {"radius.pill": 1000}}}), "radius.pill"),
        (json!({"radius": {"container": 33, "control": 10, "tag": 6}}), "radius.container"),
    ];
    for (patch, knob) in rows {
        let refusal = solve(&patched(patch.clone())).expect_err(&format!("{patch} should be refused"));
        assert_eq!(refusal.code, RefusalCode::OutOfBounds, "{patch}");
        assert!(refusal.message.contains(knob), "{patch}: {}", refusal.message);
    }
}

/// Only readability, hit size and layout are guarded; the rest is the theme's taste.
#[test]
fn taste_is_not_refused() {
    let rows = [
        json!({"surface": {"radius.container": 0, "radius.control": 0, "radius.tag": 0, "radius.pill": 0}}),
        // The legacy radius lost its ordering rule along with its narrow bounds.
        json!({"radius": {"container": 0, "control": 0, "tag": 0}}),
        json!({"radius": {"container": 4, "control": 24, "tag": 16}}),
        json!({"surface": {"border.style": "dashed"}}),
        json!({"surface": {"border.style": "double"}}),
        json!({"surface": {"shadow.raised": "hard"}}),
        json!({"surface": {"type.ui": "typewriter", "type.display": "serif, ui-rounded"}}),
        json!({"surface": {"type.mono": "Fira Code, monospace"}}),
        json!({"surface": {"icon.weight": 0.6}}),
        json!({"surface": {"motion.reveal": 800}}),
        json!({"surface": {"density": 1.5}}),
        json!({"parts": {"button": {"radius.pill": 0, "shadow.control": "hard"}, "bubble.operator": {"type.ui": "slab"}}}),
        // What the page reads the same way: 3.0 is the whole number 3, and a preset is trimmed and case-folded.
        json!({"surface": {"border.width": 3.0, "type.ui": "  Typewriter "}}),
    ];
    for patch in rows {
        if let Err(refusal) = solve(&patched(patch.clone())) {
            panic!("{patch} was refused: {refusal}");
        }
    }
}

/// A tiny SVG a sprite slot can hold: percent-encoded, so its address has no quote, bracket or space.
const DOT: &str = "data:image/svg+xml,%3Csvg%20xmlns=%27http://www.w3.org/2000/svg%27%20viewBox=%270%200%204%204%27%3E%3Ccircle%20cx=%272%27%20cy=%272%27%20r=%271%27/%3E%3C/svg%3E";

fn frames(last: Value) -> Value {
    json!([{"at": 0, "opacity": 0, "y": 8, "scale": 0.9}, {"at": 100, "opacity": 1, "y": 0, "scale": last}])
}

/// A skin rides the solved theme exactly as sent. Every way it could fetch a
/// file, outweigh the page, move more than opacity and transform, or leave text
/// unreadable is refused with the code and the field that names it.
#[test]
fn a_skin_is_kept_as_sent_and_held_to_the_table() {
    let skin = json!({
        "colors": {"ink": ["#000000", "#FFFFFF"]},
        "fill": {
            "gradient": {"kind": "linear", "angle": 90, "stops": [{"at": 0, "color": ["#FFFFFF", "#000000"]}, {"at": 100, "color": ["#FFFFFF66", "#00000055"]}]},
            "pattern": {"name": "dots", "color": ["#FFFFFF59", "#00000040"], "size": 12},
        },
        "sprites": {"mascot": DOT, "cursor": DOT},
        "motion": {
            "enter": {"keyframes": frames(json!(1)), "duration": 240, "easing": "springy"},
            "hover": {"keyframes": [{"at": 0, "rotate": 0}, {"at": 100, "rotate": 2}], "duration": 120},
            "idle": {"keyframes": [{"at": 0, "y": 0}, {"at": 50, "y": -2}, {"at": 100, "y": 0}], "duration": 3000},
        },
    });
    let wire = json!({"parts": {"button": {"radius.pill": 4, "skin": skin}}});
    let theme = solve(&patched(wire.clone())).unwrap_or_else(|refusal| panic!("{refusal}")).theme;
    assert_eq!(json!(theme)["parts"], wire["parts"]);
    assert!(theme.paints_freely(), "a skin changes what text sits on, so only a capture can say it reads");
    assert!(!solve(&patched(json!({"parts": {"button": {"radius.pill": 4}}}))).unwrap().theme.paints_freely());
    let on_toast = json!({"parts": {"toast": {"skin": {"motion": {"success": {"keyframes": frames(json!(1)), "duration": 200}}}}}});
    solve(&patched(on_toast)).unwrap_or_else(|refusal| panic!("{refusal}"));

    let svg = |bytes: usize| format!("data:image/svg+xml,{}", "a".repeat(bytes));
    let on = |patch: Value| patched(json!({"parts": {"button": {"skin": patch}}}));
    let rows = [
        (json!({"sprites": {"mascot": "https://example.com/m.png"}}), RefusalCode::ImageRefused, "mascot"),
        (json!({"sprites": {"mascot": "/files/m.png"}}), RefusalCode::ImageRefused, "mascot"),
        (json!({"sprites": {"mascot": "data:image/svg+xml,%3Csvg%3E%3Canimate/%3E%3C/svg%3E"}}), RefusalCode::ImageRefused, "animat"),
        (json!({"sprites": {"mascot": svg(17_000)}}), RefusalCode::ImageRefused, "mascot"),
        (json!({"sprites": {"wings": DOT}}), RefusalCode::OutOfBounds, "wings"),
        (json!({"colors": {"accent": "#FFFFFF"}}), RefusalCode::OutOfBounds, "accent"),
        (json!({"colors": {"ink": "red"}}), RefusalCode::OutOfBounds, "colors.ink"),
        (json!({"fill": {"pattern": {"name": "plaid", "color": "#000000", "size": 8}}}), RefusalCode::OutOfBounds, "pattern.name"),
        (json!({"fill": {"gradient": {"kind": "linear", "stops": [{"at": 0, "color": "#FFFFFF"}]}}}), RefusalCode::OutOfBounds, "stops"),
        (json!({"motion": {"exit": {"keyframes": frames(json!(1)), "duration": 200}}}), RefusalCode::OutOfBounds, "exit"),
        (json!({"motion": {"success": {"keyframes": frames(json!(1)), "duration": 200}}}), RefusalCode::OutOfBounds, "success"),
        (json!({"motion": {"enter": {"keyframes": frames(json!(1)), "duration": 9000}}}), RefusalCode::OutOfBounds, "duration"),
        (json!({"motion": {"idle": {"keyframes": frames(json!(1)), "duration": 200}}}), RefusalCode::OutOfBounds, "duration"),
        (json!({"motion": {"enter": {"keyframes": [{"at": 0, "margin": 4}, {"at": 100}], "duration": 200}}}), RefusalCode::OutOfBounds, "margin"),
        (json!({"motion": {"enter": {"keyframes": [{"at": 0, "x": 900}, {"at": 100}], "duration": 200}}}), RefusalCode::OutOfBounds, "keyframes[0].x"),
        (json!({"motion": {"enter": {"keyframes": frames(json!(1)), "duration": 200, "repeat": 9}}}), RefusalCode::OutOfBounds, "repeat"),
        (json!({"layout": {"width": 4}}), RefusalCode::OutOfBounds, "layout"),
        // Ink pale on a pale surface: the pair list refuses it, naming the part.
        (json!({"colors": {"ink": "#E0E0E0"}}), RefusalCode::ContrastUnsolvable, "part button"),
        (json!({"fill": {"gradient": {"kind": "linear", "stops": [{"at": 0, "color": "#000000"}, {"at": 100, "color": "#000000"}]}}}), RefusalCode::ContrastUnsolvable, "its fill"),
    ];
    for (patch, code, needle) in rows {
        let refusal = solve(&on(patch.clone())).expect_err(&format!("{patch} should be refused"));
        assert_eq!(refusal.code, code, "{patch}: {}", refusal.message);
        assert!(refusal.message.contains(needle), "{patch}: {}", refusal.message);
    }
    // Each skin is within its limit, but together they outweigh the theme's.
    let heavy = |part: &str| (part.to_owned(), json!({"skin": {"sprites": {"tile": svg(15_000)}}}));
    let parts: serde_json::Map<String, Value> = ["button", "chip", "badge.unread"].map(heavy).into_iter().collect();
    let together = patched(json!({ "parts": parts }));
    let refusal = solve(&together).unwrap_err();
    assert_eq!(refusal.code, RefusalCode::ImageRefused);
}

/// The table's own defaults and font presets pass the checker, and the
/// vocabulary tells an agent every knob and part the table holds.
#[test]
fn the_table_agrees_with_its_checker_and_its_vocabulary() {
    let table: Value = serde_json::from_str(include_str!("../../../../hub-web/surface-tokens.json")).unwrap();
    let vocabulary = surface::vocabulary();
    let check = |knob: &str, value: &Value, part: Option<&str>| {
        let knobs = BTreeMap::from([(knob.to_owned(), value.clone())]);
        match part {
            Some(part) => surface::check(&BTreeMap::new(), &BTreeMap::from([(part.to_owned(), knobs)])),
            None => surface::check(&knobs, &BTreeMap::new()),
        }
    };
    for (name, knob) in table["knobs"].as_object().unwrap() {
        check(name, &knob["default"], None).unwrap_or_else(|refusal| panic!("{refusal}"));
        assert_eq!(check(name, &knob["default"], Some("button")).is_ok(), knob["parts"] == true, "{name} on a part");
        assert!(vocabulary.contains(name.as_str()), "{name} is missing from the vocabulary");
    }
    for preset in table["fonts"]["presets"].as_object().unwrap().keys() {
        check("type.ui", &json!(preset), None).unwrap_or_else(|refusal| panic!("{refusal}"));
        assert!(vocabulary.contains(preset.as_str()), "{preset} is missing from the vocabulary");
    }
    // The legacy enums are the table's own lists, so a page and the hub accept the same names.
    let named = |key: &str| table[key].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    for easing in named("easings") {
        serde_json::from_value::<Easing>(json!(easing)).unwrap_or_else(|error| panic!("easing {easing}: {error}"));
    }
    for pace in named("paces") {
        serde_json::from_value::<Pace>(json!(pace)).unwrap_or_else(|error| panic!("pace {pace}: {error}"));
    }
    for level in named("overlay") {
        serde_json::from_value::<Shadow>(json!(level)).unwrap_or_else(|error| panic!("shadow {level}: {error}"));
    }
    for part in table["parts"].as_object().unwrap().keys() {
        surface::check(&BTreeMap::new(), &BTreeMap::from([(part.clone(), BTreeMap::new())])).unwrap();
        assert!(vocabulary.contains(part.as_str()), "{part} is missing from the vocabulary");
    }
    // Every skin role, slot and moment the table names is one the checker takes, and a moment
    // with no trigger belongs to the parts that name its selector and no others.
    let skinned = |part: &str, skin: Value| surface::check(&BTreeMap::new(), &BTreeMap::from([(part.to_owned(), BTreeMap::from([("skin".to_owned(), skin)]))]));
    let skin = &table["skin"];
    for role in skin["colors"].as_object().unwrap().keys() {
        assert!(Role::from_name(role).is_some(), "{role} is not a role the solver sets");
        skinned("button", json!({"colors": {role: "#112233"}})).unwrap_or_else(|refusal| panic!("{role}: {refusal}"));
        assert!(vocabulary.contains(role.as_str()), "{role} is missing from the vocabulary");
    }
    for slot in skin["sprites"]["slots"].as_object().unwrap().keys() {
        skinned("button", json!({"sprites": {slot: DOT}})).unwrap_or_else(|refusal| panic!("{slot}: {refusal}"));
        assert!(vocabulary.contains(slot.as_str()), "{slot} is missing from the vocabulary");
    }
    for (moment, definition) in skin["motion"]["moments"].as_object().unwrap() {
        assert!(vocabulary.contains(moment.as_str()), "{moment} is missing from the vocabulary");
        let spec = json!({"keyframes": frames(json!(1)), "duration": if definition["loop"] == true { 3000 } else { 200 }});
        for (part, entry) in table["parts"].as_object().unwrap() {
            let named = entry["moments"].get(moment).is_some();
            let takes = skinned(part, json!({"motion": {moment: spec}})).is_ok();
            assert_eq!(takes, definition.get("trigger").is_some() || named, "{moment} on {part}");
        }
    }
}

/// The demo theme the docs and captures show solves to the fixture the specimen page serves, so the two cannot drift.
#[test]
fn the_demo_skin_theme_solves_to_the_fixture_the_captures_serve() {
    let spec: ThemeSpec = serde_json::from_str(include_str!("../../../../hub-web/fixtures/skin-demo-spec.json")).unwrap();
    let fixture: Value = serde_json::from_str(include_str!("../../../../hub-web/fixtures/solved-skin-demo.json")).unwrap();
    let solved = solve(&spec).unwrap_or_else(|refusal| panic!("{refusal}")).theme;
    assert_eq!(json!(solved), fixture);
}
