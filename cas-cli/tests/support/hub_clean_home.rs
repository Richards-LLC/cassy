use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;

use super::hub_fixture;

#[cfg(unix)]
pub(super) fn install_tailscale_mock(_home: &Path, path: &Path, script: &str) {
    cas::test_paths::warm_stub(path, script);
}

fn fixture_tailscale(home: &Path, path: &OsStr) -> PathBuf {
    std::env::split_paths(path)
        .map(|dir| dir.join("tailscale"))
        .find(|cli| cli.starts_with(home) && cli.is_file())
        .unwrap_or_else(|| home.join("missing-tailscale"))
}

pub(super) fn cas_command(home: &Path, path: &OsStr) -> Command {
    let mut command = Command::new(cas::test_paths::cas_binary());
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", path)
        .env("CAS_TEST_HUB_PATH", path)
        .env("TAILSCALE", fixture_tailscale(home, path))
        .env("CAS_SKIP_FACTORY_TOOLING", "1");
    command
}

pub(super) fn cas_process_command(home: &Path, path: &OsStr) -> std::process::Command {
    let mut command = std::process::Command::new(cas::test_paths::cas_binary());
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", path)
        .env("CAS_TEST_HUB_PATH", path)
        .env("TAILSCALE", fixture_tailscale(home, path))
        .env("CAS_SKIP_FACTORY_TOOLING", "1");
    command
}

pub(super) fn system_path() -> OsString {
    std::env::var_os("PATH").unwrap_or_default()
}

pub(super) fn private_home() -> hub_fixture::PrivateHubTempDir {
    hub_fixture::private_hub_tempdir()
}

/// Bind the client before connecting so Linux cannot reuse its port as a
/// probe's source port and connect to itself. Keep the established pair open
/// because a bound-only socket times out on macOS instead of refusing.
/// macOS can still explicitly rebind the port with SO_REUSEADDR.
#[cfg(unix)]
pub(super) fn reserve_refused_loopback_port() -> (u16, (TcpStream, TcpStream)) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let listener_addr = listener.local_addr().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    let client = runtime.block_on(async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
        socket
            .connect(listener_addr)
            .await
            .unwrap()
            .into_std()
            .unwrap()
    });
    let (peer, _) = listener.accept().unwrap();
    let endpoint = client.local_addr().unwrap();
    let probe = TcpStream::connect_timeout(&endpoint, Duration::from_secs(1));
    assert!(
        matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused),
        "expected connection refusal from reserved loopback target {endpoint}, got {probe:?}"
    );
    (endpoint.port(), (client, peer))
}

// false omits the explicit flag and exercises the default host policy (Serve ON).
pub(super) fn start_hub(home: &Path, path: &OsStr, explicit_tailscale_flag: bool) -> Value {
    assert!(
        !home.join(".cas").exists(),
        "process proof must start with an actually absent CAS home"
    );
    let mut command = cas_command(home, path);
    command.args(["--json", "hub", "start", "--port", "0"]);
    if explicit_tailscale_flag {
        command.arg("--tailscale-serve");
    }
    let output = command.output().expect("start clean-home hub process");
    assert!(
        output.status.success(),
        "clean-home hub start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("start output is JSON")
}

pub(super) fn assert_health_status_and_stop(home: &Path, path: &OsStr, record: &Value) -> Value {
    let port = record["port"].as_u64().expect("hub port");
    let health_response = ureq::get(&format!("http://127.0.0.1:{port}/v1/health"))
        .set("Host", "spoof.tail.example")
        .set("Forwarded", "proto=https;host=spoof.tail.example")
        .set("X-Forwarded-Proto", "https")
        .set("X-Forwarded-Host", "spoof.tail.example")
        .set("Tailscale-User-Login", "spoof@example.com")
        .timeout(Duration::from_secs(2))
        .call()
        .expect("clean-home health request");
    assert_eq!(
        health_response.header("strict-transport-security"),
        None,
        "the documented plaintext listener ignores client-spoofed TLS headers"
    );
    let health: Value = health_response.into_json().expect("health JSON");
    assert_eq!(
        health,
        serde_json::json!({"schema_version":1,"ready":true,"build":env!("CARGO_PKG_VERSION")})
    );

    let status = cas_command(home, path)
        .args(["--json", "hub", "status"])
        .output()
        .expect("clean-home hub status");
    assert!(
        status.status.success(),
        "clean-home hub status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status: Value = serde_json::from_slice(&status.stdout).expect("status output is JSON");
    assert_eq!(status["running"], true);
    assert_eq!(status["record"]["pid"], record["pid"]);

    let stop = cas_command(home, path)
        .args(["--json", "hub", "stop"])
        .output()
        .expect("clean-home hub stop");
    assert!(
        stop.status.success(),
        "clean-home hub stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let stop: Value = serde_json::from_slice(&stop.stdout).expect("stop output is JSON");
    assert_eq!(stop["stopped"], true);
    assert!(!home.join(".cas/hub/process.json").exists());
    stop
}

/// A Tailscale CLI that keeps one Serve route in `$HOME/mock-serve` and runs
/// the shell line `on_publish` once it has installed one. Returns its directory.
#[cfg(unix)]
pub(super) fn install_route_mock(home: &Path, on_publish: &str) -> PathBuf {
    let bin = home.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let script = r##"#!/bin/sh
case "$*" in
  'status --json') printf '%s' '{"Self":{"DNSName":"legacy.tail.example."}}' ;;
  'serve status --json')
    if [ -f "$HOME/mock-serve" ]; then
      target=$(/bin/cat "$HOME/mock-serve")
      printf '{"Web":{"legacy.tail.example:443":{"Handlers":{"/":{"Proxy":"%s"}}}}}' "$target"
    else printf '%s' '{}'; fi ;;
  'serve --bg --yes --https=443 '*)
    printf '%s' "$5" > "$HOME/mock-serve"
    : > "$HOME/mock-published"
    ON_PUBLISH ;;
  'serve --https=443 off') /bin/rm -f "$HOME/mock-serve"; printf '%s' off >> "$HOME/mock-calls" ;;
  *) exit 9 ;;
esac
"##;
    install_tailscale_mock(home, &bin.join("tailscale"), &script.replace("ON_PUBLISH", on_publish));
    bin
}
