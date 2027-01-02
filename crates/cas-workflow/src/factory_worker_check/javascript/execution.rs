//! Run selections under worker limits and record stability proof.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::bounded_process::Command;

use super::super::{
    self as worker_check,
    stability::{Identity, Proof},
};
use super::discovery::{declared_sites, select_changed_tests, source_rows};
use super::report::{
    Exit, playwright_failure, playwright_found_no_tests, playwright_report_root, playwright_spec_identity,
    validate_declared_discovery, validate_report_with_inherited, verify_run, walk_playwright_specs,
};
use super::{
    IsolatedCheckoutRequired, SHAPE, ZeroTests, invocation, owning_package, related_tests,
    runner_configs, runner_path, runner_root, safe_path, web_attribution,
};

/// A `node --test` reporter emitting the Vitest/Jest JSON shape that
/// `validate_report` reads. Suite names join a test's own name with spaces,
/// as `--test-name-pattern` matches them.
const NODE_TEST_REPORTER: &str = r#"export default async function* (source) {
  const names = [], inside = [], files = new Map();
  let success = true;
  for await (const { type, data } of source) {
    if (type === 'test:start') {
      names[data.nesting] = data.name;
      inside[data.nesting] = [];
    }
    if (type !== 'test:pass' && type !== 'test:fail') continue;
    const file = files.get(data.file) ?? { name: data.file, status: 'passed', assertionResults: [] };
    files.set(data.file, file);
    const failed = type === 'test:fail' && !data.skip && !data.todo;
    if (failed) {
      success = false;
      file.status = 'failed';
    }
    if (data.details?.type === 'suite') continue;
    const below = inside[data.nesting] ?? [];
    const row = {
      fullName: [...names.slice(0, data.nesting), data.name].join(' '),
      failureType: failed ? data.details?.error?.failureType : undefined,
      subtestFailures: failed ? below.filter(child => child.status === 'failed').map(child => child.failureType ?? null) : undefined,
      status: data.skip ? 'skipped' : data.todo ? 'todo' : failed ? 'failed' : 'passed',
    };
    for (const child of below) (child.parentTests ??= []).push(row.fullName);
    for (let depth = 0; depth < data.nesting; depth++) inside[depth]?.push(row);
    file.assertionResults.push(row);
  }
  yield JSON.stringify({ success, testResults: [...files.values()] });
}
"#;

pub fn execute(cas_root: &Path, args: &[String], cwd: &Path, test_env: &[String]) -> Result<()> {
    let invocation = invocation(args).context(SHAPE)?;
    if args.iter().any(|arg| arg == "-t" || arg.starts_with("--testNamePattern")) {
        eprintln!("Widening the caller's name filter to the capped changed-test selection");
    }
    let repo = PathBuf::from(worker_check::git(cwd, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    // Paths are as the shell sees them: relative to the invocation directory.
    let cwd = cwd.canonicalize()?;
    let relative = |path: &str| -> Result<String> {
        cwd.join(path)
            .strip_prefix(&repo)
            .ok()
            .and_then(Path::to_str)
            .filter(|path| safe_path(path))
            .map(str::to_owned)
            .with_context(|| format!("{path} is outside the repository"))
    };
    let files = invocation.files.iter().map(|file| relative(file)).collect::<Result<Vec<_>>>()?;
    let runner_config = invocation
        .config
        .as_deref()
        .map(|config| {
            let mut config = repo.join(relative(config)?);
            if !config.is_file() && let Some(file) = files.first() {
                let (package, _) = runner_root(&repo, file, invocation.runner)?;
                config = package.join(invocation.config.as_deref().expect("config"));
            }
            if !config.is_file() {
                bail!("{} config not found: {}", invocation.runner, config.display());
            }
            Ok(config)
        })
        .transpose()?;
    let cas_root = cas_root.canonicalize()?;
    let worktree_root = crate::config::worktree_root_for_cas_root(&cas_root);
    let canonical_worktree_root = worktree_root
        .canonicalize()
        .unwrap_or_else(|_| worktree_root.clone());
    if !repo.starts_with(&canonical_worktree_root)
        && !crate::factory_review_scratch::is_managed_checkout(&cas_root, &repo)
    {
        return Err(IsolatedCheckoutRequired.into());
    }
    let cas_root = cas_root.as_path();
    let head = worker_check::clean_head(&repo)?;
    let config = crate::config::Config::load(cas_root)?.factory();
    let base = worker_check::proof_diff_base(cas_root, &repo, config.epic_base_branch.as_deref())?;
    let mut tests = Vec::new();
    let mut widened = BTreeMap::new();
    for file in &files {
        let mut report = |path: &str, line| {
            eprintln!("FIXTURE_CONTRACT_HINT {path}:{line}: If this value stands in for a producer, check it against the producer's actual return type (e.g. `satisfies` instead of a cast) and runtime invariants.");
        };
        match select_changed_tests(&repo, &base, &head, std::slice::from_ref(file), None, Some(&mut report)) {
            Ok(selected) if !selected.is_empty() => tests.extend(selected),
            result => {
                let cause = result.err().map(|error| format!("{error:#}")).unwrap_or_else(|| "no static changed-test selection".into());
                let Some(scope) = worker_check::widened::scope(&repo, file) else {
                    eprintln!("Nothing to run for {file}: no capped run can select a test for it ({cause}); park owes it none");
                    continue;
                };
                eprintln!("Widening {file} to {scope:?} for one capped pass: {cause}");
                widened.entry(scope).or_insert_with(|| (file.clone(), cause));
            }
        }
    }
    let _lane = lock_lane(cas_root, &repo, args)?;
    let _slot = worker_check::admit(&worker_check::queue_command(cas_root, args, None, test_env), || {
        worker_check::admit_checkout_build(cas_root, &repo).map_err(|cause| {
            worker_check::recorded_refusal(
                cas_root,
                &repo,
                &cause,
                crate::factory_capacity_wait::CapacityKind::Other,
            )
        })
    })?;
    worker_check::stability::invalidate(cas_root, &repo, &head, &tests)?;
    if invocation.runner == "playwright" {
        for spec in tests.iter().map(|test| &test.path).collect::<BTreeSet<_>>() {
            worker_check::widened::invalidate(cas_root, &repo, &head, &worker_check::widened::Scope::File(spec.clone()))?;
        }
    }
    for (scope, (file, cause)) in &widened {
        execute_tests(cas_root, &repo, &head, invocation.runner, runner_config.as_deref(), &[], Some((scope, file, cause)), test_env)?;
    }
    if tests.is_empty() { return Ok(()); }
    let proof = execute_tests(cas_root, &repo, &head, invocation.runner, runner_config.as_deref(), &tests, None, test_env)?;
    // The selection ran no test; its owning package's run already printed.
    if proof.tests.is_empty() { return Ok(()); }
    println!(
        "stability: PASS {head} {} {} tests {} pass(es) in {} ms",
        proof.runner,
        proof.tests.len(),
        proof.consecutive_passes,
        proof.elapsed_ms
    );
    for test in &proof.inactive {
        println!(
            "stability: INACTIVE {} :: {} (environment-gated, skipped by its registration condition in the selected run; not counted as passing; set the environment it reads and rerun to prove it)",
            test.path, test.name
        );
    }
    Ok(())
}

pub(super) fn lock_lane(cas_root: &Path, repo: &Path, args: &[String]) -> Result<worker_check::LaneLock> {
    if let Some(lane) = worker_check::try_lock_lane_with_command(cas_root, repo, &args.join(" "))? {
        return Ok(lane);
    }
    Err(worker_check::lane_lock_refusal(&worker_check::lane_lock_path(cas_root, repo)?))
}

/// The one execution boundary (GH #2369): a selection that cannot run a test,
/// because it selects none or names a spec no runner config lists, runs the
/// owning package instead, and park accepts that package receipt for the
/// selection's inputs. A failing run still fails: unsure means run more.
pub(super) fn execute_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    runner: &str,
    runner_config: Option<&Path>,
    tests: &[Identity],
    widened: Option<(&worker_check::widened::Scope, &str, &str)>,
    test_env: &[String],
) -> Result<Proof> {
    let error = match execute_selection(cas_root, repo, head, runner, runner_config, tests, widened, test_env) {
        Err(error) if error.downcast_ref::<ZeroTests>().is_some()
            && !matches!(widened, Some((worker_check::widened::Scope::Package(_), _, _))) => error,
        result => return result,
    };
    let file = widened.map(|(_, file, _)| file).or_else(|| tests.first().map(|test| test.path.as_str()))
        .context("an empty selection names no input")?;
    let package = worker_check::widened::owning_package(repo, file, runner);
    let cause = format!("{}; no runnable focused selection: {error:#}", widened.map_or("changed tests", |(_, _, cause)| cause));
    eprintln!("Running {file}'s package {package:?} instead: {error:#}");
    execute_selection(cas_root, repo, head, runner, runner_config, &[], Some((&package, file, cause.as_str())), test_env)
}

fn execute_selection(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    runner: &str,
    runner_config: Option<&Path>,
    tests: &[Identity],
    widened: Option<(&worker_check::widened::Scope, &str, &str)>,
    test_env: &[String],
) -> Result<Proof> {
    let environment = test_env.iter().map(|spec| {
        worker_check::javascript_test_environment_spec(spec).context("invalid JavaScript test input")
    }).collect::<Result<Vec<_>>>()?;
    let start = Instant::now();
    let config = crate::config::Config::load(cas_root)?.factory();
    let high = crate::factory_build_memory::memory_high(
        config.worker_memory_high_gib,
        config.max_concurrent_builders,
        &std::fs::read_to_string("/proc/meminfo").unwrap_or_default(),
    );
    let mut by_file: BTreeMap<&str, Vec<&Identity>> = BTreeMap::new();
    for test in tests {
        by_file.entry(&test.path).or_default().push(test);
    }
    // GH #2146, #2200: a helper holds no tests; each test importing it runs on
    // its own, a Playwright spec under the config that owns it.
    let consumers = match widened {
        Some((worker_check::widened::Scope::Related(helper), _, _)) if matches!(runner, "playwright" | "node") => {
            let Some((_, specs)) = related_tests(repo, helper).filter(|(owner, _)| *owner == runner) else {
                bail!(ZeroTests::new(format!("no {runner} test imports {helper}")));
            };
            eprintln!("Running {helper} through its importing tests: {}", specs.join(" "));
            specs
        }
        _ => Vec::new(),
    };
    if let Some((scope, file, _)) = widened {
        worker_check::widened::invalidate(cas_root, repo, head, scope)?;
        if consumers.is_empty() { by_file.insert(file, Vec::new()); }
        for spec in &consumers { by_file.insert(spec, Vec::new()); }
    }
    let mut configs = BTreeMap::new();
    let mut covered: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut count = 0;
    let mut inactive = BTreeSet::new();
    let mut attribution_notes = Vec::new();
    let mut inherited_failures = BTreeSet::new();
    let mut inherited_rows = BTreeSet::new();
    let mut attempt = None;
    // GH #2172: a Playwright run writes its reports under the task's artifact
    // directory; a failure keeps them so the traces it printed stay readable,
    // and (GH #2304) a pass keeps the captures it wrote.
    let reports = if runner == "playwright" {
        let parent = javascript_reports_parent(cas_root, repo);
        std::fs::create_dir_all(&parent)?;
        tempfile::Builder::new().prefix(&format!("playwright-{}-", head.get(..12).unwrap_or(head))).tempdir_in(parent)?
    } else {
        tempfile::tempdir()?
    };
    let whole_package = matches!(widened, Some((worker_check::widened::Scope::Package(_), _, _)));
    let outcome = (|| -> Result<()> {
    for (index, (path, selected)) in by_file.into_iter().enumerate() {
        attempt = None;
        // One config path: the caller's own `--config` wins over the
        // discovered runner config (cas-1468); never pass both.
        let (package, discovered) = if let Some((worker_check::widened::Scope::Package(directory), _, _)) = widened {
            let package = repo.join(directory);
            let config = runner_root(repo, path, runner).ok().filter(|(owner, _)| *owner == package)
                .and_then(|(_, config)| config).or_else(|| super::runner_config(&package, runner));
            (package, config)
        } else { runner_root(repo, path, runner)? };
        let discovered = if consumers.is_empty() || runner != "playwright" || runner_config.is_some() { discovered } else {
            Some(listing_owner(repo, path, &package, &environment, high, reports.path())?)
        };
        let used = runner_config.map(Path::to_path_buf).or(discovered);
        let used_config = used.clone();
        if runner == "playwright" && matches!(widened, Some((worker_check::widened::Scope::File(_) | worker_check::widened::Scope::Related(_), _, _)))
            && let Some(config) = used.as_deref().and_then(|config| config.strip_prefix(repo).ok()).and_then(Path::to_str)
        {
            configs.insert(path.to_string(), config.to_string());
        }
        let config: Vec<std::ffi::OsString> = used
            .into_iter()
            .flat_map(|config| ["--config".into(), config.into_os_string()])
            .collect();
        let executable = if runner == "node" {
            PathBuf::from("node")
        } else {
            runner_path(repo, &package, runner)?
        };
        // GH #2196: Jest runs from the package that owns the config, as the raw command does.
        let cwd = if runner == "jest" { owning_package(repo, &package) } else { package.clone() };
        let source = std::fs::read_to_string(repo.join(path))?;
        let expected_rows = source_rows(path, &source).unwrap_or_default();
        let whole_file = runner == "vitest" && widened.is_none()
            && selected.iter().any(|test| test.parameterized && !expected_rows.contains_key(*test));
        if whole_file { eprintln!("Running all of {path}: its changed table rows cannot be named from source"); }
        let sites = if widened.is_none() { declared_sites(path, &source)? } else { Vec::new() };
        if !sites.is_empty() {
            if runner != "playwright" {
                bail!("declared stability identities require native Playwright discovery");
            }
            let (report, log) = (reports.path().join(format!("discovery-{index}.json")), reports.path().join(format!("discovery-{index}.log")));
            attempt = Some(Attempt { path, whole_package, config: used_config.clone(), report: report.clone(), log: log.clone() });
            let mut command = Command::new(&executable);
            command
                .envs(environment.iter().copied())
                .current_dir(&package)
                .env("CI", "1")
                .arg("test")
                .args(&config)
                .args(["--list", "--reporter=json"])
                .arg(regex::escape(&repo.join(path).to_string_lossy()))
                .env("PLAYWRIGHT_JSON_OUTPUT_FILE", &report);
            if !run_scoped_javascript(command, high, &reports.path().join("discovery-scope"), Some(&log))?.success() {
                bail!("Playwright native discovery failed for {path}");
            }
            let report = serde_json::from_slice(
                &std::fs::read(report).context("Playwright discovery report missing")?,
            )?;
            validate_declared_discovery(repo, &report, path, &sites)?;
        }
        let pattern = selected
            .iter()
            .map(|test| format!("(?:{})", test.name_pattern()))
            .collect::<Vec<_>>()
            .join("|");
        let pattern = if runner == "playwright" {
            // GH #2349: Playwright greps the title path followed by the test's
            // tags (`title @tag`), so a tagged test needs the tag suffix too.
            format!("(?:^|\\s)(?:{pattern})(?:\\s@\\S+)*$")
        } else {
            format!("^(?:{pattern})$")
        };
        let selected: Vec<_> = selected.into_iter().cloned().collect();
        // Playwright prints raw errors and process logs beside its JSON report:
        // they stay in this file, and a failure names it.
        let log = (runner == "playwright").then(|| reports.path().join(format!("report-{index}.log")));
        if let Some(log) = &log {
            attempt = Some(Attempt { path, whole_package, config: used_config.clone(), report: log.with_extension("json"), log: log.clone() });
        }
        let run = |iteration| -> Result<(Exit, Value)> {
            // Each spec is its own Playwright launch, and a launch clears its
            // `--output`: a shared path keeps only the last spec's evidence.
            let report = reports.path().join(format!("report-{}.json", if runner == "playwright" { index } else { iteration }));
            if runner == "vitest" {
                match std::fs::remove_file(&report) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error).context("clear previous Vitest JSON report");
                    }
                    _ => {}
                }
            }
            let mut command = Command::new(&executable);
            command.current_dir(&cwd).env("CI", "1").envs(environment.iter().copied());
            let file = repo.join(path);
            match runner {
                "vitest" => {
                    if matches!(widened, Some((worker_check::widened::Scope::Related(_), _, _))) {
                        command.args(["related", "--run"]);
                    } else { command.arg("run"); }
                    command
                        .args(&config)
                        .args([
                            "--retry",
                            "0",
                            "--bail",
                            "1",
                            "--maxWorkers",
                            "1",
                            "--maxConcurrency",
                            "1",
                            "--no-file-parallelism",
                            "--reporter=json",
                            "--outputFile",
                        ])
                        .arg(&report);
                }
                "jest" => {
                    command
                        .args(&config)
                        .args([
                            "--runInBand",
                            "--maxConcurrency=1",
                            "--bail=1",
                            "--json",
                            "--outputFile",
                        ])
                        .arg(&report);
                }
                "playwright" => {
                    let output = reports.path().join("playwright-output").join(index.to_string());
                    command
                        .arg("test")
                        .args(&config)
                        .args([
                            "--repeat-each",
                            "1",
                            "--retries",
                            "0",
                            "--max-failures",
                            if widened.is_some() { "0" } else { "1" },
                            "--workers",
                            "1",
                            "--reporter=json",
                            "--output",
                        ])
                        .arg(&output)
                        .env("JOURNEY_OUTPUT", &output)
                        .env_remove("JOURNEY_RECEIPTS")
                        .env("PLAYWRIGHT_JSON_OUTPUT_FILE", &report);
                }
                "node" => {
                    let reporter = reports.path().join("node-test-reporter.mjs");
                    std::fs::write(&reporter, NODE_TEST_REPORTER)?;
                    command
                        .args(["--test", "--test-concurrency=1", "--test-reporter=spec"])
                        .arg("--test-reporter-destination=stdout")
                        .arg(format!("--test-reporter={}", reporter.display()))
                        .arg(format!("--test-reporter-destination={}", report.display()));
                }
                _ => bail!("unsupported stability runner: {runner}"),
            }
            if widened.is_none() && !whole_file {
                match runner {
                    "node" => { command.arg(format!("--test-name-pattern={pattern}")); }
                    "playwright" => { command.args(["--grep", &pattern]); }
                    _ => { command.args(["--testNamePattern", &pattern]); }
                }
            }
            if !whole_package {
                if runner == "jest" {
                    command.arg(if matches!(widened, Some((worker_check::widened::Scope::Related(_), _, _))) {
                        "--findRelatedTests"
                    } else { "--runTestsByPath" });
                }
                if runner == "playwright" { command.arg(regex::escape(&file.to_string_lossy())); }
                else { command.arg(&file); }
            }
            let marker = reports.path().join(format!("scope-{iteration}"));
            let status = run_scoped_javascript(command, high, &marker, log.as_deref())?;
            let success = status.success();
            let read_report = || -> Result<Value> {
                let bytes = std::fs::read(&report).with_context(|| {
                    format!("{runner} did not produce a stability report for {path}")
                })?;
                Ok(serde_json::from_slice(&bytes)?)
            };
            let value = if runner == "vitest" {
                read_report().with_context(|| VitestReportUnavailable { path: path.to_string(), status })?
            } else {
                read_report()?
            };
            Ok((if success { Ok(()) } else { Err(status.to_string()) }, value))
        };
        let (ran, skipped) = if widened.is_some() && runner == "playwright" {
            let (exit, report) = run(0)?;
            let success = exit.is_ok();
            let inherited = if success { BTreeSet::new() } else {
                if playwright_found_no_tests(&report) {
                    let mut has_specs = false;
                    let _ = walk_playwright_specs(&report["suites"], &[], &mut |_, _| {
                        has_specs = true;
                        Ok(())
                    });
                    if !has_specs {
                        bail!(ZeroTests::new(format!("{runner} executed zero tests")));
                    }
                }
                if report["errors"].as_array().is_some_and(|errors| !errors.is_empty()) {
                    bail!("playwright reported an error outside any test for {path}, which base attribution cannot inherit");
                }
                let mut inherited = BTreeSet::new();
                let note = web_attribution::attribute(cas_root, repo, head, &package,
                    &executable, &config, &report, &environment, high, &mut inherited);
                inherited_rows.extend(inherited.iter().cloned());
                attribution_notes.push(note.map_err(|error| anyhow::anyhow!(crate::gates::tag("G-61", format!("{error:#}"))))?);
                inherited_failures.extend(inherited.iter().map(|(test, _)| test.clone()));
                inherited
            };
            validate_report_with_inherited(runner, repo, &report, &selected, 1, &inherited, None,
                if consumers.is_empty() { &[] } else { std::slice::from_ref(&path) })?
        } else { verify_run(runner, repo, &selected, &expected_rows, whole_file, run)? };
        count += ran;
        inactive.extend(skipped);
        // GH #2146: a stability run that executed every test of a spec under
        // its config also proves that spec as a helper's consumer. A partial
        // selection proves nothing about the spec's other tests.
        if runner == "playwright" && widened.is_none() && !selected.is_empty()
            && let Some(config) = used_config.as_deref()
            && let Some(relative) = config.strip_prefix(repo).ok().and_then(Path::to_str)
            && playwright_listing(repo, &package, &executable, config, path, &environment, high, reports.path())
                .is_some_and(|listed| listed.iter().filter(|test| test.path == path)
                    .all(|ran| selected.iter().any(|chosen| chosen.selects(ran))))
        {
            covered.insert(path.to_string(), (relative.to_string(), selected.len() as u64));
        }
    }
    attempt = None;
    if !tests.is_empty() && tests.iter().all(|test| inactive.contains(test)) {
        bail!(crate::gates::tag("G-61", format!(
            "{runner} executed zero tests: every changed test is environment-gated and its registration condition skipped it ({}); set the environment that condition reads and rerun worker-check to prove them",
            inactive.iter().map(|test| format!("{} :: {}", test.path, test.name)).collect::<Vec<_>>().join("; ")
        )));
    }
    Ok(())
    })();
    if let Err(error) = outcome {
        if error.is::<ZeroTests>() || error.is::<VitestReportUnavailable>() {
            return Err(error);
        }
        if runner == "vitest" {
            return Err(match retain_vitest_reports(cas_root, repo, head, reports.path()) {
                Ok(kept) => anyhow::anyhow!(
                    "{error:#}\nVitest JSON report (redacted) retained at {}.",
                    kept.display()
                ),
                Err(capture) => anyhow::anyhow!(
                    "{error:#}\nCould not retain the Vitest JSON report: {capture:#}"
                ),
            });
        }
        if runner != "playwright" {
            return Err(error);
        }
        // The failure stays first; the kept directory follows it.
        let kept = reports.keep();
        return Err(match attempt {
            Some(attempt) => anyhow::anyhow!("{error:#}\n{}", attempt.guide(cas_root, repo, &inherited_rows, test_env)),
            None => anyhow::anyhow!("{error:#}\nPlaywright evidence is kept at {}.", kept.display()),
        });
    }
    if worker_check::clean_head(repo)? != head {
        bail!("repository changed during JavaScript stability run");
    }
    if runner == "playwright" && let Some(kept) = keep_passed_playwright_evidence(reports) {
        println!("playwright: PASS {head} evidence (frames, traces, receipts) kept at {}", kept.display());
    }
    let proof = Proof {
        runner: runner.to_string(),
        tests: tests.iter().filter(|test| !inactive.contains(*test)).cloned().collect(),
        consecutive_passes: worker_check::stability::REQUIRED_PASSES,
        elapsed_ms: start.elapsed().as_millis(),
        inactive: inactive.into_iter().collect(),
    };
    if let Some((scope, _, cause)) = widened {
        let proof = worker_check::widened::Proof { runner: runner.into(), scope: scope.clone(), reason: format!("widened:{cause} {}", attribution_notes.join("; ")), configs,
            inherited: inherited_failures.len() as u64 };
        let totals = proof.totals(count as u64);
        worker_check::widened::record(cas_root, repo, head, proof, count as u64)?;
        println!("widened: PASS {head} {scope:?} {totals}; passes=1");
    } else {
        worker_check::stability::record(cas_root, repo, head, proof.clone())?;
        for (spec, (config, count)) in covered {
            worker_check::widened::record(cas_root, repo, head, worker_check::widened::Proof {
                runner: runner.into(), scope: worker_check::widened::Scope::File(spec.clone()),
                reason: "stability:every test of the spec".into(), configs: BTreeMap::from([(spec, config)]), inherited: 0,
            }, count)?;
        }
    }
    Ok(proof)
}

/// One Playwright launch, for the guide its failure prints.
struct Attempt<'a> {
    path: &'a str,
    /// The launch ran every spec of the package that owns `path`.
    whole_package: bool,
    config: Option<PathBuf>,
    report: PathBuf,
    log: PathBuf,
}

impl Attempt<'_> {
    /// Where the launch failed, the files that show why and a replay of that
    /// spec alone. Bounded: no error text, page content or process output.
    fn guide(&self, cas_root: &Path, repo: &Path, inherited: &BTreeSet<(Identity, String)>, test_env: &[String]) -> String {
        let report = std::fs::read(&self.report).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let failure = report.as_ref().map(|report| playwright_failure(repo, report, inherited)).unwrap_or_default();
        let mut lines: Vec<String> = failure.location.iter().map(|location| format!("Failed: {location}")).collect();
        lines.extend(failure.evidence.iter().map(|(label, path)| format!("{label}: {path}")));
        if failure.evidence.is_empty() {
            lines.push("No trace or error context was recorded.".into());
            if self.log.is_file() { lines.push(format!("Run log: {}", self.log.display())); }
        }
        if report.is_some() { lines.push(format!("Full report: {}", self.report.display())); }
        // A package run names the input that chose it; its failing spec is the narrower replay.
        let spec = if self.whole_package { failure.spec.as_deref().unwrap_or(self.path) } else { self.path };
        let mut args = vec!["playwright".to_string()];
        if let Some(config) = self.config.as_deref().and_then(|config| config.strip_prefix(repo).ok()).and_then(Path::to_str) {
            args.extend(["--config".into(), config.into()]);
        }
        args.push(spec.into());
        if invocation(&args).is_some() {
            lines.push(format!("Replay from the repository root, changes committed: {}",
                worker_check::check_command(cas_root, &args, None, test_env, false)));
        }
        lines.join("\n")
    }
}

/// Copy only the report protocol payload; temporary scope files stay private
/// and success receipts retain their existing lifecycle.
fn retain_vitest_reports(cas_root: &Path, repo: &Path, head: &str, reports: &Path) -> Result<PathBuf> {
    let parent = javascript_reports_parent(cas_root, repo);
    std::fs::create_dir_all(&parent)?;
    let kept = tempfile::Builder::new()
        .prefix(&format!("vitest-{}-", head.get(..12).unwrap_or(head)))
        .tempdir_in(parent)?;
    let mut count = 0;
    for entry in std::fs::read_dir(reports)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry.file_name().to_string_lossy().starts_with("report-")
            && entry.path().extension().is_some_and(|extension| extension == "json")
        {
            let report: Value = serde_json::from_slice(&std::fs::read(entry.path())?)?;
            let redacted = crate::ai_enrichment::redact_json(&report);
            std::fs::write(kept.path().join(entry.file_name()), serde_json::to_vec_pretty(&redacted)?)?;
            count += 1;
        }
    }
    anyhow::ensure!(count > 0, "no Vitest JSON report was produced");
    Ok(kept.keep())
}

/// GH #2304: bytes one task's worker-check directory may hold before a
/// passing run's captures are dropped; failure evidence is never capped.
const PASSED_EVIDENCE_BUDGET: u64 = 256 << 20;

/// GH #2304: a passing run that wrote captures keeps them beside the failure
/// evidence, where a QA ledger can cite them; one that wrote none leaves
/// nothing behind.
fn keep_passed_playwright_evidence(reports: tempfile::TempDir) -> Option<PathBuf> {
    let files = |root: &Path| walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .fold((0u64, 0u64), |(count, bytes), entry| (count + 1, bytes + entry.metadata().map_or(0, |meta| meta.len())));
    if files(&reports.path().join("playwright-output")).0 == 0 { return None; }
    let held = files(reports.path().parent()?).1;
    if held > PASSED_EVIDENCE_BUDGET {
        eprintln!("Playwright captures of the passing run were not kept: the task's worker-check directory holds {held} bytes, over the {PASSED_EVIDENCE_BUDGET} byte budget");
        return None;
    }
    Some(reports.keep())
}

/// Where failure reports live: the task's artifact directory, or a shared
/// worker-check one when no task owns the checkout.
fn javascript_reports_parent(cas_root: &Path, repo: &Path) -> PathBuf {
    let configured = crate::config::Config::load(cas_root).ok().and_then(|config| config.factory().artifacts_root.clone());
    let base = crate::config::project_factory_artifacts_root(
        cas_root,
        &crate::config::resolved_factory_artifacts_root(configured.as_deref()),
    );
    let owner = crate::factory_capacity_wait::bound_task(cas_root, repo).unwrap_or_else(|| "worker-check".into());
    base.join(owner).join("worker-check")
}

/// `log` takes the command's stdout and stderr; without it they are inherited.
pub(super) fn run_scoped_javascript(command: Command, high: u64, marker: &Path, log: Option<&Path>) -> Result<std::process::ExitStatus> {
    let _ = std::fs::remove_file(marker);
    let mut command = crate::factory_build_memory::scope_command(
        command,
        cfg!(target_os = "linux").then_some(Path::new("systemd-run")),
        high,
        marker,
    );
    if let Some(log) = log {
        let file = std::fs::File::create(log)?;
        command.stdout(file.try_clone()?).stderr(file);
    }
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    #[cfg(unix)]
    let _signals = worker_check::WorkerWaitSignals::install()?;
    let mut child = command
        .spawn()
        .context("start JavaScript stability command")?;
    #[cfg(unix)]
    let status = worker_check::wait_for_worker_command(&mut child, &mut false)?;
    #[cfg(not(unix))]
    let status = child.wait()?;
    Ok(status)
}

/// GH #2146: Playwright's own `--list` of `spec` under `config`, every test the
/// config would run in that file; `None` when the listing cannot be produced.
fn playwright_listing(
    repo: &Path, directory: &Path, executable: &Path, config: &Path, spec: &str,
    environment: &[(&str, &str)], high: u64, scratch: &Path,
) -> Option<BTreeSet<Identity>> {
    let report = scratch.join("listing.json");
    let _ = std::fs::remove_file(&report);
    let mut command = Command::new(executable);
    command.envs(environment.iter().copied()).current_dir(directory).env("CI", "1")
        .arg("test").arg("--config").arg(config).args(["--list", "--reporter=json"])
        .arg(regex::escape(&repo.join(spec).to_string_lossy()))
        .env("PLAYWRIGHT_JSON_OUTPUT_FILE", &report);
    if !run_scoped_javascript(command, high, &scratch.join("listing-scope"), Some(&scratch.join("listing.log"))).ok()?.success() { return None; }
    let listed: Value = serde_json::from_slice(&std::fs::read(&report).ok()?).ok()?;
    let root = playwright_report_root(repo, &listed);
    let mut tests = BTreeSet::new();
    walk_playwright_specs(&listed["suites"], &[], &mut |names, spec| {
        tests.insert(playwright_spec_identity(repo, root, names, spec)?);
        Ok(())
    }).ok()?;
    Some(tests).filter(|tests| tests.iter().any(|test| test.path == spec))
}

/// The Playwright config that lists `spec`. Configs beside the spec's nearest
/// default, `playwright.responsive.config.ts` among them, each own different
/// specs; the listing decides, nearest directory first and a directory's
/// default before its siblings.
fn listing_owner(
    repo: &Path, spec: &str, package: &Path, environment: &[(&str, &str)], high: u64, scratch: &Path,
) -> Result<PathBuf> {
    let executable = runner_path(repo, package, "playwright")?;
    let mut directory = repo.join(spec);
    while directory.pop() && directory.starts_with(repo) {
        for config in runner_configs(&directory, "playwright") {
            if playwright_listing(repo, &directory, &executable, &config, spec, environment, high, scratch).is_some() {
                return Ok(config);
            }
        }
        if directory == repo { break; }
    }
    bail!(ZeroTests::new(format!("no Playwright config lists {spec}")))
}

#[derive(Debug, thiserror::Error)]
#[error("Vitest JSON report unavailable for {path} (process {status})")]
pub(super) struct VitestReportUnavailable {
    pub(super) path: String,
    pub(super) status: std::process::ExitStatus,
}
