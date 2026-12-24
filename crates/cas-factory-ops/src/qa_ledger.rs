//! One ledger grammar for CLI preflight, close and verifier evidence gates.
//! This checks structure and capture readability, never the truth of a capture.
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Application bindings shared by the QA workflows.
pub struct Application;

pub const HEADER: &str =
    "| id | cell | expected | observed | verdict | label | evidence path | defect task |";
const LABELS: &[&str] = &[
    "source-inferred",
    "fixture",
    "real-build",
    "eyewitness",
    "eyewitness/telemetry",
    "deployed-verification",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    #[serde(rename = "PASS")]
    Pass,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "NOT A ROUTE")]
    NotARoute,
    #[serde(rename = "NOT EXERCISED")]
    NotExercised,
    #[serde(rename = "DEFERRED")]
    Deferred,
}
impl Verdict {
    fn name(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::NotARoute => "NOT A ROUTE",
            Self::NotExercised => "NOT EXERCISED",
            Self::Deferred => "DEFERRED",
        }
    }
    fn parse(value: &str) -> Option<Self> {
        match value {
            "PASS" => Some(Self::Pass),
            "FAIL" => Some(Self::Fail),
            "NOT A ROUTE" => Some(Self::NotARoute),
            "DEFERRED" => Some(Self::Deferred),
            _ if value
                .strip_prefix("NOT EXERCISED:")
                .is_some_and(|reason| !reason.trim().is_empty() && reason.trim() != "<reason>") =>
            {
                Some(Self::NotExercised)
            }
            _ => None,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct Row {
    pub line: usize,
    pub id: String,
    pub cell: String,
    pub expected: String,
    pub observed: String,
    pub verdict: Verdict,
    pub label: String,
    pub evidence_path: String,
    pub defect_task: String,
}
impl Row {
    pub fn deferred_owner(&self) -> Option<&str> {
        self.evidence_path
            .strip_prefix("deferred: deployed-verification owner=")
            .filter(|owner| {
                !owner.is_empty() && !owner.chars().any(|c| c.is_whitespace() || c.is_control())
            })
    }
}
#[derive(Debug, Serialize)]
pub struct Diagnostic {
    pub line: usize,
    pub row_id: Option<String>,
    pub field: String,
    pub code: String,
    pub message: String,
    pub remedy: String,
}
#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub ok: bool,
    pub schema_version: u32,
    pub rows: Vec<Row>,
    pub covers: Option<Vec<String>>,
    pub counts: BTreeMap<String, usize>,
    pub labels: BTreeMap<String, usize>,
    pub diagnostics: Vec<Diagnostic>,
}
impl Report {
    fn error(
        &mut self,
        line: usize,
        id: Option<&str>,
        field: &str,
        code: &str,
        message: impl Into<String>,
        remedy: &str,
    ) {
        self.diagnostics.push(Diagnostic {
            line,
            row_id: id.map(str::to_owned),
            field: field.into(),
            code: code.into(),
            message: message.into(),
            remedy: remedy.into(),
        });
    }
    /// An explicit expected set makes missing metadata a pre-publish error.
    pub fn require_coverage(&mut self, expected: &[String]) {
        for id in expected {
            if !self.covers.as_ref().is_some_and(|ids| ids.contains(id)) {
                self.error(1, None, "covers", "coverage_missing",
                    format!("ledger coverage does not include {id}"),
                    "set covers: to every delivery ID in the intended receipt; check with --covers <ids>");
            }
        }
        self.diagnostics.sort_by_key(|d| d.line);
        self.ok = self.diagnostics.is_empty();
    }
    /// A structurally valid ledger can still record failures (GH #1713); those are evidence, never a
    /// PASS receipt. `batch_receipt` and a production walk's `cas qa ledger check` both refuse by it.
    pub fn fail_cells_refusal(&self) -> Option<String> {
        let failed: Vec<_> = self.rows.iter()
            .filter(|row| row.verdict == Verdict::Fail)
            .map(|row| format!("{} (line {}, defect {})", row.id, row.line, row.defect_task))
            .collect();
        (!failed.is_empty()).then(|| format!(
            "QA_BATCH_LEDGER_FAIL_CELLS — ledger records FAIL cells, so it cannot back a PASS receipt: {}", failed.join(", ")))
    }
    /// The refusal a production candidate's receipt would return for this ledger.
    pub fn refuse_production_walk(&mut self, refusal: String) {
        // An unresolved candidate names its own cause and fix; it has no walk_ fields to publish.
        let remedy = if refusal.starts_with("PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED") {
            "fix the cause the refusal names, then rerun the check"
        } else {
            "publish what the walk_ fields name beside this ledger, then rerun the check"
        };
        self.error(1, None, "build", "production_walk", refusal, remedy);
        self.ok = false;
    }
    pub fn refusal(&self) -> String {
        self.diagnostics
            .iter()
            .map(|d| {
                format!(
                    "line {}{} [{}]: {}; {}",
                    d.line,
                    d.row_id
                        .as_ref()
                        .map(|id| format!(" row {id}"))
                        .unwrap_or_default(),
                    d.field,
                    d.message,
                    d.remedy
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
fn cells(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut escaped = false;
    for c in line.trim().trim_matches('|').chars() {
        if c == '|' && !escaped {
            out.push(String::new());
        } else if c == '\\' && !escaped {
            escaped = true;
            continue;
        } else {
            out.last_mut().unwrap().push(c);
        }
        escaped = false;
    }
    out.into_iter()
        .map(|s| s.trim().trim_matches('`').trim().to_owned())
        .collect()
}

/// Task IDs are protocol data shared by CLI flags and ledger metadata.
pub fn covered_task_id(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.starts_with("cas-") && value.len() > 4
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Ok(value.to_owned())
    } else {
        Err("covered delivery must be a cas-* task ID".into())
    }
}

/// Read coverage alone so free-form release reports share the ledger contract.
/// Missing headers remain compatible with historical receipts; callers that
/// know the intended batch use require_coverage before publishing.
pub fn coverage(body: &str) -> Report {
    let mut report = Report { schema_version: 1, ..Report::default() };
    let mut fence = None;
    let mut matrix = false;
    let expected_header = cells(HEADER);
    for (index, line) in body.lines().enumerate() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            let marker = line.chars().next().unwrap();
            if fence == Some(marker) { fence = None; }
            else if fence.is_none() { fence = Some(marker); }
            continue;
        }
        if fence.is_some() { continue; }
        if line.contains('|') && cells(line) == expected_header { matrix = true; }
        let Some(value) = line.strip_prefix("covers:") else { continue; };
        if matrix || report.covers.is_some() {
            report.error(index + 1, None, "covers", "coverage_header",
                "coverage is duplicated or appears after the evidence matrix",
                "keep one covers: header before the matrix");
        }
        let mut ids = BTreeSet::new();
        for token in value.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
            match covered_task_id(token) {
                Ok(id) if !ids.contains(&id) => { ids.insert(id); }
                _ => report.error(index + 1, None, "covers", "coverage_id",
                    format!("invalid or duplicate covered task ID {token:?}"),
                    "list distinct cas-* task IDs separated by commas or spaces"),
            }
        }
        if ids.is_empty() {
            report.error(index + 1, None, "covers", "coverage_id", "coverage is empty",
                "list every delivery ID in the intended receipt");
        }
        report.covers = Some(ids.into_iter().collect());
    }
    report.ok = report.diagnostics.is_empty();
    report
}

/// Parse without filesystem I/O. Journey coverage consumes these same typed rows.
pub fn parse(body: &str, min_rows: usize) -> Report {
    let mut report = coverage(body);
    let mut declared_schema = false;
    // Match complete path:line tokens, including extensionless sources,
    // without accepting a URL suffix or a clock time as a citation.
    let cited = regex::Regex::new(r#"(?x)
        (?:^|[\s(\[`"'])
        /?(?:(?:[A-Za-z0-9_.-]+|\([A-Za-z0-9_.-]+\)|\[\[?[A-Za-z0-9_.-]+\]\]?)/)*
        (?:\[\[?[A-Za-z0-9_.-]+\]\]?)?[A-Za-z0-9_.-]*[A-Za-z_][A-Za-z0-9_.-]*:[1-9][0-9]*
        (?:$|[\s)\]`"',.;])
    "#).unwrap();
    let user_outcome = regex::Regex::new(r"(?:^|;\s*)(?:visible|terminal|http):\s*[^;\s]").unwrap();
    let mut header = false;
    let mut matrix = false;
    let mut fence: Option<char> = None;
    let mut metadata = String::new();
    let mut label_header: Option<(usize, String)> = None;
    let mut ids = BTreeSet::new();
    let expected_header = cells(HEADER);
    for (index, line) in body.lines().enumerate() {
        let n = index + 1;
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            let marker = line.chars().next().unwrap();
            if fence == Some(marker) {
                fence = None;
            } else if fence.is_none() {
                fence = Some(marker);
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if header && line.starts_with("schema:") {
            report.error(n, None, "schema", "ledger_schema", "schema header appears after the matrix", "put schema: 2 before the evidence matrix");
        }
        if !header {
            if let Some(version) = line.strip_prefix("schema:") {
                if declared_schema || !matches!(version.trim(), "1" | "2") {
                    report.error(n, None, "schema", "ledger_schema", "duplicate or unsupported ledger schema", "use one schema: 2 header for new walks; retain schema 1 for existing receipts");
                } else {
                    report.schema_version = version.trim().parse().unwrap();
                }
                declared_schema = true;
            }
            if let Some(labels) = line.strip_prefix("labels:") {
                label_header = Some((n, labels.into()));
            }
            // cas-f0c5: scope, surface and the title copy free text (often a
            // task title quoting "FAIL: 0"); only the other fields hold counts.
            if !["#", "scope:", "surface:"].iter().any(|prefix| line.starts_with(prefix)) {
                metadata.push_str(line);
                metadata.push('\n');
            }
        }
        if !line.contains('|') {
            if matrix && line.starts_with('#') {
                matrix = false;
            }
            continue;
        }
        let c = cells(line);
        if c == expected_header {
            if header {
                report.error(
                    n,
                    None,
                    "header",
                    "duplicate_header",
                    "duplicate matrix header",
                    "keep one evidence matrix",
                );
            }
            header = true;
            matrix = true;
            continue;
        }
        if c.iter()
            .all(|v| !v.is_empty() && v.chars().all(|ch| ch == '-' || ch == ':'))
        {
            continue;
        }
        if !matrix {
            // Do not silently accept a headerless matrix, or count later audit tables.
            if !header && c.len() == 8 {
                report.error(
                    n,
                    c.first().map(String::as_str),
                    "header",
                    "missing_header",
                    "row appears before the canonical matrix header",
                    "run cas qa ledger init --task <id>",
                );
            }
            continue;
        }
        if c.len() != 8 {
            report.error(
                n,
                c.first().map(String::as_str),
                "row",
                "columns",
                format!("expected 8 columns, observed {}", c.len()),
                "use the scaffold's eight columns; escape literal pipes with \\|",
            );
            continue;
        }
        let id = c[0].as_str();
        if id.is_empty() || !ids.insert(id.to_owned()) {
            report.error(
                n,
                Some(id),
                "id",
                "row_id",
                "row id is blank or duplicated",
                "give each matrix row a unique id",
            );
        }
        for field in [1, 2, 3] {
            if c[field].is_empty() {
                report.error(
                    n,
                    Some(id),
                    ["id", "cell", "expected", "observed"][field],
                    "required",
                    "required cell is blank",
                    "describe this cell and its observed result",
                );
            }
        }
        let Some(verdict) = Verdict::parse(&c[4]) else {
            report.error(
                n,
                Some(id),
                "verdict",
                "verdict",
                format!("invalid verdict {:?}; partial is not a verdict", c[4]),
                "use a scaffold verdict; unrun work needs NOT EXERCISED: <reason>",
            );
            continue;
        };
        if !LABELS.contains(&c[5].as_str()) {
            report.error(
                n,
                Some(id),
                "label",
                "label",
                format!("invalid evidence label {:?}", c[5]),
                "use one evidence label from the scaffold",
            );
        }
        if verdict == Verdict::Pass && c[5] == "source-inferred" {
            report.error(
                n,
                Some(id),
                "label",
                "source_pass",
                "source-inferred cannot prove PASS",
                "capture the real outcome or mark NOT EXERCISED",
            );
        }
        // Schema 1 receipts stay valid during an in-flight release. Fixtures
        // remain weaker evidence, never a substitute for a live user-path walk.
        if report.schema_version == 2 && c[5] != "fixture" {
            if matches!(verdict, Verdict::Pass | Verdict::Fail) && !cited.is_match(&c[2]) {
                report.error(n, Some(id), "expected", "expectation_source", "graded expectation has no cited source line", "cite a spec path:line in expected; an uncited expectation is a spec question, not FAIL");
            }
            if verdict == Verdict::Pass && !user_outcome.is_match(&c[3]) {
                report.error(n, Some(id), "observed", "visible_outcome", "PASS has no user-observable outcome; database-only evidence cannot prove a user path", "record visible:, terminal: or http: output backed by the capture; put database read-back after it");
            }
        }
        if verdict == Verdict::Fail
            && !(c[7].starts_with("cas-")
                && c[7].len() > 4
                && c[7].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        {
            report.error(
                n,
                Some(id),
                "defect task",
                "defect_owner",
                "FAIL has no cas-* defect task",
                "file the defect and put its task id in this row",
            );
        }
        let row = Row {
            line: n,
            id: id.into(),
            cell: c[1].clone(),
            expected: c[2].clone(),
            observed: c[3].clone(),
            verdict,
            label: c[5].clone(),
            evidence_path: c[6].clone(),
            defect_task: c[7].clone(),
        };
        if (verdict == Verdict::Deferred || row.label == "deployed-verification")
            && (verdict != Verdict::Deferred
                || row.label != "deployed-verification"
                || row.deferred_owner().is_none())
        {
            report.error(n, Some(id), "evidence path", "deferred_owner", "invalid deployed-verification deferral", "use DEFERRED / deployed-verification / deferred: deployed-verification owner=<registered supervisor>");
        }
        *report.counts.entry(verdict.name().into()).or_default() += 1;
        *report.labels.entry(row.label.clone()).or_default() += 1;
        report.rows.push(row);
    }
    if !header {
        report.error(
            1,
            None,
            "header",
            "missing_header",
            "canonical evidence matrix header is missing",
            "run cas qa ledger init --task <id>",
        );
    }
    report.counts.insert("cells".into(), report.rows.len());
    if report.rows.len() < min_rows {
        report.error(
            1,
            None,
            "rows",
            "breadth",
            format!(
                "expected at least {min_rows} rows, observed {}",
                report.rows.len()
            ),
            "include the demo happy path and three independent conditions",
        );
    }
    let count_re =
        regex::Regex::new(r"\b(cells|PASS|FAIL|NOT EXERCISED|NOT A ROUTE|DEFERRED)\s*[:=]\s*(\d+)")
            .unwrap();
    let mut counts = BTreeMap::new();
    for c in count_re.captures_iter(&metadata) {
        if counts
            .insert(c[1].to_owned(), c[2].parse::<usize>().ok())
            .is_some()
        {
            report.error(
                1,
                None,
                &c[1],
                "duplicate_count",
                "duplicate headline count",
                "keep one count per verdict",
            );
        }
    }
    for name in [
        "cells",
        "PASS",
        "FAIL",
        "NOT EXERCISED",
        "NOT A ROUTE",
        "DEFERRED",
    ] {
        let actual = report.counts.get(name).copied().unwrap_or(0);
        let required = ["cells", "PASS", "FAIL", "NOT EXERCISED"].contains(&name);
        if (required || counts.contains_key(name))
            && counts.get(name).copied().flatten() != Some(actual)
        {
            report.error(
                1,
                None,
                name,
                "count",
                format!("headline {name} must equal {actual}"),
                "update the headline from the parsed row totals",
            );
        }
    }
    let label_re = regex::Regex::new(r"([A-Za-z/-]+)\s*=\s*(\d+)").unwrap();
    let declared: BTreeMap<_, _> = label_header
        .as_ref()
        .map(|(_, s)| {
            label_re
                .captures_iter(s)
                .map(|c| (c[1].to_owned(), c[2].parse::<usize>().unwrap_or(usize::MAX)))
                .filter(|(_, count)| *count != 0)
                .collect()
        })
        .unwrap_or_default();
    if label_header.is_none() || declared != report.labels {
        report.error(
            label_header.map(|h| h.0).unwrap_or(1),
            None,
            "labels",
            "label_counts",
            format!("labels must equal {:?}", report.labels),
            "set labels: <label>=<count> for each used label",
        );
    }
    report.diagnostics.sort_by_key(|d| d.line);
    report.ok = report.diagnostics.is_empty();
    report
}

/// The ledger rules for `task`, or the minimum grammar without one. The CLI
/// check and the evidence gates share this report.
pub fn check_ledger(path: &Path, task: Option<&cas_types::Task>) -> Report {
    task.map_or_else(|| check(path, 1), |task| check_for_task(path, task))
}

/// CLI preflight and close share both row policy and canonical ownership.
pub fn check_for_task(path: &Path, task: &cas_types::Task) -> Report {
    let mut report = check(path, minimum_rows(task));
    if let Ok(body) = std::fs::read_to_string(path)
        && let Some(owner) = foreign_owner(&body, &task.id)
    {
        report.error(1, None, "owner", "ledger_owner",
            format!("ledger belongs to {owner}, not {}", task.id),
            "use this task's canonical heading or an explicit covers: header");
    }
    report.diagnostics.sort_by_key(|d| d.line);
    report.ok = report.diagnostics.is_empty();
    report
}

pub fn check_visual_capture(
    dir: &Path,
    task: &cas_types::Task,
    screenshots: &[crate::qa_evidence::BatchVisualCapture],
) -> Result<Vec<std::path::PathBuf>, String> {
    let dir = dir.canonicalize().map_err(|error| error.to_string())?;
    let ledger = crate::qa_evidence::resolve_bundle_file(&dir, "ledger", "LEDGER.md")
        .map_err(|refusal| refusal.problem)?;
    let report = check_for_task(&ledger, task);
    if !report.ok {
        return Err(report.refusal());
    }
    let capture = report.rows.iter().find_map(|row| {
        if !matches!(row.verdict, Verdict::Pass | Verdict::Fail) {
            return None;
        }
        let path = evidence_cell_path(&dir, &row.evidence_path)?;
        screenshots.iter().any(|shot| shot.path == path && shot.cell == row.cell && capture_matches(&path, &shot.sha256))
            .then_some(path)
    });
    capture.map(|path| vec![ledger, path]).ok_or_else(|| {
        "LEDGER.md needs a PASS or FAIL row citing a readable screenshot of the changed state from the delivered run".into()
    })
}

pub fn capture_matches(path: &Path, sha256: &str) -> bool {
    use std::io::{Cursor, Read};

    const LIMIT: usize = 25 * 1024 * 1024;
    if !path.is_file() {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut bytes = Vec::new();
    if file.take((LIMIT + 1) as u64).read_to_end(&mut bytes).is_err()
        || bytes.len() > LIMIT
        || format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&bytes)) != sha256
    {
        return false;
    }
    let decoder = png::Decoder::new_with_limits(Cursor::new(bytes.as_slice()), png::Limits { bytes: LIMIT });
    let Ok(mut reader) = decoder.read_info() else { return false };
    let Some(size) = reader.output_buffer_size().filter(|size| *size <= LIMIT) else { return false };
    reader.next_frame(&mut vec![0; size]).is_ok() && reader.finish().is_ok()
}

/// Content hash of an image capture (PNG, JPEG or WebP by signature, not by
/// name); `None` for logs and other text evidence, which steps may share.
fn frame_digest(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = [0u8; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    let image = head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"\xff\xd8\xff")
        || (head.starts_with(b"RIFF") && &head[8..] == b"WEBP");
    image
        .then(|| crate::artifacts::digest_file(path).ok().map(|(sha256, _)| sha256))
        .flatten()
}

/// The same parser plus safe readable PASS captures, relative to the ledger.
pub fn check(path: &Path, min_rows: usize) -> Report {
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(error) => {
            let mut report = Report::default();
            report.error(
                1,
                None,
                "path",
                "read",
                format!("cannot read ledger: {error}"),
                "create the ledger with cas qa ledger init --task <id>",
            );
            return report;
        }
    };
    let mut report = parse(&body, min_rows);
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize();
    let mut failures = Vec::new();
    for row in report.rows.iter().filter(|r| r.verdict == Verdict::Pass) {
        let readable = root
            .as_ref()
            .ok()
            .and_then(|root| evidence_cell_path(root, &row.evidence_path))
            .is_some_and(|p| p.is_file() && std::fs::File::open(p).is_ok());
        if !readable {
            failures.push((row.line, row.id.clone()));
        }
    }
    for (line, id) in failures {
        report.error(
            line,
            Some(&id),
            "evidence path",
            "capture",
            "PASS capture is missing, unreadable or outside the ledger directory",
            "save a readable capture inside the task evidence directory",
        );
    }
    if report.schema_version == 2 {
        let mut first_use = BTreeMap::new();
        let mut reused = Vec::new();
        for row in report.rows.iter().filter(|r| {
            matches!(r.verdict, Verdict::Pass | Verdict::Fail) && r.label != "fixture"
        }) {
            let digest = root
                .as_ref()
                .ok()
                .and_then(|root| evidence_cell_path(root, &row.evidence_path))
                .and_then(|path| frame_digest(&path));
            if let Some(digest) = digest {
                let first = first_use.entry(digest).or_insert_with(|| row.id.clone());
                if *first != row.id {
                    reused.push((row.line, row.id.clone(), first.clone()));
                }
            }
        }
        for (line, id, first) in reused {
            report.error(
                line,
                Some(&id),
                "evidence path",
                "capture_reused",
                format!("capture bytes already cited by row {first}"),
                "capture this step's own frame; one frame cannot grade two steps",
            );
        }
    }
    report.diagnostics.sort_by_key(|d| d.line);
    report.ok = report.diagnostics.is_empty();
    report
}

/// Where a row's evidence cell points inside `ledger_dir` (canonical): one
/// path, relative to the ledger directory, absolute but inside it, or another
/// machine's artifacts path (cas-ddc4). `None` when it names nothing that
/// exists inside the directory. The ledger check and the park publisher
/// (cas-fd1c) both read the cell this way.
pub fn evidence_cell_path(ledger_dir: &Path, cell: &str) -> Option<std::path::PathBuf> {
    let resolve = |cited: &str| {
        crate::qa_evidence::resolve_bundle_file(ledger_dir, "ledger capture", cited).ok()
    };
    resolve(cell).or_else(|| {
        // cas-ddc4: a ledger written on another machine cites its captures by
        // that machine's absolute path.
        foreign_capture(ledger_dir, cell).and_then(|local| resolve(local.to_str()?))
    })
}

/// The task-relative name a row's evidence cell cites, whether or not that file
/// is here yet: [`evidence_cell_path`] read lexically, for a ledger whose
/// captures another machine published (cas-e556). `None` for a cell that does
/// not stay inside the ledger directory.
pub fn evidence_cell_name(ledger_dir: &Path, cell: &str) -> Option<String> {
    use std::path::Component;
    let cited = Path::new(cell);
    let local = if cited.is_absolute() {
        let foreign = foreign_capture(ledger_dir, cell);
        foreign.as_deref().unwrap_or(cited).strip_prefix(ledger_dir).ok()?.to_path_buf()
    } else {
        cited.to_path_buf()
    };
    let name = local.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
    (!name.is_empty() && local.components().all(|part| matches!(part, Component::Normal(_)))).then_some(name)
}

/// Where a capture cited by another machine's absolute artifacts path sits in
/// this ledger's own task directory (cas-ddc4). A path of the form
/// `<home>/.cas/artifacts/<project-key>/<task>/<file>` names `<task>/<file>`
/// under the same project's artifacts root on any machine, and the project key
/// differs per machine. The task directory is the ledger directory or the
/// nearest ancestor with the task's name; the caller still requires the result
/// to resolve inside the ledger directory. `None` for a relative path or one
/// that is not under an artifacts root.
fn foreign_capture(ledger_dir: &Path, cited: &str) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let cited = Path::new(cited);
    if !cited.is_absolute() {
        return None;
    }
    let parts: Vec<_> = cited.components().collect();
    // Match either the default `<home>/.cas/artifacts/<project-key>/<task>/<file>`
    // layout or a nondefault `[factory] artifacts_root` layout
    // `<root>/<project-key>/<task>/<file>` whose `<project-key>` matches
    // `cas_types::factory_scratch::is_project_key` (C-rest #6).
    let under_project = parts
        .windows(2)
        .position(|pair| pair[0].as_os_str() == ".cas" && pair[1].as_os_str() == "artifacts")
        .and_then(|artifacts| parts.get(artifacts + 3..))
        .or_else(|| {
            let key_idx = parts.iter().position(|part| {
                matches!(
                    part,
                    Component::Normal(seg)
                        if seg.to_str().is_some_and(cas_types::factory_scratch::is_project_key)
                )
            })?;
            parts.get(key_idx + 1..)
        })?;
    if under_project.len() < 2 || !under_project.iter().all(|part| matches!(part, Component::Normal(_))) {
        return None;
    }
    let task_dir = ledger_dir
        .ancestors()
        .find(|dir| dir.file_name() == Some(under_project[0].as_os_str()))?;
    Some(task_dir.parent()?.join(under_project.iter().collect::<std::path::PathBuf>()))
}

/// The task a canonical ledger was written for: the id in its
/// `# QA evidence: <id>` title, unless its `covers:` header names `task_id`.
/// `None` when the ledger does not name another task.
pub fn foreign_owner(body: &str, task_id: &str) -> Option<String> {
    let heading = body
        .lines()
        .find_map(|line| line.trim().strip_prefix("# QA evidence:"))?
        .trim();
    // A descriptive suffix is prose; the leading valid task ID is protocol data.
    // Preserve invalid headings as foreign rather than silently granting ownership.
    let first = heading.split_whitespace().next()?;
    let owner = if covered_task_id(first).is_ok() { first } else { heading };
    let covered = coverage(body).covers.is_some_and(|ids| ids.iter().any(|id| id == task_id));
    (!owner.is_empty() && owner != task_id && !covered).then(|| owner.to_string())
}

/// True when `body` declares itself a canonical QA evidence ledger: the
/// scaffold's `# QA evidence:` title, a `schema:` header or the matrix header.
/// Any other `LEDGER.md` (a no-code audit report) is ordinary prose and tables.
pub fn declares_canonical(body: &str) -> bool {
    let expected = cells(HEADER);
    let mut fence = false;
    body.lines().map(str::trim).any(|line| {
        if line.starts_with("```") || line.starts_with("~~~") {
            fence = !fence;
            return false;
        }
        !fence
            && (DECLARATION_MARKERS.iter().any(|marker| line.starts_with(marker))
                || (line.contains('|') && cells(line) == expected))
    })
}

/// Line prefixes that declare a canonical QA ledger. Task start announces
/// these same markers, so start and close classify a `LEDGER.md` alike.
pub const DECLARATION_MARKERS: [&str; 2] = ["# QA evidence:", "schema:"];

pub fn minimum_rows(task: &cas_types::Task) -> usize {
    if task.execution_note.as_deref() != Some("no-code") && !task.demo_statement.trim().is_empty() {
        4
    } else {
        1
    }
}

/// Honest starting point. Predicted journeys retain their IDs for G8 coverage.
pub fn scaffold(task: &cas_types::Task, journeys: &[(String, String)], revision: &str) -> String {
    scaffold_with_coverage(task, journeys, revision, &[])
}

pub fn scaffold_with_coverage(
    task: &cas_types::Task,
    journeys: &[(String, String)],
    revision: &str,
    covers: &[String],
) -> String {
    let no_code = task.execution_note.as_deref() == Some("no-code");
    let mut rows: Vec<_> = journeys
        .iter()
        .map(|(id, name)| (id.clone(), name.clone()))
        .collect();
    let min = minimum_rows(task);
    if rows.is_empty() {
        rows.push((
            "M01".into(),
            if task.demo_statement.is_empty() {
                "Review delivery evidence".into()
            } else {
                task.demo_statement.clone()
            },
        ));
    }
    for name in ["Invalid input", "Boundary condition", "Adjacent surface"] {
        if rows.len() < min {
            let mut index = rows.len() + 1;
            while rows.iter().any(|(id, _)| id == &format!("M{index:02}")) {
                index += 1;
            }
            rows.push((format!("M{index:02}"), name.into()));
        }
    }
    let verdict = if no_code {
        "NOT A ROUTE"
    } else {
        "NOT EXERCISED: not run against the named build"
    };
    let clean = |s: &str| s.replace(['\n', '\r'], " ").replace('|', "\\|");
    let coverage = if covers.is_empty() { String::new() }
        else { format!("covers: {}\n", covers.join(", ")) };
    let mut out = format!(
        "# QA evidence: {}\n\nschema: 2\n{coverage}build: {}\nscope: {}\nsurface: {}\nbudget: 30 minutes\ncells={}; PASS=0; FAIL=0; NOT EXERCISED={}; NOT A ROUTE={}\nlabels: source-inferred={}\nsweep: not configured\n\n{}\n| --- | --- | --- | --- | --- | --- | --- | --- |\n",
        task.id,
        clean(revision),
        clean(&task.title),
        if no_code {
            "no-code delivery"
        } else {
            "fill in the exercised surface"
        },
        rows.len(),
        if no_code { 0 } else { rows.len() },
        if no_code { rows.len() } else { 0 },
        rows.len(),
        HEADER
    );
    for (id, name) in rows {
        out.push_str(&format!("| {} | {} | Describe the expected outcome [source: path:line] | {} | {verdict} | source-inferred | - | - |\n", clean(&id), clean(&name), if no_code { "No runtime route; review the delivery artifact" } else { "Not run; capture against the named build" }));
    }
    out.push_str("\n## Constants vs expectation\n\n| constant | location | visible contract | predictable? | defect task |\n| --- | --- | --- | --- | --- |\n\n## Contradictions\n\n| terminal state | surface | visible claim | conflicting surface | defect task |\n| --- | --- | --- | --- | --- |\n\n## Honesty\n\nRecord unavailable devices, automation artifacts and unrun conditions here.\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_verdicts_require_cited_visible_evidence_cas_3d6d() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LEDGER.md");
        std::fs::write(dir.path().join("capture.txt"), "captured user result").unwrap();
        for (schema, expected, observed, verdict, diagnostic) in [
            ("schema: 2", "Revised hook [source: docs/guide.md:17]", "database: row saved; credits charged", "PASS", Some("visible_outcome")),
            ("schema: 2", "Invented Make It Mine offer", "visible: offer shown", "FAIL", Some("expectation_source")),
            ("schema: 2", "Revised hook", "visible: revised card", "PASS", Some("expectation_source")),
            ("schema: 2", "Revised hook [source: docs/guide.md:17]", "visible: revised card; readback: row saved", "PASS", None),
            ("schema: 2", "Created [source: docs/api.md:9]", "http: 201 created", "PASS", None),
            ("schema: 2", "Usage [source: docs/cli.md:3]", "terminal: Usage: app", "PASS", None),
            ("schema: 2", "Usage (skills/local-image/scripts/gen:213)", "terminal: Usage: app", "PASS", None),
            ("schema: 2", "Usage [source: README:3]", "terminal: Usage: app", "PASS", None),
            ("schema: 2", "Updated task [source: app/explorer/(protected)/tasks/[id]/TaskDetailClient.tsx:638]", "visible: task updated", "PASS", None),
            ("schema: 2", "Item page [source: pages/items/[itemId].tsx:12]", "visible: item shown", "PASS", None),
            ("schema: 2", "Docs page [source: app/[[...slug]]/page.tsx:3]", "visible: docs shown", "PASS", None),
            ("schema: 2", "Usage (skills/local-image/scripts/gen:0)", "terminal: Usage: app", "PASS", Some("expectation_source")),
            ("schema: 2", "Usage at 12:30", "terminal: Usage: app", "PASS", Some("expectation_source")),
            ("schema: 2", "Usage https://example.com/scripts/gen.py:213", "terminal: Usage: app", "PASS", Some("expectation_source")),
            ("schema: 2", "Updated task [source: https://example.com/app/explorer/(protected)/tasks/[id]/TaskDetailClient.tsx:638]", "visible: task updated", "PASS", Some("expectation_source")),
            ("schema: 2", "Hook [source: docs/guide.md:0]", "visible: revised card", "PASS", Some("expectation_source")),
            ("schema: 3", "Hook", "database: row saved", "PASS", Some("ledger_schema")),
            ("schema: 1", "Legacy expectation", "database: row saved", "PASS", None),
            ("", "Legacy expectation", "database: row saved", "PASS", None),
        ] {
            let pass = usize::from(verdict == "PASS");
            let body = format!("{schema}\ncells=1; PASS={pass}; FAIL={}; NOT EXERCISED=0\nlabels: real-build=1\n{HEADER}\n| M01 | revise | {expected} | {observed} | {verdict} | real-build | capture.txt | cas-fixture |\n", 1 - pass);
            std::fs::write(&path, body).unwrap();
            let report = check_ledger(&path, None);
            match diagnostic {
                Some(code) => assert!(report.diagnostics.iter().any(|d| d.code == code), "{observed}: {}", report.refusal()),
                None => assert!(report.ok, "{}", report.refusal()),
            }
        }
    }

    #[test]
    fn scaffold_round_trip_preserves_honest_rows_and_task_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LEDGER.md");
        let mut task = cas_types::Task::new("cas-ledger".into(), "CLI | evidence".into());
        task.demo_statement = "Open command help".into();
        let journeys = vec![("M02".into(), "Help | reader".into())];
        for no_code in [false, true] {
            task.execution_note = no_code.then(|| "no-code".into());
            std::fs::write(&path, scaffold(&task, &journeys, "fixture-revision")).unwrap();
            let report = check_ledger(&path, Some(&task));
            assert!(report.ok, "{}", report.refusal());
            assert_eq!(report.rows[0].id, "M02");
            assert_eq!(report.rows[0].cell, "Help | reader");
            assert_eq!(report.rows.len(), if no_code { 1 } else { 4 });
            assert!(report.rows.iter().all(|r| r.verdict
                == if no_code {
                    Verdict::NotARoute
                } else {
                    Verdict::NotExercised
                }));
        }
    }

    #[test]
    fn one_frame_cannot_grade_two_steps_gh1513() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("LEDGER.md");
        for (name, body) in [("a.png", "frame a"), ("copy-of-a.png", "frame a"), ("b.png", "frame b")] {
            std::fs::write(dir.path().join(name), [b"\x89PNG\r\n\x1a\n".as_slice(), body.as_bytes()].concat()).unwrap();
        }
        std::fs::write(dir.path().join("run.log"), "terminal: ok").unwrap();
        for (schema, cited, reused) in [
            ("schema: 2\n", ["a.png", "a.png"], true),
            ("schema: 2\n", ["a.png", "copy-of-a.png"], true),
            ("schema: 2\n", ["a.png", "b.png"], false),
            ("schema: 2\n", ["run.log", "run.log"], false),
            ("", ["a.png", "copy-of-a.png"], false),
        ] {
            let rows: String = cited.iter().enumerate().map(|(i, cell)| format!(
                "| M0{} | step | ok [source: docs/guide.md:1] | visible: ok | PASS | real-build | {cell} | - |\n", i + 1)).collect();
            std::fs::write(&path, format!("{schema}cells=2; PASS=2; FAIL=0; NOT EXERCISED=0\nlabels: real-build=2\n{HEADER}\n{rows}")).unwrap();
            let report = check(&path, 1);
            assert_eq!(report.ok, !reused, "{schema}{cited:?}: {}", report.refusal());
            assert_eq!(report.diagnostics.iter().any(|d| d.code == "capture_reused"), reused, "{cited:?}");
        }
    }

    /// cas-ddc4: ledgers written on prowl cite captures by `/Users/...` paths.
    /// Restored on soundwave, the same files sit in this task's directory.
    #[test]
    fn a_capture_cited_by_another_machines_artifacts_path_resolves_to_the_local_file_cas_ddc4() {
        let home = tempfile::tempdir().unwrap();
        let task_dir = home.path().join(".cas/artifacts/cassy-local/cas-7555a");
        std::fs::create_dir_all(task_dir.join("logs")).unwrap();
        std::fs::write(task_dir.join("selected-tests-UkVUFi.log"), "test: PASS").unwrap();
        std::fs::write(task_dir.join("logs/nested.log"), "test: PASS").unwrap();
        let path = task_dir.join("LEDGER.md");
        let ledger = |cited: &str| format!(
            "cells=1; PASS=1; FAIL=0; NOT EXERCISED=0\nlabels: real-build=1\n{HEADER}\n| M01 | tests | pass | pass | PASS | real-build | {cited} | - |\n"
        );
        let foreign = "/Users/pippenz/.cas/artifacts/cassy-ee10/cas-7555a";
        for (cited, accepted) in [
            (format!("{foreign}/selected-tests-UkVUFi.log"), true),
            (format!("{foreign}/logs/nested.log"), true),
            (format!("{foreign}/missing.log"), false),
            (format!("{foreign}/../../../etc/passwd"), false),
            ("/Users/pippenz/.cas/artifacts/cassy-ee10/cas-other/selected-tests-UkVUFi.log".to_string(), false),
            ("/Users/pippenz/elsewhere/cas-7555a/selected-tests-UkVUFi.log".to_string(), false),
        ] {
            let body = ledger(&cited);
            std::fs::write(&path, &body).unwrap();
            let report = check(&path, 1);
            assert_eq!(report.ok, accepted, "{cited}: {}", report.refusal());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body, "the check never rewrites the ledger");
        }
    }

    #[test]
    fn diagnostics_reject_bad_counts_labels_verdicts_and_escaping_captures() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        env.set_current_dir(dir.path());
        let path = Path::new("LEDGER.md");
        let base = format!(
            "cells=1; PASS=1; FAIL=0; NOT EXERCISED=0\nlabels: real-build=1\n{HEADER}\n| M01 | help | usage | usage | PASS | real-build | capture.txt | - |\n"
        );
        std::fs::write(dir.path().join("capture.txt"), "usage").unwrap();
        std::fs::write(&path, &base).unwrap();
        assert!(check(&path, 1).ok);
        let absolute = dir.path().join("capture.txt");
        std::fs::write(path, base.replace("capture.txt", absolute.to_str().unwrap())).unwrap();
        assert!(check(path, 1).ok);
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(path, base.replace("capture.txt", outside.path().to_str().unwrap())).unwrap();
        assert!(check(path, 1).diagnostics.iter().any(|d| d.code == "capture"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), dir.path().join("escape.txt")).unwrap();
            std::fs::write(path, base.replace("capture.txt", dir.path().join("escape.txt").to_str().unwrap())).unwrap();
            assert!(check(path, 1).diagnostics.iter().any(|d| d.code == "capture"));
        }
        // cas-f0c5: init copies the task title into scope; quoted verdict text is not a count.
        let quoted = "# QA evidence: cas-c6e3\nscope: CI flake gate prints 'FAIL: 0 flaky test(s)' on a real failure\nsurface: PASS: 3 rows\n";
        std::fs::write(&path, format!("{quoted}{base}")).unwrap();
        let report = check(&path, 1);
        assert!(report.ok, "scope text is not a headline count: {}", report.refusal());
        std::fs::write(
            &path,
            base.replace(
                "labels: real-build=1",
                "labels: fixture=0; real-build=1; eyewitness=0",
            ),
        )
        .unwrap();
        let report = check(&path, 1);
        assert!(report.ok, "zero label counts: {}", report.refusal());
        for (body, code) in [
            (base.replace("cells=1", "cells=2"), "count"),
            (
                base.replace("labels: real-build=1", "labels: real-build=2"),
                "label_counts",
            ),
            (base.replace("| PASS |", "| partial |"), "verdict"),
            (base.replace("real-build", "source-inferred"), "source_pass"),
            (
                base.replace("| real-build |", "| real-build/fixture |"),
                "label",
            ),
            (base.replace("capture.txt", "../outside.txt"), "capture"),
            (base.replace("capture.txt", "missing.txt"), "capture"),
            (format!("{base}schema: 2\n"), "ledger_schema"),
        ] {
            std::fs::write(&path, body).unwrap();
            let report = check(&path, 1);
            assert!(
                !report.ok && report.diagnostics.iter().any(|d| d.code == code),
                "{code}: {}",
                report.refusal()
            );
        }
        // A fenced example is not proof; other audit tables do not count.
        assert_eq!(parse(&format!("```\n{base}```\n"), 1).rows.len(), 0);
    }
}
