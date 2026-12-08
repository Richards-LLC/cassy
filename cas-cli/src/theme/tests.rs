use chrono::{Duration, TimeZone, Utc};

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
