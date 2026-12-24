//! Recipe walks: every step leaves a numbered index and a settled screenshot,
//! and the bundle's LEDGER.md follows `cas qa ledger check`.

use super::ui::{Action, Device, Direction, Screen};
use crate::qa_ledger::HEADER;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    name: String,
    /// App under test: scopes logcat and decides whose crash fails the walk.
    package: String,
    /// Named build, copied to the ledger.
    build: String,
    steps: Vec<Step>,
}

/// One key per step, as in `- tap: Sign in`.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Step {
    open: Option<String>,
    tap: Option<String>,
    #[serde(rename = "type")]
    enter: Option<Enter>,
    key: Option<String>,
    swipe: Option<Direction>,
    expect: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Enter {
    into: String,
    text: String,
}

enum Move {
    Act(Action),
    Expect(String),
}

impl Step {
    fn parse(self) -> Result<Move> {
        let mut moves: Vec<Move> = [
            self.open.map(|target| Action::Open { target }),
            self.tap.map(|element| Action::Tap { element }),
            self.enter.map(|enter| Action::Type { element: enter.into, text: enter.text }),
            self.key.map(|name| Action::Key { name }),
            self.swipe.map(|direction| Action::Swipe { direction }),
        ].into_iter().flatten().map(Move::Act).collect();
        moves.extend(self.expect.map(Move::Expect));
        ensure!(moves.len() == 1, "each step takes exactly one of open, tap, type, key, swipe or expect");
        Ok(moves.remove(0))
    }
}

impl Move {
    /// What the timeline says. Typed text may be a credential, so only its length.
    fn describe(&self) -> String {
        match self {
            Move::Act(Action::Open { target }) => format!("open {target}"),
            Move::Act(Action::Tap { element }) => format!("tap {element:?}"),
            Move::Act(Action::Type { element, text }) => format!("type {} characters into {element:?}", text.len()),
            Move::Act(Action::Key { name }) => format!("key {name}"),
            Move::Act(Action::Swipe { direction }) => format!("swipe {direction:?}").to_lowercase(),
            Move::Expect(label) => format!("expect {label:?}"),
        }
    }
}

#[derive(Serialize)]
struct Entry {
    step: usize,
    action: String,
    at: String,
    millis: u128,
    screenshot: Option<String>,
    ui: Option<String>,
    capture: Option<String>,
    diff: Vec<String>,
    error: Option<String>,
}

#[derive(Serialize)]
pub struct Outcome {
    pub ledger: PathBuf,
    pub steps: usize,
    pub failure: Option<String>,
}

pub fn run(device: &Device, recipe_path: &Path, out: &Path, task: Option<&str>) -> Result<Outcome> {
    let source = std::fs::read_to_string(recipe_path).with_context(|| format!("read {}", recipe_path.display()))?;
    let recipe: Recipe = serde_yaml::from_str(&source).with_context(|| format!("parse {}", recipe_path.display()))?;
    let moves = recipe.steps.into_iter().map(Step::parse).collect::<Result<Vec<_>>>()?;
    ensure!(moves.iter().any(|step| matches!(step, Move::Expect(_))), "a walk needs at least one expect step to prove anything");
    ensure!(recipe.package.chars().all(|c| c.is_ascii_alphanumeric() || "._".contains(c)), "invalid package {:?}", recipe.package);
    if out.read_dir().is_ok_and(|mut entries| entries.next().is_some()) {
        bail!("{} is not empty; existing evidence is preserved", out.display());
    }
    std::fs::create_dir_all(out.join("screenshots"))?;
    std::fs::create_dir_all(out.join("ui"))?;
    std::fs::write(out.join("recipe.yaml"), redact(&source))?;

    let since = device.shell("date +%s.%N")?;
    let (seconds, fraction) = since.trim().split_once('.').unwrap_or((since.trim(), "0"));
    ensure!(!seconds.is_empty() && seconds.bytes().all(|b| b.is_ascii_digit()), "device clock returned {since:?}");
    let millis: String = fraction.chars().filter(char::is_ascii_digit).take(3).collect();
    let since = format!("{seconds}.{millis:0<3}");

    let mut timeline = Vec::new();
    let mut before = Screen::default();
    for (at, step) in moves.iter().enumerate() {
        let entry = walk_step(device, step, at + 1, out, &mut before)?;
        let failed = entry.error.is_some();
        timeline.push(entry);
        if failed {
            break;
        }
    }
    std::fs::write(out.join("timeline.json"), serde_json::to_vec_pretty(&timeline)?)?;

    let crash = device.shell(&format!("logcat -d -b crash -v threadtime -T {since}"))?;
    std::fs::write(out.join("logcat-crash.txt"), &crash)?;
    // An app that died has no pid; keep every process then.
    let main = device.shell(&format!(
        "pid=$(pidof -s {}); logcat -d -b main,system -v threadtime -T {since} ${{pid:+--pid=$pid}}", recipe.package))?;
    std::fs::write(out.join("logcat-main.txt"), main)?;

    let crashed = crash.contains(&recipe.package);
    // A crash explains the step it broke, so it comes first.
    let failures: Vec<String> = crashed.then(|| format!("{} crashed; see logcat-crash.txt", recipe.package)).into_iter()
        .chain(timeline.iter().find_map(|entry| entry.error.as_ref().map(|error| format!("step {}: {error}", entry.step))))
        .collect();
    let failure = (!failures.is_empty()).then(|| failures.join("\n"));
    let ledger = out.join("LEDGER.md");
    let lines = step_lines(&source);
    std::fs::write(&ledger, render_ledger(task, &recipe.name, &recipe.build, &device.serial, &moves, &lines, &timeline, crashed, out))?;
    Ok(Outcome { ledger, steps: timeline.len(), failure })
}

/// Run one step. Its failure is evidence, so it is recorded with the screen it
/// left behind; only a bundle that cannot be written stops the walk.
fn walk_step(device: &Device, step: &Move, n: usize, out: &Path, before: &mut Screen) -> Result<Entry> {
    let (at, start) = (chrono::Utc::now().to_rfc3339(), Instant::now());
    let acted = match step {
        Move::Expect(label) => device.wait_for(label).map(drop),
        Move::Act(action) => {
            let screen = match action {
                Action::Tap { element } | Action::Type { element, .. } => device.wait_for(element),
                _ => Ok(before.clone()),
            };
            // A swipe needs the screen size, which the first step does not know yet.
            screen.and_then(|screen| if screen.is_unread() { device.index() } else { Ok(screen) }).and_then(|screen| {
                device.perform(action, &screen, |wanted| screen.find(wanted).with_context(|| format!("no element {wanted:?}")))
            })
        }
    };
    let mut entry = Entry {
        step: n, action: step.describe(), at, millis: 0, screenshot: None, ui: None, capture: None, diff: Vec::new(),
        error: acted.err().map(|error| format!("{error:#}")),
    };
    match device.observe(before) {
        Ok((screen, diff, frame)) => {
            // What was waited for must be in the captured evidence too.
            if let Move::Expect(label) = step && entry.error.is_none() && screen.find(label).is_none() {
                entry.error = Some(format!("{label:?} vanished before it could be captured"));
            }
            let (screenshot, ui) = (format!("screenshots/{n:02}.png"), format!("ui/{n:02}.txt"));
            frame.save(&out.join(&screenshot))?;
            std::fs::write(out.join(&ui), screen.render())?;
            entry.capture = Some(frame.note(screen.is_settled()));
            (entry.screenshot, entry.ui, entry.diff) = (Some(screenshot), Some(ui), diff);
            *before = screen;
        }
        Err(error) => { entry.error.get_or_insert(format!("{error:#}")); }
    }
    entry.millis = start.elapsed().as_millis();
    Ok(entry)
}

/// The recipe is kept as evidence; what it types is not.
fn redact(source: &str) -> String {
    regex::Regex::new(r#"(?m)(\btext:\s*)("[^"]*"|'[^']*'|[^,}\n]+)"#).expect("valid pattern")
        .replace_all(source, "$1(redacted)").into_owned()
}

/// The 1-based source line of each step, which its ledger row cites.
fn step_lines(source: &str) -> Vec<usize> {
    source.lines().enumerate()
        .skip_while(|(_, line)| !line.starts_with("steps:"))
        .filter(|(_, line)| line.trim_start().starts_with("- "))
        .map(|(at, _)| at + 1).collect()
}

#[allow(clippy::too_many_arguments)]
fn render_ledger(
    task: Option<&str>, name: &str, build: &str, serial: &str, moves: &[Move], lines: &[usize], timeline: &[Entry], crashed: bool, out: &Path,
) -> String {
    let clean = |text: &str| text.lines().next().unwrap_or_default().replace('|', "\\|");
    let (mut rows, mut pass, mut fail, mut unrun) = (String::new(), 0, 0, 0);
    let mut cited = BTreeSet::new();
    for (at, step) in moves.iter().enumerate() {
        let entry = timeline.get(at);
        let error = entry.and_then(|entry| entry.error.as_deref());
        let Move::Expect(label) = step else {
            // Actions are the route to an outcome; only a broken one earns a row.
            if let Some(error) = error {
                fail += 1;
                let evidence = entry.and_then(|entry| entry.screenshot.as_deref()).unwrap_or("timeline.json");
                rows.push_str(&format!("| S{:02} | {} | step completes [source: recipe.yaml:{}] | {} | FAIL | real-build | {evidence} | - |\n",
                    at + 1, clean(&step.describe()), lines.get(at).unwrap_or(&1), clean(error)));
            }
            continue;
        };
        let (observed, verdict, evidence) = match entry {
            None => { unrun += 1; ("not reached".into(), "NOT EXERCISED: an earlier step failed".to_owned(), "-".to_owned()) }
            Some(entry) => {
                // The ledger refuses one frame as proof of two rows; the index still tells them apart.
                let mut evidence = entry.screenshot.clone().unwrap_or_else(|| "timeline.json".into());
                if let Ok(frame) = std::fs::read(out.join(&evidence)) && !cited.insert(frame) {
                    evidence = entry.ui.clone().unwrap_or(evidence);
                }
                match error {
                    Some(error) => { fail += 1; (clean(error), "FAIL".into(), evidence) }
                    None => { pass += 1; (format!("visible: {}", clean(label)), "PASS".into(), evidence) }
                }
            }
        };
        rows.push_str(&format!("| S{:02} | {} | {} is on screen [source: recipe.yaml:{}] | {observed} | {verdict} | real-build | {evidence} | - |\n",
            at + 1, clean(name), clean(label), lines.get(at).unwrap_or(&1)));
    }
    // Reported even when every screen still looked right.
    if crashed {
        fail += 1;
        rows.push_str(&format!("| CRASH | {} | no crash during the walk [source: recipe.yaml:1] | the app crashed | FAIL | real-build | logcat-crash.txt | - |\n",
            clean(name)));
    }
    let cells = pass + fail + unrun;
    // The ledger gate reads a `# QA evidence:` title as the owning task, so only a task goes there.
    let title = task.map_or_else(|| format!("# {}", clean(name)), |task| format!("# QA evidence: {task}"));
    let covers = task.map(|task| format!("covers: {task}\n")).unwrap_or_default();
    format!(
        "{title}\n\nschema: 2\n{covers}build: {}\nscope: {}\nsurface: Android {serial}\ncells={cells}; PASS={pass}; FAIL={fail}; NOT EXERCISED={unrun}\nlabels: real-build={cells}\nsweep: not configured\n\n{HEADER}\n| --- | --- | --- | --- | --- | --- | --- | --- |\n{rows}",
        clean(build), clean(name))
}
