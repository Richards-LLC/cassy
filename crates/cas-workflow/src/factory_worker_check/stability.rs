//! Changed-test stability evidence shares the capped runner's receipt store.
//! Park shares the test receipt's input/ancestry validation; adapters run tests.
use super::*;

pub mod rust;

pub const REQUIRED_PASSES: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Identity {
    pub path: String,
    pub name: String,
    /// The name is a parameterized title template (`it.each`): `%s`-style
    /// and `$field` placeholders match each runtime row's interpolated name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parameterized: bool,
    /// GH #2223: registered through an environment condition
    /// (`env ? it : it.skip`, `skipIf`/`runIf`), so a run where that
    /// condition is off reports the case skipped by design.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub environment_gated: bool,
}

impl Identity {
    pub fn exact(path: impl Into<String>, name: impl Into<String>) -> Self {
        Self { path: path.into(), name: name.into(), parameterized: false, environment_gated: false }
    }

    /// The runtime-name regex body (unanchored) this identity selects.
    pub fn name_pattern(&self) -> String {
        if !self.parameterized {
            return regex::escape(&self.name);
        }
        let mut pattern = String::new();
        let mut chars = self.name.chars().peekable();
        while let Some(ch) = chars.next() {
            match (ch, chars.peek().copied()) {
                ('%', Some('%')) => {
                    chars.next();
                    pattern.push('%');
                }
                ('%', Some('p' | 's' | 'd' | 'i' | 'f' | 'j' | 'o' | 'O' | '#' | '$')) => {
                    chars.next();
                    pattern.push_str(".*");
                }
                // Jest's `$#` is the row index of an object table (GH #2225).
                ('$', Some('#')) => {
                    chars.next();
                    pattern.push_str(".*");
                }
                ('$', Some(next)) if next.is_ascii_alphabetic() || next == '_' => {
                    while chars.peek().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.')) {
                        chars.next();
                    }
                    pattern.push_str(".*");
                }
                _ => pattern.push_str(&regex::escape(&ch.to_string())),
            }
        }
        pattern
    }

    /// Whether a runtime test (repository-relative path, full name) is one
    /// this identity selects: the exact name, or any row of its template.
    pub fn selects(&self, runtime: &Identity) -> bool {
        self.path == runtime.path
            && if self.parameterized {
                regex::Regex::new(&format!("^(?:{})$", self.name_pattern()))
                    .is_ok_and(|pattern| pattern.is_match(&runtime.name))
            } else {
                self.name == runtime.name
            }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proof {
    pub runner: String,
    #[serde(serialize_with = "serialize_changed_tests")]
    pub tests: Vec<Identity>,
    pub consecutive_passes: u32,
    pub elapsed_ms: u128,
    /// Changed environment-gated tests every repeat reported skipped by their
    /// own registration condition: dispositioned, never counted as passing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inactive: Vec<Identity>,
}

fn serialize_changed_tests<S: serde::Serializer>(tests: &[Identity], serializer: S) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Row<'a> {
        #[serde(flatten)]
        identity: &'a Identity,
        reason: &'static str,
    }
    serializer.collect_seq(tests.iter().map(|identity| Row { identity, reason: "changed-test" }))
}

pub(super) fn valid(proof: &Proof) -> bool {
    matches!(proof.runner.as_str(), "nextest" | "vitest" | "jest" | "playwright" | "node")
        && proof.consecutive_passes >= REQUIRED_PASSES
        && !proof.tests.is_empty()
        && proof.inactive.iter().all(|test| test.environment_gated)
        && proof.tests.iter().all(|test| !test.name.is_empty()
            && !test.path.is_empty() && !Path::new(&test.path).is_absolute()
            && Path::new(&test.path).components().all(|part|
                matches!(part, std::path::Component::Normal(_))))
}

pub(super) fn records(cas_root: &Path, repo: &Path, head: &str) -> Result<Vec<(PathBuf, CheckReceipt)>> {
    let repo = repo.canonicalize()?;
    let directory = receipt_path(cas_root, &repo, head).parent().context("receipt directory")?.to_owned();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() { continue; }
        let Ok(record) = serde_json::from_slice::<CheckReceipt>(&std::fs::read(entry.path())?) else { continue; };
        if record.repo == repo && (record.head == head || receipt_head_is_ancestor(&repo, &record.head, head)) {
            records.push((entry.path(), record));
        }
    }
    Ok(records)
}

pub fn missing(passing: &PassingTests<'_>, tests: &[Identity]) -> Vec<Identity> {
    if tests.is_empty() { return Vec::new(); }
    let covered = passing.records().iter()
        .filter_map(|(_, _, test)| test.stability.as_ref())
        .filter(|proof| valid(proof)).flat_map(|proof| proof.tests.iter().chain(&proof.inactive)).collect::<BTreeSet<_>>();
    tests.iter().filter(|test| !covered.contains(*test)).cloned().collect()
}

/// GH #2288: earlier five-pass proofs for these tests that this tip could not
/// carry, each with the changed proof inputs that voided it (`None`: its head
/// is not an ancestor, or the range is unreadable).
pub fn invalidated(passing: &PassingTests<'_>, tests: &[Identity]) -> Vec<(String, Option<Vec<String>>)> {
    let mut refused = passing.voided().iter()
        .filter(|(_, test, _)| test.stability.as_ref()
            .is_some_and(|proof| valid(proof) && proof.tests.iter().any(|test| tests.contains(test))))
        .map(|(head, _, inputs)| (head.clone(), inputs.clone())).collect::<Vec<_>>();
    refused.sort();
    refused.dedup();
    refused
}

/// Snapshot only evidence the normal park consumer accepts at this tip.
/// Admission still invalidates it before launching a possibly failing child.
pub(super) fn prior(passing: &PassingTests<'_>, tests: &[Identity]) -> Vec<(Proof, Option<batch::Evidence>)> {
    if tests.is_empty() { return Vec::new(); }
    passing.records().iter().filter_map(|(_, _, test)| Some((test.stability.as_ref()?, &test.batch)))
        .filter(|(proof, _)| proof.runner == "nextest" && valid(proof))
        .filter_map(|(proof, batch)| {
            let mut proof = proof.clone();
            proof.tests.retain(|test| tests.contains(test));
            (!proof.tests.is_empty()).then(|| (proof, batch.clone()))
        }).collect()
}

/// The one proof base park and the capped runner both diff from: the newest
/// `merge-base` of `head` with the target's remote-tracking ref, its local
/// ref, or the name itself. A queued successor's stale local ref must not
/// widen park's changed tests beyond what the runner (and the rebased
/// delivery) really changed (cas-69a0).
pub fn proof_base(repo: &Path, target: &str, head: &str) -> Result<String> {
    let mut best: Option<String> = None;
    let mut failure = None;
    for candidate in [format!("refs/remotes/origin/{target}"), format!("refs/heads/{target}"), target.to_owned()] {
        match git(repo, &["merge-base", &candidate, head]) {
            Ok(base) if best.as_deref().is_none_or(|held| held != base
                && git(repo, &["merge-base", "--is-ancestor", held, &base]).is_ok()) => best = Some(base),
            Ok(_) => {}
            Err(error) => failure = Some(error),
        }
    }
    match (best, failure) {
        (Some(base), _) => Ok(base),
        (None, Some(error)) => Err(error),
        (None, None) => bail!("no proof base for {target}"),
    }
}

/// Tests this delivery changed. Rust keeps its per-range ownership adapter,
/// intersected with the same surviving net changes the capped runner repeats. JavaScript
/// reads only the delivered head over the net diff from the scoped proof base
/// (`merge-base(target, head)`), so reverted edits, target content merged into
/// the lane and unparseable intermediate commits never count; with delivery
/// ranges, only lines blamed on the task's own commits count (foreign PR work
/// on the same branch stays out).
pub fn required(repo: &Path, head: &str, target: &str, paths: &[String],
    ranges: Option<&[(String, String)]>) -> Result<Vec<Identity>> {
    required_with_discovery(repo, head, target, paths, ranges, &mut rust::Discovery::default())
}

fn required_with_discovery(repo: &Path, head: &str, target: &str, paths: &[String],
    ranges: Option<&[(String, String)]>, discovery: &mut rust::Discovery) -> Result<Vec<Identity>> {
    let base = proof_base(repo, target, head)?;
    let fallback = [(base.clone(), head.to_owned())];
    let owned = ranges.map(|ranges| delivery_commits(repo, ranges)).transpose()?;
    let ranges = ranges.unwrap_or(&fallback);
    // Historical ranges establish ownership, not whether a test edit survived.
    // After integration, keep the attributed base rather than collapsing proof
    // onto the already-landed tip. Otherwise compare with the current target.
    let net_base = net_proof_base(&base, head, Some(ranges));
    let live = discovery.changed(repo, net_base, head, paths)?.into_iter()
        .map(|test| test.identity).collect::<BTreeSet<_>>();
    let mut required = BTreeSet::new();
    for (from, to) in ranges {
        required.extend(discovery.changed(repo, from, to, paths)?.into_iter()
            .map(|test| test.identity).filter(|identity| live.contains(identity)));
    }
    required.extend(super::javascript::changed_tests(repo, net_base, head, paths, owned.as_ref())?);
    Ok(required.into_iter().collect())
}

fn net_proof_base<'a>(base: &'a str, head: &str, ranges: Option<&'a [(String, String)]>) -> &'a str {
    if base == head { ranges.and_then(|ranges| ranges.first()).map_or(base, |(from, _)| from) } else { base }
}

fn delivery_commits(repo: &Path, ranges: &[(String, String)]) -> Result<BTreeSet<String>> {
    let mut commits = BTreeSet::new();
    for (from, to) in ranges {
        commits.extend(git(repo, &["rev-list", &format!("{from}..{to}")])?
            .lines().map(str::to_owned));
    }
    Ok(commits)
}

/// Classify each touched input independently. An uncertain input widens;
/// identified tests in other files still owe their normal stability proof.
pub fn requirements(repo: &Path, head: &str, target: &str, paths: &[String],
    ranges: Option<&[(String, String)]>) -> Result<(Vec<Identity>, Vec<super::widened::Scope>)> {
    let mut tests = BTreeSet::new();
    let mut widened = BTreeSet::new();
    let mut discovery = rust::Discovery::default();
    // GH #2329: a generated bundle (hub-web/dist, which the C-37 drift gate makes
    // a lane commit beside its source) runs no tests and owes no proof; the
    // source it was built from keeps its own.
    for path in paths.iter().filter(|path| (path.ends_with(".rs") || super::javascript::javascript(path))
        && !super::append_only_or_generated(path)) {
        match required_with_discovery(repo, head, target, std::slice::from_ref(path), ranges, &mut discovery) {
            Ok(selected) => tests.extend(selected),
            Err(error) => {
                if error.downcast_ref::<rust::MissingTest>().is_some() { return Err(error); }
                match super::widened::scope(repo, path) {
                    Some(scope) => {
                        eprintln!("Changed-test classification uncertain for {path} ({error:#}); widening to {scope:?}");
                        widened.insert(scope);
                    }
                    None => eprintln!("Changed-test classification uncertain for {path} ({error:#}); no capped run can select a test for it"),
                }
            }
        }
    }
    let mut catalogues = paths.iter().filter(|path| path.ends_with(".json")).peekable();
    if catalogues.peek().is_some() {
        let base = proof_base(repo, target, head).ok();
        let net_base = base.as_deref().map(|base| net_proof_base(base, head, ranges));
        for data in catalogues {
            for spec in super::javascript::catalogue_specs(repo, net_base, head, data)? {
                widened.insert(super::widened::Scope::File(spec));
            }
        }
    }
    Ok((tests.into_iter().collect(), widened.into_iter().collect()))
}

/// The command that proves these changed tests, one per runner (cas-1468).
/// A file whose runner is unknown gets each valid form as its own command.
pub fn rerun_commands(cas_root: &Path, repo: &Path, head: &str, tests: &[Identity]) -> Vec<String> {
    let command = |runner: &str, files: &str| format!(
        "`cas factory worker-check --cas-root {} -- {runner} {files}`", cas_root.display());
    // Files group by runner and by the config that lists them: Jest (GH #2058),
    // or a Playwright config other than the default (GH #2195).
    let mut known: BTreeMap<(&str, Option<String>), BTreeSet<&str>> = BTreeMap::new();
    let mut unknown = BTreeSet::new();
    let mut rust = false;
    // cas-fcb1: each changed Rust test's own crate, harness and exact name.
    let mut named: BTreeMap<(String, Option<String>), BTreeSet<&str>> = BTreeMap::new();
    let owners = rust::owners(repo, head, tests).unwrap_or_default();
    for test in tests {
        if test.path.ends_with(".rs") {
            match owners.get(test) {
                Some(selection) => { named.entry(selection.clone()).or_default().insert(test.name.as_str()); }
                None => rust = true,
            }
        } else if let Some(runner) = super::javascript::runner_hint(repo, &test.path) {
            let owner = match runner {
                "jest" => super::javascript::jest_owner(repo, &test.path),
                "playwright" => super::javascript::playwright_owner(repo, &test.path),
                _ => None,
            }.map(|config| config.display().to_string());
            known.entry((runner, owner)).or_default().insert(test.path.as_str());
        } else {
            unknown.insert(test.path.as_str());
        }
    }
    let mut commands: Vec<String> = known.into_iter().map(|((runner, config), files)| {
        let files = files.into_iter().collect::<Vec<_>>().join(" ");
        command(runner, &match config {
            Some(config) => format!("--config {config} {files}"),
            None => files,
        })
    }).collect();
    commands.extend(unknown.into_iter().map(|file| format!(
        "no runner config, dependency or local executable identifies {file}; run the one it uses: {}",
        ["jest", "vitest", "playwright"].map(|runner| command(runner, file)).join(" or "),
    )));
    commands.extend(named.into_iter().map(|((package, harness), names)| {
        let target = harness.map_or("--lib".to_owned(), |harness| format!("--test {harness}"));
        let filter = names.into_iter().map(|name| format!("test(={name})")).collect::<Vec<_>>().join(" | ");
        // cas-23114: the capped runner is the worker's only Cargo path (H-03
        // refuses raw cargo). cas-e751: it needs --cas-root.
        command(&format!("nextest run -p {package} {target} -E"), &format!("'{filter}'"))
    }));
    if rust {
        commands.push(command("nextest run -p <crate> --lib -E", "'test(<name>)'"));
    }
    commands
}

/// A failed rerun may not leave an earlier overlapping five-pass proof usable.
/// Only the rerun tests lose credit: a receipt that also covered other tests
/// keeps them under a receipt of their own (cas-69a0).
pub fn invalidate(cas_root: &Path, repo: &Path, head: &str, tests: &[Identity]) -> Result<Withdrawn> {
    let mut withdrawn = Vec::new();
    if tests.is_empty() { return Ok(withdrawn); }
    for (path, record) in records(cas_root, repo, head)? {
        let Some((proof, batch)) = record.test.and_then(|test| Some((test.stability?, test.batch))) else { continue };
        if !proof.tests.iter().chain(&proof.inactive).any(|test| tests.contains(test)) { continue; }
        let bytes = std::fs::read(&path)?;
        std::fs::remove_file(&path)?;
        withdrawn.push((path, Some(bytes)));
        let mut kept = proof;
        kept.tests.retain(|test| !tests.contains(test));
        kept.inactive.retain(|test| !tests.contains(test));
        if valid(&kept) { withdrawn.push(persist(cas_root, &record.repo, &record.head, kept, batch)?); }
    }
    Ok(withdrawn)
}

/// Non-Rust adapters use the same envelope without claiming Rust crate proof.
/// The caller holds the worker lane and capped admission through execution.
pub fn record(cas_root: &Path, repo: &Path, head: &str, proof: Proof) -> Result<()> {
    record_with_batch(cas_root, repo, head, proof, None)
}

/// [`record`] for a proof a batch candidate produced, which stays one.
pub(super) fn record_with_batch(cas_root: &Path, repo: &Path, head: &str, proof: Proof, batch: Option<batch::Evidence>) -> Result<()> {
    if clean_head(repo)? != head || !valid(&proof) {
        bail!("STABILITY_PROOF_INVALID: clean exact tip and nonempty passing test identities required");
    }
    persist(cas_root, &repo.canonicalize()?, head, proof, batch)?;
    Ok(())
}

/// Writes the receipt; returns its path and the bytes it replaced.
fn persist(cas_root: &Path, repo: &Path, head: &str, mut proof: Proof, batch: Option<batch::Evidence>) -> Result<(PathBuf, Option<Vec<u8>>)> {
    proof.tests.sort();
    proof.tests.dedup();
    let mut identity = serde_json::to_vec(&proof.tests)?;
    if let Some(batch) = &batch { identity.extend(serde_json::to_vec(batch)?); }
    let key = hex::encode(Sha256::digest(identity));
    let selection = TargetedTest { package: proof.runner.clone(), harness: None,
        filter: format!("test(stability_{key})") };
    let path = test_receipt_path(cas_root, repo, head, &selection);
    let receipt = CheckReceipt {
        no_default_features: false, target: None,
        workspace: None, ran: None, batch: None,
        head: head.into(), repo: repo.to_path_buf(), packages: Vec::new(),
        test: Some(TestReceipt { filter: selection.filter, harness: None,
            workspace: None, ran: None, requested: None,
            count: proof.tests.len() as u64, stability: Some(proof), widened: None, selected_log: None,
            host_path_opt_out: None, supervisor_recorded: None, batch }),
    };
    std::fs::create_dir_all(path.parent().context("receipt directory")?)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("receipt directory")?)?;
    use std::io::Write;
    file.write_all(&serde_json::to_vec(&receipt)?)?;
    let earlier = std::fs::read(&path).ok();
    file.persist(&path)?;
    Ok((path, earlier))
}
