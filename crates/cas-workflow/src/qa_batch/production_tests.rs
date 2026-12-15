//! Walk fixtures (`cfg(any(test, feature = "test-support"))`) shared with the
//! application's QA batch tests, and the walk tests that need no host. The
//! tests that drive the application live in
//! `cas-cli/src/workflow_app_tests/qa_batch/production_tests.rs`.
use super::*;

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub const CAPTURE: &[u8] = include_bytes!("../../../../scripts/visual-qa-fixtures/batch-park/pass/127-0-0-1-52391-ranking-expanded-light-390x800.png");

/// The file of the frame a sweep records for `state` (`None`: the page at rest) in the walk matrix.
fn frame_name(state: Option<&str>, width: u64, height: u64, scheme: &str) -> String {
    format!("frame-{}-{width}x{height}-{scheme}.png", state.unwrap_or("rest"))
}

/// A strict sweep bundle of build `revision` served at `origin` under `dir`: the fixture's frames,
/// and for each of `states` a frame at every viewport and scheme of the walk matrix. Returns the
/// fixture's `[expanded]` capture, which a ledger cites.
fn sweep_of(dir: &Path, origin: &str, revision: &str, states: &[Option<&str>]) -> String {
    let mut report: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../../scripts/visual-qa-fixtures/batch-park/pass/visual-qa.json",
    )).unwrap();
    report["build"]["revision"] = revision.into();
    report["generatedAt"] = chrono::Utc::now().to_rfc3339().into();
    let page = format!("{origin}/ranking/");
    report["urls"] = serde_json::json!([page]);
    let (name, sha) = (report["screenshots"][1]["path"].as_str().unwrap().to_owned(), report["screenshots"][1]["sha256"].clone());
    let screenshots = report["screenshots"].as_array_mut().unwrap();
    screenshots.iter_mut().for_each(|shot| shot["url"] = page.clone().into());
    std::fs::create_dir_all(dir.join("visual-qa")).unwrap();
    std::fs::write(dir.join("visual-qa").join(&name), CAPTURE).unwrap();
    for state in states {
        for (width, height) in crate::qa_evidence::BATCH_SWEEP_VIEWPORTS {
            for scheme in crate::qa_evidence::BATCH_SWEEP_SCHEMES {
                let path = frame_name(*state, width, height, scheme);
                std::fs::write(dir.join("visual-qa").join(&path), CAPTURE).unwrap();
                let mut shot = serde_json::json!({
                    "path": path, "url": page, "scheme": scheme, "sha256": sha,
                    "viewport": {"name": format!("{width}x{height}"), "width": width, "height": height},
                });
                if let Some(state) = state {
                    shot["state"] = (*state).into();
                }
                screenshots.push(shot);
            }
        }
    }
    std::fs::write(dir.join("visual-qa/visual-qa.json"), report.to_string()).unwrap();
    format!("visual-qa/{name}")
}

/// A strict sweep bundle of build `revision` under `dir` with the walk matrix at rest: its report
/// and the capture a ledger cites.
pub fn write_sweep(dir: &Path, revision: &str) -> String {
    sweep_of(dir, "http://127.0.0.1:52391", revision, &[None])
}

/// The text of the ledger a walk of build `build` publishes covering `covering`: a row `(id, cited)`
/// each, citing the sweep capture `cited` or not run. A rendered delivery that selects no journey owes
/// the row whose id is its task id.
pub fn walk_text(covering: &str, build: &str, rows: &[(&str, Option<&str>)]) -> String {
    let passed = rows.iter().filter(|(_, cited)| cited.is_some()).count();
    let matrix: String = rows.iter().map(|(id, cited)| match cited {
        Some(path) => format!("| {id} | /ranking/ [expanded] | Ranking visible (src/index.html:1) | visible: Ranking | PASS | real-build | {path} | - |\n"),
        None => format!("| {id} | /ranking/ [expanded] | Ranking visible (src/index.html:1) | not run | NOT EXERCISED: browser unavailable | real-build | - | - |\n"),
    }).collect();
    format!(
        "schema: 2\nbuild: {build}\ncovers: {covering}\ncells={n}; FAIL=0; PASS={passed}; NOT EXERCISED={}\nlabels: real-build={n}\n{}\n{matrix}",
        rows.len() - passed, crate::qa_ledger::HEADER, n = rows.len(),
    )
}

/// The ledger the no-code walk task `owner` publishes in `dir` with this `text`. Its path and artifact id.
pub fn publish_text(
    artifacts: &cas_store::SqliteArtifactStore, root: &Path, dir: &Path, owner: &Task, text: &str,
) -> (std::path::PathBuf, String) {
    let ledger = dir.join("LEDGER.md");
    std::fs::write(&ledger, text).unwrap();
    let context = crate::artifacts::PublishContext {
        store: artifacts,
        roots: crate::artifacts::paths::PublishRoots::new(root, &dir.join("artifacts"), &owner.id),
        task_id: owner.id.clone(), cloud: None,
    };
    let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact;
    (ledger, artifact.id)
}

/// The ledger the no-code walk task `owner` publishes in `dir` for build `build`, covering
/// `covering`, with these `rows` (see `walk_text`). Its path and artifact id.
pub fn publish_walk(
    artifacts: &cas_store::SqliteArtifactStore, root: &Path, dir: &Path, owner: &Task, covering: &str, build: &str, rows: &[(&str, Option<&str>)],
) -> (std::path::PathBuf, String) {
    publish_text(artifacts, root, dir, owner, &walk_text(covering, build, rows))
}

/// The ledger body and parsed rows of a walk of `head` whose PASS rows are `(id, cell, capture)`.
pub fn walk_ledger(head: &str, rows: &[(&str, &str, &str)]) -> (String, crate::qa_ledger::Report) {
    let matrix: String = rows.iter().map(|(id, cell, capture)| format!(
        "| {id} | {cell} | Ranking visible (src/index.html:1) | visible: Ranking | PASS | real-build | {capture} | - |\n",
    )).collect();
    let body = format!(
        "schema: 2\nbuild: {head}\ncovers: cas-walk\ncells={n}; FAIL=0; PASS={n}; NOT EXERCISED=0\nlabels: real-build={n}\n{}\n{matrix}",
        crate::qa_ledger::HEADER, n = rows.len(),
    );
    let report = crate::qa_ledger::parse(&body, 1);
    (body, report)
}

#[cfg(test)]
fn edit_report(dir: &Path, change: impl Fn(&mut serde_json::Value)) {
    let path = dir.join(crate::qa_evidence::BATCH_VISUAL_REPORT);
    let mut report: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut report);
    std::fs::write(path, report.to_string()).unwrap();
}

/// The result of validating a walk of `head` whose base sweep is served at 52391 and whose one
/// journey, `journey-a` with two steps, is swept at `origin`; each `edit_*` changes that sweep's report.
/// The batch also carries delivery `cas-bare`, which selects no journey: `base_row` is the id of the
/// PASS row citing the base sweep.
#[cfg(test)]
fn validate_walk(
    repo: &Path, ledger_dir: &Path, head: &str, origin: &str, base_row: &str,
    edit_base: impl Fn(&mut serde_json::Value), edit_journey: impl Fn(&mut serde_json::Value),
) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(ledger_dir);
    let base_capture = write_sweep(ledger_dir, head);
    let sweep_dir = ledger_dir.join("walk/journey-a");
    sweep_of(&sweep_dir, origin, head, &[Some("step-1"), Some("step-2")]);
    edit_report(ledger_dir, edit_base);
    edit_report(&sweep_dir, edit_journey);
    let step = format!("walk/journey-a/visual-qa/{}", frame_name(Some("step-1"), 390, 844, "light"));
    let (body, report) = walk_ledger(head, &[(base_row, "/ranking/ [expanded]", base_capture.as_str()), ("journey-a", "/ranking/ [step-1]", step.as_str())]);
    let candidate = cas_store::ProductionCandidate { base_sha: head.into(), source_sha: head.into(), tree: head.into() };
    production::Walk {
        candidate: Some((candidate, repo.to_path_buf())),
        carry: None,
        owed: production::Owed {
            journeys: std::collections::BTreeMap::from([("journey-a".to_owned(), 2)]),
            fallbacks: std::collections::BTreeSet::from(["cas-bare".to_owned()]),
        },
        ..Default::default()
    }.validate(&repo.join(".cas"), head, &body, &ledger_dir.join("LEDGER.md"), &report).map(drop)
}

/// cas-c706: the walk matrix and one served candidate are what a batch receipt requires.
#[test]
fn walk_validate_holds_a_sweep_missing_a_matrix_frame_or_from_another_served_candidate() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "export const theme = 'rose';\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.test"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "candidate"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let ledger_dir = directory.path().join("ledger");
    let served = "http://127.0.0.1:52391";
    let keep = |_: &mut serde_json::Value| {};
    let walk = |origin: &str, edit_base: &dyn Fn(&mut serde_json::Value), edit_journey: &dyn Fn(&mut serde_json::Value)| {
        validate_walk(&repo, &ledger_dir, &head, origin, "cas-bare", edit_base, edit_journey)
    };
    walk(served, &keep, &keep).unwrap();
    for (result, code, frame) in [
        (walk(served, &|report| report["screenshots"].as_array_mut().unwrap().retain(|shot| shot["viewport"]["width"] != 320), &keep),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "320x568 light"),
        (walk(served, &keep, &|report| report["screenshots"].as_array_mut().unwrap().retain(|shot| shot["scheme"] != "dark")),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "[step-1] 320x568 dark"),
        (walk(served, &keep, &|report| report["screenshots"].as_array_mut().unwrap().retain(|shot| shot["state"] != "step-2")),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "[step-2] 320x568 light"),
        // cas-c706: the matched journey's PASS and another row's PASS on the base sweep do not
        // stand in for the unmatched delivery's own changed-state cell.
        (validate_walk(&repo, &ledger_dir, &head, served, "M01", &keep, &keep),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "walk_fallback_missing=cas-bare"),
        (walk("http://127.0.0.1:52392", &keep, &keep), "PRODUCTION_BATCH_QA_BUILD_MISMATCH", "walk/journey-a ran on"),
        (walk(served, &keep, &|report| report["build"]["sha256"] = "b".repeat(64).into()), "PRODUCTION_BATCH_QA_BUILD_MISMATCH", "walk/journey-a ran on"),
    ] {
        let error = result.unwrap_err();
        assert!(error.starts_with(code) && error.contains(frame), "{frame}: {error}");
    }
}

/// cas-4fc9: in a project without a committed bundle, a delivery that selects no journey is bound to the
/// base sweep by the capture its own PASS row cites, whatever the row calls the cell. A capture the
/// sweep does not list, or whose bytes differ, still refuses, and the refusal names why per row.
#[test]
fn walk_fallback_row_is_bound_by_its_cited_capture_and_refusals_name_the_failing_condition() {
    let (directory, head) = committed(&[("apps/frontend/app/src/utils/index.ts", "export const formatDate = String;\n")]);
    let repo = directory.path();
    let ledger_dir = repo.join("ledger");
    let listed = write_sweep(&ledger_dir, &head);
    std::fs::write(ledger_dir.join("forged.png"), CAPTURE).unwrap();
    let validate = |capture: &str| {
        let (body, report) = walk_ledger(&head, &[("cas-f7ba", "Dashboard analytics events tab light-1440x900", capture)]);
        let candidate = cas_store::ProductionCandidate { base_sha: head.clone(), source_sha: head.clone(), tree: head.clone() };
        production::Walk {
            candidate: Some((candidate, repo.to_path_buf())),
            carry: None,
            owed: production::Owed { journeys: Default::default(), fallbacks: std::collections::BTreeSet::from(["cas-f7ba".to_owned()]) },
            ..Default::default()
        }.validate(&repo.join(".cas"), &head, &body, &ledger_dir.join("LEDGER.md"), &report).map(drop)
    };
    validate(&format!("visual-qa/{}", frame_name(None, 1440, 900, "light"))).unwrap();
    validate(&listed).unwrap();
    let mut altered = CAPTURE.to_vec();
    altered.push(0);
    std::fs::write(ledger_dir.join(&listed), altered).unwrap();
    for (capture, condition) in [("forged.png", "capture_not_in_sweep"), (listed.as_str(), "capture_bytes_differ")] {
        let error = validate(capture).unwrap_err();
        let fields: Vec<_> = error.split_ascii_whitespace().collect();
        assert!(fields.contains(&"walk_fallback_missing=cas-f7ba"), "{error}");
        assert!(fields.contains(&format!("walk_fallback_rows=line7:{condition}").as_str()), "{error}");
    }
}

/// A native journey capture and receipt bound to the existing candidate sweep.
pub fn native_capture(ledger_dir: &Path, head: &str, journey: &str) -> (String, serde_json::Value) {
    let sweep: serde_json::Value = serde_json::from_slice(&std::fs::read(ledger_dir.join(crate::qa_evidence::BATCH_VISUAL_REPORT)).unwrap()).unwrap();
    let sha = sweep["screenshots"][1]["sha256"].as_str().unwrap();
    std::fs::create_dir_all(ledger_dir.join(format!("journeys/{journey}"))).unwrap();
    let cited = format!("journeys/{journey}/J02.png");
    std::fs::write(ledger_dir.join(&cited), CAPTURE).unwrap();
    let captures = serde_json::json!([{
        "journey": journey, "status": "PASS", "path": cited, "sha256": sha,
        "url": "http://127.0.0.1:52392/commander/", "state": "step-2",
        "scheme": "light", "viewport": {"width": 1280, "height": 800},
        "generatedAt": chrono::Utc::now().to_rfc3339(), "source_sha": head,
        "dist_sha256": "d".repeat(64), "observedAssets": sweep["build"]["assets"],
    }]);
    let receipt = serde_json::json!({
        "schema": 1, "producer": "journey-eval", "head_sha": head,
        "created_at": chrono::Utc::now().to_rfc3339(), "suite_exit": 0, "errors": [],
        "selection_ids": [journey],
        "results": [{"id": journey, "status": "PASS", "passed": 1, "failed": 0, "skipped": 0}],
        "build": {"source_sha": head, "dist_sha256": "d".repeat(64)}, "captures": captures,
    });
    (cited, receipt)
}

/// The paired WebSocket journey's own frames count, with the same build,
/// freshness, native verdict and image checks as the strict browser sweep.
#[test]
fn walk_validate_accepts_native_journey_captures_and_refuses_unbound_evidence() {
    let (directory, head) = committed(&[("hub-web/dist/app.js", "candidate bundle")]);
    let repo = directory.path();
    let ledger_dir = repo.join("ledger");
    let base_capture = write_sweep(&ledger_dir, &head);
    let (cited, receipt) = native_capture(&ledger_dir, &head, "journey-a");
    let validate = |receipt: &serde_json::Value, id: &str, verdict: crate::qa_ledger::Verdict| {
        std::fs::write(ledger_dir.join(crate::qa_evidence::BATCH_JOURNEY_REPORT), receipt.to_string()).unwrap();
        let (body, mut report) = walk_ledger(&head, &[("M01", "/ranking/ [expanded]", base_capture.as_str()), (id, "/commander/ [step-2]", cited.as_str())]);
        report.rows[1].verdict = verdict;
        production::Walk {
            candidate: Some((cas_store::ProductionCandidate { base_sha: head.clone(), source_sha: head.clone(), tree: head.clone() }, repo.to_path_buf())),
            carry: None, owed: production::Owed { journeys: BTreeMap::from([("journey-a".into(), 2)]), ..Default::default() },
            ..Default::default()
        }.validate(&repo.join(".cas"), &head, &body, &ledger_dir.join("LEDGER.md"), &report).map(drop)
    };
    validate(&receipt, "journey-a", crate::qa_ledger::Verdict::Pass).unwrap();
    assert!(validate(&receipt, "journey-a", crate::qa_ledger::Verdict::Fail).is_err());
    let corruptions: &[(&str, fn(&mut serde_json::Value))] = &[
        ("candidate", |run| run["build"]["source_sha"] = "0".repeat(40).into()),
        ("candidate build", |run| run["captures"][0]["observedAssets"]["main"] = "0".repeat(64).into()),
        ("candidate build", |run| run["captures"][0]["dist_sha256"] = "0".repeat(64).into()),
        ("stale journey run", |run| run["created_at"] = "2000-01-01T00:00:00Z".into()),
        ("stale journey capture", |run| run["captures"][0]["generatedAt"] = "2000-01-01T00:00:00Z".into()),
        ("hash mismatch", |run| run["captures"][0]["sha256"] = "0".repeat(64).into()),
        ("did not all pass", |run| run["results"][0]["status"] = "FAIL".into()),
        ("passing native journey", |run| run["captures"][0]["status"] = "FAIL".into()),
        ("passing native journey", |run| run["captures"][0]["journey"] = "other-journey".into()),
    ];
    for (case, corrupt) in corruptions {
        let mut run = receipt.clone();
        corrupt(&mut run);
        assert!(validate(&run, "journey-a", crate::qa_ledger::Verdict::Pass).is_err(), "accepted corruption: {case}");
    }
    // The refusal a ledger check returns for a journey without evidence carries the shared rule's id.
    let refusal = validate(&receipt, "other-journey", crate::qa_ledger::Verdict::Pass).expect_err("a frame cannot attest another journey");
    let fields: Vec<_> = refusal.split_ascii_whitespace().collect();
    assert!(fields.contains(&format!("walk_journey_evidence={}", production::JOURNEY_EVIDENCE_ID).as_str()), "{refusal}");
    std::fs::write(ledger_dir.join(&cited), b"replaced after the run").unwrap();
    assert!(validate(&receipt, "journey-a", crate::qa_ledger::Verdict::Pass).is_err());
}

/// A repository whose HEAD commits `files`, and that commit.
pub fn committed(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    for (path, body) in files {
        let path = directory.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let repo = directory.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "fixture"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    (directory, head)
}

/// cas-c706: the walk sweeps a journey only when the candidate registry names it a live main
/// journey with a rendered entry, and a journey the legacy catalog selects keeps its place though
/// no owner glob matches the changed path.
#[test]
fn walk_journeys_are_the_live_rendered_main_journeys_the_paths_select() {
    let journey = |id: &str, status: &str, url: &str, owners: &str| format!(
        "  - id: {id}\n    status: {status}\n    status_reason: Fixture\n    entry: {{url: '{url}', trigger: Open}}\n    steps: [Arrive, Reply]\n    owners: [{owners}]\n    invariants: [INV]\n",
    );
    let registry = |selection: &str, surface: &str, main: &str, journeys: &str| format!(
        "version: 1\nupdated: '2026-10-30'\nselection: {selection}\nsurfaces: ['{surface}']\nmain_journeys: [{main}]\ninvariants:\n  INV: {{statement: Arrived, check: Read state}}\njourneys:\n{journeys}",
    );
    let globs = [
        journey("flow", "live", "/flow", "'src/**'"), journey("side", "live", "/side", "'src/**'"),
        journey("terminal", "live", "cas task list", "'src/**'"), journey("dim", "dark", "/dim", "'src/**'"),
    ].concat();
    let (repo, head) = committed(&[("src/flow.ts", "flow"), (crate::qa_registry::DEFAULT_PATH, registry("globs", "src/**", "flow, terminal, dim", &globs).as_str())]);
    let walked = |repo: &Path, head: &str, path: &str| production::walk_journeys(repo, &crate::config::QaConfig::default(), head, &[path.to_owned()]).unwrap();
    assert_eq!(walked(repo.path(), &head, "src/flow.ts"), [("flow".to_owned(), 2)]);
    let catalog = "## hub-web\n\n### HUB-J1 · Reply\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/reply.ts`\n- **Suite:** `hub-web/e2e/reply.journey.ts`\n";
    let legacy = journey("HUB-J1", "live", "/commander/", "'hub-web/src/reply.ts'");
    let (repo, head) = committed(&[
        ("scripts/journeys-for-diff.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/journeys-for-diff.py"))),
        ("docs/qa/journeys.md", catalog), (crate::qa_registry::DEFAULT_PATH, registry("legacy_catalog", "hub-web/**", "HUB-J1", &legacy).as_str()),
        ("hub-web/src/reply.ts", "export const reply = true;"), ("hub-web/src/new-view.ts", "export const view = true;"),
        ("hub-web/e2e/reply.journey.ts", "test('HUB-J1 reply', () => {});"),
    ]);
    assert_eq!(walked(repo.path(), &head, "hub-web/src/new-view.ts"), [("HUB-J1".to_owned(), 2)]);
}
