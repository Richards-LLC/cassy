//! The theme capture listener through the `cas` application: it serves a
//! scene in the hub's own wrapper, under the hub's own policies.
use std::io::{Read, Write};
use std::net::TcpStream;

use crate::theme::capture::*;
use crate::theme::{PerScheme, SchemePair};

fn stub_assets(name: &str) -> Option<(&'static [u8], &'static str)> {
    (name == SPECIMEN).then_some((b"<!doctype html>".as_slice(), "text/html; charset=utf-8"))
}

#[test]
fn listener_serves_only_the_assets_under_commander() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = SpecimenServer::start(Served { assets: stub_assets, theme: Some(b"{}".to_vec()), background: Some(PerScheme::Each(SchemePair { light: (b"noon".to_vec(), "image/webp".into()), dark: (b"dusk".to_vec(), "image/png".into()) })), scene: Some(b"<p>scene</p>".to_vec()) }).unwrap();
    let get = |target: &str| {
        let mut stream = TcpStream::connect(server.addr).unwrap();
        write!(stream, "GET {target} HTTP/1.1\r\nhost: x\r\nsec-fetch-dest: iframe\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    };
    let found = get("/commander/theme-specimen.html?scheme=dark");
    assert!(found.starts_with("HTTP/1.1 200") && found.ends_with("<!doctype html>"), "{found}");
    assert!(get("/commander/preview-theme.json").ends_with("{}"));
    for (scheme, media_type, still) in [("light", "image/webp", "noon"), ("dark", "image/png", "dusk")] {
        let image = get(&format!("/commander/preview-background-{scheme}"));
        assert!(image.contains(media_type) && image.ends_with(still), "{image}");
    }
    assert!(get("/commander/preview-background").starts_with("HTTP/1.1 404"));
    // Only the scene carries a policy, and it is the sandbox with scripts and no way back to the page.
    assert!(!found.contains("content-security-policy"), "{found}");
    let wrapper = get("/commander/preview-scene/wrapper");
    assert!(wrapper.contains("script-src 'sha256-") && wrapper.contains("frame-src 'self'"));
    assert!(wrapper.ends_with(&crate::hub::scene_wrapper()));
    let scene = get("/commander/preview-scene/scene");
    let policy = scene.lines().find(|line| line.starts_with("content-security-policy: ")).unwrap_or_default();
    assert!(scene.ends_with("<p>scene</p>") && policy.contains("sandbox allow-scripts;") && !policy.contains("allow-same-origin") && policy.ends_with(&format!("frame-ancestors http://{} 'self'", server.addr)), "{scene}");
    assert!(get("/commander/../etc/passwd").starts_with("HTTP/1.1 404"));
    assert!(get("/theme-specimen.html").starts_with("HTTP/1.1 404"));
}
