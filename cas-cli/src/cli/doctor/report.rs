//! Doctor report formatting and phase timing.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::cli::Cli;
use crate::ui::components::{Formatter, Verdict};
use crate::ui::theme::{ActiveTheme, Icons};

use super::{Check, CheckGroup, CheckStatus};

/// Wall time attributed to one check (cas-ba01 / GH #700).
///
/// `doctor` is a sequence of blocks that push checks onto one vector, so the
/// unit that can honestly be measured is the block, not the individual check.
/// When a block emits several checks they all carry the block's duration and
/// `shared` is set, because claiming the same 60 seconds three times over
/// without saying so would be a worse lie than the missing timing this fixes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CheckTiming {
    phase: String,
    duration: Duration,
    /// How many checks this phase produced. `1` means the duration is this
    /// check's alone.
    checks_in_phase: usize,
}

impl CheckTiming {
    fn shared(&self) -> bool {
        self.checks_in_phase > 1
    }

    /// `(1.2s)`, or `(1.2s for 3 checks)` when the phase is shared.
    fn label(&self) -> String {
        if self.shared() {
            format!(
                "({} for {} checks)",
                duration_label(self.duration),
                self.checks_in_phase
            )
        } else {
            format!("({})", duration_label(self.duration))
        }
    }
}

/// One measured block of `execute`, including blocks that produced no check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Phase {
    label: String,
    duration: Duration,
    checks: usize,
}

/// Stopwatch over `execute`'s sequential blocks.
///
/// Deliberately not a closure-wrapping API: `execute` is one long imperative
/// function with early returns, and threading every block through a closure
/// would restructure code this task has no business restructuring. `mark` is
/// called after a block and attributes the time since the previous mark to
/// whatever checks appeared in that window.
pub(super) struct PhaseRecorder {
    last: Instant,
    phases: Vec<Phase>,
    /// One entry per check, in check order.
    per_check: Vec<CheckTiming>,
}

impl PhaseRecorder {
    pub(super) fn new() -> Self {
        Self::new_at(Instant::now())
    }

    /// Start the clock at an explicit instant so timing behaviour can be
    /// asserted exactly instead of with a tolerance window.
    fn new_at(start: Instant) -> Self {
        Self {
            last: start,
            phases: Vec::new(),
            per_check: Vec::new(),
        }
    }

    /// Close the current block, attributing its elapsed time to the checks
    /// pushed since the last `mark`.
    pub(super) fn mark(&mut self, label: &str, checks: &[Check]) {
        self.mark_at(label, checks, Instant::now())
    }

    fn mark_at(&mut self, label: &str, checks: &[Check], now: Instant) {
        let duration = now.saturating_duration_since(self.last);
        self.last = now;
        let new_checks = checks.len().saturating_sub(self.per_check.len());
        self.phases.push(Phase {
            label: label.to_string(),
            duration,
            checks: new_checks,
        });
        for _ in 0..new_checks {
            self.per_check.push(CheckTiming {
                phase: label.to_string(),
                duration,
                checks_in_phase: new_checks,
            });
        }
    }

    pub(super) fn per_check(&self) -> &[CheckTiming] {
        &self.per_check
    }

    /// Phases that produced no check still spent real time; a slowest-phase
    /// table that dropped them could not account for the total.
    pub(super) fn phases(&self) -> &[Phase] {
        &self.phases
    }
}

/// Rendered report text is emitted verbatim (GH #697 / cas-a869).
///
/// A digit-grouping pass used to run over each finished line, with no way to
/// know whether a digit run was a count or part of an identifier. It turned
/// `cas-7791` into `cas-7,791`, made UUIDs and RFC3339 timestamps unpasteable,
/// and so corrupted precisely the tokens an operator copies into the next
/// command. Grouping was cosmetic; the corruption was not, so the pass is
/// gone and counts render as plain integers. Do not reintroduce a
/// post-processing pass over rendered lines — any future grouping must happen
/// where the number is still a number, before it becomes prose.
fn status_verdict(status: &CheckStatus) -> Verdict {
    match status {
        CheckStatus::Ok => Verdict::Ok,
        CheckStatus::Info => Verdict::Info,
        CheckStatus::Warning => Verdict::Warning,
        CheckStatus::Error => Verdict::Error,
    }
}

fn status_label(status: &CheckStatus, glyphs: bool) -> &'static str {
    status_verdict(status).label(glyphs)
}

fn status_name(status: &CheckStatus) -> &'static str {
    match status {
        CheckStatus::Ok => "ok",
        CheckStatus::Info => "info",
        CheckStatus::Warning => "warning",
        CheckStatus::Error => "error",
    }
}

fn full_message(check: &Check) -> String {
    check.message.clone()
}

/// Serialize the checks, adding the measured duration where one exists.
///
/// `timings` is positional: entry `i` measures check `i`. An unmeasured check
/// (an early return before the recorder ran) omits the fields rather than
/// reporting a zero, because "not measured" and "took no time" are different
/// facts and automation must be able to tell them apart.
pub(super) fn serialize_checks(checks: &[Check], timings: &[CheckTiming]) -> Vec<serde_json::Value> {
    checks
        .iter()
        .enumerate()
        .map(|(index, check)| {
            let (message, remediation) = check.parts();
            let mut value = serde_json::json!({
                "name": check.name,
                "status": status_name(&check.status),
                "message": message,
                "group": check.group().json_name(),
                "remediation": remediation,
            });
            if let (Some(timing), Some(object)) = (timings.get(index), value.as_object_mut()) {
                object.insert(
                    "duration_ms".to_string(),
                    serde_json::json!(timing.duration.as_millis() as u64),
                );
                object.insert("phase".to_string(), serde_json::json!(timing.phase));
                object.insert(
                    "duration_shared".to_string(),
                    serde_json::json!(timing.shared()),
                );
            }
            value
        })
        .collect()
}

fn duration_label(duration: Duration) -> String {
    if duration.as_secs() == 0 {
        format!("{}ms", duration.as_millis())
    } else {
        format!("{:.1}s", duration.as_secs_f64())
    }
}

/// Wrap at word boundaries. A single token wider than the line (a scope id, a
/// URL) is cut with an ellipsis rather than split across lines: a split token
/// reads as two tokens, and `--verbose` prints every message whole.
fn wrap_report_text(text: &str, width: usize, glyphs: bool) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }

    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();

    for word in text.split_whitespace() {
        let word = if word.chars().count() > width {
            cut_with_ellipsis(word, width, glyphs)
        } else {
            word.to_string()
        };
        let word_len = word.chars().count();
        if current.is_empty() {
            current = word;
        } else if current.chars().count() + 1 + word_len <= width {
            current.push(' ');
            current.push_str(&word);
        } else {
            lines.push(std::mem::replace(&mut current, word));
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Body text is written in the terminal's own foreground: only marks carry
/// colour, so a line reads on a light or a dark screen alike (cas-4df0).
fn write_report_line(fmt: &mut Formatter<'_>, text: &str) -> std::io::Result<()> {
    fmt.write_text(text)?;
    fmt.newline()
}

/// One finding row: coloured mark, name (with a repeat count when identical
/// findings were collapsed), then the message wrapped under a hanging indent.
/// Lines a finding's cause or remedy may take in the grouped view before it
/// is cut with an ellipsis; `--verbose` prints every message whole. Three
/// lines is name → cause → remedy territory; a longer message is a paragraph
/// the reader asked not to be given (cas-cli-craft).
const FINDING_MAX_LINES: usize = 3;

/// Keep the first `max_lines` of a wrapped message, ending the last kept line
/// with an ellipsis when anything was dropped.
fn cap_lines(mut lines: Vec<String>, max_lines: usize, width: usize, glyphs: bool) -> Vec<String> {
    if lines.len() <= max_lines {
        return lines;
    }
    lines.truncate(max_lines.max(1));
    if let Some(last) = lines.last_mut() {
        *last = cut_with_ellipsis(&format!("{last} "), width, glyphs);
    }
    lines
}

/// `text` cut to at most `width` cells, ending in `…` (or `...` on a locale
/// that cannot show it) so the cut is visible.
fn cut_with_ellipsis(text: &str, width: usize, glyphs: bool) -> String {
    let ellipsis = if glyphs { "\u{2026}" } else { "..." };
    let keep = width.saturating_sub(ellipsis.chars().count()).max(1);
    let mut cut: String = text.chars().take(keep).collect();
    cut.push_str(ellipsis);
    cut
}

fn write_finding(
    fmt: &mut Formatter<'_>,
    check: &Check,
    repeats: usize,
    name_width: usize,
    width: usize,
    verbose: bool,
) -> std::io::Result<()> {
    if check.name == "communication SLOs" {
        fmt.write_raw("  ")?;
        fmt.mark(status_verdict(&check.status))?;
        fmt.write_bold_plain(" communication SLOs")?;
        fmt.newline()?;
        for line in check.message.lines() {
            for part in wrap_report_text(line, width.saturating_sub(4), fmt.unicode()) {
                write_report_line(fmt, &format!("    {part}"))?;
            }
        }
        return Ok(());
    }
    let max_lines = if verbose { usize::MAX } else { FINDING_MAX_LINES };
    let times = if fmt.unicode() { "\u{00d7}" } else { "x" };
    let name = if repeats > 1 {
        format!("{} {times}{repeats}", check.name)
    } else {
        check.name.clone()
    };
    let mark = status_label(&check.status, fmt.glyphs());
    let prefix_width = 2 + mark.chars().count() + 1 + name_width + 2;
    let available = width.saturating_sub(prefix_width).max(1);
    let (message, remediation) = check.parts();
    let glyphs = fmt.unicode();
    let message_lines = cap_lines(
        wrap_report_text(&message, available, glyphs),
        max_lines,
        available,
        glyphs,
    );
    let hanging_indent = " ".repeat(prefix_width);
    for (line_index, message_line) in message_lines.iter().enumerate() {
        if line_index == 0 {
            fmt.write_raw("  ")?;
            fmt.mark(status_verdict(&check.status))?;
            fmt.write_raw(" ")?;
            fmt.write_bold_plain(&format!("{name:<name_width$}"))?;
            fmt.write_raw("  ")?;
            fmt.write_text(message_line)?;
            fmt.newline()?;
        } else {
            write_report_line(fmt, &format!("{hanging_indent}{message_line}"))?;
        }
    }
    if let Some(remediation) = remediation {
        let indent = 4;
        let arrow_width = Icons::arrow_right(fmt.unicode()).chars().count() + 1;
        let remedy_width = width.saturating_sub(indent + arrow_width).max(1);
        let remedy_lines = cap_lines(
            wrap_report_text(&remediation, remedy_width, glyphs),
            max_lines,
            remedy_width,
            glyphs,
        );
        let mut remedy_lines = remedy_lines.into_iter();
        if let Some(first) = remedy_lines.next() {
            fmt.remedy(indent, &first)?;
        }
        let continuation = " ".repeat(indent + arrow_width);
        for line in remedy_lines {
            write_report_line(fmt, &format!("{continuation}{line}"))?;
        }
    }
    Ok(())
}

fn write_ok_section_line(
    fmt: &mut Formatter<'_>,
    group: CheckGroup,
    checks: &[&Check],
    width: usize,
) -> std::io::Result<()> {
    let label = format!("{:<14}", group.label());
    let indent = " ".repeat(14);
    let mark_width = status_label(&CheckStatus::Ok, fmt.glyphs()).chars().count();
    let mut used = label.chars().count();
    let mut first_on_line = true;
    fmt.write_raw(&label)?;
    for check in checks {
        let pair_width = mark_width + 1 + check.name.chars().count();
        let gap = if first_on_line { 0 } else { 2 };
        if !first_on_line && used + gap + pair_width > width {
            fmt.newline()?;
            fmt.write_raw(&indent)?;
            used = indent.len();
            first_on_line = true;
        }
        if !first_on_line {
            fmt.write_raw("  ")?;
            used += 2;
        }
        fmt.mark(Verdict::Ok)?;
        fmt.write_raw(" ")?;
        fmt.write_text(&check.name)?;
        used += pair_width;
        first_on_line = false;
    }
    fmt.newline()
}

/// Phases faster than this are noise in the slowest-phase table; the table
/// exists to point at the one check that spent the minute (GH #700).
const SLOW_PHASE_THRESHOLD: Duration = Duration::from_millis(100);

fn render_report(
    fmt: &mut Formatter<'_>,
    checks: &[Check],
    timings: &[CheckTiming],
    phases: &[Phase],
    canonical_id: &str,
    version: &str,
    elapsed: Duration,
    verbose: bool,
) -> std::io::Result<()> {
    let width = match fmt.width() as usize {
        width if width < 40 => 80,
        width => width,
    };
    let ok = checks
        .iter()
        .filter(|check| matches!(check.status, CheckStatus::Ok))
        .count();
    let infos = checks
        .iter()
        .filter(|check| matches!(check.status, CheckStatus::Info))
        .count();
    let warnings = checks
        .iter()
        .filter(|check| matches!(check.status, CheckStatus::Warning))
        .count();
    let errors = checks
        .iter()
        .filter(|check| matches!(check.status, CheckStatus::Error))
        .count();

    // Line one is the verdict: mark, one repeatable word, the justifying
    // count; then where and which version. A reader who stops here has the
    // answer (cas-cli-craft).
    let (verdict, word) = if errors > 0 {
        (Verdict::Error, format!("{errors} {}", plural(errors, "error")))
    } else if warnings > 0 {
        (
            Verdict::Warning,
            format!("{warnings} {}", plural(warnings, "warning")),
        )
    } else {
        (Verdict::Ok, "healthy".to_string())
    };
    let dot = Icons::separator_dot(fmt.unicode());
    let info_detail = if infos == 0 {
        String::new()
    } else {
        format!("{infos} info {dot} ")
    };
    fmt.verdict(
        verdict,
        &word,
        &format!("{ok} ok {dot} {info_detail}{canonical_id} {dot} {version}"),
    )?;
    fmt.rule()?;

    let groups = [
        CheckGroup::Host,
        CheckGroup::Store,
        CheckGroup::Indexes,
        CheckGroup::Cloud,
        CheckGroup::Config,
        CheckGroup::Integrations,
    ];
    for group in groups {
        let section: Vec<&Check> = checks
            .iter()
            .filter(|check| check.group() == group)
            .collect();
        if section.is_empty() {
            continue;
        }
        let ok_checks: Vec<&Check> = section
            .iter()
            .copied()
            .filter(|check| matches!(check.status, CheckStatus::Ok) && check.name != "communication SLOs")
            .collect();
        if ok_checks.len() == section.len() {
            write_ok_section_line(fmt, group, &ok_checks, width)?;
            continue;
        }

        if ok_checks.is_empty() {
            fmt.write_bold_plain(group.label())?;
            fmt.newline()?;
        } else {
            write_ok_section_line(fmt, group, &ok_checks, width)?;
        }

        // Identical findings (the same check reporting once per instance)
        // collapse to one row with a count; `--verbose` lists every instance.
        let findings = collapse_findings(&section);
        let name_width = findings
            .iter()
            .map(|(check, repeats)| {
                check.name.chars().count()
                    + if *repeats > 1 {
                        2 + repeats.to_string().len()
                    } else {
                        0
                    }
            })
            .max()
            .unwrap_or(0);
        for (check, repeats) in findings {
            write_finding(fmt, check, repeats, name_width, width, verbose)?;
        }
    }

    if verbose {
        fmt.newline()?;
        fmt.write_bold_plain("verbose")?;
        fmt.newline()?;
        for (index, check) in checks.iter().enumerate() {
            let timing = timings
                .get(index)
                .map(|timing| format!(" {}", timing.label()))
                .unwrap_or_default();
            fmt.mark(status_verdict(&check.status))?;
            write_report_line(
                fmt,
                &format!(" {}: {}{timing}", check.name, full_message(check)),
            )?;
        }

        // The per-check line answers "how long did this take"; the table
        // answers the question GH #700 actually asked, which is "which one is
        // eating the minute". Ranking is over phases, including any that
        // produced no check, so the times still add up to the total.
        let mut slowest: Vec<&Phase> = phases
            .iter()
            .filter(|phase| phase.duration >= SLOW_PHASE_THRESHOLD)
            .collect();
        slowest.sort_by(|a, b| b.duration.cmp(&a.duration));
        slowest.truncate(10);
        if !slowest.is_empty() {
            fmt.newline()?;
            fmt.write_bold_plain("slowest phases")?;
            fmt.newline()?;
            let label_width = slowest
                .iter()
                .map(|phase| phase.label.chars().count())
                .max()
                .unwrap_or(0);
            for phase in slowest {
                write_report_line(
                    fmt,
                    &format!(
                        "  {:<label_width$}  {:>8}  {:>3} check(s)",
                        phase.label,
                        duration_label(phase.duration),
                        phase.checks,
                        label_width = label_width
                    ),
                )?;
            }
        }
    }

    fmt.newline()?;
    // Info rows are counted only when present so the grammar scripts grep
    // for stays `N ok · N warnings · N errors · time` on a quiet store.
    let info_part = if infos == 0 {
        String::new()
    } else {
        format!("{infos} info {dot} ")
    };
    let summary = format!(
        "{ok} ok {dot} {info_part}{warnings} warnings {dot} {errors} errors {dot} {}",
        duration_label(elapsed)
    );
    if verbose {
        return fmt.receipt(&summary);
    }
    // The escape hint joins the summary when the line has room for it and
    // takes its own receipt line when it does not — a receipt never wraps.
    let hint = "cas doctor --verbose for timings and full messages";
    let joined = format!("{summary} {dot} {hint}");
    if joined.chars().count() <= width {
        fmt.receipt(&joined)
    } else {
        fmt.receipt(&summary)?;
        fmt.receipt(hint)
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        noun.to_string()
    } else {
        format!("{noun}s")
    }
}

/// Non-OK checks in section order, with consecutive checks that share a name
/// and status folded into one entry carrying its repeat count.
fn collapse_findings<'a>(section: &[&'a Check]) -> Vec<(&'a Check, usize)> {
    let mut findings: Vec<(&'a Check, usize)> = Vec::new();
    for check in section
        .iter()
        .copied()
        .filter(|check| !matches!(check.status, CheckStatus::Ok) || check.name == "communication SLOs")
    {
        match findings.last_mut() {
            Some((last, repeats))
                if last.name == check.name
                    && std::mem::discriminant(&last.status)
                        == std::mem::discriminant(&check.status) =>
            {
                *repeats += 1;
            }
            _ => findings.push((check, 1)),
        }
    }
    findings
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn render_report_plain(
    checks: &[Check],
    timings: &[CheckTiming],
    phases: &[Phase],
    canonical_id: &str,
    version: &str,
    elapsed: Duration,
    verbose: bool,
    width: u16,
) -> String {
    let mut output = Vec::new();
    {
        let mut fmt = Formatter::new(
            &mut output,
            crate::ui::components::OutputMode::Plain,
            ActiveTheme::default(),
            width,
        );
        render_report(
            &mut fmt,
            checks,
            timings,
            phases,
            canonical_id,
            version,
            elapsed,
            verbose,
        )
        .unwrap();
    }
    String::from_utf8(output).expect("doctor report is UTF-8")
}

pub(super) fn output_checks(
    checks: &[Check],
    cli: &Cli,
    elapsed: Duration,
    cas_root: Option<&Path>,
) -> anyhow::Result<()> {
    output_checks_timed(checks, &[], &[], cli, elapsed, cas_root)
}

pub(super) fn output_checks_timed(
    checks: &[Check],
    timings: &[CheckTiming],
    phases: &[Phase],
    cli: &Cli,
    elapsed: Duration,
    cas_root: Option<&Path>,
) -> anyhow::Result<()> {
    if cli.json {
        println!(
            "{}",
            serde_json::to_string(&serialize_checks(checks, timings))?
        );
        return Ok(());
    }

    let canonical_id = cas_root
        .and_then(crate::cloud::resolve_canonical_id)
        .unwrap_or_else(|| "<uninitialized>".to_string());
    let mut out = std::io::stdout();
    let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
    render_report(
        &mut fmt,
        checks,
        timings,
        phases,
        &canonical_id,
        env!("CARGO_PKG_VERSION"),
        elapsed,
        cli.verbose,
    )?;
    fmt.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_report_uses_sections_remediation_and_a_verbatim_summary() {
        let checks = vec![
            Check::new("database", CheckStatus::Ok, "SQLite database found"),
            Check::new("entries", CheckStatus::Ok, "1234567 entries accessible"),
            Check::new(
                "search index",
                CheckStatus::Warning,
                "index is stale; Run `cas index`",
            ),
        ];

        let report = render_report_plain(
            &checks,
            &[],
            &[],
            "example/project",
            "3.10.1",
            std::time::Duration::from_millis(123),
            true,
            80,
        );

        for check in &checks {
            assert!(report.contains(&check.name), "{report}");
        }
        assert!(report.contains("cas index"), "{report}");
        // GH #697 (cas-a869): counts render verbatim. The digit-grouping
        // pass that produced `1,234,567` here also produced `cas-7,791` and
        // comma-riddled UUIDs on real reports, so it is gone rather than
        // narrowed.
        assert!(report.contains(&checks[1].message));
        assert!(!report.contains("1,234,567"));
    }

    #[test]
    fn mixed_sections_pack_ok_checks_on_the_section_line() {
        let checks = vec![
            Check::new("legacy search index", CheckStatus::Ok, "available"),
            Check::new(
                "search index",
                CheckStatus::Warning,
                "index is stale; Run `cas index`",
            ),
            Check::new("symbol index", CheckStatus::Ok, "available"),
        ];

        let report = render_report_plain(
            &checks,
            &[],
            &[],
            "example/project",
            "3.10.1",
            Duration::from_millis(1),
            false,
            100,
        );

        let indexes_line = report
            .lines()
            .find(|line| line.contains(&checks[0].name))
            .expect("mixed section line");
        assert!(indexes_line.contains(&checks[2].name));
        let cause = checks[1].message.split(';').next().unwrap();
        let warning_line = report.lines().find(|line| line.contains(cause)).unwrap();
        assert!(warning_line.contains(&checks[1].name));
        assert!(!warning_line.contains(&checks[0].name));
    }

    #[test]
    fn non_ok_messages_cap_at_three_lines_and_verbose_prints_them_whole() {
        let message = "573 foreign task row(s) from 9 other project(s) (Accounting, Penguinz, Woodworking, abundant details that operators need)";
        let checks = vec![Check::new(
            "cross-project rows",
            CheckStatus::Warning,
            message,
        )];

        let grouped = render_report_plain(
            &checks,
            &[],
            &[],
            "example/project",
            "3.10.1",
            Duration::from_millis(1),
            false,
            60,
        );
        let finding_lines: Vec<&str> = grouped
            .lines()
            .skip_while(|line| !line.contains(&checks[0].name))
            .take_while(|line| !line.is_empty())
            .collect();
        assert_eq!(
            finding_lines.len(),
            FINDING_MAX_LINES,
            "a finding is name → cause → remedy, not a paragraph:\n{grouped}"
        );
        assert!(
            finding_lines.last().unwrap().ends_with('\u{2026}'),
            "the cut is marked:\n{grouped}"
        );

        for line in grouped.lines() {
            assert!(
                line.chars().count() <= 60,
                "line wider than the terminal: {line:?}"
            );
        }

        let verbose = render_report_plain(
            &checks,
            &[],
            &[],
            "example/project",
            "3.10.1",
            Duration::from_millis(1),
            true,
            60,
        );
        let compact_report: String = verbose.split_whitespace().collect();
        let compact_message: String = message.split_whitespace().collect();
        assert!(
            compact_report.contains(&compact_message),
            "--verbose carries the whole diagnostic:\n{verbose}"
        );
    }

    #[test]
    fn long_tokens_are_cut_not_split_and_repeats_fold_into_one_row() {
        let scope = "team_project_registered_2a57bec9-5dfa-4a8f-b711-31f9aeb8d6cb_gabber-studio=2026-08-31T18:04:22";
        let mut checks = vec![Check::new(
            "cloud identity metadata",
            CheckStatus::Warning,
            &format!("foreign cloud scope(s): {scope}"),
        )];
        for root in ["/tmp/.tmpA", "/tmp/.tmpB", "/tmp/.tmpC"] {
            checks.push(Check::new(
                "registered project roots",
                CheckStatus::Warning,
                &format!("Registered root `{root}` is excluded from discovery"),
            ));
        }

        let report = render_report_plain(
            &checks,
            &[],
            &[],
            "example/project",
            "3.10.1",
            Duration::from_millis(1),
            false,
            80,
        );
        // The scope id is wider than the message column: it ends in an
        // ellipsis on one line instead of continuing on the next.
        let scope_line = report
            .lines()
            .find(|line| line.contains(&scope[..20]))
            .expect("scope line");
        assert!(scope_line.ends_with('\u{2026}'), "{scope_line:?}");
        assert!(
            !report.contains(&scope[scope.len() / 2..]),
            "a token must not be split across lines:\n{report}"
        );
        // Three identical findings become one row with a count.
        assert_eq!(
            report.matches(&checks[1].name).count(),
            1,
            "{report}"
        );
        assert!(report.contains(&format!("{} \u{00d7}3", checks[1].name)), "{report}");
        for line in report.lines() {
            assert!(line.chars().count() <= 80, "overflow: {line:?}");
        }
    }

    #[test]
    fn narrow_or_unknown_width_uses_eighty_column_layout() {
        let checks = vec![
            Check::new("database", CheckStatus::Ok, "SQLite database found"),
            Check::new("entries", CheckStatus::Ok, "1234567 entries accessible"),
        ];

        let expected = render_report_plain(
            &checks,
            &[],
            &[],
            "example/project",
            "3.10.1",
            Duration::from_millis(1),
            false,
            80,
        );
        for width in [0, 1, 39] {
            assert_eq!(
                render_report_plain(
                    &checks,
                    &[],
                    &[],
                    "example/project",
                    "3.10.1",
                    Duration::from_millis(1),
                    false,
                    width,
                ),
                expected,
                "width {width} should use the 80-column fallback"
            );
        }
    }

    #[test]
    fn doctor_json_is_a_superset_with_group_and_remediation() {
        let checks = vec![Check::new(
            "symbol index",
            CheckStatus::Warning,
            "coverage incomplete; Run `cas index code`",
        )];

        let json = serialize_checks(&checks, &[]);
        assert_eq!(json[0]["name"], "symbol index");
        assert_eq!(json[0]["status"], "warning");
        assert_eq!(json[0]["message"], "coverage incomplete");
        assert_eq!(json[0]["group"], "indexes");
        assert_eq!(json[0]["remediation"], "Run `cas index code`");
        assert!(
            json[0].get("duration_ms").is_none(),
            "an unmeasured check must not claim a duration: {}",
            json[0]
        );
    }

    /// GH #700: 30 checks, 76 seconds, and no way to tell which check spent it.
    /// The recorder attributes a block's wall time to the checks that block
    /// produced.
    #[test]
    fn phase_recorder_attributes_each_block_to_the_checks_it_produced() {
        let mut checks = Vec::new();
        let start = Instant::now();
        let mut recorder = PhaseRecorder::new_at(start);

        checks.push(Check::new("database", CheckStatus::Ok, "found"));
        recorder.mark_at("store", &checks, start + Duration::from_millis(10));

        checks.push(Check::new("foreign rows", CheckStatus::Ok, "clean"));
        recorder.mark_at("foreign rows", &checks, start + Duration::from_secs(62));

        let timings = recorder.per_check();
        assert_eq!(timings.len(), checks.len());
        assert_eq!(timings[0].phase, "store");
        assert_eq!(timings[0].duration, Duration::from_millis(10));
        assert_eq!(timings[1].phase, "foreign rows");
        assert_eq!(
            timings[1].duration,
            Duration::from_secs(62) - Duration::from_millis(10),
            "each phase is measured from the previous mark, not from the start"
        );
        assert!(!timings[1].shared());
    }

    /// A block that emits several checks cannot claim its whole cost for each
    /// one silently — the shared label says so out loud.
    #[test]
    fn phase_recorder_marks_a_shared_phase_and_keeps_empty_phases() {
        let mut checks = Vec::new();
        let start = Instant::now();
        let mut recorder = PhaseRecorder::new_at(start);

        recorder.mark_at("migrations", &checks, start + Duration::from_millis(5));
        checks.push(Check::new("a", CheckStatus::Ok, "ok"));
        checks.push(Check::new("b", CheckStatus::Ok, "ok"));
        recorder.mark_at("integrations", &checks, start + Duration::from_secs(9));

        let timings = recorder.per_check();
        assert_eq!(timings.len(), 2);
        assert!(timings[0].shared() && timings[1].shared());
        assert_eq!(timings[0].checks_in_phase, 2);
        assert_eq!(timings[0].label(), "(9.0s for 2 checks)");

        let phases = recorder.phases();
        assert_eq!(phases.len(), 2);
        assert_eq!(phases[0].label, "migrations");
        assert_eq!(
            phases[0].checks, 0,
            "a phase that produced no check still spent time and must be kept"
        );

    }

    /// The operator-facing half: `--verbose` must print the duration beside
    /// the check, and the slowest phases as a table.
    #[test]
    fn verbose_report_prints_per_check_durations_and_a_slowest_phase_table() {
        let checks = vec![
            Check::new("database", CheckStatus::Ok, "SQLite database found"),
            Check::new("foreign rows", CheckStatus::Warning, "12 peer databases"),
        ];
        let timings = vec![
            CheckTiming {
                phase: "store".into(),
                duration: Duration::from_millis(12),
                checks_in_phase: 1,
            },
            CheckTiming {
                phase: "foreign rows".into(),
                duration: Duration::from_secs(62),
                checks_in_phase: 1,
            },
        ];
        let phases = vec![
            Phase {
                label: "store".into(),
                duration: Duration::from_millis(12),
                checks: 1,
            },
            Phase {
                label: "foreign rows".into(),
                duration: Duration::from_secs(62),
                checks: 1,
            },
        ];

        let report = render_report_plain(
            &checks,
            &timings,
            &phases,
            "example/project",
            "0.0.0-test",
            Duration::from_secs(62),
            true,
            100,
        );

        assert!(
            report.contains("(62.0s)"),
            "the slow check must carry its duration: {report}"
        );
        assert!(
            report.contains("slowest"),
            "verbose must rank the phases: {report}"
        );
        let table_line = report
            .lines()
            .find(|line| line.contains("foreign rows") && line.contains("62.0s"))
            .unwrap_or_default();
        assert!(
            !table_line.is_empty(),
            "the slowest phase must be named with its cost: {report}"
        );
    }

    /// Timing is diagnostic detail, not the default report's business.
    #[test]
    fn non_verbose_report_stays_free_of_timing_noise() {
        let checks = vec![Check::new("database", CheckStatus::Ok, "found")];
        let timings = vec![CheckTiming {
            phase: "store".into(),
            duration: Duration::from_secs(62),
            checks_in_phase: 1,
        }];
        let phases = vec![Phase {
            label: "store".into(),
            duration: Duration::from_secs(62),
            checks: 1,
        }];

        let report = render_report_plain(
            &checks,
            &timings,
            &phases,
            "example/project",
            "0.0.0-test",
            Duration::from_secs(62),
            false,
            100,
        );
        assert!(!report.contains("slowest"), "report: {report}");
        assert!(!report.contains("(62.0s)"), "report: {report}");
    }

    /// Automation reads JSON, and a per-check duration there is what makes a
    /// regression in doctor's own cost detectable in CI.
    #[test]
    fn json_carries_the_measured_duration_and_phase_per_check() {
        let checks = vec![Check::new("foreign rows", CheckStatus::Ok, "clean")];
        let timings = vec![CheckTiming {
            phase: "foreign rows".into(),
            duration: Duration::from_millis(62_100),
            checks_in_phase: 2,
        }];

        let json = serialize_checks(&checks, &timings);
        assert_eq!(json[0]["duration_ms"], 62_100);
        assert_eq!(json[0]["phase"], "foreign rows");
        assert_eq!(
            json[0]["duration_shared"], true,
            "a shared phase duration must be labelled as shared: {}",
            json[0]
        );
    }

    /// GH #699: this is the reported shape — every per-session check is green
    /// while two supervisors share one clone and either can reap the other's
    /// workers. The per-session verdicts must stay green (they are correct in
    /// isolation) and the cross-session pass must add the warning.
    /// GH #697 (cas-a869): identifiers and timestamps must survive rendering
    /// byte-for-byte. The report used to run a digit-grouping pass over the
    /// whole rendered line, so `cas-7791` printed as `cas-7,791`, a UUID
    /// became unpasteable, and an RFC3339 timestamp grew three commas — it
    /// corrupted exactly the tokens an operator copies into the next command.
    #[test]
    fn rendered_messages_never_group_digits_inside_ids_uuids_or_timestamps() {
        let check = Check {
            name: "cross-project rows".to_string(),
            status: CheckStatus::Warning,
            message: "cas-7791 held by befc4155-89ca-4fb3-9b05-65323a4bf357 \
                      recorded_at=2026-09-03T18:59:18.226617643+00:00 across 3240 rows"
                .to_string(),
        };

        let rendered = full_message(&check);

        assert!(
            !rendered.contains(','),
            "no separator may be injected anywhere in a rendered line: {rendered}"
        );
        assert!(rendered.contains("cas-7791"), "{rendered}");
        assert!(
            rendered.contains("befc4155-89ca-4fb3-9b05-65323a4bf357"),
            "{rendered}"
        );
        assert!(
            rendered.contains("2026-09-03T18:59:18.226617643+00:00"),
            "{rendered}"
        );
        assert!(rendered.contains("3240 rows"), "{rendered}");
    }

    /// The JSON surface renders through its own path, so pin it separately —
    /// a machine reader is exactly who cannot tolerate `cas-7,791`.
    #[test]
    fn serialized_checks_keep_identifiers_verbatim() {
        let checks = vec![Check {
            name: "factory session".to_string(),
            status: CheckStatus::Ok,
            message: "supervisors: 1; noble-koala-5 (befc4155-89ca-4fb3-9b05-65323a4bf357)"
                .to_string(),
        }];

        let serialized = serialize_checks(&checks, &[]);
        let message = serialized[0]["message"].as_str().expect("message string");
        assert_eq!(
            message,
            "supervisors: 1; noble-koala-5 (befc4155-89ca-4fb3-9b05-65323a4bf357)"
        );
    }
}
