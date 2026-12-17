use super::integration::{Application, DeliveryEvidence};
use super::{ancestor, commit};
use crate::config::{Config, QaConfig};
use crate::delivery_identity::{changed_paths, merged_tree};
use crate::git_evidence::git_text;
use crate::qa_evidence::{BATCH_JOURNEY_REPORT, BATCH_SWEEP_FLAGS, BATCH_VISUAL_REPORT, BatchVisualCapture, batch_matrix, missing_frame, walk_state};
use crate::qa_ledger::{Report, Row, Verdict, evidence_cell_path};
use crate::store::open_task_store;
use cas_store::{ProductionCandidate, ProductionCarry};
use cas_types::Task;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn branch(root: &Path, repo: &Path) -> Option<String> {
    branch_with(&*Application, root, repo)
}

fn branch_with<E: DeliveryEvidence + ?Sized>(evidence: &E, root: &Path, repo: &Path) -> Option<String> {
    let default = evidence.default_branch(repo).ok()?;
    Config::configured_epic_base_branch(repo)
        .or_else(|| Config::load(root).ok()?.factory().epic_base_branch)
        .is_none_or(|target| target == default)
        .then_some(default)
}

/// The rendered paths a delivery owes visual evidence for, with the QA config that named
/// them; `None` when it owes none.
fn rendered_paths(
    root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str,
) -> Result<Option<(QaConfig, Vec<String>)>, String> {
    let qa = Config::load(root).map_err(|error| error.to_string())?.qa();
    let paths = delivery_paths(root, repo, task, anchor, target)?;
    if !crate::qa_pass::owes_visual_evidence(task, &qa, &paths) {
        return Ok(None);
    }
    let rendered = crate::qa_pass::rendered_surface_paths(&qa, &paths);
    Ok(Some((qa, rendered)))
}

/// Whether `task`'s delivery onto `target` changed a rendered surface; unresolvable reads false.
pub fn is_rendered_delivery(root: &Path, repo: &Path, task: &Task, target: &str) -> bool {
    super::resolved_delivery_anchor(repo, task, target)
        .is_some_and(|anchor| rendered_paths(root, repo, task, &anchor, target).is_ok_and(|paths| paths.is_some()))
}

/// The journeys the batch walk sweeps for the rendered `paths` at `assembled`, each with its
/// step count: the candidate registry's live `main_journeys` that have a rendered entry.
/// A journey the legacy selector selects keeps its place without matching an owner glob.
pub(super) fn walk_journeys(repo: &Path, qa: &QaConfig, assembled: &str, paths: &[String]) -> Result<Vec<(String, usize)>, String> {
    let changes: Vec<crate::qa_impact::Change> = paths.iter().map(|path| crate::qa_impact::Change::modified(path.as_str())).collect();
    let impact = crate::qa_impact::analyze(repo, qa, &changes, None, Some(assembled)).map_err(|error| format!("{error:#}"))?;
    Ok(impact.journeys.into_iter()
        .filter(|journey| (journey.main || matches!(journey.kind.as_deref(), Some("email" | "notification"))) && journey.status == "live"
            && journey.entry.as_ref().is_some_and(|entry| entry.url.starts_with('/') || entry.url.contains("://")))
        .map(|journey| (journey.id, journey.steps.len().max(1)))
        .collect())
}

pub fn rendered_journeys(
    root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str, assembled: &str,
) -> Result<Option<Vec<(String, usize)>>, String> {
    let Some((qa, rendered)) = rendered_paths(root, repo, task, anchor, target)? else { return Ok(None) };
    walk_journeys(repo, &qa, assembled, &rendered).map(Some)
}

pub(super) fn delivery_paths(
    root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str,
) -> Result<Vec<String>, String> {
    delivery_paths_with(&*Application, root, repo, task, anchor, target)
}

fn delivery_paths_with<E: DeliveryEvidence + ?Sized>(
    evidence: &E, root: &Path, repo: &Path, task: &Task, anchor: &str, target: &str,
) -> Result<Vec<String>, String> {
    let history = crate::store::open_agent_store(root).map_err(|error| error.to_string())?
        .get_lease_history(&task.id, None)
        .map_err(|error| error.to_string())?;
    Ok(match evidence.qa_paths(repo, target, &history, task, anchor) {
        Some(paths) => paths,
        None => crate::qa_evidence::content_paths(repo, &format!("{anchor}^1"), anchor)?,
    })
}

/// The production branch a delivery's QA is still deferred to: it has a deferral and has not landed
/// there. A release walk (`release_walk`, `qa.visual_gate=release`) also owes one that landed
/// without a walk of a production candidate.
fn deferred_branch(root: &Path, repo: &Path, task: &Task, anchor: &str, release_walk: bool) -> Result<Option<String>, String> {
    let Some(branch) = branch(root, repo) else { return Ok(None) };
    let deferred = cas_store::has_qa_batch_deferral(root, &task.id).map_err(|error| error.to_string())?
        && (super::integration_state(repo, anchor, &branch) != Some(true)
            || (release_walk && landed_owes_release(root, repo, &task.id, anchor, &branch)?));
    Ok(deferred.then_some(branch))
}

/// Whether the delivery at `anchor`, already on production `branch`, still owes the release walk.
fn landed_owes_release(root: &Path, repo: &Path, id: &str, anchor: &str, branch: &str) -> Result<bool, String> {
    let Some(project) = crate::cloud::resolve_canonical_id(root).filter(|_| release_owns_visual(root)) else { return Ok(false) };
    let Some(tip) = commit(repo, &format!("refs/remotes/origin/{branch}")).or_else(|| commit(repo, &format!("refs/heads/{branch}"))) else {
        return Ok(false);
    };
    release_owes(root, repo, &project, id, anchor, last_tag(repo, &tip).as_deref())
}

fn recording_candidate<E: DeliveryEvidence + ?Sized>(
    evidence: &E,
    root: &Path, repo: &Path, task: &Task, anchor: &str, head: &str, release_walk: bool,
) -> Result<Option<(ProductionCandidate, Vec<(String, usize)>, Option<ProductionCarry>)>, String> {
    let Some(branch) = deferred_branch(root, repo, task, anchor, release_walk)? else { return Ok(None) };
    let unresolved = || format!("PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED candidate_sha={head}");
    let base = commit(repo, &format!("refs/remotes/origin/{branch}"))
        .or_else(|| commit(repo, &format!("refs/heads/{branch}")))
        .ok_or_else(unresolved)?;
    let lacks = || format!("{} — candidate {head} does not contain origin/{branch} {base}; merge it into the source branch and re-walk", unresolved());
    let Some(journeys) = rendered_journeys(root, repo, task, anchor, &branch, head)? else { return Ok(None) };
    let tree = git_text(repo, &["rev-parse", &format!("{head}^{{tree}}")]).ok_or_else(unresolved)?;
    let parents = git_text(repo, &["show", "-s", "--format=%P", head]).ok_or_else(unresolved)?;
    let parents: Vec<_> = parents.split_ascii_whitespace().collect();
    let prepared = git_text(repo, &["show", "-s", "--format=%s", head])
        .is_some_and(|subject| evidence.is_candidate_subject(&subject));
    let fork = (!prepared).then(|| git_text(repo, &["merge-base", &base, head])).flatten();
    let (walked, source) = match parents.as_slice() {
        // Production moved after this candidate was prepared: its first parent is the base it walked.
        [first, second] if prepared && (*first == base || ancestor(repo, first, &base) == Some(true)) => (*first, *second),
        _ if !prepared && (ancestor(repo, &base, head) == Some(true) || merging_changes_no_tree(repo, &base, head, &tree)) => {
            (base.as_str(), head)
        }
        _ => match fork.as_deref() {
            Some(fork) => (fork, head),
            None => return Err(lacks()),
        },
    };
    let carry = if walked == base { None } else {
        let cause = || if prepared { unresolved() } else { lacks() };
        let qa = Config::load(root).map_err(|_| unresolved())?.qa();
        let rebuilt = evidence.prepared_tree(repo, &base, source);
        let (previous, current) = match rebuilt {
            Some(current) => (tree.clone(), current),
            // Without a new prepared tree, check the base's contribution. Merge admission
            // still compares the receipt with the actual regenerated tree before publication.
            None => (merged_tree(repo, walked, source).ok_or_else(cause)?,
                merged_tree(repo, &base, source).ok_or_else(cause)?),
        };
        let drifted = rendered_drift(repo, &qa, &previous, &current, true).ok_or_else(cause)?;
        if !drifted.is_empty() {
            return Err(format!("{} walked_base_sha={walked} drifted_paths={}", cause(), drifted.join(",")));
        }
        let moved = changed_paths(repo, walked, &base).ok_or_else(cause)?.len();
        Some(ProductionCarry { base_sha: base.clone(), changed_paths: moved, built_sha: None })
    };
    Ok(Some((ProductionCandidate { base_sha: walked.into(), source_sha: source.into(), tree }, journeys, carry)))
}

/// A release branch cut before main's merge commit landed holds main's tree without that commit:
/// merging main changes nothing, so the walked tree is exactly what lands.
fn merging_changes_no_tree(repo: &Path, base: &str, head: &str, tree: &str) -> bool {
    merge_tree_candidate(repo, base, head).is_ok_and(|merged| merged.tree == tree)
}

const COMMANDER_DIST: &str = "hub-web/dist";

/// The committed built-asset directory a walk is bound to: the project's `qa.asset_root`, else
/// Cassy's own Commander bundle.
fn asset_root(qa: &QaConfig) -> &str {
    Some(qa.asset_root.trim().trim_end_matches('/')).filter(|root| !root.is_empty()).unwrap_or(COMMANDER_DIST)
}

/// Git hashes the entire published bundle, including lazy chunks and static assets. A tree that
/// commits none has the empty identity: its walk is bound by `ProductionCandidate::tree` and
/// by rendered-path drift.
fn asset_hash(repo: &Path, qa: &QaConfig, tree: &str) -> Option<String> {
    git_text(repo, &["ls-tree", "-d", "--object-only", tree, "--", asset_root(qa)])
}

/// The id of the one rule for a walk journey's evidence. The merge refusal, `cas qa ledger check`
/// and the verifier's walk review all carry it as `walk_journey_evidence=<id>`, so they cannot drift
/// into different forms; `Walk::validate` is the single place that enforces it.
pub const JOURNEY_EVIDENCE_ID: &str = "native_or_sweep";

/// The rule `JOURNEY_EVIDENCE_ID` names, in the words every surface shows a walker or verifier.
pub fn journey_evidence_rule() -> String {
    format!("walk_journey_evidence={JOURNEY_EVIDENCE_ID}: each walk_journeys entry is a PASS row whose id is the journey and \
        whose evidence is a capture of that journey from one of two sources. NATIVE: the project's journey runner (journey-eval) \
        run on this candidate into the ledger directory; its `{BATCH_JOURNEY_REPORT}` and `journeys/` captures record passing native \
        tests, this build and the entry assets the base sweep observed (the runner serves from its own origin; the build binds it), \
        and the capture's cell is the journey's page plus `[step-N]`. It is the only source for a journey that needs live hub \
        state, which a mocked-HTTP sweep cannot reach. SWEEP: the journey's own `runVisualQa` call (the walk_matrix arrays; states \
        step-1 to step-<the journey's registry steps>) into walk/<journey>/visual-qa on the same served origin and build as the \
        base sweep. A base-sweep frame, a capture from another build, or a row whose id is another journey is not journey evidence. \
        FALLBACK: each walk_fallbacks entry is a rendered delivery that selects no walk_journeys entry; it owes its own PASS row, whose id \
        is that delivery's task id, citing a capture the base sweep lists (a page that renders the change; its cell is free text). \
        A PASS row of any other id does not stand in for it.")
}

/// What a walk of some deliveries owes: the rendered journeys they select, each with its registry
/// step count, and the deliveries that select none, each of which owes a changed-state cell of its own.
#[derive(Default)]
pub(super) struct Owed {
    pub(super) journeys: BTreeMap<String, usize>,
    pub(super) fallbacks: BTreeSet<String>,
}

impl Owed {
    fn add(&mut self, delivery: &str, journeys: Vec<(String, usize)>) {
        if journeys.is_empty() {
            self.fallbacks.insert(delivery.to_owned());
        }
        self.journeys.extend(journeys);
    }
}

/// The required walk's build, asset identity, and evidence fields.
fn requirements(head: &str, qa: &QaConfig, assets: Option<&str>, owed: Option<&Owed>) -> String {
    let list = |ids: Option<Vec<&str>>| match ids {
        None => "unresolved".to_owned(),
        Some(ids) if ids.is_empty() => "none".to_owned(),
        Some(ids) => ids.join(","),
    };
    let journeys = list(owed.map(|owed| owed.journeys.keys().map(String::as_str).collect()));
    let fallbacks = list(owed.map(|owed| owed.fallbacks.iter().map(String::as_str).collect()));
    // The root is named only when it bound something or the project configured it.
    let root = match (assets, qa.asset_root.trim()) {
        (Some(""), "") => String::new(),
        _ => format!(" walk_asset_root={}", asset_root(qa)),
    };
    let assets = match assets {
        Some("") => "none",
        Some(hash) => hash,
        None => "unresolved",
    };
    format!("walk_build={head} walk_asset_hash={assets}{root} walk_bundle={BATCH_VISUAL_REPORT} walk_sweep={} walk_matrix={} walk_journeys={journeys} walk_fallbacks={fallbacks} walk_journey_evidence={JOURNEY_EVIDENCE_ID}",
        BATCH_SWEEP_FLAGS.replace(' ', ","), batch_matrix())
}

/// The walk a ledger records for a production candidate: the candidate and what its covered
/// deliveries owe (`Owed`). `verification action=batch_receipt`
/// and `cas qa ledger check` both build and validate it here, so they refuse the same ledgers.
#[derive(Default)]
pub struct Walk {
    pub(super) candidate: Option<(ProductionCandidate, PathBuf)>,
    pub(super) carry: Option<ProductionCarry>,
    pub(super) owed: Owed,
    pub(super) template_journeys: BTreeSet<String>,
    /// Deliveries `cover` found no candidate for in an ordinary receipt: `validate` walks the landed ones that still owe the release walk once the receipt bears a candidate.
    pub(super) uncovered: Vec<(Task, PathBuf, String, String)>,
}

pub(super) struct ValidatedWalk {
    pub candidate: ProductionCandidate,
    pub asset_hash: String,
    pub carry: Option<ProductionCarry>,
}

impl Walk {
    /// `release_walk`: the receipt is a release walk's, which stands for the deliveries landed on production that it owes.
    pub(super) fn cover(&mut self, root: &Path, repo: &Path, task: &Task, anchor: &str, head: &str, release_walk: bool) -> Result<(), String> {
        let Some((candidate, journeys, carry)) = recording_candidate(&*Application, root, repo, task, anchor, head, release_walk)? else {
            if !release_walk {
                self.uncovered.push((task.clone(), repo.to_path_buf(), anchor.to_owned(), head.to_owned()));
            }
            return Ok(());
        };
        if self.candidate.as_ref().is_some_and(|(existing, _)| existing != &candidate) {
            return Err(format!("PRODUCTION_BATCH_QA_BUILD_MISMATCH candidate_sha={head}"));
        }
        self.candidate = Some((candidate, repo.to_path_buf()));
        self.carry = carry;
        self.owed.add(&task.id, journeys);
        let qa = Config::load(root).map_err(|error| error.to_string())?.qa();
        let target = branch(root, repo).ok_or("no production branch")?;
        let paths = delivery_paths(root, repo, task, anchor, &target)?;
        self.template_journeys.extend(super::templates::selected(repo, &qa, &paths, head).unwrap_or_default()
            .into_iter().map(|journey| journey.id));
        Ok(())
    }

    /// The candidate, assets and carry a strict production ledger attests: a base sweep of the
    /// walk matrix with a PASS row citing one of its frames, one such row of its own (id: the task
    /// id) for each delivery that selects no journey, and for each affected journey its own
    /// sweep (`walk/<journey>/`) of the matrix at states `step-1..step-<steps>` with a PASS row for
    /// the journey citing one of its frames. A passing native journey may supply its own frame
    /// instead, bound to the same candidate and observed entry assets. Every route sweep came
    /// from one served candidate.
    pub(super) fn validate(
        mut self, root: &Path, head: &str, body: &str, ledger: &Path, report: &Report,
    ) -> Result<Option<ValidatedWalk>, String> {
        // A receipt bearing a candidate stands for every delivery it lists: a landed one that still
        // owes the release walk is held to the same rules, so listing it cannot discharge it unwalked.
        if self.candidate.is_some() {
            for (task, repo, anchor, built) in std::mem::take(&mut self.uncovered) {
                self.cover(root, &repo, &task, &anchor, &built, true)?;
            }
        }
        let Some((candidate, repo)) = self.candidate else { return Ok(None) };
        // The receipt's own refusal, so the ledger check cannot approve a ledger the receipt refuses.
        if let Some(refusal) = report.fail_cells_refusal() {
            return Err(refusal);
        }
        let qa = Config::load(root).map_err(|error| error.to_string())?.qa();
        let assets = asset_hash(&repo, &qa, &candidate.tree);
        let required = requirements(head, &qa, assets.as_deref(), Some(&self.owed));
        let mut builds = body.lines().filter_map(|line| line.strip_prefix("build: ")).map(str::trim);
        let mismatch = || format!("PRODUCTION_BATCH_QA_BUILD_MISMATCH candidate_sha={head} {required}");
        let (Some(built), None) = (builds.next(), builds.next()) else { return Err(mismatch()) };
        if built != head {
            if commit(&repo, built).as_deref() != Some(built) || ancestor(&repo, built, head) != Some(true) {
                return Err(mismatch());
            }
            let drifted = rendered_drift(&repo, &qa, built, head, false).ok_or_else(mismatch)?;
            if !drifted.is_empty() {
                return Err(format!("{} walked_build={built} drifted_paths={}", mismatch(), drifted.join(",")));
            }
            let moved = changed_paths(&repo, built, head).ok_or_else(mismatch)?.len();
            let carried = self.carry.take().unwrap_or(ProductionCarry { base_sha: candidate.base_sha.clone(), changed_paths: 0, built_sha: None });
            self.carry = Some(ProductionCarry { changed_paths: carried.changed_paths + moved, built_sha: Some(built.into()), ..carried });
        }
        let refused = |problem: String| format!("PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED candidate_sha={head} {required} — {problem}");
        let asset_hash = assets.ok_or_else(|| refused("cannot read the candidate asset tree".into()))?;
        let dir = ledger.parent().ok_or("ledger has no directory")?.canonicalize().map_err(|error| refused(error.to_string()))?;
        let not_before = crate::qa_evidence::committer_time(&repo, built).ok_or_else(|| refused("cannot read the candidate commit time".into()))?;
        let swept = |sweep_dir: &Path, states: &[Option<String>], templates_only: bool| -> Result<crate::qa_evidence::BatchSweep, String> {
            let sweep = crate::qa_evidence::batch_visual_evidence(sweep_dir, not_before, built, Some(&candidate.base_sha), &repo, &qa.registry.path).map_err(&refused)?;
            match if templates_only && sweep.template_only { None } else { missing_frame(&sweep.captures, states) } {
                Some(frame) => Err(refused(format!("the sweep in {} has no readable frame at {frame}; the walk matrix is {}", sweep_dir.display(), batch_matrix()))),
                None => Ok(sweep),
            }
        };
        let base = swept(&dir, &[None], self.owed.journeys.keys().all(|id| self.template_journeys.contains(id)))?;
        let cells = passing_rows(&dir, report, &base.captures);
        if let Some(delivery) = self.owed.fallbacks.iter().find(|delivery| !cells.contains(&delivery.as_str())) {
            let rows: Vec<String> = report.rows.iter().filter(|row| row.id == *delivery)
                .filter_map(|row| row_miss(&dir, row, &base.captures).map(|miss| format!("line{}:{miss}", row.line)))
                .collect();
            let rows = if rows.is_empty() { "none".to_owned() } else { rows.join(",") };
            return Err(refused(format!("walk_fallback_missing={delivery} walk_fallback_rows={rows} (this delivery selects no walk journey and has no PASS row of its own citing a capture listed in this candidate's base sweep with the same bytes). {}", journey_evidence_rule())));
        }
        if cells.is_empty() {
            return Err(refused("at least one PASS row must cite a capture of the changed state from this candidate's browser run".into()));
        }
        let native = if self.owed.journeys.keys().any(|id| !self.template_journeys.contains(id)) {
            crate::qa_evidence::batch_journey_captures(&dir, not_before, built).map_err(&refused)?
        } else { Vec::new() };
        for (journey, steps) in &self.owed.journeys {
            if self.template_journeys.contains(journey) { continue; }
            if native.iter().any(|(id, capture)| id == journey
                && passing_rows(&dir, report, std::slice::from_ref(capture)).contains(&journey.as_str())) { continue; }
            if !journey.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
                return Err(refused(format!("journey {journey} cannot name a sweep directory")));
            }
            let sweep_dir = dir.join("walk").join(journey).canonicalize()
                .map_err(|_| refused(format!("journey {journey} has no sweep in walk/{journey}/{BATCH_VISUAL_REPORT}")))?;
            let states: Vec<Option<String>> = (1..=*steps).map(|step| Some(walk_state(step))).collect();
            let sweep = swept(&sweep_dir, &states, false)?;
            if sweep.served != base.served {
                return Err(format!("PRODUCTION_BATCH_QA_BUILD_MISMATCH candidate_sha={head} {required} — walk/{journey} ran on {}, the base sweep on {}", sweep.served, base.served));
            }
            if !passing_rows(&dir, report, &sweep.captures).contains(&journey.as_str()) {
                return Err(refused(format!("journey {journey} has no PASS row with its own evidence. {}", journey_evidence_rule())));
            }
        }
        Ok(Some(ValidatedWalk { candidate, asset_hash, carry: self.carry }))
    }
}

/// Why `row` is not a PASS citing a readable frame of `captures` (`None` when it is). The cited
/// file, listed in the sweep with the same bytes, binds a row; the cell column is the walker's
/// label for it, not the sweep's page id (cas-4fc9).
fn row_miss(dir: &Path, row: &Row, captures: &[BatchVisualCapture]) -> Option<&'static str> {
    if row.verdict != Verdict::Pass {
        return Some("not_pass");
    }
    let Some(path) = evidence_cell_path(dir, &row.evidence_path) else { return Some("evidence_missing") };
    match captures.iter().find(|shot| shot.path == path) {
        None => Some("capture_not_in_sweep"),
        Some(shot) if !crate::qa_ledger::capture_matches(&path, &shot.sha256) => Some("capture_bytes_differ"),
        Some(_) => None,
    }
}

/// The ids of the PASS rows citing a readable frame of `captures`.
fn passing_rows<'a>(dir: &Path, report: &'a Report, captures: &[BatchVisualCapture]) -> Vec<&'a str> {
    report.rows.iter()
        .filter(|row| row_miss(dir, row, captures).is_none())
        .map(|row| row.id.as_str())
        .collect()
}

/// `cas qa ledger check --task <owner>`: the refusal `batch_receipt` would return for the
/// production candidate this ledger's `build:` names, before the ledger is published.
pub fn check_ledger(root: &Path, owner: &Task, ledger: &Path, report: &Report) -> Result<(), String> {
    // An unreadable ledger is already the ledger check's own diagnostic.
    let Ok(ledger) = ledger.canonicalize() else { return Ok(()) };
    let Ok(body) = std::fs::read_to_string(&ledger) else { return Ok(()) };
    let head = body.lines().find_map(|line| line.strip_prefix("build: ")).map(str::trim).filter(|head| !head.is_empty());
    let covers = report.covers.clone().unwrap_or_else(|| vec![owner.id.clone()]);
    // A scope the receipt cannot resolve is the receipt's refusal, not a defect in this ledger.
    let walked = if covers == [owner.id.as_str()] { head.and_then(|head| walked_scope(root, owner, head).ok().flatten()) } else { None };
    let tasks = open_task_store(root).map_err(|error| error.to_string())?;
    let mut walk = Walk::default();
    // A delivery the receipt refuses before it reaches the walk rules is not judged here.
    for id in walked.as_ref().unwrap_or(&covers) {
        let Ok(task) = tasks.get(id) else { continue };
        let Ok((repo, target)) = super::task_context(root, &task) else { continue };
        let Some(anchor) = super::resolved_delivery_anchor(&repo, &task, &target) else { continue };
        let Some(head) = head else {
            // Without `build:` no candidate can be named, so the walk a rendered deferred delivery owes cannot be attested.
            if let Some(branch) = deferred_branch(root, &repo, &task, &anchor, false)?
                && rendered_paths(root, &repo, &task, &anchor, &branch)?.is_some()
            {
                return Err(format!("PRODUCTION_BATCH_QA_BUILD_MISMATCH candidate_sha=none — the ledger has no `build:` naming the \
                    candidate it walked, and {id} owes a production walk"));
            }
            continue;
        };
        let Some(staging) = commit(&repo, head) else { continue };
        if ancestor(&repo, &anchor, &staging) == Some(true) {
            walk.cover(root, &repo, &task, &anchor, &staging, walked.is_some())?;
        }
    }
    match head {
        Some(head) => walk.validate(root, head, &body, &ledger, report).map(drop),
        None => Ok(()),
    }
}

/// What the deliveries in `scope` owe a walk at `head`: its sweeps and changed-state cells.
fn scope_owed(root: &Path, repo: &Path, scope: &[(String, String)], head: &str) -> Result<Owed, String> {
    let branch = branch(root, repo).ok_or("no production branch")?;
    let tasks = open_task_store(root).map_err(|error| error.to_string())?;
    let mut owed = Owed::default();
    for (id, anchor) in scope {
        let task = tasks.get(id).map_err(|error| error.to_string())?;
        if let Some(journeys) = rendered_journeys(root, repo, &task, anchor, &branch, head)? {
            owed.add(id, journeys);
        }
    }
    Ok(owed)
}

pub fn affected(
    root: &Path, repo: &Path, target: &str, base: &str, source: &str,
) -> Result<Vec<(String, String)>, String> {
    let target = target.strip_prefix("refs/heads/").unwrap_or(target);
    let target = target.strip_prefix("origin/").unwrap_or(target);
    if branch(root, repo).as_deref() != Some(target) {
        return Ok(Vec::new());
    }
    affected_deliveries(root, repo, target, base, source)
}

/// `qa.visual_gate=release`: the release walk, not each delivery's merge, checks rendered changes.
pub fn release_owns_visual(root: &Path) -> bool {
    Config::load(root).is_ok_and(|config| config.qa().visual_gate == crate::config::QaVisualGate::Release)
}

/// The commit of the last tag `base` descends from; `None` before the repository's first release.
fn last_tag(repo: &Path, base: &str) -> Option<String> {
    git_text(repo, &["describe", "--tags", "--abbrev=0", base]).and_then(|tag| commit(repo, tag.trim()))
}

/// Whether the delivery at `anchor`, landed on production, still owes the release walk its visual
/// check: it landed after the release tag `since` (every landed delivery, before the first
/// release) and no walk of a production candidate names it. A receipt that validated no candidate
/// saw no sweep, so it discharges nothing.
fn release_owes(root: &Path, repo: &Path, project: &str, id: &str, anchor: &str, since: Option<&str>) -> Result<bool, String> {
    if let Some(tag) = since
        && ancestor(repo, anchor, tag).ok_or_else(|| format!("cannot resolve delivery {id} at {tag}"))?
    {
        return Ok(false);
    }
    Ok(!cas_store::qa_batch_receipts_for_task(root, project, id)
        .map_err(|error| error.to_string())?
        .iter().any(|receipt| receipt.production_candidate.is_some() && receipt.task_heads.get(id).map(String::as_str) == Some(anchor)))
}

/// The deliveries a release candidate's walk covers. Under `qa.visual_gate=release` this adds
/// each rendered delivery that landed since the base's last tag, or ever before the first
/// release, without a walk of its own, since its merge owed none.
pub fn release_deliveries(
    root: &Path, repo: &Path, target: &str, base: &str, source: &str,
) -> Result<Vec<(String, String)>, String> {
    scoped_deliveries(&*Application, root, repo, target, base, source, release_owns_visual(root))
}

pub fn affected_deliveries(
    root: &Path, repo: &Path, target: &str, base: &str, source: &str,
) -> Result<Vec<(String, String)>, String> {
    scoped_deliveries(&*Application, root, repo, target, base, source, false)
}

fn scoped_deliveries<E: DeliveryEvidence + ?Sized>(
    evidence: &E,
    root: &Path, repo: &Path, target: &str, base: &str, source: &str, release: bool,
) -> Result<Vec<(String, String)>, String> {
    let deferred = cas_store::production_qa_batch_deferrals(root).map_err(|error| error.to_string())?;
    if deferred.is_empty() {
        return Ok(Vec::new());
    }
    let project = crate::cloud::resolve_canonical_id(root).ok_or("project identity unavailable")?;
    let store = open_task_store(root).map_err(|error| error.to_string())?;
    let since = release.then(|| last_tag(repo, base)).flatten();
    let mut deliveries = Vec::new();
    for id in deferred {
        let task = store.get(&id).map_err(|error| error.to_string())?;
        if !evidence.owns_task(&task, root, Some(&project)) {
            continue;
        }
        let Some(anchor) = super::resolved_delivery_anchor(repo, &task, target) else { continue };
        let reachability = |head| ancestor(repo, &anchor, head)
            .ok_or_else(|| format!("cannot resolve delivery {} at {head}", task.id));
        if !reachability(source)? {
            continue;
        }
        let owed = !reachability(base)? || (release && release_owes(root, repo, &project, &id, &anchor, since.as_deref())?);
        if owed && rendered_paths(root, repo, &task, &anchor, target)?.is_some() && !gated_before_merge(root, repo, &id, &anchor)? {
            deliveries.push((id, anchor));
        }
    }
    Ok(deliveries)
}

fn gated_before_merge(root: &Path, repo: &Path, id: &str, anchor: &str) -> Result<bool, String> {
    Ok(cas_store::satisfying_qa_passes(root, id).map_err(|error| error.to_string())?
        .iter().any(|pass| commit(repo, &pass.bound_head).as_deref() == Some(anchor)))
}

pub fn admit(
    root: &Path, repo: &Path, target: &str, candidate: &ProductionCandidate,
    candidate_sha: Option<&str>, waiver_task: Option<&str>,
) -> Result<(), String> {
    let named = candidate_sha.unwrap_or(&candidate.source_sha);
    let scope = affected(root, repo, target, &candidate.base_sha, &candidate.source_sha)
        .map_err(|error| format!("PRODUCTION_BATCH_QA_SCOPE_UNRESOLVED candidate_sha={named}: {error}"))?;
    admit_scoped(root, repo, candidate, candidate_sha, waiver_task, &scope).map_err(String::from)
}

/// Compare the assembled trees saved in the receipt and the current candidate.
fn rendered_drift(repo: &Path, qa: &QaConfig, walked: &str, current: &str, registry: bool) -> Option<Vec<String>> {
    let paths = changed_paths(repo, walked, current)?;
    let mut rendered = crate::qa_pass::rendered_surface_paths(qa, &paths);
    if registry {
        rendered.extend(paths.into_iter().filter(|path| crate::qa_registry::is_registry_input(&qa.registry.path, path)));
    }
    if asset_hash(repo, qa, walked)? != asset_hash(repo, qa, current)? {
        rendered.push(asset_root(qa).into());
    }
    Some(rendered)
}

fn receipt_drift(repo: &Path, qa: &QaConfig, receipt: &cas_store::QaBatchReceipt, base: &str, tree: &str) -> Option<Vec<String>> {
    let walked = receipt.production_candidate.as_ref()?;
    let walked_assets = receipt.production_asset_hash.clone().or_else(|| asset_hash(repo, qa, &walked.tree))?;
    if walked_assets != asset_hash(repo, qa, tree)? {
        return Some(vec![asset_root(qa).into()]);
    }
    let paths = changed_paths(repo, &walked.tree, tree).or_else(|| {
        // An imported receipt can outlive its candidate tree. The saved asset hash
        // still binds the bundle, and both bases can be checked for other rendered drift.
        let previous = merged_tree(repo, &walked.base_sha, &walked.source_sha)?;
        let current = merged_tree(repo, base, &walked.source_sha)?;
        changed_paths(repo, &previous, &current)
    })?;
    Some(crate::qa_pass::rendered_surface_paths(qa, &paths))
}

/// The structured reason a merge refusal carries when no walk, receipt or
/// waiver covers the production candidate (cas-38c3).
pub const QA_REQUIRED_REASON: &str = "production_batch_qa_required";

/// Why [`admit_scoped`] refused a production candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmitRefusal {
    /// No walk, receipt or waiver covers the candidate; the message says how to supply one.
    WalkRequired(String),
    /// Admission could not be evaluated.
    Unavailable(String),
}

impl AdmitRefusal {
    /// The structured hold reason, when the refusal is a walk to staff.
    pub fn reason(&self) -> Option<&'static str> {
        matches!(self, Self::WalkRequired(_)).then_some(QA_REQUIRED_REASON)
    }
}

impl From<AdmitRefusal> for String {
    fn from(refusal: AdmitRefusal) -> Self {
        match refusal { AdmitRefusal::WalkRequired(message) | AdmitRefusal::Unavailable(message) => message }
    }
}

impl From<String> for AdmitRefusal {
    fn from(message: String) -> Self { Self::Unavailable(message) }
}

impl From<&str> for AdmitRefusal {
    fn from(message: &str) -> Self { Self::Unavailable(message.to_string()) }
}

// gate-audit[has_production_waiver]: selector Revalidates the production waiver already issued and logged for this exact source, or for each carried delivery at its own tip, carried across a target that only moved forward under an unchanged delivery diff; does not issue a new waiver.
pub fn admit_scoped(
    root: &Path, repo: &Path, candidate: &ProductionCandidate, candidate_sha: Option<&str>, waiver_task: Option<&str>,
    scope: &[(String, String)],
) -> Result<(), AdmitRefusal> {
    if scope.is_empty() {
        return Ok(());
    }
    // A raw merge names no task: each delivery it carries is waived at its own tip.
    let waived = match waiver_task {
        Some(id) => crate::qa_pass::sync::has_production_waiver(root, repo, id, candidate, None)?,
        None => scope.iter().all(|(id, tip)|
            crate::qa_pass::sync::has_production_waiver(root, repo, id, candidate, Some(tip.as_str())) == Ok(true)),
    };
    if waived {
        return Ok(());
    }
    let project = crate::cloud::resolve_canonical_id(root).ok_or("project identity unavailable")?;
    let qa = Config::load(root).map_err(|error| error.to_string())?.qa();
    let mut drift = None;
    for receipt in cas_store::list_qa_batch_receipts(root, &project).map_err(|error| error.to_string())? {
        let Some(walked) = receipt.production_candidate.as_ref().filter(|_| {
            receipt.schema_version == cas_store::QA_BATCH_RECEIPT_SCHEMA
                && scope.iter().all(|(task, anchor)| receipt.task_heads.get(task) == Some(anchor))
        }) else { continue };
        if walked.source_sha != candidate.source_sha {
            continue;
        }
        if walked.tree == candidate.tree {
            return Ok(());
        }
        let paths = match receipt_drift(repo, &qa, &receipt, &candidate.base_sha, &candidate.tree) {
            Some(paths) if paths.is_empty() => return Ok(()),
            Some(paths) => format!("drifted_paths={}", paths.join(",")),
            None => "drift_unresolved=true".into(),
        };
        drift.get_or_insert(format!(" walked_base_sha={} {paths}", walked.base_sha));
    }
    let named = candidate_sha.unwrap_or(&candidate.source_sha);
    let assets = asset_hash(repo, &qa, &candidate.tree);
    let required = requirements(named, &qa, assets.as_deref(), scope_owed(root, repo, scope, named).ok().as_ref());
    let waiver = match waiver_task {
        Some(id) => format!("log one waiver instead: `verification action=qa_waive task_id={id} head_sha={} summary=<why>`",
            candidate.source_sha),
        None => format!("log one waiver per delivery, each bound to its own delivery tip: {}",
            scope.iter().map(|(id, tip)| format!("`verification action=qa_waive task_id={id} summary=<why>` for delivery_tip={tip}"))
                .collect::<Vec<_>>().join(" and ")),
    };
    Err(AdmitRefusal::WalkRequired(format!("PRODUCTION_BATCH_QA_REQUIRED candidate_sha={named} source_sha={} base_sha={} tree={}{} {required} — \
        staff the browser walk of this candidate as its own no-code QA task, or under the epic that owns these deliveries. Its ledger carries `build: {named}`; \
        the report of a sweep run with the walk_sweep flags against this build sits beside the ledger at walk_bundle, \
        holds a frame at every walk_matrix viewport in each scheme, and at least one row is a PASS row citing a capture from it. \
        {} \
        `cas qa ledger check <ledger path> --task <the walk task>` applies these rules before publishing. Then record it: \
        `verification action=batch_receipt task_ids=<the walk task> staging_sha={named} \
        ledger_artifact_id=<ledger artifact> ledger_path=<ledger path> ledger_author=<who walked it>`. \
        Or, when the supervisor accepts the delivery without a walk, {waiver} — it carries to this merge while the \
        tip and its diff stay unchanged and the target only moves forward",
        candidate.source_sha, candidate.base_sha, candidate.tree, drift.unwrap_or_default(), journey_evidence_rule())))
}

/// Whether a published strict batch walk saw the rendered surface `source` has on `target`: a
/// receipt covering `task` whose walked build fingerprints the same, with a bundle that meets the
/// walk rules at that build.
pub fn covering_walk(
    root: &Path, repo: &Path, task: &Task, candidate: &str, target: &str, qa: &QaConfig,
) -> bool {
    use crate::delivery_identity::DeliveryIdentity;
    let surface = |source: &str, target: &str| DeliveryIdentity::measure(repo, source, target, None)?.surface_fingerprint(qa);
    let Some(project) = crate::cloud::resolve_canonical_id(root) else { return false };
    let Ok(receipts) = cas_store::list_qa_batch_receipts(root, &project) else { return false };
    let walks: Vec<_> = receipts.iter()
        .filter(|receipt| receipt.schema_version == cas_store::QA_BATCH_RECEIPT_SCHEMA && receipt.task_heads.contains_key(&task.id))
        .filter_map(|receipt| Some((receipt, receipt.production_candidate.as_ref()?)))
        .collect();
    if walks.is_empty() { return false; }
    let Some(current) = surface(candidate, target) else { return false };
    let Some(assets) = asset_hash(repo, qa, candidate) else { return false };
    walks.into_iter().any(|(receipt, walked)| {
        let ledger = Path::new(&receipt.ledger_path);
        asset_hash(repo, qa, &walked.tree).as_deref() == Some(assets.as_str())
            && surface(&receipt.staging_sha, &walked.base_sha).as_deref() == Some(current.as_str())
            && ledger.parent().zip(crate::qa_evidence::committer_time(repo, &receipt.staging_sha)).is_some_and(|(dir, not_before)|
                crate::qa_evidence::batch_visual_evidence(dir, not_before, &receipt.staging_sha, Some(&walked.base_sha), repo, &qa.registry.path).is_ok())
    })
}

/// The batch receipts recorded for `task_id` so far. A walk worker cannot record its own, so the
/// supervisor's lands after the worker wrote its checklist; the verifier reads this, not the checklist.
/// A walk's receipt names the deliveries it walked (`walked_scope`), so the walk task's own is found
/// through the ledger it published.
pub fn task_receipts(root: &Path, task_id: &str) -> Vec<serde_json::Value> {
    let Some(project) = crate::cloud::resolve_canonical_id(root) else { return Vec::new() };
    let artifacts = cas_store::SqliteArtifactStore::open(root).ok();
    let published_by_task = |ledger_id: &str| artifacts.as_ref()
        .and_then(|store| store.get(ledger_id).ok().flatten())
        .is_some_and(|ledger| ledger.task_id == task_id);
    cas_store::list_qa_batch_receipts(root, &project).unwrap_or_default().into_iter()
        .filter(|receipt| receipt.task_heads.contains_key(task_id) || published_by_task(&receipt.ledger_artifact_id))
        .map(|receipt| serde_json::json!({
            "id": receipt.id, "staging_sha": receipt.staging_sha, "ledger_artifact_id": receipt.ledger_artifact_id,
            "recorded_at": receipt.recorded_at, "recorded_by": receipt.recorder_agent_id,
        }))
        .collect()
}

/// GH #2831: a release walk is its own no-code task. Naming that task in a batch receipt
/// at `head` stands for every deferred rendered delivery the production gate admits there;
/// `None` for any other task, or when `head` is no production candidate.
pub(super) fn walked_scope(root: &Path, walk: &Task, head: &str) -> Result<Option<Vec<String>>, String> {
    Ok(walked_deliveries(root, walk, head)?.map(|(_, scope)| scope.into_iter().map(|(id, _)| id).collect()))
}

fn walked_deliveries(root: &Path, walk: &Task, head: &str) -> Result<Option<(PathBuf, Vec<(String, String)>)>, String> {
    let epic = walk.task_type == cas_types::TaskType::Epic;
    if !epic && !crate::qa_pass::is_no_code(walk) {
        return Ok(None);
    }
    let (repo, _) = super::task_context(root, walk)?;
    let Some(branch) = branch(root, &repo) else { return Ok(None) };
    let base = commit(&repo, &format!("refs/remotes/origin/{branch}"))
        .or_else(|| commit(&repo, &format!("refs/heads/{branch}")));
    let (Some(base), Some(head)) = (base, commit(&repo, head)) else { return Ok(None) };
    let scope = release_deliveries(root, &repo, &branch, &base, &head)?;
    // An epic walks only for the deliveries it owns.
    if epic {
        let store = open_task_store(root).map_err(|error| error.to_string())?;
        let children = store.get_subtasks(&walk.id).map_err(|error| error.to_string())?;
        if !scope.iter().all(|(id, _)| children.iter().any(|child| &child.id == id)) {
            return Ok(None);
        }
    }
    Ok((!scope.is_empty()).then_some((repo, scope)))
}

/// `cas qa ledger init` for a walk task whose build is a production candidate: what that walk
/// must publish, in the fields of the merge refusal that asked for it.
pub fn walk_requirements(root: &Path, walk: &Task, head: &str) -> Option<String> {
    let (repo, scope) = walked_deliveries(root, walk, head).ok()??;
    let qa = Config::load(root).ok()?.qa();
    let assets = asset_hash(&repo, &qa, head);
    Some(requirements(head, &qa, assets.as_deref(), scope_owed(root, &repo, &scope, head).ok().as_ref()))
}

pub fn admit_tip(
    root: &Path, repo: &Path, target: &str, base: &str, source: &str, waiver_task: Option<&str>,
) -> Result<(), String> {
    let target = target.strip_prefix("refs/heads/").unwrap_or(target);
    let target = target.strip_prefix("origin/").unwrap_or(target);
    if branch(root, repo).as_deref() != Some(target) {
        return Ok(());
    }
    let scope = release_deliveries(root, repo, target, base, source)
        .map_err(|error| format!("PRODUCTION_BATCH_QA_SCOPE_UNRESOLVED candidate_sha={source}: {error}"))?;
    if scope.is_empty() { return Ok(()); }
    let candidate = merge_tree_candidate(repo, base, source)?;
    admit_scoped(root, repo, &candidate, Some(source), waiver_task, &scope).map_err(String::from)
}

pub fn merge_tree_candidate(repo: &Path, base: &str, source: &str) -> Result<ProductionCandidate, String> {
    let tree = merged_tree(repo, base, source)
        .and_then(|result| result.lines().next().map(str::to_owned))
        .ok_or_else(|| format!("PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED candidate_sha={source}"))?;
    Ok(ProductionCandidate { base_sha: base.into(), source_sha: source.into(), tree })
}

pub fn listed_tip(root: &Path, repo: &Path, task: &Task) -> Option<String> {
    super::resolved_delivery_anchor(repo, task, &branch(root, repo)?)
}

pub fn candidate_for_waiver(
    root: &Path, repo: &Path, task: &Task, target: &str, source: &str,
) -> Result<Option<ProductionCandidate>, String> {
    match standalone_candidate(&*Application, root, repo, task, target, source) {
        Err(_) if listed_tip(root, repo, task).as_deref() == Some(source) => Ok(None),
        result => result,
    }
}

fn standalone_candidate<E: DeliveryEvidence + ?Sized>(
    evidence: &E,
    root: &Path, repo: &Path, task: &Task, target: &str, source: &str,
) -> Result<Option<ProductionCandidate>, String> {
    let Some(production) = branch(root, repo) else { return Ok(None) };
    let has_deferral = if task.task_type == cas_types::TaskType::Epic {
        cas_store::production_qa_batch_deferrals(root).map(|tasks| !tasks.is_empty())
    } else {
        cas_store::has_qa_batch_deferral(root, &task.id)
    }.map_err(|error| error.to_string())?;
    if !has_deferral { return Ok(None); }
    let base = crate::worktree::GitOperations::new(repo.to_path_buf()).fetch_merge_target(&production)
        .map_err(|error| error.to_string())?
        .or_else(|| commit(repo, &format!("refs/heads/{production}")))
        .ok_or_else(|| format!("PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED candidate_sha={source}"))?;
    if affected_deliveries(root, repo, &production, &base, source)?.is_empty() { return Ok(None); }
    // A delivery into an epic or other branch reaches production inside a larger head.
    if task.task_type == cas_types::TaskType::Epic || target != production {
        return merge_tree_candidate(repo, &base, source).map(Some);
    }
    let tree = match evidence.prepared_tree(repo, &base, source) {
        Some(tree) => tree,
        None => evidence.regenerated_tree(repo, &base, source)?,
    };
    Ok(Some(ProductionCandidate { source_sha: source.into(), base_sha: base, tree }))
}

pub fn validate_landing(
    repo: &Path, candidate: &ProductionCandidate, candidate_sha: &str, landed: &str, base: &str,
) -> Result<(), String> {
    let range = format!("{base}..{landed}");
    let parents = format!(" {base} {}", candidate.source_sha);
    if base == candidate.base_sha
        && git_text(repo, &["rev-list", "--first-parent", "--parents", &range])
            .and_then(|history| history.lines().last().map(|line| line.ends_with(&parents))) == Some(true)
        && git_text(repo, &["rev-parse", &format!("{landed}^{{tree}}")]).as_deref() == Some(candidate.tree.as_str())
    {
        return Ok(());
    }
    Err(format!("PRODUCTION_BATCH_QA_REQUIRED candidate_sha={candidate_sha} base_sha={base} landing_sha={landed}"))
}

pub fn integrated_candidate(root: &Path, repo: &Path, target: &str, receipt: &cas_store::QaBatchReceipt) -> Option<String> {
    let candidate = receipt.production_candidate.as_ref()?;
    if receipt.schema_version != cas_store::QA_BATCH_RECEIPT_SCHEMA || receipt.staging_sha == candidate.source_sha {
        return None;
    }
    let range = format!("{}..{}", candidate.base_sha, target);
    let history = git_text(repo, &["log", "--first-parent", "--reverse", "--format=%H %T %P", &range])?;
    exact_landing(candidate, &history).or_else(|| drifted_landing(root, repo, receipt, &history))
}

fn exact_landing(candidate: &ProductionCandidate, history: &str) -> Option<String> {
    let mut commits = history.lines();
    let mut first = commits.next()?.split_ascii_whitespace();
    let merge = first.next()?;
    let tree = first.next()?;
    if first.next()? != candidate.base_sha || first.next()? != candidate.source_sha || first.next().is_some() {
        return None;
    }
    if tree == candidate.tree {
        return Some(merge.to_owned());
    }
    let mut parent = merge;
    for line in commits {
        let mut fields = line.split_ascii_whitespace();
        let landed = fields.next()?;
        let tree = fields.next()?;
        if fields.next()? != parent || fields.next().is_some() { break; }
        if tree == candidate.tree { return Some(landed.to_owned()); }
        parent = landed;
    }
    None
}

/// Find the clean merge of the walked source and compare its final generated assets to the walk.
fn drifted_landing(root: &Path, repo: &Path, receipt: &cas_store::QaBatchReceipt, history: &str) -> Option<String> {
    let candidate = receipt.production_candidate.as_ref()?;
    let qa = Config::load(root).ok()?.qa();
    let mut commits = history.lines().peekable();
    while let Some(line) = commits.next() {
        let Some(mut landed) = clean_landing(repo, line, &candidate.source_sha, |_| true) else { continue };
        while let Some(next) = commits.peek() {
            let mut fields = next.split_ascii_whitespace();
            let next = fields.next()?;
            fields.next()?; // tree
            if fields.next() != Some(landed.as_str()) || fields.next().is_some()
                || !changed_paths(repo, &landed, next)?.iter().all(|path| crate::qa_pass::is_generated_artifact(path))
            {
                break;
            }
            landed = next.to_owned();
            commits.next();
        }
        let base = line.split_ascii_whitespace().nth(2)?;
        if receipt_drift(repo, &qa, receipt, base, &landed).is_some_and(|paths| paths.is_empty()) {
            return Some(landed);
        }
    }
    None
}

/// `line` (`%H %T %P`) merged `source` as its second parent onto a base `accepts`, and its tree is
/// exactly the clean merge of the two: the merge, or `None`. A base that moved since review is
/// judged by the caller.
pub fn clean_landing(
    repo: &Path, line: &str, source: &str, accepts: impl FnOnce(&str) -> bool,
) -> Option<String> {
    let fields: Vec<&str> = line.split_ascii_whitespace().collect();
    let &[merge, tree, base, parent] = fields.as_slice() else { return None };
    (parent == source
        && accepts(base)
        && merge_tree_candidate(repo, base, source).is_ok_and(|merged| merged.tree == tree))
        .then(|| merge.to_owned())
}
