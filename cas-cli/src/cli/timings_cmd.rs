//! `cas timings` (cas-01d5): the recent seconds of each launch, update and
//! reload phase, one column per machine.
//!
//! The marks live in each machine's own `~/.cas/timings.jsonl`; `--from <host>`
//! reads another machine's over ssh, so one command lines prowl up against
//! soundwave.

use std::io;
use crate::bounded_process::Command;

use anyhow::{Context, Result, bail};
use clap::Args;

use crate::timings::{self, Kind, Mark, PhaseStat, Summary};
use crate::ui::components::table::Column as TableColumn;
use crate::ui::components::{Border, Formatter, Renderable, Table};
use crate::ui::theme::ActiveTheme;

#[derive(Args, Debug, Clone)]
pub struct TimingsArgs {
    /// Also read this machine's timings over ssh (repeatable), e.g. `--from prowl`
    #[arg(long = "from", value_name = "SSH_HOST")]
    from: Vec<String>,
    /// Print this machine's marks as JSON, for another machine's `--from`
    #[arg(long, hide = true)]
    export: bool,
}

pub(crate) fn execute(args: &TimingsArgs) -> Result<()> {
    if args.export {
        println!("{}", serde_json::to_string(&timings::recorded())?);
        return Ok(());
    }
    let mut machines = vec![(local_label(), timings::recorded())];
    for host in &args.from {
        match fetch(host) {
            Ok(marks) => machines.push((host.rsplit('@').next().unwrap_or(host).to_owned(), marks)),
            Err(error) => eprintln!("warning: no timings from {host}: {error:#}"),
        }
    }
    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
    render(&machines, &mut fmt)?;
    Ok(())
}

fn local_label() -> String {
    hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
        .map(|name| name.split('.').next().unwrap_or(&name).to_owned())
        .unwrap_or_else(|| "this machine".to_owned())
}

/// Another machine's marks. Its non-interactive ssh shell may not have `cas` on
/// PATH, so the install directory goes first.
fn fetch(host: &str) -> Result<Vec<Mark>> {
    if host.starts_with('-') {
        bail!("not an ssh host");
    }
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "--", host])
        .arg("PATH=\"$HOME/.local/bin:$PATH\" cas timings --export")
        .output()
        .context("could not run ssh")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("{}", stderr.lines().find(|line| !line.trim().is_empty()).unwrap_or("ssh failed").trim());
    }
    serde_json::from_slice(&output.stdout)
        .context("unreadable reply; does that machine run a Cassy with `cas timings`?")
}

fn render(machines: &[(String, Vec<Mark>)], fmt: &mut Formatter<'_>) -> io::Result<()> {
    let mut shown = false;
    let mut listed = false;
    let mut dialog = false;
    for kind in Kind::ALL {
        let summaries: Vec<(&str, Summary)> = machines
            .iter()
            .map(|(label, marks)| (label.as_str(), timings::summarize(kind, &timings::runs(kind, marks))))
            .collect();
        if summaries.iter().all(|(_, summary)| summary.runs == 0) {
            continue;
        }
        shown = true;
        listed |= !kind.milestones().is_empty();
        dialog |= kind == Kind::Dialog;
        fmt.subheading(&format!("{}: median seconds per phase", kind.as_str()))?;
        table(kind, &summaries).render(fmt)?;
        fmt.newline()?;
    }
    if shown {
        fmt.write_muted("slowest: the phase with the largest median. last Ns !: the latest run took over twice its median.")?;
        if listed {
            fmt.newline()?;
            fmt.write_muted("listed: the hub's first sessions listing that holds the session; the Commander dialog closes a poll later.")?;
        }
        if dialog {
            fmt.newline()?;
            fmt.write_muted("dialog: the wait from the click to the Commander dialog closing, timed by the browser. accepted is the click reaching the hub, dialog_closed the close after the listing.")?;
        }
    } else {
        fmt.write_text("No timings recorded yet. Launch a session from Commander or run `cas update`.")?;
    }
    fmt.newline()
}

fn table(kind: Kind, summaries: &[(&str, Summary)]) -> Table {
    let mut columns = vec![TableColumn::new("phase")];
    columns.extend(summaries.iter().map(|(label, summary)| {
        let runs = summary.runs;
        TableColumn::new(format!("{label} ({runs} run{})", if runs == 1 { "" } else { "s" }))
    }));
    let mut rows = Vec::new();
    for name in kind.chain()[1..].iter().copied() {
        rows.extend(row(name, summaries, |summary| summary.phases.iter().find(|stat| stat.name == name)));
    }
    rows.extend(row("total", summaries, |summary| summary.total.as_ref()));
    for name in kind.milestones().iter().copied() {
        rows.extend(row(name, summaries, |summary| summary.milestones.iter().find(|stat| stat.name == name)));
    }
    Table::new().columns_detailed(columns).rows(rows).border(Border::None).indent(2)
}

/// One row, or none when no machine has the phase.
fn row<'a>(
    label: &str,
    summaries: &'a [(&str, Summary)],
    find: impl Fn(&'a Summary) -> Option<&'a PhaseStat>,
) -> Option<Vec<String>> {
    let stats: Vec<Option<&PhaseStat>> = summaries.iter().map(|(_, summary)| find(summary)).collect();
    if stats.iter().all(Option::is_none) {
        return None;
    }
    let mut cells = vec![label.to_owned()];
    cells.extend(
        summaries
            .iter()
            .zip(stats)
            .map(|((_, summary), stat)| cell(stat, summary.slowest.as_deref() == Some(label))),
    );
    Some(cells)
}

fn cell(stat: Option<&PhaseStat>, slowest: bool) -> String {
    let Some(stat) = stat else { return "-".to_owned() };
    let mut text = format!("{:.1}s", stat.median);
    if slowest {
        text.push_str(" slowest");
    }
    if stat.outlier {
        text.push_str(&format!(" last {:.1}s !", stat.last));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::OutputMode;

    /// One Commander launch: the click at `at`, each phase `gaps_ms` after the last.
    fn launch(run: &str, at: i64, gaps_ms: [i64; 9], listed_ms: i64) -> Vec<Mark> {
        let mut t = at;
        let mut marks = vec![Mark::at(Kind::Launch, run, "accepted", t)];
        for (name, gap) in Kind::Launch.chain()[1..].iter().zip(gaps_ms) {
            t += gap;
            marks.push(Mark::at(Kind::Launch, run, name, t));
        }
        marks.push(Mark::at(Kind::Launch, run, "listed", at + listed_ms));
        marks
    }

    /// prowl stalls in `spawn` on its latest launch; soundwave is steady and
    /// slowest in `daemon_up`. One table puts both side by side.
    #[test]
    fn two_machines_read_side_by_side_with_the_slowest_phase_and_the_stall_marked() {
        let prowl_gaps = |spawn| [1_000, 200, 300, spawn, 2_000, 1_000, 3_000, 1_000, 2_000];
        let prowl: Vec<Mark> = [
            launch("a", 0, prowl_gaps(6_000), 9_000),
            launch("b", 100_000, prowl_gaps(6_000), 9_000),
            launch("c", 200_000, prowl_gaps(15_000), 18_000),
        ]
        .concat();
        // The browser behind prowl's slow launch clicked 2 s before the hub accepted it and closed the dialog 6 s after the listing.
        let prowl: Vec<Mark> = [prowl, vec![Mark::at(Kind::Launch, "c", "click", 198_000), Mark::at(Kind::Launch, "c", "dialog_closed", 224_000)]].concat();
        let soundwave_gaps = [500, 100, 100, 800, 1_500, 4_000, 1_000, 500, 700];
        let soundwave: Vec<Mark> = (0..3).flat_map(|n| launch(&format!("s{n}"), n * 100_000, soundwave_gaps, 7_000)).collect();

        let mut bytes = Vec::new();
        let mut fmt = Formatter::new(&mut bytes, OutputMode::Plain, ActiveTheme::default(), 120);
        render(&[("prowl".to_owned(), prowl), ("soundwave".to_owned(), soundwave)], &mut fmt).unwrap();
        let text = String::from_utf8(bytes).unwrap();

        let line = |name: &str| {
            text.lines().map(str::trim).find(|line| line.starts_with(name)).unwrap_or_else(|| panic!("no {name} row in:\n{text}")).to_owned()
        };
        assert!(text.contains("prowl (3 runs)") && text.contains("soundwave (3 runs)"), "{text}");
        assert!(line("spawn").contains("6.0s slowest last 15.0s !") && line("spawn").contains("0.8s"), "{text}");
        assert!(line("daemon_up").contains("4.0s slowest"), "{text}");
        assert!(line("total").contains("16.5s"), "{text}");
        assert!(line("listed").contains("9.0s") && line("listed").contains("7.0s"), "{text}");
        assert!(text.contains("dialog: median seconds per phase") && text.contains("prowl (1 run)"), "{text}");
        assert!(line("dialog_closed").contains("6.0s") && line("dialog_closed").ends_with('-'), "{text}");
        assert!(!text.contains("update:") && !text.contains("reload:"), "kinds with no runs are left out:\n{text}");
    }
}
