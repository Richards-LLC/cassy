//! `Themes` through the `cas` application: setting and reverting a theme
//! reports it to Cloud and counts the paired browsers through the hub.
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};

use crate::theme::capture::{self, Capture, CapturesUnavailable, Shots};
use crate::theme::library::{LibrarySpec, ThemeLibrary};
use crate::theme::ops::*;
use crate::theme::store::{Author, ThemeChoice};
use crate::theme::{PairCheck, PairKind, PerScheme, Refusal, RefusalCode, Scheme, ThemeSpec, default_colourway, solve};

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 6, 17, minute, 0).unwrap()
}

fn agent(role: &str) -> Author {
    Author { name: "agile-hawk-33".into(), role: role.into() }
}

/// What a finished capture run hands back: the four captures capture.rs plans, one per viewport and scheme.
fn shots(unreadable: Vec<PairCheck>) -> Shots {
    let captures = capture::Viewport::ALL
        .into_iter()
        .flat_map(|viewport| Scheme::ALL.map(|scheme| Capture { viewport, scheme, path: PathBuf::from(format!("{viewport:?}-{scheme:?}.png")), graphics: Default::default() }))
        .collect();
    Shots { captures, unreadable }
}

fn forest() -> Value {
    json!({
        "name": "Harbour",
        "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"},
        "surface": {"type.scale": 1.2, "border.style": "dashed", "type.mono": "Fira Code, monospace"},
        "parts": {"badge.unread": {"radius.tag": 4}},
    })
}

fn requested(preview_id: &str) -> SetRequest {
    SetRequest { preview_id: Some(preview_id.into()), intent: Some("requested".into()), ..SetRequest::default() }
}

fn code(result: Result<Value, Refusal>) -> RefusalCode {
    result.unwrap_err().code
}

/// A hub's `auth.json` holding one browser it still accepts, one it
/// revoked and one idle for over 30 days.
fn pair_browsers(hub_root: &Path) {
    let browser = |id: &str, last_used: &str, revoked_at: Option<&str>| {
        json!({
            "device_id": id, "credential_id": id, "device_label": "Chrome", "operator_label": "Daniel",
            "controller_origin": "https://hub.example", "scopes": ["machine-read"],
            "issued_at": "2026-10-01T12:00:00Z", "last_used_at": last_used, "expires_at": "2027-01-01T12:00:00Z",
            "revoked_at": revoked_at, "credential_hash": id, "public_key_thumbprint": id,
            "public_key": {"kty": "EC", "crv": "P-256", "x": id, "y": id},
        })
    };
    let devices = [
        browser("live", "2026-12-05T12:00:00Z", None),
        browser("revoked", "2026-12-05T12:00:00Z", Some("2026-12-06T12:00:00Z")),
        browser("idle", "2026-10-02T12:00:00Z", None),
    ];
    std::fs::write(hub_root.join("auth.json"), json!({"devices": devices}).to_string()).unwrap();
}

/// Without a browser the preview still returns its report and says why it
/// could not look; a supervisor may set from it once, inside 30 minutes.
#[test]
fn set_only_from_a_preview_inside_thirty_minutes() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let themes = Themes::new(temp.path());
    pair_browsers(temp.path());
    let no_browser = |_: &Path, _: &ThemeChoice| Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() });
    let waves = || {
        let mut spec = forest();
        spec["css"] = json!(ROSE_WAVES);
        spec
    };
    let looked = |unreadable: Vec<PairCheck>| move |_: &Path, _: &ThemeChoice| Ok::<_, CapturesUnavailable>(shots(unreadable));

    assert_eq!(code(themes.set(agent("supervisor"), SetRequest { spec: true, ..requested("") }, at(0))), RefusalCode::PreviewRequired);
    assert_eq!(code(themes.set(agent("supervisor"), requested("0123456789abcdef"), at(0))), RefusalCode::PreviewRequired);

    let preview = themes.preview_with(forest(), at(0), no_browser).unwrap();
    assert_eq!(preview.summary()["theme"]["surface"], forest()["surface"]);
    assert!(preview.captures.is_err());
    assert_eq!(preview.report.pairs.iter().filter(|pair| !pair.pass).count(), 0);

    assert_eq!(code(themes.set(agent("worker"), requested(&preview.preview_id), at(1))), RefusalCode::RoleRefused);
    assert_eq!(code(themes.set(agent("supervisor"), requested(&preview.preview_id), at(31))), RefusalCode::PreviewExpired);

    let set = themes.set(agent("supervisor"), requested(&preview.preview_id), at(30)).unwrap();
    assert_eq!(set["id"], preview.preview_id);
    assert_eq!(set["author"]["name"], "agile-hawk-33");
    assert_eq!(set["intent"], "requested");
    assert_eq!(set["seen_captures"], false);
    assert_eq!(set["applied"]["hubs_written"], 1);
    assert_eq!(set["applied"]["browsers_paired"], 1);

    let read = themes.read(at(30)).unwrap();
    assert_eq!(read["current"]["id"], preview.preview_id);
    assert_eq!(read["owner"], "operator");
    assert_eq!(read["history"][0]["name"], "Harbour");
    assert_eq!(read["current"]["choice"]["custom"]["surface"], forest()["surface"]);
    assert_eq!(read["current"]["choice"]["custom"]["parts"], forest()["parts"]);

    let unseen = themes.preview_with(waves(), at(32), no_browser).unwrap();
    assert_eq!(code(themes.set(agent("supervisor"), requested(&unseen.preview_id), at(33))), RefusalCode::PreviewRequired);
    let line = PairCheck { kind: PairKind::Contrast, fg: "p Gate run failed".into(), bg: "the page (phone, dark)".into(), scheme: Scheme::Dark, ratio: 1.67, floor: 4.5, pass: false };
    let unreadable = themes.preview_with(waves(), at(34), looked(vec![line.clone()])).unwrap_err();
    assert_eq!((unreadable.code, unreadable.pairs), (RefusalCode::RenderUnreadable, vec![line]));
    assert_eq!(code(themes.set(agent("supervisor"), requested(&unseen.preview_id), at(35))), RefusalCode::PreviewRequired);
    let seen = themes.preview_with(waves(), at(36), looked(Vec::new())).unwrap();
    assert_eq!(seen.preview_id, unseen.preview_id);
    assert_eq!(seen.captures.as_ref().map(Vec::len), Ok(4));
    assert_eq!(code(themes.set(agent("worker"), requested(&seen.preview_id), at(37))), RefusalCode::RoleRefused);
    let set = themes.set(agent("supervisor"), requested(&seen.preview_id), at(37)).unwrap();
    assert_eq!(set["seen_captures"], true);
    assert_eq!(themes.read(at(37)).unwrap()["current"]["choice"]["custom"]["css"], ROSE_WAVES);
}

/// Both scenes the vocabulary offers are specs that preview as written, and
/// like css each is set only from a preview that was photographed.
#[test]
fn the_example_scenes_preview_as_written_and_are_never_set_unseen() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let no_browser = |_: &Path, _: &ThemeChoice| Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() });
    let looked = |_: &Path, _: &ThemeChoice| Ok::<_, CapturesUnavailable>(shots(Vec::new()));

    for (key, scene) in [("example_with_scene", BLUSTERY_DAY_SCENE), ("example_with_weather", RAIN_WALK_SCENE)] {
        let temp = tempfile::tempdir().unwrap();
        let themes = Themes::new(temp.path());
        let example = vocabulary()[key].clone();

        let unseen = themes.preview_with(example.clone(), at(0), no_browser).unwrap();
        assert_eq!(unseen.summary()["theme"]["scene"], format!("{} bytes, as sent", scene.len()), "{key}");
        assert_eq!(code(themes.set(agent("supervisor"), requested(&unseen.preview_id), at(1))), RefusalCode::PreviewRequired, "{key}");

        let seen = themes.preview_with(example, at(2), looked).unwrap();
        assert_eq!(seen.preview_id, unseen.preview_id, "{key}");
        let set = themes.set(agent("supervisor"), requested(&seen.preview_id), at(3)).unwrap();
        assert_eq!(set["seen_captures"], true, "{key}");
        assert_eq!(themes.read(at(3)).unwrap()["current"]["choice"]["custom"]["scene"], scene, "{key}");
    }
}

#[test]
fn library_apply_requires_a_matching_preview_on_this_machine() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    let source = Themes::new(source_dir.path());
    let target = Themes::new(target_dir.path());
    let without_browser = |_: &Path, _: &ThemeChoice| Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() });
    let preview = source.preview_with(forest(), at(0), without_browser).unwrap();
    let spec = source.library_spec(Some(&preview.preview_id)).unwrap().spec;
    assert_eq!(spec, serde_json::from_value::<ThemeSpec>(forest()).unwrap());

    let apply = |spec: ThemeSpec, id: &str| {
        target.set_from_library(
            agent("supervisor"),
            LibrarySpec {
                spec,
                background_image: None,
                scene_assets: Default::default(),
                scene_source: None,
            },
            None,
            id.into(),
            Some("requested".into()),
            at(1),
        )
    };
    assert_eq!(code(apply(spec.clone(), &preview.preview_id)), RefusalCode::PreviewRequired);

    let local = target.preview_with(json!(spec), at(0), without_browser).unwrap();
    let mut changed = spec.clone();
    changed.css = Some(ROSE_WAVES.into());
    assert_eq!(code(apply(changed.clone(), &local.preview_id)), RefusalCode::PreviewRequired);
    let unseen = target.preview_with(json!(changed), at(0), without_browser).unwrap();
    assert_eq!(code(apply(changed, &unseen.preview_id)), RefusalCode::PreviewRequired);
    assert_eq!(target.read(at(1)).unwrap()["revision"], 0);
    assert_eq!(apply(spec.clone(), &local.preview_id).unwrap()["id"], local.preview_id);
    assert_eq!(target.library_spec(None).unwrap().spec, spec);

    std::fs::remove_file(local.report_path).unwrap();
    let restored = solve(&target.library_spec(None).unwrap().spec).unwrap();
    assert_eq!(restored.theme, local.theme);
}

/// A worker cannot revert either; the operator at a terminal can, and a
/// revert returns to the theme before.
#[test]
fn revert_goes_back_one_step_for_everyone_but_workers() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let themes = Themes::new(temp.path());
    let by = |key: &str| SetRequest { colourway: Some(key.into()), intent: Some("requested".into()), ..SetRequest::default() };
    themes.set(agent("standard"), by("petrol"), at(0)).unwrap();
    themes.set(agent("standard"), by("moss"), at(1)).unwrap();

    assert_eq!(code(themes.revert(agent("worker"), None, at(2))), RefusalCode::RoleRefused);
    let back = themes.revert(Author::operator(), None, at(2)).unwrap();
    assert_eq!(back["name"], "petrol");
    let home = themes.revert(Author::operator(), Some("default"), at(3)).unwrap();
    assert_eq!(home["name"], default_colourway());
    assert_eq!(code(themes.revert(agent("supervisor"), Some("sideways"), at(4))), RefusalCode::OutOfBounds);
}

/// A pair is kept, applied, read back and reverted whole, and one bad half keeps nothing.
#[test]
fn a_light_and_dark_pair_is_kept_whole_or_refused() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let hub = temp.path().join("hub");
    let themes = Themes::new(&hub);
    let looked = |_: &Path, _: &ThemeChoice| Ok::<_, CapturesUnavailable>(shots(Vec::new()));
    let still = |name: &str, bytes: &[u8]| {
        let path = temp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let pixel = |colour: [u8; 3]| {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.write_header().unwrap().write_image_data(&colour).unwrap();
        bytes
    };
    let (noon_bytes, dusk_bytes) = (pixel([200, 230, 250]), pixel([8, 24, 48]));
    let (noon, dusk) = (still("noon.png", &noon_bytes), still("dusk.png", &dusk_bytes));
    let preview = |images: Value| {
        let mut spec = forest();
        spec["css"] = json!(":root .conversation-shell { background: var(--theme-background-image) center / cover no-repeat; }");
        spec["background_image"] = images;
        themes.preview_with(spec, at(0), looked)
    };

    for (images, code) in [
        (json!({"light": noon, "dark": still("moving.gif", b"GIF89a")}), RefusalCode::ImageRefused),
        (json!({"light": noon, "dark": still("header-only.jpg", b"\xff\xd8\xff\xe0")}), RefusalCode::ImageRefused),
        (json!({"light": noon}), RefusalCode::OutOfBounds),
    ] {
        assert_eq!(preview(images).unwrap_err().code, code);
    }
    assert!(!hub.join("theme/images").exists() && !hub.join("theme/previews").exists(), "a refused pair leaves nothing behind");

    let kept = preview(json!({"light": noon, "dark": dusk})).unwrap();
    let report = std::fs::read_to_string(&kept.report_path).unwrap();
    assert!(!report.contains(temp.path().to_str().unwrap()), "{report}");
    let Some(PerScheme::Each(pair)) = &kept.theme.background else { panic!("the theme carries a pair") };
    let kept_dusk = hub.join("theme/images").join(&pair.dark.id);
    std::fs::write(&kept_dusk, &noon_bytes).unwrap();
    assert_eq!(code(themes.set(agent("supervisor"), requested(&kept.preview_id), at(1))), RefusalCode::ImageRefused);
    assert_eq!(themes.read(at(1)).unwrap()["revision"], 0, "a swapped half applies nothing");
    std::fs::write(&kept_dusk, &dusk_bytes).unwrap();
    themes.set(agent("supervisor"), requested(&kept.preview_id), at(1)).unwrap();
    // With its preview gone, only the applied theme keeps the images through the next preview's pruning.
    std::fs::remove_dir_all(hub.join("theme/previews")).unwrap();
    themes.preview_with(forest(), at(2), looked).unwrap();
    let read = Themes::new(&hub).read(at(2)).unwrap();
    let applied = &read["current"]["choice"]["custom"]["background"];
    for (scheme, bytes) in [("light", &noon_bytes), ("dark", &dusk_bytes)] {
        let id = applied[scheme]["id"].as_str().unwrap();
        assert_eq!(std::fs::read(hub.join("theme/images").join(id)).unwrap(), *bytes);
    }

    // The team library holds one image, so a pair is refused before anything is sent.
    let library = ThemeLibrary::new("http://127.0.0.1:1", "token".into(), "team-a").unwrap();
    assert_eq!(library.save(themes.library_spec(None).unwrap(), None, None, "here").unwrap_err().code, RefusalCode::ImageRefused);

    themes.revert(agent("supervisor"), None, at(3)).unwrap();
    let reverted = themes.read(at(3)).unwrap();
    assert!(reverted["current"]["choice"]["custom"].is_null());

    std::fs::remove_file(&kept_dusk).unwrap();
    let from_history = SetRequest { history_id: Some(kept.preview_id.clone()), intent: Some("requested".into()), ..SetRequest::default() };
    assert_eq!(code(themes.set(agent("supervisor"), from_history, at(4))), RefusalCode::ImageRefused);
    assert_eq!(code(themes.revert(agent("supervisor"), None, at(4))), RefusalCode::ImageRefused);
    assert_eq!(themes.read(at(4)).unwrap(), reverted, "a lost half leaves the current theme alone");
}
