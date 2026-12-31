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
    assert!(scene.ends_with("<p>scene</p>"), "{scene}");
    let expected = crate::hub::scene_csp(&format!("http://{} 'self'", server.addr));
    assert_eq!(policy, format!("content-security-policy: {expected}"));
    assert!(get("/commander/../etc/passwd").starts_with("HTTP/1.1 404"));
    assert!(get("/theme-specimen.html").starts_with("HTTP/1.1 404"));
}

/// Platform proof. Set TMPDIR to the proof folder to retain the two sets of PNGs.
#[test]
#[ignore = "requires sandboxed Chromium with ANGLE SwiftShader and the built Commander specimen"]
fn scene_shader_and_fallback_reach_all_four_previews() {
    // The shader depends on the authored head and standards mode. Its canvas
    // is detached until load, when it replaces the opposite kind of canvas.
    const SCENE: &str = r##"<!-- license --><!doctype html><html lang="en"><head data-backend="webgl2">
<script>const bundled = window.sceneAssets?.["tex.png"]?.bytes.length === 69;</script>
<style>body{margin:0}canvas{display:block;width:100vw;height:100vh}</style></head><body>
<canvas></canvas><script>
const fallback = BIND_2D || bundled !== BUNDLED;
const loading = document.querySelector("canvas");
loading.getContext(fallback ? "webgl2" : "2d");
const canvas = document.createElement("canvas");
// Binding 2D first makes the real WebGL2 request fail on the same canvas.
if (fallback || document.head.dataset.backend !== "webgl2" || document.compatMode !== "CSS1Compat") canvas.getContext("2d");
const gl = canvas.getContext("webgl2");
addEventListener("load", () => {
  loading.replaceWith(canvas);
  if (gl) {
    const program = gl.createProgram();
    for (const [type, source] of [
      [gl.VERTEX_SHADER, "void main(){gl_Position=vec4(gl_VertexID==1?3.:-1.,gl_VertexID==2?3.:-1.,0.,1.);}"],
      [gl.FRAGMENT_SHADER, "precision highp float; out vec4 color; void main(){color=vec4(0.,1.,0.,1.);}"]
    ]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, "#version 300 es\n" + source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    gl.useProgram(program);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  } else {
    const ctx = canvas.getContext("2d");
    ctx.fillStyle = "magenta";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
  }
}, {once:true});
addEventListener("message", event => {
  const port = event.ports[0];
  port.onmessage = ({data}) => {
    if (data.scene === "ping") port.postMessage({scene:"pong",frames:0,work:0});
  };
}, {once:true});
</script></body></html>"##;
    let dir = tempfile::tempdir().unwrap().keep();
    let texture = dir.join("tex.png");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQWXkGAAJeAYoQeoHSAAAAAElFTkSuQmCC";
    std::fs::write(&texture, base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).unwrap()).unwrap();
    std::fs::create_dir(dir.join(".cas")).unwrap();
    let themes = crate::theme::ops::Themes::new(&dir).in_project(&dir.join(".cas"));
    for (bundled, bind, backend, pixel) in [
        (false, "false", "webgl2", [0, 255, 0]),
        (true, "false", "webgl2", [0, 255, 0]),
        (true, "true", "2d", [255, 0, 255]),
    ] {
        let mut spec = serde_json::json!({
            "name": "Shader", "seeds": {"canvas":"#F4F5F7", "accent":"#3B5BDB"},
            "css": ".scene-frame { inset: auto 0 0; height: 12px; z-index: 50; } dialog[open]::backdrop { background: transparent !important; }",
            "scene": SCENE.replace("BIND_2D", bind).replace("BUNDLED", &bundled.to_string()),
        });
        if bundled {
            spec["scene_assets"] = serde_json::json!({"tex.png": texture});
        }
        let preview = themes.preview(spec, chrono::Utc::now()).unwrap();
        let summary = preview.summary();
        let captures = preview.captures.unwrap();
        assert_eq!(captures.len(), 4);
        for (index, shot) in captures.iter().enumerate() {
            let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&shot.path).unwrap())).read_info().unwrap();
            let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
            let frame = reader.next_frame(&mut pixels).unwrap();
            let offset = (frame.height as usize - 6) * frame.line_size + frame.width as usize / 2 * frame.color_type.samples();
            let rgb = &pixels[offset..offset + 3];
            eprintln!("{} rgb={rgb:?}", summary["captures"][index]);
            assert_eq!(rgb, pixel, "{shot:?}");
            assert_eq!(summary["captures"][index]["gpu_backend"], backend);
            assert!(!shot.graphics.gpu_disabled_by_sandbox);
        }
    }

    // Soft raised shadows are what left the desktop tabs unpainted.
    let mut spec = serde_json::json!({
        "name": "Tabs", "seeds": {"canvas":"#F4F5F7", "accent":"#3B5BDB"}, "surface": {"shadow.raised":"soft"},
        "scene": "<!doctype html><style>body {background: #2d6e8a}</style><body></body>",
    });
    themes.preview(spec.clone(), chrono::Utc::now()).unwrap();
    spec["css"] = "@media (min-width: 1000px) { .conversation-tabs, #conversation-tab, #team-tab { background:#888888 !important; color:#888888 !important; } }".into();
    let refusal = themes.preview(spec, chrono::Utc::now()).unwrap_err();
    let mut lines: Vec<_> = refusal.pairs.iter().map(|pair| (pair.fg.as_str(), pair.bg.as_str(), pair.floor)).collect();
    lines.sort_by_key(|line| (line.1, line.0));
    let expected = ["conversation-show-work view", "page"].map(|shown| ["dark", "light"].map(|scheme| format!("the {shown} (desktop, {scheme})"))).concat();
    assert_eq!(lines, expected.iter().flat_map(|page| [("button Conversation", page.as_str(), 4.5), ("button Team", page.as_str(), 4.5)]).collect::<Vec<_>>());
}
