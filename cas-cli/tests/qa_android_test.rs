//! `cas qa android` against fake `adb`, `emulator` and `aapt2` (GH #2914), so CI needs no KVM.
//! The emulator shim is a real process tree; the adb shim models what the real tools refuse.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const EMULATOR: &str = r#"#!/bin/sh
S="$(dirname "$0")/../state"
[ "$1" = -list-avds ] && { cat "$S/avds"; exit 0; }
all="$*"
while [ $# -gt 0 ]; do
  case "$1" in -port) port=$2;; -snapshot) [ -e "$S/snap-$2" ] || echo "Failed to load snapshot '$2'";; esac
  shift
done
echo "$all" > "$S/$port.args"
echo home > "$S/$port.screen"
# Like netsimd: the first emulator in a runtime directory starts it, and all of them die with it.
radio="$XDG_RUNTIME_DIR/netsim.ini"
[ -e "$radio" ] || { sleep 600 & echo $! > "$radio"; }
echo "$$ $(cat "$radio")" > "$S/$port.pids"
while kill -0 "$(cat "$radio")" 2>/dev/null; do sleep 0.1; done
"#;

const ADB: &str = r#"#!/bin/sh
S="$(dirname "$0")/../state"
port=${2#emulator-}; shift 2
echo "$*" >> "$S/adb.log"
screen=$(cat "$S/$port.screen" 2>/dev/null)
[ "$1" = wait-for-device ] && rm -f "$S/offline"
[ -e "$S/offline" ] && { echo "adb: device offline" >&2; exit 1; }
refuse_read_only() { grep -q -- -read-only "$S/$port.args" && { echo "KO: Snapshot $1 is disabled because \"-read-only\" was specified"; exit 0; }; }
case "$*" in
  *sys.boot_completed) [ -e "$S/$port.pids" ] && [ ! -e "$S/no-boot" ] && echo 1;;
  "emu avd snapshot save "*) refuse_read_only save; touch "$S/snap-$5"; echo OK;;
  "emu avd snapshot load "*) refuse_read_only load; echo OK;;
  # The emulator exits; its radio daemon does not.
  "emu kill") read emulator radio < "$S/$port.pids"; kill "$emulator"; echo OK;;
  "exec-out screencap")
    # 10x10 RGBA. A streaming screen repaints every pixel in every frame.
    n=$(cat "$S/frames" 2>/dev/null || echo 0); n=$((n + 1)); echo $n > "$S/frames"
    case "$screen" in *stream*) shade=$((n % 200 + 50));; *) shade=${#screen};; esac
    printf '\012\000\000\000\012\000\000\000\001\000\000\000\000\000\000\000'
    head -c 400 /dev/zero | tr '\000' "\\$(printf %03o $shade)";;
  push*) touch "$S/$port.helper";;
  *CasUiDump*)
    [ -e "$S/$port.helper" ] && { cat "$S/$screen.xml"; exit; }
    case "$*" in *"[ -f "*) ;; *) echo "F DEBUG: app_process aborted" >> "$S/crash";; esac
    exit 1;;
  *"uiautomator dump"*) echo "ERROR: could not get idle state." >&2; exit 1;;
  "shell input tap"*) next=$(cat "$S/$screen.tap" 2>/dev/null) && echo "$next" > "$S/$port.screen"; true;;
  *"date +"*) echo 1798145751.446272297;;
  *"-b crash"*) cat "$S/crash" 2>/dev/null; true;;
  *"-b main,system"*) echo "I/App: main slice";;
esac
"#;

const HOME_SCREEN: &str = r#"<?xml version='1.0'?><hierarchy rotation="0"><node class="android.widget.FrameLayout" package="com.example.app" bounds="[0,0][10,10]">
<node class="android.widget.FrameLayout" package="com.example.app" resource-id="com.example.app:id/start" clickable="true" bounds="[0,0][4,4]"><node class="android.widget.TextView" text="Start &amp; go" bounds="[1,1][3,3]"/></node>
<node class="android.widget.TextView" text="Ready" resource-id="com.example.app:id/status" bounds="[0,6][4,8]"/>
<node class="android.widget.EditText" hint="Email" clickable="true" bounds="[4,4][8,8]"/>
<node class="android.widget.EditText" text="hunter2" password="true" clickable="true" bounds="[8,8][10,10]"/>
</node></hierarchy>"#;

const STREAM_SCREEN: &str = r#"<?xml version='1.0'?><hierarchy rotation="0"><node class="android.widget.FrameLayout" package="com.example.app" bounds="[0,0][10,10]">
<node class="android.widget.Button" text="Stop" clickable="true" bounds="[0,0][4,4]"/>
<node class="android.widget.TextView" text="Answering" resource-id="com.example.app:id/status" bounds="[0,6][4,8]"/>
<node class="android.widget.EditText" hint="Email" clickable="true" bounds="[4,4][8,8]"/>
</node></hierarchy>"#;

struct Kit {
    dir: tempfile::TempDir,
    avd: String,
}

impl Kit {
    fn new(test: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Port and AVD claims are host-wide, so parallel runs need their own AVD.
        let kit = Self { avd: format!("fake_{test}_{}", std::process::id()), dir };
        std::fs::create_dir_all(kit.state("")).unwrap();
        std::fs::create_dir_all(kit.path("project")).unwrap();
        std::fs::write(kit.state("avds"), format!("INFO | noise\n{}\n", kit.avd)).unwrap();
        for (name, body) in [("emulator/emulator", EMULATOR), ("platform-tools/adb", ADB)] {
            kit.script(name, body);
        }
        std::fs::write(kit.state("home.xml"), HOME_SCREEN).unwrap();
        std::fs::write(kit.state("stream.xml"), STREAM_SCREEN).unwrap();
        // The tap script reaches adb as one argument, so the shim keys on the screen.
        std::fs::write(kit.state("home.tap"), "stream").unwrap();
        cas::store::init_cas_dir(&kit.path("project")).unwrap();
        kit
    }

    fn path(&self, name: &str) -> PathBuf { self.dir.path().join(name) }
    /// The space is deliberate: records and process tables both carry this path.
    fn sdk(&self) -> PathBuf { self.path("my sdk") }
    fn state(&self, name: &str) -> PathBuf { self.sdk().join("state").join(name) }

    fn script(&self, name: &str, body: &str) {
        let path = self.sdk().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command { self.cas(&[&["qa", "android"], args].concat()) }

    fn cas(&self, args: &[&str]) -> Command {
        let mut command = Command::new(cas::test_paths::cas_binary());
        for (key, _) in std::env::vars().filter(|(key, _)| key.starts_with("CAS_")) {
            command.env_remove(key);
        }
        command.args(args).current_dir(self.path("project"))
            .env("HOME", self.dir.path()).env("ANDROID_HOME", self.sdk())
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str]) -> Output { self.command(args).output().unwrap() }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn refused(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(!output.status.success(), "{args:?} must be refused: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
    }

    fn lease(&self, extra: &[&str]) -> String {
        serial(&self.ok(&[&["lease", "--avd", &self.avd], extra].concat()))
    }

    fn args(&self, serial: &str) -> String { std::fs::read_to_string(self.state(&format!("{}.args", port(serial)))).unwrap() }

    /// Directories holding the disk overlays of a lease.
    fn overlays(&self) -> usize { std::fs::read_dir(self.path("project/.cas/android/tmp")).unwrap().count() }

    /// The emulator and the child it started.
    fn pids(&self, port: &str) -> Vec<u32> {
        std::fs::read_to_string(self.state(&format!("{port}.pids"))).unwrap()
            .split_whitespace().map(|pid| pid.parse().unwrap()).collect()
    }
}

/// A failed assertion must not leave shims running.
impl Drop for Kit {
    fn drop(&mut self) {
        for entry in std::fs::read_dir(self.state("")).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            if let Some(port) = name.strip_suffix(".pids") {
                let _ = self.run(&["release", port]);
            }
        }
    }
}

fn serial(lease: &str) -> String { lease.split(' ').next().unwrap().to_owned() }
fn port(serial: &str) -> &str { serial.strip_prefix("emulator-").unwrap() }

fn all_live(pids: &[u32]) -> bool { pids.iter().all(|pid| cas_runtime::process_liveness::pid_alive(*pid)) }

fn assert_reaped(pids: &[u32]) {
    let start = Instant::now();
    while pids.iter().any(|pid| cas_runtime::process_liveness::pid_alive(*pid)) {
        assert!(start.elapsed() < Duration::from_secs(20), "{pids:?} survived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn leases_never_share_a_port_and_leave_no_process_behind() {
    let kit = Kit::new("lease");
    let pair: Vec<_> = (0..2).map(|_| kit.command(&["lease", "--avd", &kit.avd]).spawn().unwrap()).collect();
    let pair: Vec<String> = pair.into_iter().map(|lease| {
        let output = lease.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serial(&String::from_utf8(output.stdout).unwrap())
    }).collect();
    assert_ne!(pair[0], pair[1], "concurrent leases must not collide");
    for serial in &pair {
        let args = kit.args(serial);
        assert!(args.contains("-no-window") && args.contains("-read-only"), "{args}");
    }
    kit.refused(&["lease", "--avd", &kit.avd, "--writable"]);

    let stranger = kit.command(&["release", &pair[0]])
        .env("CAS_AGENT_ROLE", "worker").env("CAS_SESSION_ID", "someone-else").output().unwrap();
    assert!(!stranger.status.success(), "a worker released a lease it does not own: {stranger:?}");

    let (first, second) = (kit.pids(port(&pair[0])), kit.pids(port(&pair[1])));
    assert!(all_live(&first) && all_live(&second));
    kit.ok(&["release", &pair[0]]);
    assert_reaped(&first);
    assert!(all_live(&second), "releasing one lease must not touch another");
    let listed = kit.ok(&["list"]);
    assert!(!listed.contains(&pair[0]) && listed.contains(&pair[1]), "{listed}");

    // An emulator that dies on its own takes its helpers and overlays with it.
    // SAFETY: signals only a shim this test leased and saw alive.
    unsafe { libc::kill(second[0] as libc::pid_t, libc::SIGKILL) };
    assert_reaped(&second);
    let start = Instant::now();
    while kit.ok(&["list"]).contains(&pair[1]) { assert!(start.elapsed() < Duration::from_secs(20)); }
    assert_eq!(kit.overlays(), 0);
}

#[test]
fn warm_snapshots_save_from_a_writable_lease_and_restore_into_read_only_ones() {
    let kit = Kit::new("snapshot");
    let writable = kit.lease(&["--writable"]);
    kit.ok(&["snapshot-save", &writable, "warm"]);
    let saved_by = kit.pids(port(&writable));
    kit.ok(&["release", &writable]);
    assert_reaped(&saved_by);

    let owner = |command: &mut Command| { command.env("CAS_AGENT_ROLE", "worker").env("CAS_SESSION_ID", "owner"); };
    let mut lease = kit.command(&["lease", "--avd", &kit.avd, "--snapshot", "warm"]);
    owner(&mut lease);
    let warm = serial(&String::from_utf8(lease.output().unwrap().stdout).unwrap());
    assert!(kit.args(&warm).contains("-snapshot warm"));
    kit.refused(&["snapshot-save", &warm, "again"]);
    let before = kit.pids(port(&warm));
    kit.ok(&["snapshot-load", &warm, "warm"]);
    assert_reaped(&before);
    assert!(all_live(&kit.pids(port(&warm))), "the lease keeps its port after a restore");
    let mut index = kit.command(&["index", &warm]);
    owner(&mut index);
    assert!(index.output().unwrap().status.success(), "a restore by someone else keeps the owner");

    // Restores that race for one serial must leave one live emulator, never two or a wiped one.
    let race: Vec<_> = (0..2).map(|_| kit.command(&["snapshot-load", &warm, "warm"]).spawn().unwrap()).collect();
    let won = race.into_iter().map(|load| load.wait_with_output().unwrap().status.success()).filter(|ok| *ok).count();
    assert!(won >= 1);
    assert!(all_live(&kit.pids(port(&warm))));
    assert_eq!(kit.overlays(), 1);

    // The real emulator only logs a missing snapshot and cold boots.
    kit.refused(&["snapshot-load", &warm, "absent"]);
    assert_reaped(&kit.pids(port(&warm)));
}

#[test]
fn cancelling_a_boot_reaps_its_emulator() {
    let kit = Kit::new("cancel");
    std::fs::write(kit.state("no-boot"), "").unwrap();
    let lease = kit.command(&["lease", "--avd", &kit.avd]).spawn().unwrap();
    let start = Instant::now();
    let port = loop {
        let started = std::fs::read_dir(kit.state("")).unwrap().flatten()
            .find_map(|entry| Some(entry.file_name().to_str()?.strip_suffix(".pids")?.to_owned()));
        if let Some(port) = started.filter(|port| kit.pids(port).len() == 2) { break port; }
        assert!(start.elapsed() < Duration::from_secs(60), "the emulator never started");
        std::thread::sleep(Duration::from_millis(20));
    };
    let pids = kit.pids(&port);
    // SAFETY: signals only the child this test spawned and has not reaped.
    unsafe { libc::kill(lease.id() as libc::pid_t, libc::SIGTERM) };
    let output = lease.wait_with_output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert_reaped(&pids);
    assert!(kit.ok(&["list"]).contains("No live leases"));
}

#[test]
fn a_streaming_screen_is_indexed_and_diffed_without_waiting_for_idle() {
    let kit = Kit::new("index");
    let lease = kit.lease(&[]);
    let index = kit.ok(&["index", &lease]);
    assert_eq!(index, "com.example.app 10x10 settled\n1 button \"Start & go\" #start\n2 text \"Ready\" #status\n3 field \"Email\"\n4 field \"(password)\"\n");
    let diff = kit.ok(&["act", &lease, "tap", "1"]);
    assert_eq!(diff, "com.example.app 10x10 streaming\n+ 5 button \"Stop\"\n~ 2 text \"Answering\" #status\n- 1 button \"Start & go\" #start\n- 4 field \"(password)\"\n");
    let log = std::fs::read_to_string(kit.state("adb.log")).unwrap();
    assert!(log.contains("input tap 2 2"), "taps the centre of element 1: {log}");
    assert!(!log.contains("uiautomator dump"), "stock uiautomator waits for idle: {log}");
}

fn ledger_check(kit: &Kit, ledger: &Path, task: &str) -> Output {
    kit.cas(&["qa", "ledger", "check", ledger.to_str().unwrap(), "--task", task]).output().unwrap()
}

#[test]
fn a_walk_writes_a_valid_ledger_bundle_and_a_crash_fails_it() {
    let kit = Kit::new("walk");
    let store = cas::store::open_task_store(&kit.path("project/.cas")).unwrap();
    store.add(&cas::types::Task::new("cas-walk1".into(), "walk the app".into())).unwrap();
    let lease = kit.lease(&["--task", "cas-walk1"]);
    let recipe = kit.path("recipe.yaml");
    std::fs::write(&recipe, "name: Ask a question\npackage: com.example.app\nbuild: 1.0-debug\nsteps:\n  - open: com.example.app\n  - expect: Ready\n  - type: {into: Email, text: s3cret-token}\n  - expect: Answering\n").unwrap();
    let recipe = recipe.to_str().unwrap();
    let bundle = kit.path("bundle");
    // The real adb does this for a moment after some snapshot restores.
    std::fs::write(kit.state("offline"), "").unwrap();
    kit.ok(&["walk", &lease, recipe, "--out", bundle.to_str().unwrap()]);

    let checked = ledger_check(&kit, &bundle.join("LEDGER.md"), "cas-walk1");
    assert!(checked.status.success(), "{checked:?}\n{}", std::fs::read_to_string(bundle.join("LEDGER.md")).unwrap());
    let timeline: serde_json::Value = serde_json::from_slice(&std::fs::read(bundle.join("timeline.json")).unwrap()).unwrap();
    assert_eq!(timeline.as_array().unwrap().len(), 4);
    for step in timeline.as_array().unwrap() {
        let png = std::fs::File::open(bundle.join(step["screenshot"].as_str().unwrap())).unwrap();
        let info = png::Decoder::new(std::io::BufReader::new(png)).read_info().unwrap();
        assert_eq!((info.info().width, info.info().height), (10, 10));
        assert!(std::fs::read_to_string(bundle.join(step["ui"].as_str().unwrap())).unwrap().contains("#status"));
    }
    assert_eq!(std::fs::read_to_string(bundle.join("logcat-crash.txt")).unwrap(), "", "the harness must not log a crash");
    assert!(std::fs::read_to_string(bundle.join("logcat-main.txt")).unwrap().contains("main slice"));
    let log = std::fs::read_to_string(kit.state("adb.log")).unwrap();
    assert!(log.contains("logcat -d -b crash -v threadtime -T 1798145751.446"), "logs start at the walk: {log}");
    for file in ["recipe.yaml", "timeline.json", "LEDGER.md"] {
        assert!(!std::fs::read_to_string(bundle.join(file)).unwrap().contains("s3cret"), "{file} leaks typed text");
    }

    std::fs::write(kit.state("crash"), "E AndroidRuntime: Process: com.example.app, PID: 7\n").unwrap();
    let crashed = kit.path("crashed");
    std::fs::write(kit.state(&format!("{}.screen", port(&lease))), "home\n").unwrap();
    let output = kit.refused(&["walk", &lease, recipe, "--out", crashed.to_str().unwrap()]);
    assert!(output.contains("com.example.app crashed"), "{output}");
    let ledger = std::fs::read_to_string(crashed.join("LEDGER.md")).unwrap();
    assert!(ledger.contains("| FAIL | real-build | logcat-crash.txt |"), "{ledger}");
}

#[test]
fn check_release_refuses_leaks_and_passes_debug_only_hooks() {
    let kit = Kit::new("release");
    let write = |root: &str, file: &str, body: &str| {
        let path = kit.path(root).join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    let clean = [
        ("app/build.gradle.kts", "android {\n  // debuggable = true\n  defaultConfig { buildConfigField(\"boolean\", \"BYPASS_BIOMETRIC\", \"false\") }\n  buildTypes {\n    getByName(\"debug\") { buildConfigField(\"boolean\", \"BYPASS_BIOMETRIC\", \"true\") }\n    create(\"staging\") { isDebuggable = true }\n    release { isMinifyEnabled = true }\n  }\n}\n"),
        ("app/src/debug/AndroidManifest.xml", "<manifest><application android:usesCleartextTraffic=\"true\"/></manifest>"),
        ("app/src/staging/java/Hooks.kt", "val allowScreenshots = true\n"),
        ("app/src/main/AndroidManifest.xml", "<manifest><!-- android:debuggable=\"true\" --><application android:usesCleartextTraffic=\"false\"/></manifest>"),
        ("app/src/main/res/xml/net.xml", "<network-security-config><debug-overrides><trust-anchors><certificates src=\"user\"/></trust-anchors></debug-overrides></network-security-config>"),
        ("app/src/main/java/Main.kt", "fun f() {\n  val url = \"https://x\"\n  if (BuildConfig.DEBUG) {\n    window.clearFlags(LayoutParams.FLAG_SECURE)\n  }\n}\n"),
    ];
    for (file, body) in clean { write("clean", file, body); }
    let passed = kit.ok(&["check-release", kit.path("clean").to_str().unwrap()]);
    assert!(passed.starts_with("PASS"), "{passed}");

    for (at, (file, body, finding)) in [
        ("app/build.gradle", "android { buildTypes { release { debuggable true } } }", "app/build.gradle:1: debuggable:"),
        ("app/build.gradle.kts", "android { buildTypes { getByName(\"release\") { isDebuggable = true } } }", "app/build.gradle.kts:1: debuggable:"),
        ("app/build.gradle", "android { buildTypes { release { initWith debug } } }", "app/build.gradle:1: release-inits-from-debug:"),
        ("app/build.gradle", "android { sourceSets { main { res.srcDirs += 'src/debug/res' } } }", "app/build.gradle:1: debug-source-in-release:"),
        ("app/src/main/AndroidManifest.xml", "<application\n  android:debuggable=\"true\"/>", "AndroidManifest.xml:2: debuggable:"),
        ("app/src/release/res/xml/net.xml", "<base-config cleartextTrafficPermitted=\"true\"/>", "net.xml:1: cleartext:"),
        ("app/src/main/java/Main.kt", "const val SKIP_BIOMETRIC: Boolean = true", "Main.kt:1: security-bypass:"),
        ("app/src/main/java/Main.kt", "if (!BuildConfig.DEBUG) {\n  window.clearFlags(LayoutParams.FLAG_SECURE)\n}", "Main.kt:2: flag-secure-cleared:"),
    ].into_iter().enumerate() {
        let root = format!("leak{at}");
        write(&root, "app/build.gradle", "android { }");
        write(&root, file, body);
        let refusal = kit.refused(&["check-release", kit.path(&root).to_str().unwrap()]);
        assert!(refusal.contains(finding), "{file}: {body}\n{refusal}");
    }

    // Output recorded from build-tools 36 on a package built with these flags.
    kit.script("build-tools/36/aapt2", r#"#!/bin/sh
case "$*" in
  *AndroidManifest.xml*clean.apk) echo 'E: manifest (line=2)';;
  *AndroidManifest.xml*) cat <<X
E: manifest (line=2)
    E: application (line=9)
      A: http://schemas.android.com/apk/res/android:debuggable(0x0101000f)=true
      A: http://schemas.android.com/apk/res/android:networkSecurityConfig(0x01010527)=@0x7f110002
X
;;
  "dump resources"*) printf '    resource 0x7f110002 xml/net\n      () (file) res/xml/net.xml type=XML\n';;
  *res/xml/net.xml*) printf 'E: network-security-config (line=2)\n    E: base-config (line=3)\n      A: cleartextTrafficPermitted=true\n';;
esac
"#);
    for apk in ["clean.apk", "leaky.apk"] { std::fs::write(kit.path(apk), "").unwrap(); }
    kit.ok(&["check-release", kit.path("clean.apk").to_str().unwrap()]);
    let leaky = kit.run(&["check-release", kit.path("leaky.apk").to_str().unwrap(), "--json"]);
    assert!(!leaky.status.success(), "{leaky:?}");
    let report: serde_json::Value = serde_json::from_slice(&leaky.stdout).unwrap();
    assert_eq!(report["findings"], serde_json::json!(["AndroidManifest.xml: debuggable", "res/xml/net.xml: cleartext"]));
}
