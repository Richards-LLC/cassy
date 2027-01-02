//! Evaluate runner reports against selected identities and failure semantics.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::super::stability::Identity;
use super::discovery::{DeclaredSite, Expansion};
use super::{NotRun, ProcessFailed, ZeroTests, safe_path};

pub(super) fn validate_declared_discovery(
    repo: &Path,
    report: &Value,
    path: &str,
    sites: &[DeclaredSite],
) -> Result<()> {
    type Location = (String, usize, usize);
    if report
        .get("errors")
        .and_then(Value::as_array)
        .is_none_or(|errors| !errors.is_empty())
    {
        bail!("Playwright discovery did not produce an error-free report");
    }
    let root = Path::new(
        report
            .get("config")
            .and_then(|config| config.get("rootDir"))
            .and_then(Value::as_str)
            .context("discovery rootDir missing")?,
    );
    let mut discovered = BTreeMap::<Location, BTreeMap<String, BTreeSet<String>>>::new();
    walk_playwright_specs(
        report.get("suites").context("discovery suites missing")?,
        &[],
        &mut |names, spec| {
            let identity = playwright_spec_identity(repo, root, names, spec)?;
            let location = (
                identity.path,
                spec["line"].as_u64().context("discovery spec line")? as usize,
                spec["column"].as_u64().context("discovery spec column")? as usize,
            );
            let tests = spec["tests"].as_array().context("discovery spec tests")?;
            if tests.is_empty() {
                bail!("discovery spec has no projects");
            }
            for test in tests {
                let project = test.get("projectId").or_else(|| test.get("projectName"))
                    .and_then(Value::as_str).context("discovery project missing")?;
                if !discovered.entry(location.clone()).or_default().entry(project.to_string())
                    .or_default().insert(identity.name.clone())
                {
                    bail!("ambiguous duplicate discovered identity at {}:{}:{}", location.0, location.1, location.2);
                }
            }
            Ok(())
        },
    )?;
    let mut declared = BTreeMap::new();
    for site in sites {
        let location = (path.to_string(), site.line, site.column);
        let expected: BTreeSet<_> = site.names.iter().cloned().collect();
        for name in &site.names {
            if declared.insert(name.clone(), location.clone()).is_some() {
                bail!("ambiguous declared runtime identity: {name}");
            }
        }
        let projects = discovered
            .get(&location)
            .context("declared registration missing from native discovery")?;
        if projects.is_empty() || projects.values().any(|actual| actual != &expected) {
            bail!(
                "declared identities do not match native expansion at {path}:{}:{}",
                site.line,
                site.column
            );
        }
    }
    for (location, projects) in &discovered {
        if location.0 != path {
            continue;
        }
        for name in projects.values().flatten() {
            if declared
                .get(name)
                .is_some_and(|expected| expected != location)
            {
                bail!("declared identity has an ambiguous native registration: {name}");
            }
        }
    }
    Ok(())
}

/// Playwright exits 1 and reports "No tests found" when a selection matches none.
/// A spec that fails to load reports that line too, after its own error: a failure.
pub(super) fn playwright_found_no_tests(report: &Value) -> bool {
    report.get("errors").and_then(Value::as_array).is_some_and(|errors| !errors.is_empty() && errors.iter()
        .all(|error| error.get("message").and_then(Value::as_str).is_some_and(|message| message.contains("No tests found"))))
}

/// A run that executed nothing is a zero-test selection only when the runner
/// reported no failure: it passed, Vitest/Jest found no test file, or
/// Playwright found no test. Otherwise it is a failing run (GH #2172).
fn found_no_tests(runner: &str, success: bool, report: &Value) -> bool {
    success || if runner == "playwright" { playwright_found_no_tests(report) } else {
        report.get("testResults").and_then(Value::as_array).is_some_and(Vec::is_empty)
    }
}

pub(super) type Exit = std::result::Result<(), String>;

/// Executed count and the environment-gated selected tests every repeat
/// reported inactive.
// gate-audit[whole_file]: selector Drops the name filter so a run executes more tests; every row it reports must still pass and match iteration 1, so it waives no G-61 check.
pub(super) fn verify_run(
    runner: &str,
    repo: &Path,
    tests: &[Identity],
    expected: &BTreeMap<Identity, Expansion>,
    whole_file: bool,
    run: impl FnOnce(usize) -> Result<(Exit, Value)>,
) -> Result<(usize, BTreeSet<Identity>)> {
    let mut expected = expected.clone();
    let (exit, report) = run(0)?;
    let mut selection = tests.to_vec();
    if whole_file {
        let rows = report_rows(repo, &report);
        selection.extend(rows.iter().filter(|(row, status)| *status == "passed" && !tests.iter().any(|test| test.selects(row)))
            .map(|(row, _)| row.clone()).collect::<BTreeSet<_>>());
        let underivable: Vec<_> = tests.iter().filter(|test| test.parameterized && !expected.contains_key(*test)).collect();
        for test in underivable {
            let mut names = Expansion::new();
            for (row, _) in rows.iter().filter(|(row, _)| test.selects(row)) { *names.entry(row.name.clone()).or_default() += 1; }
            expected.insert(test.clone(), names);
        }
    }
    let failed = |report_passed| ProcessFailed {
        runner: runner.into(), iteration: 1, status: exit.clone().err().unwrap_or_default(), report_passed,
    };
    let (ran, skipped) = match validate_report_with_inherited(
        runner,
        repo,
        &report,
        &selection,
        1,
        &BTreeSet::new(),
        // cas-c1df: Vitest's expanded row names are derived from the
        // source tables and every iteration must produce exactly them.
        (runner == "vitest").then_some(&expected),
        &[],
    ) {
        Err(error) if error.downcast_ref::<ZeroTests>().is_some() && !found_no_tests(runner, exit.is_ok(), &report) => {
            return Err(failed(false).into());
        }
        Err(error) if runner == "vitest" && !error.is::<ZeroTests>() && let Err(status) = &exit => {
            return Err(error).with_context(|| format!("vitest process failed ({status})"));
        }
        result => result?,
    };

    if exit.is_err() {
        return Err(failed(true).into());
    }
    Ok((ran, skipped))
}

fn report_rows(repo: &Path, report: &Value) -> Vec<(Identity, String)> {
    report["testResults"].as_array().into_iter().flatten().filter_map(|file| {
        let path = report_path(repo, file["name"].as_str()?).ok()?;
        Some(file["assertionResults"].as_array().into_iter().flatten().filter_map(move |test| Some((
            Identity::exact(path.clone(), test["fullName"].as_str()?), test["status"].as_str().unwrap_or_default().to_owned(),
        ))).collect::<Vec<_>>())
    }).flatten().collect()
}

pub(super) fn validate_report(
    runner: &str,
    repo: &Path,
    report: &Value,
    tests: &[Identity],
    repeats: usize,
) -> Result<(usize, BTreeSet<Identity>)> {
    validate_report_with_inherited(runner, repo, report, tests, repeats, &BTreeSet::new(), None, &[])
}

/// `expected` holds the names each changed `it.each` test expands to, read
/// from its source table. With it, every template must have an entry and the
/// rows the templates selected must be exactly those names and multiplicities.
/// `files` are the spec files a widened run must have executed, and the only
/// ones it may have: a missing or unrelated file is not proof (GH #2146).
pub(super) fn validate_report_with_inherited(
    runner: &str, repo: &Path, report: &Value, tests: &[Identity], repeats: usize,
    inherited: &BTreeSet<(Identity, String)>, expected: Option<&BTreeMap<Identity, Expansion>>, files: &[&str],
) -> Result<(usize, BTreeSet<Identity>)> {
    let mut results: BTreeMap<Identity, usize> = BTreeMap::new();
    // Runtime rows an environment-gated selected test reported skipped.
    let mut skipped_rows = BTreeSet::new();
    if runner == "playwright" {
        let root = playwright_report_root(repo, report);
        let mut projects = BTreeMap::new();
        playwright_results(
            repo,
            root,
            report.get("suites").context("Playwright suites missing")?,
            &mut projects,
            inherited,
        )?;
        // GH #2207: Playwright applies --repeat-each only to the projects the
        // run selects; a dependency (setup) project keeps its own repeatEach.
        let declared: BTreeMap<&str, u64> = report.pointer("/config/projects").and_then(Value::as_array)
            .into_iter().flatten().filter_map(|project| Some((project.get("repeatEach")?.as_u64()?, project)))
            .flat_map(|(each, project)| ["id", "name"].into_iter()
                .filter_map(move |key| Some((project.get(key)?.as_str()?, each))))
            .collect();
        let required: BTreeSet<String> = projects.keys()
            .filter(|(identity, _)| files.contains(&identity.path.as_str())).map(|(_, project)| project.clone()).collect();
        for ((identity, project), count) in projects {
            if !files.is_empty() && !files.contains(&identity.path.as_str()) && !required.contains(&project)
                && !tests.iter().any(|test| test.selects(&identity)) { continue; }
            let dependency = declared.get(project.as_str()).copied()
                .filter(|each| *each != repeats as u64);
            if let Some(each) = dependency && !tests.iter().any(|test| test.selects(&identity)) {
                // Every scheduled run of an unchanged dependency passed.
                if count as u64 != each {
                    bail!("playwright dependency {project} requires {each} passing runs: {} :: {}",
                        identity.path, identity.name);
                }
                continue;
            }
            if count != repeats {
                if dependency.is_some() {
                    bail!(
                        "playwright requires {repeats} passing repeats per project: {} :: {}. A changed dependency test needs its own capped run: worker-check -- playwright {}",
                        identity.path, identity.name, identity.path
                    );
                }
                bail!(
                    "playwright requires {repeats} passing repeats per project: {} :: {}",
                    identity.path,
                    identity.name
                );
            }
            results.insert(identity, count);
        }
        if results.is_empty() && playwright_found_no_tests(report) {
            bail!(ZeroTests::new(format!("{runner} executed zero tests")));
        }
        if report
            .get("errors")
            .and_then(Value::as_array)
            .is_some_and(|errors| !errors.is_empty())
        {
            bail!("Playwright stability report contains runner errors");
        }
    } else {
        let reported = report.get("testResults").and_then(Value::as_array).context("testResults missing")?;
        // Vitest and Jest call a run that found no test file unsuccessful.
        if reported.is_empty() { bail!(ZeroTests::new(format!("{runner} executed zero tests"))); }
        for file in reported {
            let path = report_path(
                repo,
                file.get("name")
                    .and_then(Value::as_str)
                    .context("test file missing")?,
            )?;
            for test in file
                .get("assertionResults")
                .and_then(Value::as_array)
                .context("assertionResults missing")?
            {
                let name = test
                    .get("fullName")
                    .and_then(Value::as_str)
                    .context("test fullName missing")?;
                let id = Identity::exact(path.clone(), name);
                let nested = runner == "node" && test.get("parentTests").and_then(Value::as_array).into_iter().flatten()
                    .filter_map(Value::as_str)
                    .any(|parent| tests.iter().any(|selected| selected.selects(&Identity::exact(path.clone(), parent))));
                match test.get("status").and_then(Value::as_str) {
                    Some("passed") => {
                        if test
                            .get("invocations")
                            .and_then(Value::as_u64)
                            .is_some_and(|count| count != 1)
                            || test
                                .get("retryReasons")
                                .and_then(Value::as_array)
                                .is_some_and(|reasons| !reasons.is_empty())
                        {
                            bail!(
                                "{runner} retried a failing test: {} :: {}",
                                id.path,
                                id.name
                            );
                        }
                        if !nested { *results.entry(id).or_default() += 1; }
                    }
                    Some("pending" | "skipped" | "todo" | "disabled")
                        if !tests.iter().any(|test| test.selects(&id)) => {}
                    Some("pending" | "skipped")
                        if tests.iter().any(|test| test.environment_gated && test.selects(&id)) => {
                        skipped_rows.insert(id);
                    }
                    Some(status @ ("pending" | "skipped" | "todo" | "disabled")) => bail!(NotRun {
                        runner: runner.into(), path: id.path, name: id.name, status: status.into(),
                    }),
                    Some("failed") => bail!("{runner} assertion failed: {} :: {}", id.path, id.name),
                    _ => bail!("{runner} report has an invalid assertion status: {} :: {}", id.path, id.name),
                }
            }
            if file.get("status").and_then(Value::as_str) == Some("failed") {
                bail!("{runner} suite failed: {path}");
            }
        }
        if report.get("success").and_then(Value::as_bool) != Some(true) {
            bail!("{runner} stability report was unsuccessful");
        }
    }
    if results.is_empty() && skipped_rows.is_empty() { bail!(ZeroTests::new(format!("{runner} executed zero tests"))); }
    // A template identity is proved when every row it selected passed. An
    // environment-gated one whose rows were all skipped is inactive instead.
    // Distinct rows may share one runtime name (GH #2138, #2225), so how many
    // rows there must be comes from the source table, not from the run (cas-c1df).
    let mut inactive = BTreeSet::new();
    for test in tests {
        let skipped = skipped_rows.iter().any(|row| test.selects(row));
        if skipped && !results.keys().any(|ran| test.selects(ran)) {
            inactive.insert(test.clone());
            continue;
        }
        if skipped {
            bail!("{runner} environment-gated test both ran and skipped rows: {} :: {}", test.path, test.name);
        }
        let mut rows = results.iter().filter(|(ran, _)| test.selects(ran)).peekable();
        if rows.peek().is_none() || rows.any(|(_, count)| *count < repeats) {
            bail!(
                "{runner} stability requires {repeats} passing results: {} :: {}",
                test.path,
                test.name
            );
        }
    }
    if let Some(expected) = expected {
        let mut want: BTreeMap<Identity, usize> = BTreeMap::new();
        for test in tests.iter().filter(|test| test.parameterized) {
            let Some(names) = expected.get(test) else {
                bail!(
                    "{runner} stability cannot derive the expanded rows of {} :: {} from its source table; prove the whole spec file instead of a changed-test selection",
                    test.path,
                    test.name
                );
            };
            for (name, rows) in names {
                *want.entry(Identity::exact(test.path.clone(), name.clone())).or_default() += rows * repeats;
            }
        }
        let have: BTreeMap<Identity, usize> = results
            .iter()
            .filter(|(ran, _)| tests.iter().any(|test| test.parameterized && test.selects(ran)))
            .map(|(ran, count)| (ran.clone(), *count))
            .collect();
        if let Some(row) = want.keys().chain(have.keys()).find(|row| want.get(*row) != have.get(*row)) {
            bail!(
                "{runner} stability expects {} passing results from the source table, saw {}: {} :: {}",
                want.get(row).copied().unwrap_or(0),
                have.get(row).copied().unwrap_or(0),
                row.path,
                row.name
            );
        }
    }
    if !tests.is_empty() && results.keys().any(|ran| !tests.iter().any(|test| test.selects(ran))) {
        bail!("{runner} ran tests outside the changed selection");
    }
    for file in files {
        if !results.keys().any(|ran| ran.path == *file) {
            bail!(crate::gates::tag("G-61", format!("{runner} executed no test of the required spec {file}")));
        }
    }
    if let Some(ran) = results.keys().find(|ran| !files.is_empty() && !files.contains(&ran.path.as_str())) {
        bail!(crate::gates::tag("G-61", format!("{runner} ran {} outside the required specs", ran.path)));
    }
    // Jest/Vitest count executed rows, not distinct names (GH #2166, #2246).
    // A Playwright test that failed in any project did not pass.
    Ok((if runner == "playwright" {
        results.keys().filter(|ran| !inherited.iter().any(|(failed, _)| failed == *ran)).count()
    } else { results.values().sum() }, inactive))
}

fn report_path(repo: &Path, path: &str) -> Result<String> {
    let path = Path::new(path);
    // A runner may report the resolved path: macOS `/var` is `/private/var`.
    let canonical = repo.canonicalize().ok();
    let path = if path.is_absolute() {
        path.strip_prefix(repo)
            .or_else(|error| canonical.as_deref().map_or(Err(error), |repo| path.strip_prefix(repo)))
            .context("reported test is outside the repository")?
    } else {
        path
    };
    let path = path.to_str().context("test path is not UTF-8")?;
    if !safe_path(path) {
        bail!("invalid reported test path");
    }
    Ok(path.to_string())
}

pub(super) fn playwright_report_root<'a>(repo: &'a Path, report: &'a Value) -> &'a Path {
    report.pointer("/config/rootDir").and_then(Value::as_str).map(Path::new).unwrap_or(repo)
}

pub(super) fn playwright_spec_identity(repo: &Path, root: &Path, names: &[&str], spec: &Value) -> Result<Identity> {
    let file = root.join(spec["file"].as_str().context("spec file")?);
    let title = spec["title"].as_str().context("spec title")?;
    let path = report_path(repo, file.to_str().context("spec path encoding")?)?;
    let name = names.iter().copied().chain(std::iter::once(title)).collect::<Vec<_>>().join(" ");
    Ok(Identity::exact(path, name))
}

pub(super) fn walk_playwright_specs<'a>(
    suites: &'a Value,
    ancestry: &[&'a str],
    visit: &mut impl FnMut(&[&str], &Value) -> Result<()>,
) -> Result<()> {
    for suite in suites.as_array().context("Playwright suites array")? {
        let mut names = ancestry.to_vec();
        // Root suites are files, not describe titles.
        if !ancestry.is_empty() || suite.get("column").and_then(Value::as_u64).unwrap_or(0) != 0 {
            names.push(suite["title"].as_str().context("suite title")?);
        }
        for spec in suite
            .get("specs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            visit(&names, spec)?;
        }
        if let Some(nested) = suite.get("suites") {
            walk_playwright_specs(nested, &names, visit)?;
        }
    }
    Ok(())
}

/// Where a failed Playwright report points: never its messages, which can
/// carry page text, process logs or credentials.
#[derive(Default)]
pub(super) struct PlaywrightFailure {
    /// The failing test's spec file; `None` when no test failed.
    pub(super) spec: Option<String>,
    pub(super) location: Option<String>,
    /// Labelled attachments that exist on disk.
    pub(super) evidence: Vec<(&'static str, String)>,
}

/// The first failing test outside `inherited`, else the first runner error.
pub(super) fn playwright_failure(repo: &Path, report: &Value, inherited: &BTreeSet<(Identity, String)>) -> PlaywrightFailure {
    let place = |location: &Value| -> Option<String> {
        let path = report_path(repo, location["file"].as_str()?).ok()?;
        Some(format!("{path}:{}:{}", location["line"].as_u64()?, location["column"].as_u64()?))
    };
    let root = playwright_report_root(repo, report);
    let mut found: Option<PlaywrightFailure> = None;
    let _ = walk_playwright_specs(&report["suites"], &[], &mut |names, spec| {
        let id = playwright_spec_identity(repo, root, names, spec)?;
        for test in spec["tests"].as_array().into_iter().flatten() {
            let project = test.get("projectId").or_else(|| test.get("projectName")).and_then(Value::as_str).unwrap_or_default();
            if found.is_some() || test["status"] != "unexpected" || inherited.contains(&(id.clone(), project.to_string())) { continue; }
            let result = test["results"].as_array().and_then(|results| results.last()).unwrap_or(&Value::Null);
            // A timeout's first error has no location; a later one does.
            let error = result["errors"].as_array().into_iter().flatten().map(|error| &error["location"])
                .chain([&result["errorLocation"], &result["error"]["location"]]).find_map(place);
            let project: String = test["projectName"].as_str().unwrap_or(project).chars().filter(|ch| !ch.is_control()).take(80).collect();
            let project = if project.is_empty() { project } else { format!("[{project}] ") };
            let error = error.map(|error| format!(", error at {error}")).unwrap_or_default();
            found = Some(PlaywrightFailure {
                location: Some(format!("{project}{}:{}:{}{error}", id.path, spec["line"].as_u64().unwrap_or(1), spec["column"].as_u64().unwrap_or(1))),
                spec: Some(id.path.clone()),
                evidence: [("error-context", "Error context"), ("trace", "Trace")].into_iter().filter_map(|(name, label)| {
                    let path = result["attachments"].as_array()?.iter().find(|attachment| attachment["name"] == name)?["path"].as_str()?;
                    Path::new(path).is_file().then(|| (label, path.to_string()))
                }).collect(),
            });
        }
        Ok(())
    });
    found.unwrap_or_else(|| PlaywrightFailure {
        location: report["errors"].as_array().into_iter().flatten().find_map(|error| place(&error["location"]))
            .map(|location| format!("outside any test, error at {location}")),
        ..PlaywrightFailure::default()
    })
}

fn playwright_results(
    repo: &Path,
    root: &Path,
    suites: &Value,
    results: &mut BTreeMap<(Identity, String), usize>,
    inherited: &BTreeSet<(Identity, String)>,
) -> Result<()> {
    walk_playwright_specs(suites, &[], &mut |names, spec| {
        let id = playwright_spec_identity(repo, root, names, spec)?;
        for test in spec["tests"].as_array().context("spec tests")? {
            let attempts = test["results"].as_array().context("test results")?;
            let project = test.get("projectId").or_else(|| test.get("projectName"))
                .and_then(Value::as_str).unwrap_or_default();
            let row = (id.clone(), project.to_string());
            if test["expectedStatus"] != "passed" || attempts.len() != 1
                || (attempts[0]["status"] != "passed" && !inherited.contains(&row))
                || attempts[0]["retry"].as_u64().unwrap_or(0) != 0
            {
                bail!("playwright stability failed: {} :: {}", id.path, id.name);
            }
            *results.entry(row).or_default() += 1;
        }
        Ok(())
    })
}
