//! Offline behavior contracts for the cas-image-generate shell helper.

use assert_cmd::Command;
use base64::Engine;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

#[cfg(unix)]

fn repo_root() -> PathBuf {
    cas::test_paths::workspace_root()
}

#[cfg(unix)]
#[test]
fn helper_streams_large_reference_and_honors_returned_mime() {
    let project = TempDir::new().expect("temporary image-generation project");
    let reference = project.path().join("reference image.png");
    let reference_bytes: Vec<u8> = (0..256 * 1024).map(|index| (index % 251) as u8).collect();
    fs::write(&reference, &reference_bytes).expect("write large reference fixture");
    assert!(
        fs::metadata(&reference)
            .expect("stat reference fixture")
            .len()
            > 200_000,
        "reference fixture must exercise the large-file path"
    );

    let bin = project.path().join("bin");
    fs::create_dir(&bin).expect("create fake provider bin");
    let payload_capture = project.path().join("payload.json");
    let fake_curl = bin.join("curl");
    cas::test_paths::warm_stub(
        &fake_curl,
        r##"#!/usr/bin/env bash
set -euo pipefail
payload=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --data-binary)
            payload="${2#@}"
            shift 2
            ;;
        *)
            shift
            ;;
    esac
done
[[ -n "$payload" ]] || { echo "fake curl did not receive --data-binary" >&2; exit 1; }
cp "$payload" "$CURL_PAYLOAD_CAPTURE"
printf '%s' '{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/jpeg","data":"anBlZy1maXh0dXJl"}}]}}]}'
"##,
    );

    let script = repo_root()
        .join("cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh");
    let requested_output = project.path().join("generated.png");
    let actual_output = project.path().join("generated.jpg");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    Command::new("/bin/bash")
        .arg(&script)
        .args([
            "--prompt",
            "preserve the supplied reference",
            "--output",
            requested_output.to_str().expect("requested output path"),
            "--reference",
            reference.to_str().expect("reference path"),
        ])
        .env("GEMINI_API_KEY", "offline-test-key")
        .env("CURL_PAYLOAD_CAPTURE", &payload_capture)
        .env("PATH", path)
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "wrote={}",
            actual_output.display()
        )))
        ;

    assert!(
        !requested_output.exists(),
        "mismatched requested extension must not lie"
    );
    assert_eq!(
        fs::read(&actual_output).expect("read generated JPEG fixture"),
        b"jpeg-fixture"
    );

    let payload: Value =
        serde_json::from_slice(&fs::read(&payload_capture).expect("read captured request payload"))
            .expect("captured request is JSON");
    let parts = payload["contents"][0]["parts"]
        .as_array()
        .expect("request has a parts array");
    assert_eq!(parts.len(), 2, "prompt and one reference must be sent");
    assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
    assert_eq!(
        parts[1]["inlineData"]["data"],
        base64::engine::general_purpose::STANDARD.encode(reference_bytes)
    );
}

/// Audit L4 F8: the asset playbook asks for 16:9, 2K, A4 and OG sizes, so the
/// helper must be able to request them instead of hoping the prompt is obeyed.
#[cfg(unix)]
#[test]
fn helper_sends_aspect_and_size_as_image_config_only_when_asked() {
    let project = TempDir::new().expect("temporary image-generation project");
    let bin = project.path().join("bin");
    fs::create_dir(&bin).expect("create fake provider bin");
    cas::test_paths::warm_stub(
        &bin.join("curl"),
        r##"#!/usr/bin/env bash
set -euo pipefail
payload=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --data-binary) payload="${2#@}"; shift 2 ;;
        *) shift ;;
    esac
done
cp "$payload" "$CURL_PAYLOAD_CAPTURE"
printf '%s' '{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"cG5n"}}]}}]}'
"##,
    );
    let script = repo_root()
        .join("cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let run = |extra: &[&str], capture: &std::path::Path| {
        let output = project.path().join("hero.png");
        Command::new("/bin/bash")
            .arg(&script)
            .args(["--prompt", "hero", "--output", output.to_str().unwrap()])
            .args(extra)
            .env("GEMINI_API_KEY", "offline-test-key")
            .env("CURL_PAYLOAD_CAPTURE", capture)
            .env("PATH", &path)
            .assert()
            .success();
        serde_json::from_slice::<Value>(&fs::read(capture).expect("captured payload"))
            .expect("payload is JSON")
    };

    let sized = run(
        &["--aspect", "16:9", "--size", "2K"],
        &project.path().join("sized.json"),
    );
    assert_eq!(sized["generationConfig"]["responseModalities"][0], "IMAGE");
    assert_eq!(
        sized["generationConfig"]["imageConfig"]["aspectRatio"],
        "16:9"
    );
    assert_eq!(sized["generationConfig"]["imageConfig"]["imageSize"], "2K");

    let plain = run(&[], &project.path().join("plain.json"));
    assert!(
        plain.get("generationConfig").is_none(),
        "without --aspect/--size the request keeps the model defaults: {plain}"
    );

    Command::new("/bin/bash")
        .arg(&script)
        .args([
            "--prompt",
            "hero",
            "--output",
            "x.png",
            "--size",
            "8K",
            "--dry-run",
        ])
        .env("GEMINI_API_KEY", "offline-test-key")
        .assert()
        .code(2)
        ;
}

#[cfg(unix)]
#[test]
fn helper_dry_run_counts_empty_and_populated_references_with_native_bash_cas_edfc() {
    let script = repo_root()
        .join("cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh");
    for (references, count) in [(vec![], 0), (vec!["one image.png", "two images.jpg"], 2)] {
        let mut command = Command::new("/bin/bash");
        command
            .arg(&script)
            .args(["--prompt", "hero", "--output", "unused.png", "--dry-run"]);
        for reference in references {
            command.args(["--reference", reference]);
        }
        command
            .env("GEMINI_API_KEY", "offline-test-key")
            .assert()
            .success()
            .stdout(predicates::str::contains(format!("references={count}\n")));
    }
}

/// A 24-byte PNG prefix (signature plus IHDR size), enough for the helper to
/// recognise the type and read real dimensions.
#[cfg(unix)]
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(width.to_be_bytes());
    png.extend(height.to_be_bytes());
    png
}

#[cfg(unix)]
const GATEWAY_KEY: &str = "offline-gateway-key";

/// A home whose own config names the hub, and a curl that records its
/// arguments, headers and payload, then answers with a fixture.
#[cfg(unix)]
struct GatewayWorld {
    home: TempDir,
}

#[cfg(unix)]
impl GatewayWorld {
    fn new(endpoint: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let home = TempDir::new().expect("temporary home");
        let root = home.path();
        fs::create_dir(root.join(".cas")).unwrap();
        fs::write(
            root.join(".cas/config.toml"),
            format!(
                "[factory.gateway] # hub\nendpoint = \"{endpoint}\" # local\nkey_file = \"~/client.key\"\n[other]\nendpoint = \"http://127.0.0.1:1\"\n"
            ),
        )
        .unwrap();
        fs::write(root.join("client.key"), format!("{GATEWAY_KEY}\n")).unwrap();
        fs::set_permissions(root.join("client.key"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        cas::test_paths::warm_stub(
            &root.join("bin/curl"),
            r##"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >> "$HOME/argv"
echo call >> "$HOME/calls"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --data-binary) cp "${2#@}" "$HOME/payload.json"; shift 2 ;;
        -H) cp "${2#@}" "$HOME/headers"; shift 2 ;;
        -o) cp "$HOME/response.json" "$2"; shift 2 ;;
        *) shift ;;
    esac
done
cat "$HOME/status"
"##,
        );
        Self { home }
    }

    fn respond(&self, status: &str, body: &Value) {
        fs::write(self.home.path().join("status"), status).unwrap();
        fs::write(self.home.path().join("response.json"), body.to_string()).unwrap();
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        let root = self.home.path();
        for capture in ["argv", "calls"] {
            let _ = fs::remove_file(root.join(capture));
        }
        Command::new("/bin/bash")
            .arg(repo_root().join(
                "cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh",
            ))
            .args(["--provider", "gateway", "--prompt", "a hero", "--output", "out/hero.png"])
            .args(args)
            .current_dir(root)
            .env_remove("GEMINI_API_KEY")
            .env("HOME", root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.join("bin").display()))
            .output()
            .expect("run image helper")
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.home.path().join(name)).unwrap_or_default()
    }
}

#[cfg(unix)]
#[test]
fn gateway_sends_one_gpt_image_2_request_and_reports_real_dimensions() {
    let world = GatewayWorld::new("http://127.0.0.1:8317/");
    // The live gateway answered a square request with a landscape image.
    let image = png_header(1536, 1024);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image);
    world.respond("200", &serde_json::json!({"data": [{"b64_json": encoded}]}));

    let generated = world.run(&["--aspect", "1:1"]);
    let stdout = String::from_utf8_lossy(&generated.stdout);
    let stderr = String::from_utf8_lossy(&generated.stderr);
    assert!(generated.status.success(), "{stderr}");
    let report: std::collections::HashMap<_, _> =
        stdout.lines().filter_map(|line| line.split_once('=')).collect();
    assert_eq!(report["wrote"], "out/hero.png");
    assert_eq!(report["requested"], "1024x1024");
    assert_eq!(report["dimensions"], "1536x1024");
    assert!(!stderr.is_empty(), "a size mismatch must warn");
    assert_eq!(fs::read(world.home.path().join("out/hero.png")).unwrap(), image);
    assert_eq!(
        serde_json::from_str::<Value>(&world.read("payload.json")).unwrap(),
        serde_json::json!({
            "model": "gpt-image-2", "prompt": "a hero", "n": 1, "quality": "low", "size": "1024x1024"
        })
    );
    assert_eq!(world.read("calls"), "call\n");
    assert!(world.read("headers").contains(&format!("Authorization: Bearer {GATEWAY_KEY}\n")));
    let argv = world.read("argv");
    assert!(argv.ends_with("\nhttp://127.0.0.1:8317/v1/images/generations\n"), "{argv}");
    assert!(!argv.contains(GATEWAY_KEY), "{argv}");

    fs::write(world.home.path().join("brand.webp"), b"webp").unwrap();
    let edited = world.run(&[
        "--tier", "final", "--aspect", "16:9", "--size", "2K", "--reference", "brand.webp",
    ]);
    assert!(edited.status.success(), "{}", String::from_utf8_lossy(&edited.stderr));
    assert_eq!(
        serde_json::from_str::<Value>(&world.read("payload.json")).unwrap(),
        serde_json::json!({
            "model": "gpt-image-2", "prompt": "a hero", "n": 1, "quality": "high", "size": "2560x1440",
            "images": [{"image_url": "data:image/webp;base64,d2VicA=="}]
        })
    );
    assert_eq!(world.read("calls"), "call\n");
    assert!(world.read("argv").ends_with("/v1/images/edits\n"));
}

#[cfg(unix)]
#[test]
fn gateway_refusals_write_no_image_and_never_show_the_key() {
    use std::os::unix::fs::PermissionsExt;
    let refused = |world: &GatewayWorld, args: &[&str], code: i32, calls: &str, reason: &str| {
        let output = world.run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{reason}: {stderr}");
        assert!(output.stdout.is_empty(), "{reason}: reported success");
        assert!(!stderr.contains(GATEWAY_KEY), "{reason}: showed the key");
        assert!(!world.home.path().join("out").exists(), "{reason}: wrote an image");
        assert_eq!(world.read("calls"), calls, "{reason}");
    };

    for endpoint in [
        "https://api.openai.com",
        "http://127.0.0.1@example.com",
        "http://127.0.0.1.example.com",
        "http://100.128.0.1",
        "http://example.com/.ts.net",
    ] {
        refused(&GatewayWorld::new(endpoint), &[], 2, "", endpoint);
    }

    let world = GatewayWorld::new("https://hub.example.ts.net");
    refused(&world, &["--size", "2K"], 2, "", "size without aspect");
    world.respond(
        "401",
        &serde_json::json!({"error": {"message": format!("bad key {GATEWAY_KEY}")}}),
    );
    refused(&world, &[], 1, "call\n", "HTTP 401 that echoes the key");
    world.respond("200", &serde_json::json!({"data": []}));
    refused(&world, &[], 1, "call\n", "no image data");
    world.respond("200", &serde_json::json!({"data": [{"b64_json": "bm90IGEgcG5n"}]}));
    refused(&world, &[], 1, "call\n", "not a PNG");

    let key = world.home.path().join("client.key");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    refused(&world, &[], 2, "", "key file readable by others");

    // A project config cannot stand in for, or redirect, the machine's own.
    let cas = world.home.path().join(".cas");
    let project = world.home.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::rename(&cas, project.join(".cas")).unwrap();
    refused(&world, &[], 2, "", "only a project config");
}
