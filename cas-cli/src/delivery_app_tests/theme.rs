//! Themes through the `cas` application: tests whose code path reaches the
//! application's hub services (the hub root and machine identity a theme
//! change is reported with, paired browsers, the hub's scene wrapper) or
//! drives the real MCP `theme` tool. The pure solver, checker and store
//! tests stay in `cas_delivery`.

mod capture;
mod library;
mod ops;

use chrono::{Duration, TimeZone, Utc};
use serde_json::{Value, json};

use crate::theme::store::{Author, Intent, Owner, RevertTo, ThemeChoice, ThemeStore};
use crate::theme::{
    Motion, Radius, RefusalCode, RoleOverrides, Seeds, Shadow, ThemeSpec, default_colourway, solve,
};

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
        scene_file: None,
        scene_assets: Default::default(),
    }
}

/// Mood sets need the operator's opt-in, wait while the operator holds the
/// theme, and come at most once every five minutes.
#[test]
fn mood_is_refused_when_off_held_or_limited() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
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
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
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
