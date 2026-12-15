//! Source-scoped JavaScript stability evidence. A failure is never retried.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::bounded_process::Command;

mod discovery;
mod execution;
mod importers;
mod report;
#[cfg(test)]
mod tests;
mod web_attribution;

use discovery::{source_tree, text, title};
use execution::run_scoped_javascript;

pub(crate) use discovery::{catalogue_specs, changed_tests};
pub(super) use discovery::{covering_specs, reads_committed_hub_bundle};
pub(crate) use execution::execute;
pub(crate) use importers::related_tests;

#[derive(Debug, thiserror::Error)]
#[error("Worker check requires an isolated worktree or a managed review checkout")]
struct IsolatedCheckoutRequired;

/// A focused run selected no test to execute (GH #2369). Its owning package's
/// own run proves the input instead: unsure means run more, never refuse.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ZeroTests(String);

impl ZeroTests {
    fn new(message: String) -> Self { Self(crate::gates::tag("G-61", message)) }
}

fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !path.starts_with('-')
}

pub(super) fn javascript(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "vue")
    )
}

/// A package's `package.json` selects that package's own run (GH #2164).
pub(super) fn package_manifest(path: &str) -> bool {
    Path::new(path).file_name().is_some_and(|name| name == "package.json")
}

pub(super) fn test_file(path: &str) -> bool {
    let stem = Path::new(path).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    [".test", ".spec", ".journey", ".integration"].iter().any(|suffix| stem.ends_with(suffix))
        || path.split('/').any(|part| matches!(part, "__tests__" | "tests" | "test" | "e2e"))
}

/// Files a runner's default matcher runs as tests (GH #2116, #2127): a test
/// name suffix, or jest's `__tests__` directory; declarations never are.
/// `test_file` stays the wide net for files that may hold tests. A file only
/// that net catches is a support module: a `File` run of it finds no tests,
/// so it widens to related tests for Jest/Vitest, or to its package otherwise.
pub(super) fn test_match(path: &str, runner: Option<&str>) -> bool {
    let stem = Path::new(path).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    !stem.ends_with(".d")
        && ([".test", ".spec", ".journey", ".integration"].iter().any(|suffix| stem.ends_with(suffix))
            || (runner == Some("jest") && path.split('/').any(|part| part == "__tests__")))
}

/// A scoped JavaScript stability command, however the shell names its runner.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Invocation {
    pub(crate) runner: &'static str,
    /// The runner's `--config` file, relative to the invocation directory.
    pub(crate) config: Option<String>,
    /// Test files relative to the invocation directory.
    pub(crate) files: Vec<String>,
}

pub(super) const SHAPE: &str = "JavaScript stability runs one runner on its test files: `[npx|pnpm exec|yarn|bunx] vitest|jest|playwright [run|test] [--config <file>] <test files>`, `vitest related --run <source files>`, `jest --findRelatedTests <source files>` or `node --test <test files>`; `<package>/package.json` runs that package";

/// Package-manager prefixes and runner subcommands are spelling. The capped
/// run owns selection, widening caller name filters rather than trusting them.
pub(crate) fn invocation(args: &[String]) -> Option<Invocation> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let args = match args.as_slice() {
        ["pnpm" | "yarn" | "npm", "exec", rest @ ..] => rest,
        ["npx" | "bunx" | "pnpx" | "pnpm" | "yarn", rest @ ..] => rest,
        rest => rest,
    };
    let (runner, rest) = match args {
        ["vitest", "related", rest @ ..] => ("vitest", rest),
        ["vitest", "run", rest @ ..] | ["vitest", rest @ ..] => ("vitest", rest),
        ["jest", rest @ ..] => ("jest", rest),
        ["playwright", "test", rest @ ..] | ["playwright", rest @ ..] => ("playwright", rest),
        // Node's built-in runner (cas-a4c3) takes no config file.
        ["node", "--test", rest @ ..] => ("node", rest),
        _ => return None,
    };
    let mut config = None;
    let mut files = Vec::new();
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let value = match *arg {
            "--config" | "-c" => Some(*rest.next()?),
            "--runInBand" | "-i" if runner == "jest" => continue,
            "--run" if runner == "vitest" => continue,
            "--findRelatedTests" if runner == "jest" => continue,
            "--testNamePattern" | "-t" if runner == "jest" => {
                if rest.next()?.is_empty() { return None; }
                continue;
            }
            other if runner == "jest" && other.starts_with("--testNamePattern=") => continue,
            other => other.strip_prefix("--config="),
        };
        if let Some(value) = value {
            if config.is_some() || runner == "node" || !safe_path(value) {
                return None;
            }
            config = Some(value.to_string());
        } else if safe_path(arg) && (javascript(arg) || package_manifest(arg)) {
            files.push(arg.to_string());
        } else {
            return None;
        }
    }
    (!files.is_empty()).then_some(Invocation { runner, config, files })
}

pub(super) fn allowed_args(args: &[String]) -> bool {
    invocation(args).is_some()
}

/// Whether a refused command was meant as a JavaScript stability run.
pub(super) fn names_runner(args: &[String]) -> bool {
    args.iter().take(3).any(|arg| matches!(arg.as_str(), "vitest" | "jest" | "playwright"))
        || args.windows(2).any(|pair| pair[0] == "node" && pair[1] == "--test")
}

/// A file the capped runner cannot parse, located for the person fixing it (cas-6aa9).
#[derive(Debug)]
pub(crate) struct ParseError {
    path: String,
    line: usize,
    column: usize,
    missing: bool,
    near: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ParseError { path, line, column, near, .. } = self;
        let kind = if self.missing { "missing token" } else { "unparsed" };
        write!(f, "cannot resolve changed tests in {path}: JavaScript parse error at {path}:{line}:{column} ({kind} `{near}`); rewrite that construct or move it out of the test file")
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, thiserror::Error)]
pub(crate) struct ProcessFailed {
    runner: String,
    iteration: usize,
    status: String,
    report_passed: bool,
}

impl std::fmt::Display for ProcessFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { runner, iteration, status, report_passed } = self;
        let report = if *report_passed {
            "its report passed validation, but the process failure prevents a proof receipt"
        } else { "its report shows no selected test running" };
        write!(formatter, "{runner} process failed at iteration {iteration} ({status}); {report}; no retry")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{runner} did not run the selected changed test {path} :: {name} (reported {status}): its capped name selection did not match it at runtime, or the source skips it")]
pub(crate) struct NotRun {
    runner: String,
    path: String,
    name: String,
    status: String,
}

const JEST_CONFIGS: &[&str] = &[
    "jest.config.js",
    "jest.config.ts",
    "jest.config.mjs",
    "jest.config.cjs",
    "jest.config.mts",
    "jest.config.cts",
    "jest.config.json",
];
// Vitest prefers its own config over the Vite config in the same directory.
const VITEST_CONFIGS: &[&str] = &[
    "vitest.config.ts",
    "vitest.config.mts",
    "vitest.config.cts",
    "vitest.config.js",
    "vitest.config.mjs",
    "vitest.config.cjs",
    "vite.config.ts",
    "vite.config.mts",
    "vite.config.cts",
    "vite.config.js",
    "vite.config.mjs",
    "vite.config.cjs",
];
const PLAYWRIGHT_CONFIGS: &[&str] = &[
    "playwright.config.ts",
    "playwright.config.mts",
    "playwright.config.cts",
    "playwright.config.js",
    "playwright.config.mjs",
    "playwright.config.cjs",
];

/// The runner's config in `dir`; a `"jest"` key in package.json counts for Jest.
fn runner_config(dir: &Path, runner: &str) -> Option<PathBuf> {
    let names = match runner {
        "jest" => JEST_CONFIGS,
        "vitest" => VITEST_CONFIGS,
        "playwright" => PLAYWRIGHT_CONFIGS,
        _ => &[],
    };
    names
        .iter()
        .map(|name| dir.join(name))
        .find(|config| config.is_file())
        .or_else(|| {
            let manifest = dir.join("package.json");
            (runner == "jest"
                && std::fs::read(&manifest)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .is_some_and(|manifest| manifest.get("jest").is_some()))
            .then_some(manifest)
        })
}

/// A runner config's listing: the canonical test files it selects, or `None`
/// when the runner could not list them.
type Listing = Option<BTreeSet<PathBuf>>;

thread_local! {
    static LISTINGS: std::cell::RefCell<Option<BTreeMap<(&'static str, PathBuf, PathBuf), Listing>>> =
        const { std::cell::RefCell::new(None) };
}

/// GH #2331: run `work` with each runner config listed, and each package's
/// import graph read, at most once. A close asks which config owns every
/// changed file, often several times per file, and each separate listing loads
/// the whole config again: cas-9fcc's park made about 1013 Playwright
/// listings in a 464 s judgement. Both are forgotten when `work` returns, so a
/// later close sees files written since.
pub(crate) fn with_listing_cache<T>(work: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            if self.0 { LISTINGS.with(|cache| cache.borrow_mut().take()); }
        }
    }
    let _reset = Reset(LISTINGS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.is_none().then(|| cache.replace(BTreeMap::new())).is_some()
    }));
    importers::with_graph_cache(work)
}

/// `list()` once per runner, directory and config while a cache is active;
/// `None` when no cache is active, so the caller asks about its one file.
fn cached_listing(runner: &'static str, dir: &Path, config: &Path, list: impl FnOnce() -> Listing) -> Option<Listing> {
    let key = (runner, dir.to_path_buf(), config.to_path_buf());
    if let Some(listing) = LISTINGS.with(|cache| cache.borrow().as_ref().map(|cache| cache.get(&key).cloned())) {
        return Some(listing.unwrap_or_else(|| {
            let listing = list();
            LISTINGS.with(|cache| cache.borrow_mut().as_mut().map(|cache| cache.insert(key, listing.clone())));
            listing
        }));
    }
    None
}

/// Whether the local Jest, run with `config`, lists `spec`: Jest's own
/// discovery (`roots`, `projects`, `testMatch`, `testRegex`) decides ownership.
fn jest_config_selects(repo: &Path, dir: &Path, config: &Path, spec: &Path) -> bool {
    let list = || -> Listing {
        let jest = runner_path(repo, dir, "jest").ok()?;
        let output = Command::new(jest)
            .current_dir(dir)
            .env("CI", "1")
            .arg("--config")
            .arg(config)
            .args(["--listTests", "--json"])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let listed = serde_json::from_slice::<Vec<String>>(&output.stdout).ok()?;
        Some(listed.iter().filter_map(|path| Path::new(path).canonicalize().ok()).collect())
    };
    let listing = cached_listing("jest", dir, config, list).unwrap_or_else(list);
    spec.canonicalize().is_ok_and(|spec| listing.is_some_and(|listed| listed.contains(&spec)))
}

/// The repository-relative Jest config that lists `path`, when Jest can be asked.
pub(crate) fn jest_owner(repo: &Path, path: &str) -> Option<PathBuf> {
    let (dir, config) = runner_root(repo, path, "jest").ok()?;
    let config = config?;
    if !jest_config_selects(repo, &dir, &config, &repo.join(path)) {
        return None;
    }
    config.strip_prefix(repo).ok().map(Path::to_path_buf)
}

/// Whether the local Playwright, run with `config`, lists a test in `spec`:
/// the config's own `testDir`, `testMatch`, `testIgnore` and projects decide
/// ownership (GH #2195). Listing loads the config without starting servers.
fn playwright_config_selects(repo: &Path, dir: &Path, config: &Path, spec: &Path) -> bool {
    fn lists(suite: &Value) -> bool {
        suite.get("specs").and_then(Value::as_array).is_some_and(|specs| !specs.is_empty())
            || suite.get("suites").and_then(Value::as_array).is_some_and(|suites| suites.iter().any(lists))
    }
    fn files(suite: &Value, root: &Path, listed: &mut BTreeSet<PathBuf>) {
        for spec in suite.get("specs").and_then(Value::as_array).into_iter().flatten() {
            if let Some(file) = spec.get("file").and_then(Value::as_str)
                && let Ok(file) = root.join(file).canonicalize() { listed.insert(file); }
        }
        for child in suite.get("suites").and_then(Value::as_array).into_iter().flatten() { files(child, root, listed); }
    }
    let Ok(playwright) = runner_path(repo, dir, "playwright") else { return false };
    // GH #2331: one listing of the whole config answers for every spec in a
    // close. A config that throws while loading (it needs an environment this
    // host lacks) prints no report and lists no spec, whatever the filter. A
    // test file that fails to load fails only the listings that include it,
    // so that config falls back to asking per spec.
    let whole = || -> Listing {
        let output = Command::new(&playwright).current_dir(dir).env("CI", "1")
            .arg("test").arg("--config").arg(config).args(["--list", "--reporter=json"]).output().ok()?;
        let Ok(report) = serde_json::from_slice::<Value>(&output.stdout) else { return Some(BTreeSet::new()) };
        let only_no_tests = report.get("errors").and_then(Value::as_array).is_some_and(|errors| errors.iter()
            .all(|error| error.get("message").and_then(Value::as_str).is_some_and(|message| message.starts_with("Error: No tests found"))));
        if !output.status.success() && !only_no_tests { return None; }
        let Some(root) = report.get("config").and_then(|config| config.get("rootDir")).and_then(Value::as_str) else {
            return Some(BTreeSet::new());
        };
        let root = Path::new(root).to_path_buf();
        let mut listed = BTreeSet::new();
        files(&report, &root, &mut listed);
        Some(listed)
    };
    if let Some(Some(listed)) = cached_listing("playwright", dir, config, whole) {
        return spec.canonicalize().is_ok_and(|spec| listed.contains(&spec));
    }
    let Ok(output) = Command::new(playwright).current_dir(dir).env("CI", "1")
        .arg("test").arg("--config").arg(config).args(["--list", "--reporter=json"])
        .arg(regex::escape(&spec.to_string_lossy())).output()
    else { return false };
    output.status.success()
        && serde_json::from_slice::<Value>(&output.stdout).is_ok_and(|report| lists(&report))
}

/// Whether the vitest that runs for `path` can transform a `.vue` file: its
/// config names the Vue plugin, or Nuxt's test config that brings it. With no
/// config or no plugin `vitest related <file>.vue` crashes (GH #2352).
pub(crate) fn vitest_loads_vue(repo: &Path, path: &str) -> bool {
    runner_root(repo, path, "vitest").ok().and_then(|(_, config)| config)
        .is_some_and(|config| config_sources(&config).iter()
            .any(|source| ["plugin-vue", "@nuxt/test-utils", "unplugin-vue"].iter().any(|plugin| source.contains(plugin))))
}

pub(super) fn config_sources(config: &Path) -> Vec<String> {
    static IMPORT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
        regex::Regex::new(r#"(?:\bfrom|\bimport)\s*\(?\s*['"](\.\.?/[^'"\n]+)['"]"#).expect("import pattern"));
    let Ok(own) = std::fs::read_to_string(config) else { return Vec::new() };
    let imported = IMPORT.captures_iter(&own).filter_map(|capture| {
        let base = config.parent()?.join(&capture[1]);
        std::iter::once(base.clone()).chain(["ts", "mts", "cts", "js", "mjs", "cjs"].iter()
            .map(|ext| PathBuf::from(format!("{}.{ext}", base.display())))).find(|path| path.is_file())
    }).filter_map(|path| std::fs::read_to_string(path).ok()).collect::<Vec<_>>();
    std::iter::once(own).chain(imported).collect()
}

/// The repository-relative non-default Playwright config that lists `path`,
/// when its directory's default config does not (GH #2195).
pub(crate) fn playwright_owner(repo: &Path, path: &str) -> Option<PathBuf> {
    let (dir, config) = runner_root(repo, path, "playwright").ok()?;
    let config = config?;
    if runner_config(&dir, "playwright").as_ref() == Some(&config) { return None; }
    config.strip_prefix(repo).ok().map(Path::to_path_buf)
}

fn config_name(name: &str, runner: &str) -> bool {
    javascript(name) && name.contains(".config.") && match runner {
        "jest" => name.contains("jest"),
        "playwright" => name.starts_with("playwright"),
        "vitest" => name.starts_with("vitest") || name.starts_with("vite."),
        _ => false,
    }
}

pub(crate) fn runner_config_file(path: &str) -> bool {
    let name = Path::new(path).file_name().and_then(|name| name.to_str()).unwrap_or_default();
    !test_match(path, None) && ["jest", "vitest", "playwright"].iter().any(|runner| config_name(name, runner))
}

/// The runner configs in `dir`, nearest default first. Jest repositories keep
/// further configs beside it (`jest-integration.config.js`) for other specs, as
/// Playwright ones do (`playwright.hermetic.config.ts`).
fn runner_configs(dir: &Path, runner: &str) -> Vec<PathBuf> {
    let mut configs: Vec<PathBuf> = runner_config(dir, runner).into_iter().collect();
    if matches!(runner, "jest" | "playwright") {
        let defaults = if runner == "jest" { JEST_CONFIGS } else { PLAYWRIGHT_CONFIGS };
        let mut extra: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                config_name(&name, runner) && !defaults.contains(&name.as_str())
            })
            .map(|entry| entry.path())
            .collect();
        extra.sort();
        configs.extend(extra);
    }
    configs
}

/// The runner's working directory and explicit config for a test file: the
/// nearest ancestor holding that runner's config, else the nearest
/// package.json. A nested package.json must not hide the config and its
/// transforms (cas-1468). For Jest, or for one of several Playwright configs
/// (GH #2195), the config must select the file: a spec
/// outside the default config's `testRegex` belongs to the config that
/// matches it (GH #2058); with no such config the nearest one stays.
pub(super) fn runner_root(repo: &Path, path: &str, runner: &str) -> Result<(PathBuf, Option<PathBuf>)> {
    let spec = repo.join(path);
    let mut current = spec.parent().context("test parent")?.to_path_buf();
    let (mut package, mut nearest) = (None, None);
    loop {
        let configs = runner_configs(&current, runner);
        // One Playwright config owns its directory; among several, the one
        // listing the spec does (GH #2195).
        let several = configs.len() > 1;
        for config in configs {
            let selects = match runner {
                "jest" => jest_config_selects(repo, &current, &config, &spec),
                "playwright" if several => playwright_config_selects(repo, &current, &config, &spec),
                _ => true,
            };
            if selects {
                return Ok((current, Some(config)));
            }
            nearest.get_or_insert_with(|| (current.clone(), Some(config)));
        }
        if package.is_none() && current.join("package.json").is_file() {
            package = Some(current.clone());
        }
        if current == repo || !current.pop() {
            return nearest
                .or_else(|| package.map(|package| (package, None)))
                .with_context(|| format!("no package.json found for {path}"));
        }
    }
}

/// The nearest ancestor of `dir`, inclusive, that holds a package.json.
fn owning_package(repo: &Path, dir: &Path) -> PathBuf {
    dir.ancestors().take_while(|ancestor| ancestor.starts_with(repo))
        .find(|ancestor| ancestor.join("package.json").is_file())
        .unwrap_or(dir).to_path_buf()
}

/// Runners evidenced in `dir`: config files, package.json dependencies or
/// scripts, then locally installed executables. The first nonempty kind wins.
pub(super) fn local_runners(dir: &Path) -> BTreeSet<&'static str> {
    const RUNNERS: [&str; 3] = ["jest", "vitest", "playwright"];
    let configs: BTreeSet<_> = RUNNERS
        .into_iter()
        .filter(|runner| !runner_configs(dir, runner).is_empty())
        .collect();
    if !configs.is_empty() {
        return configs;
    }
    let manifest: Value = std::fs::read(dir.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let declared: BTreeSet<_> = RUNNERS
        .into_iter()
        .filter(|runner| {
            let package = if *runner == "playwright" {
                "@playwright/test"
            } else {
                *runner
            };
            ["dependencies", "devDependencies"]
                .iter()
                .any(|field| manifest[field].get(package).is_some())
                || manifest["scripts"].as_object().is_some_and(|scripts| {
                    scripts.values().filter_map(Value::as_str).any(|script| {
                        script
                            .split(|ch: char| ch.is_whitespace() || ch == '&' || ch == ';')
                            .any(|word| word == *runner)
                    })
                })
        })
        .collect();
    if !declared.is_empty() {
        return declared;
    }
    RUNNERS
        .into_iter()
        .filter(|runner| dir.join("node_modules/.bin").join(runner).is_file())
        .collect()
}

fn imported_runner(path: &str, source: &str) -> Option<&'static str> {
    let tree = source_tree(path, source).ok()?;
    let mut pending = vec![tree.root_node()];
    let mut modules = BTreeSet::new();
    while let Some(node) = pending.pop() {
        let specifier = match node.kind() {
            "import_statement" => node.child_by_field_name("source"),
            "call_expression" if node.child_by_field_name("function").is_some_and(|callee| {
                callee.kind() == "import"
                    || (callee.kind() == "identifier" && text(callee, source) == "require")
            }) => node.child_by_field_name("arguments").and_then(|args| args.named_child(0)),
            _ => None,
        };
        if let Some(module) = specifier.and_then(|node| title(node, source)) {
            modules.insert(module);
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    [
        ("vitest", "vitest"),
        ("@jest/globals", "jest"),
        ("node:test", "node --test"),
        ("@playwright/test", "playwright"),
    ]
    .into_iter()
    .find_map(|(module, runner)| modules.contains(module).then_some(runner))
}

/// The runner a G-61 refusal names for a changed test file: its runner
/// import, else the nearest directory with runner evidence. Conflicting or
/// absent evidence leaves the runner unknown.
pub(crate) fn runner_hint(repo: &Path, path: &str) -> Option<&'static str> {
    if !package_manifest(path)
        && let Ok(source) = std::fs::read_to_string(repo.join(path))
        && let Some(runner) = imported_runner(path, &source)
    {
        return Some(runner);
    }
    let mut current = repo.join(path);
    while current.pop() && current.starts_with(repo) {
        let mut runners = local_runners(&current);
        // Beside a unit runner, a Playwright config that lists the file owns
        // it, though it imports `test` from a local fixture (GH #2294); a
        // plain test file there belongs to the unit runner.
        if runners.len() > 1 && runners.contains("playwright") {
            let spec = repo.join(path);
            if runner_configs(&current, "playwright").iter()
                .any(|config| playwright_config_selects(repo, &current, config, &spec)) {
                return Some("playwright");
            }
            runners.remove("playwright");
        }
        match runners.len() {
            0 => {}
            1 => return runners.pop_first(),
            _ => return None,
        }
    }
    None
}

fn runner_path(repo: &Path, package: &Path, runner: &str) -> Result<PathBuf> {
    let mut current = package.to_path_buf();
    loop {
        let executable = current.join("node_modules/.bin").join(runner);
        if executable.is_file() {
            return Ok(executable);
        }
        if current == repo || !current.pop() {
            break;
        }
    }
    if runner != "playwright" {
        bail!("{runner} is not installed locally for {}", package.display());
    }
    let path = std::env::var_os("PATH");
    let executable = path.iter().flat_map(|path| std::env::split_paths(path))
        .map(|dir| dir.join(runner))
        .find(|candidate| {
            let Ok(metadata) = candidate.metadata() else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return false;
                }
            }
            metadata.is_file()
        });
    if let Some(executable) = executable {
        return Ok(std::path::absolute(executable)?);
    }
    bail!(
        "Playwright is unavailable for {}. Install it locally or put the external playwright executable on PATH and set NODE_PATH for external test modules.",
        package.display()
    );
}
