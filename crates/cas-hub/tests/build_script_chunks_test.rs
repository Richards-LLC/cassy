use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fixture_cargo(package: &Path) -> Command {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(package)
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER")
        // cas-c883: self-hosted slots export a persistent per-slot target dir
        // and sccache settings; the fixture must build only into its own tree.
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("SCCACHE_") {
            command.env_remove(key);
        }
    }
    command
}

fn assert_cargo_success(output: &Output) {
    assert!(
        output.status.success(),
        "fixture Cargo failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_fixture(package: &Path) -> Output {
    let output = fixture_cargo(package)
        .args(["run", "--offline", "--locked", "-vv", "--target-dir"])
        .arg(package.join("target"))
        .output()
        .expect("start fixture Cargo");
    assert_cargo_success(&output);
    output
}

fn build_script_ran(output: &Output) -> bool {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .any(|line| line.contains("Running `") && line.contains("build-script-build"))
}

fn assert_chunks(output: &Output, expected: &[&str]) {
    let stdout = std::str::from_utf8(&output.stdout).expect("fixture output is UTF-8");
    // Verbose Cargo also forwards the build script's stdout.
    let mut chunks: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("chunk="))
        .collect();
    chunks.sort_unstable();
    assert_eq!(chunks, expected);
}

#[test]
fn commander_chunk_manifest_stays_fresh_and_tracks_dist_changes() {
    let fixture = tempfile::tempdir().expect("fixture directory");
    let package = fixture.path().join("crates/cas-hub");
    let dist = fixture.path().join("hub-web/dist");
    fs::create_dir_all(package.join("src")).expect("fixture source directory");
    fs::create_dir_all(&dist).expect("fixture dist directory");

    let production = std::env::current_dir().expect("cas-hub package directory");
    for file in ["build.rs", "src/chunk_assets.rs"] {
        fs::copy(production.join(file), package.join(file)).expect("copy production build source");
    }
    fs::write(
        package.join("Cargo.toml"),
        r#"[package]
name = "commander-chunk-fixture"
version = "0.1.0"
edition = "2024"
"#,
    )
    .expect("fixture manifest");
    fs::write(
        package.join("src/main.rs"),
        r#"fn main() {
    const CHUNKS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/commander_chunks.rs"));
    for (name, bytes) in CHUNKS {
        println!("chunk={name}:{}", std::str::from_utf8(bytes).unwrap());
    }
}
"#,
    )
    .expect("fixture main");

    match fixture_cargo(&package)
        .args(["generate-lockfile", "--offline"])
        .output()
    {
        Ok(output) => assert_cargo_success(&output),
        Err(error) => {
            println!("SKIP: nested cargo unavailable: {error}");
            return;
        }
    }

    let initial = run_fixture(&package);
    assert!(
        build_script_ran(&initial),
        "initial build did not run build.rs:\n{}",
        String::from_utf8_lossy(&initial.stderr),
    );
    assert_chunks(&initial, &[]);
    let unchanged = run_fixture(&package);
    assert!(
        !build_script_ran(&unchanged),
        "unchanged build reran build.rs:\n{}",
        String::from_utf8_lossy(&unchanged.stderr),
    );

    let script = dist.join("chunk-fixture-Ab12_cd3.js");
    for (name, contents) in [
        ("chunk-fixture-Ab12_cd3.js", "script"),
        ("chunk-fixture-Ab1-_cd3.css", "style"),
        ("chunk-rejected-Ab12_cd3.html", "rejected extension"),
        ("chunk-fixture..-Ab12_cd3.js", "rejected name"),
    ] {
        fs::write(dist.join(name), contents).expect("write fixture chunk");
    }
    assert_chunks(
        &run_fixture(&package),
        &[
            "chunk-fixture-Ab1-_cd3.css:style",
            "chunk-fixture-Ab12_cd3.js:script",
        ],
    );

    fs::write(&script, "edited script").expect("edit fixture chunk");
    assert_chunks(
        &run_fixture(&package),
        &[
            "chunk-fixture-Ab1-_cd3.css:style",
            "chunk-fixture-Ab12_cd3.js:edited script",
        ],
    );

    fs::remove_file(script).expect("remove fixture chunk");
    assert_chunks(
        &run_fixture(&package),
        &["chunk-fixture-Ab1-_cd3.css:style"],
    );
}
