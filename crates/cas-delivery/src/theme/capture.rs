//! Headless captures of the theme specimen (docs/design/hub-web/agent-themes.md §5).
//!
//! [`capture`] serves the embedded `theme-specimen.html` from a throwaway
//! loopback listener, photographs it with a headless browser at desktop and
//! phone size in both schemes, and keeps the newest [`KEEP_PREVIEWS`] folders.
//! A theme whose skins carry sprites on parts the specimen does not show (the
//! toast, a sheet) also has those parts' views measured, so a picture behind
//! their text is checked where the text is.
//! It blocks: a caller on an async runtime uses `spawn_blocking`.
//!
//! A machine with no usable browser gets [`CapturesUnavailable`] saying why and
//! how to fix it, never an empty success, so a preview can still return its
//! contrast report and tell the agent plainly that it could not look.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use cas_runtime::bounded_process::Command;
use serde::{Deserialize, Serialize};

use super::render::{self, Line};
use super::store::ThemeChoice;
use super::{PairCheck, PairKind, PerScheme, Scheme, skin};
use crate::host::Application;

/// Shows progress notes and work rows, which have no room on the specimen's one screen, so every theme that paints freely has it measured too.
const WORK_VIEW: &str = "conversation-show-work";
/// Preview folders kept under `previews/`, newest first.
pub const KEEP_PREVIEWS: usize = 20;

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);
const PARALLEL: usize = 4;
const KEEP_UNREADABLE: usize = 12;
const UNREADABLE: &str = "unreadable.json";
/// How long the listener holds a `preview-settle` request. The browser's
/// virtual clock waits for a pending request, so each one lets real frames pass.
const SETTLE: Duration = Duration::from_millis(100);
pub const SPECIMEN: &str = "theme-specimen.html";
const FIX_BROWSER: &str = "run `npx playwright install chromium-headless-shell`, or set CAS_THEME_BROWSER to a Chrome or Chromium executable";

/// What the hub serves under `/commander/`: bytes and content type by name.
pub type Assets = fn(&str) -> Option<(&'static [u8], &'static str)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Viewport {
    Desktop,
    Phone,
}

impl Viewport {
    pub const ALL: [Viewport; 2] = [Viewport::Desktop, Viewport::Phone];

    fn name(self) -> &'static str {
        match self {
            Viewport::Desktop => "desktop",
            Viewport::Phone => "phone",
        }
    }

    fn size(self) -> (u32, u32) {
        match self {
            Viewport::Desktop => (1280, 800),
            Viewport::Phone => (390, 844),
        }
    }
}

fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Light => "light",
        Scheme::Dark => "dark",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Capture {
    pub viewport: Viewport,
    pub scheme: Scheme,
    pub path: PathBuf,
    #[serde(flatten)]
    pub graphics: Graphics,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Graphics {
    /// A context the scene actually obtained. Omitted for absent or mixed evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_backend: Option<Backend>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gpu_disabled_by_sandbox: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    #[serde(rename = "webgl2")]
    WebGl2,
    #[serde(rename = "2d")]
    Canvas2d,
}

/// The four captures and, for a theme with its own CSS or image, the lines of
/// text that do not read on the page it rendered.
#[derive(Debug, Clone, PartialEq)]
pub struct Shots {
    pub captures: Vec<Capture>,
    pub unreadable: Vec<PairCheck>,
}

pub(super) fn image_path(previews_dir: &Path, id: &str) -> PathBuf {
    previews_dir.with_file_name("images").join(id)
}

/// Why no captures were made, and what the operator or agent can do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapturesUnavailable {
    pub why: String,
    pub fix: String,
}

impl std::fmt::Display for CapturesUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.why, self.fix)
    }
}

impl std::error::Error for CapturesUnavailable {}

fn unavailable(why: impl Into<String>, fix: impl Into<String>) -> CapturesUnavailable {
    CapturesUnavailable { why: why.into(), fix: fix.into() }
}

/// Photographs `choice` into `<previews_dir>/<choice id>/{desktop,phone}-{light,dark}.png`.
/// A folder that already holds all four, and the rendered check's verdict
/// where the theme needs one and the verdict measured the views it needs, is returned as it is.
pub fn capture(previews_dir: &Path, choice: &ThemeChoice) -> Result<Shots, CapturesUnavailable> {
    let browser = BrowserSearch::from_env().find()?;
    run(&browser, |name| Application.commander_capture_asset(name), previews_dir, choice)
}

/// Photographs only the desktop page, in both schemes, into `<dir>/<choice id>/`.
/// A library thumbnail needs no more, so nothing is measured.
pub fn capture_desktop(dir: &Path, choice: &ThemeChoice) -> Result<Shots, CapturesUnavailable> {
    let browser = BrowserSearch::from_env().find()?;
    run_for(&browser, |name| Application.commander_capture_asset(name), dir, choice, &[Viewport::Desktop])
}

pub(super) fn desktop_still(folder: &Path, scheme: Scheme) -> PathBuf {
    still(folder, Viewport::Desktop, scheme)
}

fn still(folder: &Path, viewport: Viewport, scheme: Scheme) -> PathBuf {
    folder.join(format!("{}-{}.png", viewport.name(), scheme_name(scheme)))
}

/// `unreadable.json`: the views it measured beyond the specimen, so a verdict from before a part had a view is measured again.
#[derive(Serialize, Deserialize)]
struct Verdict {
    views: Vec<String>,
    unreadable: Vec<PairCheck>,
    // Discard scene verdicts made by the old observer, which could alter
    // the document mode or record a loading canvas instead of the final one.
    #[serde(default, rename = "rendered_graphics")]
    graphics: Vec<Graphics>,
}

enum Job<'a> {
    Still(&'a mut Capture),
    Check { view: Option<&'a str>, viewport: Viewport, scheme: Scheme, plain: bool },
}

type Measured = (Option<String>, Viewport, Scheme, bool, Vec<Line>);

fn run(browser: &Path, assets: Assets, previews_dir: &Path, choice: &ThemeChoice) -> Result<Shots, CapturesUnavailable> {
    run_for(browser, assets, previews_dir, choice, &Viewport::ALL)
}

fn run_for(browser: &Path, assets: Assets, previews_dir: &Path, choice: &ThemeChoice, viewports: &[Viewport]) -> Result<Shots, CapturesUnavailable> {
    if assets(SPECIMEN).is_none() {
        return Err(unavailable(
            "this cas build has no theme specimen page (hub-web/dist/theme-specimen.html was not built into it)",
            "build the hub web app with `npm run build` in hub-web, then rebuild cas",
        ));
    }
    let dir = previews_dir.join(choice.id());
    let mut planned: Vec<Capture> = viewports
        .iter()
        .flat_map(|&viewport| {
            Scheme::ALL.map(|scheme| Capture { viewport, scheme, path: still(&dir, viewport, scheme), graphics: Graphics::default() })
        })
        .collect();
    let checked = viewports == Viewport::ALL && matches!(choice, ThemeChoice::Custom(theme) if theme.paints_freely());
    let scene = matches!(choice, ThemeChoice::Custom(theme) if theme.scene.is_some());
    let mut views = match choice {
        ThemeChoice::Custom(theme) => skin::sprite_views(&theme.parts),
        ThemeChoice::Colourway(_) => Vec::new(),
    };
    if checked && !views.iter().any(|view| view == WORK_VIEW) {
        views.push(WORK_VIEW.into());
    }
    let verdict = dir.join(UNREADABLE);
    if planned.iter().all(|capture| std::fs::metadata(&capture.path).is_ok_and(|meta| meta.len() > 0)) {
        if !checked {
            return Ok(Shots { captures: planned, unreadable: Vec::new() });
        }
        let saved = std::fs::read(&verdict).ok().and_then(|bytes| serde_json::from_slice::<Verdict>(&bytes).ok());
        // A pre-WebGL verdict or a nested sandbox's 2D fallback must not
        // mask the shader when the same theme is previewed on the host.
        if let Some(Verdict { unreadable, graphics, .. }) = saved.filter(|saved| {
            saved.views == views && (!scene || (saved.graphics.len() == planned.len() && !saved.graphics.iter().any(|g| g.gpu_disabled_by_sandbox)))
        }) {
            for (capture, graphics) in planned.iter_mut().zip(graphics) {
                capture.graphics = graphics;
            }
            return Ok(Shots { captures: planned, unreadable });
        }
    }
    let no_disk = |error: std::io::Error| unavailable(format!("could not write under {}: {error}", dir.display()), "make the hub's theme folder writable");
    let mut served = Served { assets, theme: None, background: None, scene: None };
    let theme_query = match choice {
        ThemeChoice::Colourway(key) => format!("colourway={}", urlencoding::encode(key)),
        ThemeChoice::Custom(theme) => {
            served.theme = Some(serde_json::to_vec(theme).map_err(|error| unavailable(format!("could not encode the theme: {error}"), "report this as a bug"))?);
            if let Some(backgrounds) = &theme.background {
                served.background = Some(backgrounds.try_map(|background| {
                    let path = image_path(previews_dir, &background.id);
                    let bytes = std::fs::read(&path)
                        .map_err(|error| unavailable(format!("could not read the theme's background image {}: {error}", path.display()), "preview the spec again with its background_image"))?;
                    Ok((bytes, background.media_type.clone()))
                })?);
            }
            served.scene = scene_bytes(previews_dir, theme)?;
            "theme=served".to_owned()
        }
    };
    let marker = format!("cas-canvas-{}:", uuid::Uuid::new_v4());
    let browser = Browser::prepare(browser, served.scene.as_mut(), &marker)?;
    std::fs::create_dir_all(&dir).map_err(no_disk)?;
    let mut jobs = Vec::new();
    if checked {
        for view in std::iter::once(None).chain(views.iter().map(|view| Some(view.as_str()))) {
            for capture in &planned {
                for plain in [false, true] {
                    jobs.push(Job::Check { view, viewport: capture.viewport, scheme: capture.scheme, plain });
                }
            }
        }
    }
    let scratch = tempfile::tempdir().map_err(no_disk)?;
    let server = SpecimenServer::start(served).map_err(|error| unavailable(format!("could not open a loopback listener: {error}"), "free up local ports and retry"))?;
    let page = |scheme: Scheme| format!("http://{}/commander/{SPECIMEN}?scheme={}&{theme_query}", server.addr, scheme_name(scheme));
    let count = planned.len() + jobs.len();
    let jobs = Mutex::new(planned.iter_mut().map(Job::Still).chain(jobs));
    let next = || jobs.lock().expect("capture jobs").next();
    let measured = Mutex::new(Vec::new());
    let failures = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(count) {
            scope.spawn(|| {
                while let Some(job) = next() {
                    let done = match job {
                        Job::Still(capture) => shoot(browser, &page(capture.scheme), capture.viewport.size(), &capture.path, false).map(|log| {
                            capture.graphics = browser.graphics(&log);
                        }),
                        Job::Check { view, viewport, scheme, plain } => {
                            let look = if plain { "&look=plain" } else { "" };
                            let shown = view.map_or_else(String::new, |view| format!("&view={view}"));
                            let name = format!("{}-{}{}", viewport.name(), scheme_name(scheme), if plain { "-plain" } else { "" });
                            let stem = scratch.path().join(view.map_or_else(|| name.clone(), |view| format!("{view}-{name}")));
                            check_shots(browser, &format!("{}{look}{shown}", page(scheme)), viewport, &stem).map(|lines| {
                                if let (Some(view), false) = (view, plain) {
                                    let _ = std::fs::copy(stem.with_extension("ink.png"), dir.join(format!("{view}-{}-{}.png", viewport.name(), scheme_name(scheme))));
                                }
                                measured.lock().expect("measured lines").push((view.map(str::to_owned), viewport, scheme, plain, lines))
                            })
                        }
                    };
                    if let Err(failure) = done {
                        failures.lock().expect("capture failures").push(failure);
                    }
                }
            });
        }
    });
    drop(jobs);
    drop(server);
    if let Some(failure) = failures.into_inner().expect("capture failures").into_iter().next() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(failure);
    }
    let unreadable = unreadable(measured.into_inner().expect("measured lines"));
    if checked {
        let graphics = planned.iter().map(|shot| shot.graphics).collect();
        let saved = serde_json::to_vec(&Verdict { views, unreadable: unreadable.clone(), graphics }).map_err(std::io::Error::other).and_then(|bytes| std::fs::write(&verdict, bytes));
        saved.map_err(no_disk)?;
    }
    prune(previews_dir);
    Ok(Shots { captures: planned, unreadable })
}

fn check_shots(browser: Browser<'_>, page: &str, viewport: Viewport, stem: &Path) -> Result<Vec<Line>, CapturesUnavailable> {
    let (ink, ground) = (stem.with_extension("ink.png"), stem.with_extension("ground.png"));
    for _ in 0..2 {
        let seen = shoot(browser, &format!("{page}&check=ink"), viewport.size(), &ink, true)?;
        let hidden = shoot(browser, &format!("{page}&check=ground"), viewport.size(), &ground, true)?;
        let Some(probes) = render::probes(&seen).filter(|probes| render::probes(&hidden) == Some(*probes)) else { continue };
        let read = |path: &Path| std::fs::read(path).map_err(|error| unavailable(format!("could not read {}: {error}", path.display()), "preview again"));
        return render::measure(&read(&ink)?, &read(&ground)?, probes)
            .map_err(|why| unavailable(format!("the rendered contrast check could not read its captures: {why}"), FIX_BROWSER));
    }
    Err(unavailable("the specimen page did not settle into one layout for the rendered contrast check", "preview again"))
}

fn unreadable(measured: Vec<Measured>) -> Vec<PairCheck> {
    let floor_2dp = |ratio: f64| (ratio * 100.0).floor() / 100.0;
    let mut unreadable = Vec::new();
    for (view, viewport, scheme, plain, themed) in &measured {
        if *plain {
            continue;
        }
        let baseline = measured.iter().find(|(w, v, s, plain, _)| *plain && w == view && v == viewport && s == scheme).map(|(.., lines)| lines.as_slice()).unwrap_or_default();
        let shown = view.as_ref().map_or_else(|| "page".to_owned(), |view| format!("{view} view"));
        unreadable.extend(render::unreadable(themed, baseline).into_iter().map(|line| PairCheck {
            kind: PairKind::Contrast,
            fg: line.label,
            bg: format!("the {shown} ({}, {})", viewport.name(), scheme_name(*scheme)),
            scheme: *scheme,
            ratio: floor_2dp(line.ratio),
            floor: floor_2dp(line.floor),
            pass: false,
        }));
    }
    unreadable.sort_by(|a, b| a.ratio.total_cmp(&b.ratio));
    unreadable.truncate(KEEP_UNREADABLE);
    unreadable
}

/// Only the opaque preview frame sees this observer. Report successful context
/// creation through Chromium's own log, without a message or network channel.
const OBSERVE_CANVAS: &str = r#"<script>(() => {
  const proto = HTMLCanvasElement.prototype, get = proto.getContext;
  const report = console.info.bind(console), contexts = new WeakMap();
  let last = "unknown";
  function sample() {
    const kinds = new Set(Array.from(document.querySelectorAll("canvas"), canvas => contexts.get(canvas)));
    const [kind] = kinds;
    const current = kinds.size === 1 && (kind === "webgl2" || kind === "2d") ? kind : "unknown";
    if (last === current) return;
    last = current;
    report("MARKER" + current + ";");
  }
  proto.getContext = function(kind, ...args) {
    const context = get.call(this, kind, ...args);
    if (context && !contexts.has(this)) {
      contexts.set(this, kind);
      if (this.isConnected) sample();
    }
    return context;
  };
  document.currentScript.remove();
  new MutationObserver(sample).observe(document, { childList: true, subtree: true });
})();</script>"#;

fn observe_canvas(scene: &mut Vec<u8>, marker: &str) {
    if let Some(at) = super::assets::script_point(scene) {
        scene.splice(at..at, OBSERVE_CANVAS.replace("MARKER", marker).bytes());
    }
}

#[derive(Clone, Copy)]
struct Browser<'a> {
    path: &'a Path,
    marker: Option<&'a str>,
    fallback: bool,
}

impl<'a> Browser<'a> {
    fn prepare(path: &'a Path, scene: Option<&mut Vec<u8>>, marker: &'a str) -> Result<Self, CapturesUnavailable> {
        let mut browser = Self { path, marker: None, fallback: false };
        let Some(scene) = scene else { return Ok(browser) };
        browser.marker = Some(marker);
        // Only a trusted blank startup can select the legacy 2D route. A
        // scene's console output or a failed screenshot must never select it.
        let (status, log) = launch(browser, |command| {
            command.args(["--dump-dom", "about:blank"]).stdout(Stdio::null());
        })?;
        if !status.success() {
            if cfg!(target_os = "linux") && (log.contains("No usable sandbox!") || log.contains("The SUID sandbox helper binary was found, but is not configured correctly")) {
                browser.fallback = true;
            } else {
                return Err(unavailable(format!("{} exited with {status}: {}", path.display(), log_tail(&log)), FIX_BROWSER));
            }
        }
        observe_canvas(scene, marker);
        Ok(browser)
    }

    fn graphics(self, log: &str) -> Graphics {
        let Some(marker) = self.marker else { return Graphics::default() };
        // A later replacement, removal or mixed set supersedes earlier evidence.
        let gpu_backend = match log.rsplit_once(marker).and_then(|(_, tail)| tail.split_once(';')) {
            Some(("webgl2", _)) if !self.fallback => Some(Backend::WebGl2),
            Some(("2d", _)) => Some(Backend::Canvas2d),
            _ => None,
        };
        Graphics { gpu_backend, gpu_disabled_by_sandbox: self.fallback }
    }
}

fn launch(browser: Browser<'_>, configure: impl FnOnce(&mut Command)) -> Result<(ExitStatus, String), CapturesUnavailable> {
    let name = browser.path.display();
    let no_file = |error: std::io::Error| unavailable(format!("could not open a browser log: {error}"), "free up disk space");
    let profile = tempfile::tempdir().map_err(|error| unavailable(format!("could not make a browser profile folder: {error}"), "free up disk space"))?;
    let mut log = tempfile::tempfile().map_err(no_file)?;
    let mut command = Command::new(browser.path);
    if browser.marker.is_some() && !browser.fallback {
        // SwiftShader is for the scene's WebGL. Rastering the page through it as well
        // leaves the top of a desktop page with soft raised shadows unpainted.
        command.args(["--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader", "--disable-gpu-rasterization"]);
    } else {
        command.args(["--disable-gpu", "--disable-webgl", "--no-sandbox"]);
    }
    // Reduced motion zeroes the theme's motion tokens, so the dialog is
    // already open and opaque when the page is photographed, not mid fade-in.
    command.args(["--headless=new", "--hide-scrollbars", "--no-first-run", "--force-prefers-reduced-motion", "--virtual-time-budget=5000"]);
    if cfg!(target_os = "linux") {
        command.arg("--ozone-platform=headless");
    }
    command
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stderr(log.try_clone().map_err(no_file)?);
    configure(&mut command);
    let mut child = command.spawn().map_err(|error| unavailable(format!("could not start {name}: {error}"), FIX_BROWSER))?;
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(status) = status else {
        return Err(unavailable(format!("{name} did not finish a capture within {} seconds", CAPTURE_TIMEOUT.as_secs()), FIX_BROWSER));
    };
    let mut bytes = Vec::new();
    let start = log.metadata().map_or(0, |meta| meta.len().saturating_sub(64 * 1024));
    if log.seek(SeekFrom::Start(start)).is_ok() {
        let _ = log.take(64 * 1024).read_to_end(&mut bytes);
    }
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

fn shoot(browser: Browser<'_>, url: &str, (width, height): (u32, u32), out: &Path, dom: bool) -> Result<String, CapturesUnavailable> {
    let name = browser.path.display();
    let no_file = |error: std::io::Error| unavailable(format!("could not open a browser log: {error}"), "free up disk space");
    let mut page = tempfile::tempfile().map_err(no_file)?;
    let stdout = if dom { Stdio::from(page.try_clone().map_err(no_file)?) } else { Stdio::null() };
    let (status, log) = launch(browser, |command| {
        if dom {
            command.arg("--dump-dom");
        } else if browser.marker.is_some() {
            command.arg("--enable-logging=stderr");
        }
        command.stdout(stdout).arg(format!("--window-size={width},{height}")).arg(format!("--screenshot={}", out.display())).arg(url);
    })?;
    let mut signature = [0u8; 8];
    let is_png = File::open(out).and_then(|mut file| file.read_exact(&mut signature)).is_ok() && signature == *b"\x89PNG\r\n\x1a\n";
    if !status.success() || !is_png {
        return Err(unavailable(format!("{name} exited with {status} and wrote no screenshot: {}", log_tail(&log)), FIX_BROWSER));
    }
    if !dom {
        return Ok(log);
    }
    let mut written = Vec::new();
    if page.seek(SeekFrom::Start(0)).is_ok() {
        let _ = page.read_to_end(&mut written);
    }
    Ok(String::from_utf8_lossy(&written).into_owned())
}

/// The last 300 characters the browser wrote to its stderr.
fn log_tail(log: &str) -> String {
    let text = log.trim();
    text[text.char_indices().rev().nth(299).map_or(0, |(start, _)| start)..].to_owned()
}

/// Removes all but the newest [`KEEP_PREVIEWS`] preview folders.
pub(super) fn prune(previews_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(previews_dir) else { return };
    let mut folders: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            meta.is_dir().then_some(())?;
            Some((meta.modified().ok()?, entry.path()))
        })
        .collect();
    folders.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in folders.into_iter().skip(KEEP_PREVIEWS) {
        let _ = std::fs::remove_dir_all(old);
    }
}

/// Where to look for a browser, in order. Built from the environment once so
/// tests can hand it a different world.
struct BrowserSearch {
    /// `CAS_THEME_BROWSER`.
    configured: Option<OsString>,
    /// Folders holding Playwright's `chromium_headless_shell-<revision>`.
    playwright: Vec<PathBuf>,
    /// Folders searched for the Chrome and Chromium names.
    path: Vec<PathBuf>,
    /// Full paths of macOS app bundles.
    apps: Vec<PathBuf>,
}

impl BrowserSearch {
    fn from_env() -> Self {
        let playwright = match std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").filter(|value| !value.is_empty() && value != "0") {
            Some(path) => vec![PathBuf::from(path)],
            None => dirs::cache_dir().map(|cache| cache.join("ms-playwright")).into_iter().collect(),
        };
        Self {
            configured: std::env::var_os("CAS_THEME_BROWSER").filter(|value| !value.is_empty()),
            playwright,
            path: std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default(),
            apps: [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
            ]
            .map(PathBuf::from)
            .to_vec(),
        }
    }

    fn find(&self) -> Result<PathBuf, CapturesUnavailable> {
        if let Some(configured) = &self.configured {
            let path = PathBuf::from(configured);
            return if path.is_file() {
                Ok(path)
            } else {
                Err(unavailable(
                    format!("CAS_THEME_BROWSER is {}, which is not a file", path.display()),
                    "point CAS_THEME_BROWSER at a Chrome or Chromium executable, or unset it so cas can search",
                ))
            };
        }
        self.playwright
            .iter()
            .find_map(|root| playwright_headless_shell(root))
            .or_else(|| {
                ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"]
                    .iter()
                    .flat_map(|name| self.path.iter().map(move |dir| dir.join(name)))
                    .chain(self.apps.iter().cloned())
                    .find(|candidate| candidate.is_file())
            })
            .ok_or_else(|| unavailable("no headless browser found (looked for CAS_THEME_BROWSER, Playwright's chromium-headless-shell, then Chrome and Chromium)", FIX_BROWSER))
    }
}

/// The newest `chromium_headless_shell-<revision>/<platform>/chrome-headless-shell`.
fn playwright_headless_shell(root: &Path) -> Option<PathBuf> {
    let mut revisions: Vec<(u64, PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let revision = name.to_str()?.strip_prefix("chromium_headless_shell-")?.parse().ok()?;
            Some((revision, entry.path()))
        })
        .collect();
    revisions.sort_by(|a, b| b.0.cmp(&a.0));
    revisions.into_iter().find_map(|(_, revision)| {
        std::fs::read_dir(revision).ok()?.filter_map(Result::ok).find_map(|platform| {
            ["chrome-headless-shell", "headless_shell"].iter().map(|name| platform.path().join(name)).find(|binary| binary.is_file())
        })
    })
}

/// The opaque specimen frame reads from the same store as the live scene.
pub fn scene_bytes(previews_dir: &Path, theme: &super::SolvedTheme) -> Result<Option<Vec<u8>>, CapturesUnavailable> {
    super::assets::document(previews_dir.parent().unwrap_or(previews_dir), theme)
        .map_err(|error| unavailable(error.to_string(), "preview the spec again with its scene assets"))
        .map(|html| html.map(String::into_bytes))
}

pub struct Served {
    pub assets: Assets,
    pub theme: Option<Vec<u8>>,
    pub background: Option<PerScheme<(Vec<u8>, String)>>,
    /// The theme's scene, served as the hub serves one: see [`respond`].
    pub scene: Option<Vec<u8>>,
}

/// A loopback HTTP listener on an ephemeral port that serves [`Served`] under
/// `/commander/` and nothing else. It lives only while a capture runs.
pub struct SpecimenServer {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl SpecimenServer {
    pub fn start(served: Served) -> std::io::Result<Self> {
        let served = Arc::new(served);
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let accept = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let served = Arc::clone(&served);
                        std::thread::spawn(move || {
                            let _ = respond(stream, &served);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        });
        Ok(Self { addr, stop, accept: Some(accept) })
    }
}

impl Drop for SpecimenServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

fn respond(mut stream: TcpStream, served: &Served) -> std::io::Result<()> {
    // Accepted sockets inherit the listener's non-blocking mode on macOS.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while request.len() < 8192 && !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&request);
    let target = head.lines().next().and_then(|line| line.strip_prefix("GET ")).and_then(|rest| rest.split(' ').next()).unwrap_or_default();
    let name = target.split('?').next().and_then(|path| path.strip_prefix("/commander/")).unwrap_or_default();
    let wrapper = Application.scene_wrapper();
    let framed = head.lines().filter_map(|line| line.split_once(':')).any(|(name, value)| name.eq_ignore_ascii_case("sec-fetch-dest") && value.trim() == "iframe");
    let background = |scheme| served.background.as_ref().map(|images| images.get(scheme)).map(|(image, media_type)| (image.as_slice(), media_type.as_str()));
    let asset: Option<(&[u8], &str)> = match name {
        "preview-settle" => {
            std::thread::sleep(SETTLE);
            return stream.write_all(b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\ncache-control: no-store\r\nconnection: close\r\n\r\n");
        }
        "preview-theme.json" => served.theme.as_deref().map(|theme| (theme, "application/json")),
        "preview-background-light" => background(Scheme::Light),
        "preview-background-dark" => background(Scheme::Dark),
        "preview-scene/wrapper" if framed => served.scene.as_ref().map(|_| (wrapper.as_bytes(), "text/html; charset=utf-8")),
        "preview-scene/scene" => served.scene.as_deref().map(|scene| (scene, "text/html; charset=utf-8")),
        name => (served.assets)(name),
    };
    match asset {
        Some((bytes, content_type)) => {
            // A scene runs script, so it gets the sandbox the hub gives it: no network, no Commander, framed only by this page.
            let policy = if name == "preview-scene/wrapper" {
                format!("content-security-policy: {}\r\n", Application.scene_wrapper_csp(&format!("http://{}", stream.local_addr()?)))
            } else if name == "preview-scene/scene" {
                format!("content-security-policy: {}\r\n", Application.scene_csp(&format!("http://{} 'self'", stream.local_addr()?)))
            } else {
                String::new()
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\ncache-control: no-store\r\nreferrer-policy: no-referrer\r\nx-content-type-options: nosniff\r\n{policy}connection: close\r\n\r\n",
                bytes.len()
            )?;
            stream.write_all(bytes)
        }
        None => stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    fn stub_assets(name: &str) -> Option<(&'static [u8], &'static str)> {
        (name == SPECIMEN).then_some((b"<!doctype html>".as_slice(), "text/html; charset=utf-8"))
    }

    /// A browser that records how it was run and writes a PNG signature where
    /// `--screenshot=` points. One log line per run, named by its pid.
    fn fake_browser(dir: &Path, log_dir: &Path) -> PathBuf {
        let path = dir.join("fake-browser.sh");
        let script = format!(
            "#!/bin/sh\nfor arg in \"$@\"; do case \"$arg\" in --screenshot=*) out=\"${{arg#--screenshot=}}\" ;; esac; done\n\
             printf '%s|display=%s|wayland=%s\\n' \"$*\" \"${{DISPLAY-unset}}\" \"${{WAYLAND_DISPLAY-unset}}\" > '{}'/$$.log\n\
             printf '\\211PNG\\r\\n\\032\\n' > \"$out\"\n",
            log_dir.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Four captures in parallel, each in its own headless, display-less run of
    /// the browser, with the theme in the page's address, in a folder named by
    /// the theme's content hash; asking again renders nothing new.
    #[test]
    fn four_headless_runs_without_a_display_land_in_the_preview_folder() {
        let _env = TestEnvGuard::with_vars(&[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0")]);
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let browser = fake_browser(temp.path(), &logs);
        let previews = temp.path().join("previews");
        let choice = ThemeChoice::Colourway("moss".into());

        let captures = run(&browser, stub_assets, &previews, &choice).unwrap().captures;
        assert_eq!(captures.len(), 4);
        for capture in &captures {
            assert_eq!(capture.path.parent().unwrap(), previews.join(choice.id()));
            assert!(capture.path.is_file(), "{capture:?}");
        }
        let runs: Vec<String> = std::fs::read_dir(&logs).unwrap().map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap()).collect();
        assert_eq!(runs.len(), 4);
        for (size, scheme) in [("1280,800", "light"), ("1280,800", "dark"), ("390,844", "light"), ("390,844", "dark")] {
            let line = runs.iter().find(|line| line.contains(&format!("--window-size={size} ")) && line.contains(&format!("scheme={scheme}&"))).unwrap_or_else(|| panic!("{size} {scheme}: {runs:?}"));
            assert!(line.contains("--headless=new") && line.contains("--force-prefers-reduced-motion ") && line.contains("/commander/theme-specimen.html?") && line.contains("colourway=moss"), "{line}");
            assert!(line.ends_with("|display=unset|wayland=unset\n"), "{line}");
        }

        run(&browser, stub_assets, &previews, &choice).unwrap();
        assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 4, "a folder that is already complete is not rendered again");
    }

    fn checking_browser(dir: &Path, themed: [u8; 3]) -> PathBuf {
        checking_browser_for(dir, themed, "")
    }

    fn checking_browser_for(dir: &Path, themed: [u8; 3], themed_on: &str) -> PathBuf {
        let flat = |name: &str, rgb: [u8; 3]| {
            let mut encoder = png::Encoder::new(File::create(dir.join(name)).unwrap(), 4, 4);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&rgb.repeat(16)).unwrap();
        };
        flat("ground.png", [255; 3]);
        flat("plain-ink.png", [0; 3]);
        flat("themed-ink.png", themed);
        let path = dir.join("checking-browser.sh");
        let script = format!(
            "#!/bin/sh\nfor arg in \"$@\"; do case \"$arg\" in --screenshot=*) out=\"${{arg#--screenshot=}}\" ;; http*) url=\"$arg\" ;; esac; done\n\
             case \"$*\" in *about:blank*) if test -f '{0}/refusal'; then cat '{0}/refusal' >&2; exit 1; fi; exit 0 ;; esac\n\
             echo \"$*\" >> '{0}'/flags.log\n\
             case \"$url\" in *look=plain*check=ink*) shot=plain-ink ;; *{1}*check=ink*) shot=themed-ink ;; *check=ink*) shot=plain-ink ;; *) shot=ground ;; esac\n\
             cp '{0}'/$shot.png \"$out\"\necho \"$url\" >> '{0}'/runs.log\n\
             printf '<html data-theme-probes=\"4 4|0 0 4 4 4.5 7 p Gate run failed\">'\n",
            dir.display(),
            themed_on
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn css_that_fades_the_text_is_named_in_every_capture() {
        let custom = |name: &str| {
            let spec = serde_json::json!({"name": name, "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"}, "css": ".thread { opacity: 1; }"});
            ThemeChoice::Custom(crate::theme::solve(&serde_json::from_value(spec).unwrap()).unwrap().theme)
        };
        let runs = |dir: &Path| std::fs::read_to_string(dir.join("runs.log")).unwrap().lines().count();

        let kept = tempfile::tempdir().unwrap();
        let shots = run(&checking_browser(kept.path(), [0; 3]), stub_assets, &kept.path().join("previews"), &custom("Kept")).unwrap();
        assert_eq!((shots.captures.len(), shots.unreadable.len()), (4, 0), "{:?}", shots.unreadable);
        assert_eq!(runs(kept.path()), 36, "four captures, then an ink and a ground shot of the specimen and the work view, themed and plain");
        let urls = std::fs::read_to_string(kept.path().join("runs.log")).unwrap();
        assert_eq!(urls.lines().filter(|url| url.contains("&view=conversation-show-work&")).count(), 16);

        let faded = tempfile::tempdir().unwrap();
        let (browser, previews, choice) = (checking_browser(faded.path(), [200; 3]), faded.path().join("previews"), custom("Faded"));
        let shots = run(&browser, stub_assets, &previews, &choice).unwrap();
        assert_eq!(shots.unreadable.len(), 8, "both views in every capture: {:?}", shots.unreadable);
        for pair in &shots.unreadable {
            assert!(!pair.pass && pair.ratio < 2.0 && pair.floor == 4.5 && pair.fg == "p Gate run failed", "{pair:?}");
        }
        assert_eq!(run(&browser, stub_assets, &previews, &choice).unwrap(), shots);
        assert_eq!(runs(faded.path()), 36);

        let gallery = tempfile::tempdir().unwrap();
        let shots = run_for(&checking_browser(gallery.path(), [200; 3]), stub_assets, &gallery.path().join("thumbnails"), &custom("Faded"), &[Viewport::Desktop]).unwrap();
        assert_eq!(shots.captures.iter().map(|shot| (shot.viewport, shot.scheme)).collect::<Vec<_>>(), [(Viewport::Desktop, Scheme::Light), (Viewport::Desktop, Scheme::Dark)]);
        assert_eq!((shots.unreadable.len(), runs(gallery.path())), (0, 2));

        let blank = tempfile::tempdir().unwrap();
        let (browser, previews) = (checking_browser(blank.path(), [255; 3]), blank.path().join("previews"));
        let mut encoder = png::Encoder::new(File::create(blank.path().join("plain-ink.png")).unwrap(), 4, 4);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header().unwrap().write_image_data(&[0; 64]).unwrap();
        assert!(run(&browser, stub_assets, &previews, &custom("Blank")).is_err(), "an unpainted baseline must not lower the floor");
    }

    #[test]
    fn a_sprite_that_hides_a_parts_text_is_caught_in_the_view_that_shows_it() {
        let cover = "data:image/svg+xml,%3Csvg%20xmlns=%27http://www.w3.org/2000/svg%27%20viewBox=%270%200%204%204%27%3E%3Crect%20width=%274%27%20height=%274%27/%3E%3C/svg%3E";
        for (part, view) in [("toast", "toast"), ("dialog", "pairing-step-1")] {
            let spec = serde_json::json!({"name": "Cover", "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"}, "parts": {part: {"skin": {"sprites": {"cover": cover}}}}});
            let choice = ThemeChoice::Custom(crate::theme::solve(&serde_json::from_value(spec).unwrap()).unwrap().theme);
            let dir = tempfile::tempdir().unwrap();
            let previews = dir.path().join("previews");
            // The folder an earlier build left: four captures and a verdict that measured the specimen alone.
            let earlier = previews.join(choice.id());
            std::fs::create_dir_all(&earlier).unwrap();
            for shot in ["desktop-light", "desktop-dark", "phone-light", "phone-dark"] {
                std::fs::write(earlier.join(format!("{shot}.png")), b"png").unwrap();
            }
            std::fs::write(earlier.join(UNREADABLE), "[]").unwrap();

            let shots = run(&checking_browser_for(dir.path(), [200; 3], &format!("view={view}")), stub_assets, &previews, &choice).unwrap();
            assert_eq!(shots.unreadable.len(), 4, "the specimen reads; only the {part}'s view is named: {:?}", shots.unreadable);
            for pair in &shots.unreadable {
                assert!(!pair.pass && pair.ratio < 2.0 && pair.bg.starts_with(&format!("the {view} view (")), "{pair:?}");
            }
            let runs = std::fs::read_to_string(dir.path().join("runs.log")).unwrap();
            assert_eq!(
                (runs.lines().count(), runs.lines().filter(|url| url.contains(&format!("&view={view}&"))).count()),
                (52, 16),
                "the 36 runs every such theme has and the view's ink and ground shots, themed and plain"
            );
            assert!(earlier.join(format!("{view}-desktop-light.png")).is_file(), "the themed view is kept beside the captures");
            assert_eq!(run(&checking_browser_for(dir.path(), [200; 3], &format!("view={view}")), stub_assets, &previews, &choice).unwrap(), shots, "the new verdict is reused");
            assert_eq!(std::fs::read_to_string(dir.path().join("runs.log")).unwrap().lines().count(), 52);
        }
    }

    /// A scene alone makes a theme one that paints freely: it is photographed
    /// and its text measured, with and without the scene, like css.
    #[test]
    fn a_scene_is_photographed_and_checked_like_css() {
        let spec = serde_json::json!({"name": "Scene", "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"}, "scene": "<!doctype html><title>s</title>"});
        let choice = ThemeChoice::Custom(crate::theme::solve(&serde_json::from_value(spec).unwrap()).unwrap().theme);
        let dir = tempfile::tempdir().unwrap();
        let browser = checking_browser(dir.path(), [0; 3]);
        let preview = |name: &str| run(&browser, stub_assets, &dir.path().join(name), &choice);
        let shots = preview("previews").unwrap();
        assert_eq!((shots.captures.len(), shots.unreadable.len()), (4, 0), "{:?}", shots.unreadable);
        assert!(shots.captures.iter().all(|shot| shot.graphics == Graphics::default()), "no canvas, no inferred backend");
        let runs = std::fs::read_to_string(dir.path().join("runs.log")).unwrap();
        assert_eq!(runs.lines().count(), 36, "four captures, then an ink and a ground shot of each view, with the scene and without");
        let flags = dir.path().join("flags.log");
        for args in std::fs::read_to_string(&flags).unwrap().lines() {
            assert!(args.contains("--use-angle=swiftshader") && args.contains("--disable-gpu-rasterization") && !args.contains("--no-sandbox"), "{args}");
        }
        let refusal = dir.path().join("refusal");
        std::fs::write(&refusal, "unrelated startup failure").unwrap();
        assert!(preview("broken").is_err());
        if cfg!(target_os = "linux") {
            std::fs::write(refusal, "No usable sandbox!").unwrap();
            std::fs::write(&flags, "").unwrap();
            let shots = preview("nested").unwrap();
            assert!(shots.captures.iter().all(|shot| shot.graphics.gpu_disabled_by_sandbox && shot.graphics.gpu_backend.is_none()));
            for args in std::fs::read_to_string(flags).unwrap().lines() {
                assert!(args.contains("--disable-gpu") && args.contains("--disable-webgl") && !args.contains("swiftshader"), "{args}");
            }
        }
    }

    /// No browser, a wrong CAS_THEME_BROWSER and no specimen page each say why
    /// and how to fix it; none is an empty success. A fake Playwright cache is
    /// found newest revision first.
    #[test]
    fn missing_pieces_are_reported_with_their_fix() {
        let temp = tempfile::tempdir().unwrap();
        let nothing = BrowserSearch { configured: None, playwright: vec![temp.path().join("none")], path: vec![temp.path().to_owned()], apps: Vec::new() };
        let missing = nothing.find().unwrap_err();
        assert!(missing.fix.contains("chromium-headless-shell") && missing.fix.contains("CAS_THEME_BROWSER"), "{missing}");
        let wrong = BrowserSearch { configured: Some(temp.path().join("nope").into_os_string()), ..nothing };
        assert!(wrong.find().unwrap_err().why.contains("CAS_THEME_BROWSER"));

        for revision in [1243, 1255] {
            let platform = temp.path().join(format!("chromium_headless_shell-{revision}/chrome-headless-shell-linux64"));
            std::fs::create_dir_all(&platform).unwrap();
            std::fs::write(platform.join("chrome-headless-shell"), "").unwrap();
        }
        let found = playwright_headless_shell(temp.path()).unwrap();
        assert!(found.to_string_lossy().contains("chromium_headless_shell-1255"), "{found:?}");

        let previews = temp.path().join("previews");
        let no_page = run(&found, |_| None, &previews, &ThemeChoice::Colourway("moss".into())).unwrap_err();
        assert!(no_page.why.contains("theme-specimen.html") && !previews.exists(), "{no_page}");
    }

    /// A browser that dies without a screenshot fails the whole preview and
    /// leaves no half-written folder behind.
    #[test]
    fn a_failed_capture_leaves_no_folder() {
        let temp = tempfile::tempdir().unwrap();
        let browser = temp.path().join("broken.sh");
        std::fs::write(&browser, "#!/bin/sh\necho 'no gpu' >&2\nexit 3\n").unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
        let previews = temp.path().join("previews");
        let failure = run(&browser, stub_assets, &previews, &ThemeChoice::Colourway("moss".into())).unwrap_err();
        assert!(failure.why.contains("no gpu"), "{failure}");
        assert_eq!(std::fs::read_dir(&previews).unwrap().count(), 0);
    }

    /// Only the newest twenty previews survive.
    #[test]
    fn only_the_newest_twenty_previews_are_kept() {
        let temp = tempfile::tempdir().unwrap();
        let base = SystemTime::now() - Duration::from_secs(10_000);
        for index in 0..25u64 {
            let folder = temp.path().join(format!("p{index:02}"));
            std::fs::create_dir(&folder).unwrap();
            File::open(&folder).unwrap().set_modified(base + Duration::from_secs(index * 10)).unwrap();
        }
        prune(temp.path());
        let mut kept: Vec<String> = std::fs::read_dir(temp.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        kept.sort();
        assert_eq!(kept.len(), KEEP_PREVIEWS);
        assert_eq!(kept.first().map(String::as_str), Some("p05"));
        assert_eq!(kept.last().map(String::as_str), Some("p24"));
    }
}
