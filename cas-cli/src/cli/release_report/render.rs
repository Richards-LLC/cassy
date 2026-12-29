//! Render report evidence as Markdown, HTML, and terminal output.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::Duration;

use anyhow::bail;
use chrono::{DateTime, NaiveDate, Utc};

use crate::bounded_process::{Command, Deadline, run_command};
use crate::ui::components::{Formatter, Verdict, ascii_fallback};

use super::collect::{
    CLOSURE_WINDOW_MINUTES, area_counts, is_non_shipped_category, parse_release_note_values,
};
use super::{
    AcquiredSources, ChangelogEntry, ReceiptReference, ReleaseEvidence, ReleaseNoteArticle,
    ReportResult, bounded_error, clean_markdown_text, command_output_detail, display_path,
    eastern, eastern_time, heading_from_entry, parse_utc,
};

pub(super) fn assemble_markdown(
    project_root: &Path,
    version: &str,
    tag: &str,
    sources: &AcquiredSources,
) -> String {
    let project = &sources.project;
    let date = sources
        .release
        .as_ref()
        .and_then(|release| release.published_at.as_deref())
        .and_then(date_from_timestamp)
        .or_else(|| {
            sources
                .changelog
                .as_ref()
                .and_then(|section| section.date.clone())
        })
        .unwrap_or_else(|| Utc::now().date_naive().to_string());
    let issue_count = sources.issues.len();
    let areas = area_counts(&sources.changes);
    let change_count = sources.changes.len();
    let plural = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    let area_frontmatter = format!(
        "[{}]",
        areas
            .iter()
            .map(|area| format!("\"{}\"", area.area))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let verdict = sources
        .release_note_user_punch
        .as_deref()
        .map(format_verdict)
        .unwrap_or_else(|| {
            if change_count == 0 {
                format!("{tag} has no listed changes in the available release sources.")
            } else {
                format!(
                    "{tag} lists {} across {}.",
                    plural(change_count, "change", "changes"),
                    plural(areas.len(), "area", "areas")
                )
            }
        });
    let publication_line = sources
        .release
        .as_ref()
        .and_then(|release| release.published_at.as_deref())
        .or(sources.release_evidence.tag_published_at.as_deref())
        .map(format_publication_line)
        .unwrap_or_else(|| format!("Draft assembled {date} · publication evidence unavailable"));

    let claim = match areas.as_slice() {
        [] => "No changes are listed for this release yet.".to_string(),
        [only] => format!(
            "{} listed, all in {}.",
            plural(change_count, "change", "changes"),
            only.area
        ),
        _ if areas.len() <= 3 => {
            let parts = areas
                .iter()
                .map(|area| format!("{} in {}", area.changes, area.area))
                .collect::<Vec<_>>();
            let (last, rest) = parts.split_last().expect("at least two areas");
            format!(
                "{} listed: {} and {last}.",
                plural(change_count, "change", "changes"),
                rest.join(", ")
            )
        }
        _ => {
            let top = areas
                .iter()
                .fold(&areas[0], |top, area| if area.changes > top.changes { area } else { top });
            format!(
                "{} listed across {} areas; {} has the most, {}.",
                plural(change_count, "change", "changes"),
                areas.len(),
                top.area,
                top.changes
            )
        }
    };
    let guide = format!(
        "One dot is one change listed in the {tag} CHANGELOG. Dots count changes, not their size or importance."
    );
    let map_rows = areas
        .iter()
        .map(|area| {
            format!(
                "| {} | {} | {} |",
                area.area,
                area.changes,
                escape_table(&area.titles.join("; "))
            )
        })
        .collect::<Vec<_>>();
    let source_refs = source_reference_line(sources, tag, project_root);
    // Page one shows measured, nonzero values only; zeros and missing
    // measurements are named in the counting note instead.
    let mut glance = Vec::<(String, String, String)>::new();
    let mut zero_notes = Vec::<String>::new();
    let mut unavailable = Vec::<&str>::new();
    if change_count > 0 {
        let mut kinds = Vec::<(String, usize)>::new();
        for change in &sources.changes {
            let kind = change.kind.to_ascii_lowercase();
            match kinds.iter_mut().find(|(known, _)| *known == kind) {
                Some((_, count)) => *count += 1,
                None => kinds.push((kind, 1)),
            }
        }
        glance.push((
            "Changes listed".to_string(),
            change_count.to_string(),
            format!(
                "{}; tests, docs, known limits and upgrade notes not counted",
                kinds
                    .iter()
                    .map(|(kind, count)| format!("{count} {kind}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    } else {
        zero_notes.push("No changes are listed in the CHANGELOG section.".to_string());
    }
    if issue_count > 0 {
        glance.push((
            "GitHub issues closed".to_string(),
            issue_count.to_string(),
            "Closures attributed by release references or issue comments".to_string(),
        ));
    } else {
        zero_notes.push("No GitHub issues are counted in this report's fixes ledger.".to_string());
    }
    let green_timing =
        if sources.release_evidence.publication_start_kind.as_deref() == Some("gate-green") {
            Some(sources.release_evidence.publication_timing())
        } else {
            sources
                .release_evidence
                .green_to_published_seconds
                .map(format_duration)
        };
    match green_timing.filter(|value| value != "unavailable") {
        Some(value) => glance.push((
            "Green to published".to_string(),
            value,
            "Merge-queue CI completion to publication".to_string(),
        )),
        None => unavailable.push("green to published"),
    }
    match sources.release_evidence.request_timing() {
        value if value == "unavailable" => unavailable.push("request to published"),
        value => glance.push((
            "Request to published".to_string(),
            value,
            "The release request, or first cut, to publication".to_string(),
        )),
    }
    match sources.release_evidence.cut_to_published_seconds {
        Some(seconds) => glance.push((
            "Cut to published".to_string(),
            format_duration(seconds),
            "The first release-train cut to publication".to_string(),
        )),
        None => unavailable.push("cut to published"),
    }
    if let Some((publication_endpoint, publication_description)) =
        sources.release_evidence.publication_endpoint()
    {
        let timing = sources.release_evidence.publication_timing();
        if timing != "unavailable" {
            glance.push((
                publication_endpoint.to_string(),
                timing,
                publication_description.to_string(),
            ));
        }
    }
    match sources.release_evidence.blocker_summary() {
        value if value == "unavailable" => unavailable.push("blockers"),
        value if value == "0" => zero_notes.push("No release stage was blocked.".to_string()),
        value => glance.push((
            "Blockers".to_string(),
            value,
            "Each blocked stage, from the block to its next completion".to_string(),
        )),
    }
    match sources.release_evidence.lesson_recurrence.as_deref() {
        None => unavailable.push("lesson recurrence"),
        Some(value) if value.trim() == "0" || value.trim().starts_with("0 ") => {
            zero_notes.push("No rescue repeated a lesson already learned.".to_string())
        }
        Some(value) => glance.push((
            "Lesson recurrence".to_string(),
            value.to_string(),
            "Rescues whose lesson was already in the failure log".to_string(),
        )),
    }
    match sources.release_evidence.interventions {
        None => unavailable.push("manual interventions"),
        Some(0) => zero_notes.push("No manual interventions.".to_string()),
        Some(count) => glance.push((
            "Manual interventions".to_string(),
            count.to_string(),
            "Rescued stages plus recorded hand fixes".to_string(),
        )),
    }
    // The stat strip shows a short figure; any qualifier joins its definition.
    let glance = glance
        .into_iter()
        .map(|(measure, value, definition)| {
            let split = value.split_once(" — ").or_else(|| {
                (measure == "Lesson recurrence")
                    .then(|| value.split_once(" ("))
                    .flatten()
            });
            match split {
                Some((figure, qualifier)) => {
                    let qualifier = if value.contains(" — ") {
                        let mut chars = qualifier.chars();
                        chars
                            .next()
                            .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                            .unwrap_or_default()
                    } else {
                        format!("({qualifier}")
                    };
                    (measure, figure.to_string(), format!("{qualifier}; {definition}"))
                }
                None => (measure, value, definition),
            }
        })
        .collect::<Vec<_>>();
    let mut method = vec![format!(
        "Changes and GitHub issues are counted separately. A change is one titled entry in the {tag} CHANGELOG section; entries under Test, Doc, Known limits, Upgrade, Migration or Operator guidance headings are listed under the hood but not counted."
    )];
    match (&sources.release_pr, &sources.closure_window) {
        (Some(pr), Some(window)) => method.push(format!(
            "A GitHub issue counts when release PR #{} or the CHANGELOG section references it and it closed between the PR opening{} and {CLOSURE_WINDOW_MINUTES} minutes after its merge ({}). Issues are closed by hand shortly after the merge, so a report run inside that window waits for referenced issues that are still open.",
            pr.number,
            window
                .opened
                .map(|opened| format!(" ({})", eastern_time(opened)))
                .unwrap_or_default(),
            eastern_time(window.closes)
        )),
        _ => method.push(
            "No merged release PR was found, so every referenced closed issue counts.".to_string(),
        ),
    }
    if sources.release.as_ref().is_some_and(|release| {
        release.is_draft != Some(true) && parse_utc(release.published_at.as_deref()).is_some()
    }) {
        method.push(format!("An issue also counts if it closed at or after publication and a comment links to this release, even outside the PR window. A comment naming this version counts when both the comment and the closure fall within {CLOSURE_WINDOW_MINUTES} minutes after publication. Each issue counts once."));
    }
    method.extend(zero_notes);
    if !unavailable.is_empty() {
        method.push(format!(
            "Not measured for this release: {}.",
            unavailable.join(", ")
        ));
    }

    let mut output = String::new();
    output.push_str("---\n");
    output.push_str(&format!("version: {version}\n"));
    output.push_str(&format!("date: {date}\n"));
    output.push_str(&format!("areas: {area_frontmatter}\n"));
    output.push_str("---\n\n");
    output.push_str(&format!(
        "# {project} {tag}\n\n{publication_line}\n\n{verdict}\n\n"
    ));
    output.push_str("## Change map\n\n");
    output.push_str(&format!("{claim}\n\n{guide}\n\n"));
    output.push_str("| Area | Changes | What changed |\n| --- | ---: | --- |\n");
    for row in &map_rows {
        output.push_str(row);
        output.push('\n');
    }
    output.push_str(&format!(
        "| Total | {change_count} | {} |\n\n{source_refs}\n\n",
        plural(areas.len(), "area", "areas")
    ));
    output.push_str("## Release at a glance\n\n");
    output.push_str("| Measure | Value | Definition |\n| --- | ---: | --- |\n");
    for (measure, value, definition) in &glance {
        output.push_str(&format!(
            "| {measure} | {} | {} |\n",
            escape_table(value),
            escape_table(definition)
        ));
    }
    output.push('\n');
    output.push_str(&method.join(" "));
    output.push_str("\n\n");
    output.push_str("## What you can do now\n\n");
    output.push_str(&was_now_sections(sources, true));
    output.push_str("\n## Under the hood\n\n");
    output.push_str(&was_now_sections(sources, false));
    output.push_str("\n## Fixes ledger\n\n");
    output.push_str("| Issue | Title | Closed | Area |\n| --- | --- | --- | --- |\n");
    for issue in &sources.issues {
        output.push_str(&format!(
            "| [#{}]({}) | {} | {} | {} |\n",
            issue.number,
            issue.url,
            escape_table(&issue.title),
            issue
                .closed_at
                .as_deref()
                .map(eastern_date_time_text)
                .unwrap_or_else(|| "unavailable".to_string()),
            issue.theme
        ));
    }
    let issue_list = |numbers: &[u64]| {
        numbers
            .iter()
            .map(|number| match &sources.github_repo {
                Some(repo) => format!("[#{number}](https://github.com/{repo}/issues/{number})"),
                None => format!("#{number}"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    output.push('\n');
    if sources.issues.is_empty() {
        output.push_str("No GitHub issues are counted in this report's fixes ledger.\n\n");
    }
    if !sources.issues_still_open.is_empty() {
        output.push_str(&format!(
            "Referenced and still open at retrieval, so not counted: {}.\n\n",
            issue_list(&sources.issues_still_open)
        ));
    }
    if !sources.issues_closed_outside.is_empty() {
        output.push_str(&format!(
            "Referenced but closed outside this release's counting window, so not counted: {}.\n\n",
            issue_list(&sources.issues_closed_outside)
        ));
    }
    output.push_str("## Install\n\n");
    output.push_str("```bash\n");
    output.push_str(&format!(
        "cas update --yes --version {version}\n"
    ));
    output.push_str("```\n\n");
    output.push_str("| Asset | Digest | Size |\n| --- | --- | ---: |\n");
    for asset in &sources.assets {
        output.push_str(&format!(
            "| {} | {} | {} |\n",
            escape_table(&asset.name),
            asset.digest.as_deref().unwrap_or("unavailable"),
            asset
                .size
                .map(|size| size.to_string())
                .unwrap_or_else(|| "unavailable".to_string())
        ));
    }
    if sources.assets.is_empty() {
        output.push_str("| No published assets | unavailable | unavailable |\n");
    }
    output.push_str("\n## Evidence and scope\n\n");
    output.push_str(&format!(
        "Retrieved: {}.\n\n",
        eastern_date_time_text(&sources.retrieved_at)
    ));
    output.push_str(&format!("{}\n\n", source_refs));
    output.push_str(
        "Each change is placed in a product area by the words in its title, then its text; a change that matches no area is listed under Other. Correct an area in the Change map table before rendering.\n\n",
    );
    if let Some(pr) = &sources.release_pr {
        output.push_str(&format!(
            "Release PR: {} (merged {}).\n\n",
            pr.url
                .as_deref()
                .map(|url| format!("<{url}>"))
                .unwrap_or_else(|| format!("#{}", pr.number)),
            eastern_date_time(pr.merged_at)
        ));
    }
    if let Some((path, _)) = &sources.release_notes {
        output.push_str(&format!(
            "Release-notes draft: `{}`.\n\n",
            display_path(path, project_root)
        ));
    } else {
        output.push_str("Release-notes draft: unavailable.\n\n");
    }
    if let Some(path) = &sources.changelog_path {
        output.push_str(&format!(
            "CHANGELOG source: `{}`.\n\n",
            display_path(path, project_root)
        ));
    } else {
        output.push_str("CHANGELOG source: unavailable.\n\n");
    }
    if let Some(release) = &sources.release {
        let release_url = release
            .url
            .as_deref()
            .map(|url| format!("<{url}>"))
            .unwrap_or_else(|| "unavailable".to_string());
        output.push_str(&format!(
            "GitHub release: {} ({}).\n\n",
            release_url,
            if release.is_draft == Some(true) {
                "draft"
            } else {
                "published or unknown"
            }
        ));
    } else {
        output.push_str("GitHub release: unavailable.\n\n");
    }
    output.push_str(&receipt_reference_line(
        sources.release_evidence.receipt_reference.as_ref(),
    ));
    output.push_str(&pipeline_latency_section(&sources.release_evidence));
    if sources.warnings.is_empty() {
        output.push_str("No source warnings.\n");
    } else {
        output.push_str("Source warnings:\n\n");
        for warning in &sources.warnings {
            output.push_str(&format!("- {}\n", escape_table(warning)));
        }
    }
    output
}

pub(super) fn was_now_sections(sources: &AcquiredSources, user_facing: bool) -> String {
    let mut output = String::new();
    let release_note_entries = sources
        .release_note_articles
        .iter()
        .filter(|article| article.user_facing == user_facing)
        .take(80)
        .collect::<Vec<_>>();
    if !release_note_entries.is_empty() {
        let mut grouped = Vec::<(String, Vec<&ReleaseNoteArticle>)>::new();
        for article in release_note_entries {
            let group = article
                .group
                .clone()
                .map(|group| report_group_heading(&group, user_facing))
                .unwrap_or_else(|| "Release changes".to_string());
            if let Some((_, articles)) = grouped.iter_mut().find(|(known, _)| known == &group) {
                articles.push(article);
            } else {
                grouped.push((group, vec![article]));
            }
        }
        for (group, articles) in grouped {
            output.push_str(&format!("### {group}\n\n"));
            for article in articles {
                output.push_str(&format!(
                    "#### {}\n\nWas: {}\n\nNow: {}\n\n",
                    article.title,
                    article.was.trim().trim_end_matches('→').trim_end(),
                    article.now
                ));
            }
        }
        return output;
    }

    let entries = sources
        .changelog
        .as_ref()
        .map(|section| section.entries.as_slice())
        .unwrap_or(&[]);
    let selected = entries
        .iter()
        .filter(|entry| is_non_shipped_category(&entry.category) != user_facing)
        .take(80)
        .collect::<Vec<_>>();
    let mut groups: HashMap<&str, Vec<&ChangelogEntry>> = HashMap::new();
    for entry in selected {
        groups
            .entry(entry.category.as_str())
            .or_default()
            .push(entry);
    }
    let mut categories = vec![
        "Added",
        "Changed",
        "Fixed",
        "Security",
        "Deprecated",
        "Removed",
        "Changes",
    ];
    // Keep the established product order, then preserve all remaining source
    // categories under the hood, including entries excluded from the totals.
    if !user_facing {
        for entry in entries {
            let category = entry.category.as_str();
            if !categories.contains(&category) {
                categories.push(category);
            }
        }
    }
    for category in categories {
        let Some(category_entries) = groups.get(category) else {
            continue;
        };
        output.push_str(&format!("### {}\n\n", category));
        for entry in category_entries {
            let now = clean_markdown_text(&entry.text);
            let title = heading_from_entry(&now);
            let (was, now) = parse_release_note_values(&now).unwrap_or_else(|| (
                "The prior behavior is not stated in the available release sources.".to_string(),
                now,
            ));
            output.push_str(&format!(
                "#### {title}\n\nWas: {was}\n\nNow: {now}\n\n"
            ));
        }
    }
    if output.is_empty() {
        output.push_str("### Source availability\n\n#### Evidence pending\n\nWas: No release change entry was available.\n\nNow: Add the release-notes or CHANGELOG source, then rerun with `--refresh-sources`.\n\n");
    }
    output
}

fn source_reference_line(sources: &AcquiredSources, tag: &str, project_root: &Path) -> String {
    let mut refs = Vec::new();
    if let Some(path) = &sources.changelog_path {
        refs.push(format!("CHANGELOG `{}`", display_path(path, project_root)));
    }
    if let Some((path, _)) = &sources.release_notes {
        refs.push(format!(
            "release-notes draft `{}`",
            display_path(path, project_root)
        ));
    }
    if let Some(repo) = &sources.github_repo {
        refs.push(format!("GitHub `{repo}` release {tag}"));
    }
    if refs.is_empty() {
        "Source: release evidence unavailable; this report remains an honest draft.".to_string()
    } else {
        format!(
            "Source: {}; retrieved {}.",
            refs.join(", "),
            eastern_date_time_text(&sources.retrieved_at)
        )
    }
}

fn report_group_heading(group: &str, user_facing: bool) -> String {
    let group = group.trim().trim_end_matches(':').trim();
    if group.eq_ignore_ascii_case("Only reply") {
        format!("{group} ({})", if user_facing { "user" } else { "dev" })
    } else {
        group.to_string()
    }
}

/// The report's "Markdown source" and "Print edition" link targets. cas-692a:
/// Chromium prints a relative link as a file:// URL into the generating
/// checkout, so for a report inside the project with a known GitHub repository
/// both name the files on its default branch: reports are committed after the
/// release tag is created. Otherwise they stay sibling names, so no local path
/// is published; the PDF printer then drops their link targets. `out_dir` must
/// exist: symlinks and `..` are resolved before it is compared to the project.
pub(super) fn report_link_hrefs(
    github_repo: Option<&str>,
    default_branch: &str,
    project_root: &Path,
    out_dir: &Path,
    tag: &str,
) -> (String, String) {
    let repo_dir = project_root.canonicalize().ok().and_then(|root| {
        let out_dir = out_dir.canonicalize().ok()?;
        out_dir.strip_prefix(root).ok().map(Path::to_path_buf)
    });
    let href = |name: String| match (github_repo, &repo_dir) {
        (Some(repo), Some(dir)) => {
            let path = dir.join(name).to_string_lossy().replace('\\', "/");
            format!("https://github.com/{repo}/blob/{default_branch}/{path}")
        }
        _ => name,
    };
    (href(format!("{tag}.md")), href(format!("{tag}.pdf")))
}

pub(super) fn render_html(
    script: &Path,
    source: &Path,
    output: &Path,
    project_root: &Path,
    timeout: Duration,
    links: (String, String),
) -> anyhow::Result<()> {
    let mut command = Command::new("python3");
    let (source_href, pdf_href) = links;
    command
        .current_dir(project_root)
        .arg(script)
        .arg(source)
        .arg("--output")
        .arg(output)
        .arg("--project-root")
        .arg(project_root)
        .arg("--cas-bin")
        .arg(std::env::current_exe()?)
        .arg("--source-href")
        .arg(source_href)
        .arg("--pdf-href")
        .arg(pdf_href);
    let output_result = run_command(&mut command, Deadline::after(timeout), timeout)
        .map_err(|error| anyhow::anyhow!(bounded_error("python3", error)))?;
    if !output_result.status.success() {
        bail!(
            "release report HTML renderer failed: {}",
            command_output_detail(&output_result)
        );
    }
    Ok(())
}

pub(super) fn render_human_output(fmt: &mut Formatter<'_>, result: &ReportResult) -> io::Result<()> {
    let warning_count = result.warnings.len();
    let verdict = if warning_count == 0 {
        Verdict::Ok
    } else {
        Verdict::Warning
    };
    let separator = if fmt.unicode() { "·" } else { "-" };
    fmt.verdict(
        verdict,
        "report ready",
        &format!(
            "{} {separator} {} change{} {separator} {} GitHub issue{} closed {separator} {} warning{}",
            result.tag,
            result.change_count,
            if result.change_count == 1 { "" } else { "s" },
            result.issue_count,
            if result.issue_count == 1 { "" } else { "s" },
            warning_count,
            if warning_count == 1 { "" } else { "s" }
        ),
    )?;

    let width = report_output_width(fmt);
    write_wrapped_field(fmt, "  Source: ", &result.source_path, width)?;
    write_wrapped_field(fmt, "  HTML:  ", &result.html_path, width)?;
    if let Some(path) = &result.pdf_path {
        write_wrapped_field(fmt, "  PDF:   ", path, width)?;
    }
    if !result.warnings.is_empty() {
        write_wrapped_field(
            fmt,
            "  Remedy: ",
            "inspect the Evidence and scope section; rerun with --refresh-sources after fixing sources.",
            width,
        )?;
        for warning in &result.warnings {
            write_wrapped_warning(fmt, warning, width)?;
        }
    }
    Ok(())
}

fn report_output_width(fmt: &Formatter<'_>) -> usize {
    let width = fmt.width() as usize;
    if width < 40 { 80 } else { width }
}

/// Wrap ordinary words and hard-wrap a single long value (usually an absolute
/// path) with one spare cell. The spare cell avoids terminal-qa mistaking a
/// continuation of a path for a word split at the right edge.
fn wrap_report_output(text: &str, width: usize) -> Vec<String> {
    crate::ui::word_wrap::wrap_words(
        text,
        width,
        |text| text.chars().count(),
        crate::ui::word_wrap::OverlongWordPolicy::HardWrap { spare_columns: 1 },
    )
    .lines
}

fn output_text_for_locale(fmt: &Formatter<'_>, text: &str) -> String {
    if fmt.unicode() {
        text.to_string()
    } else {
        ascii_fallback(text).into_owned()
    }
}

fn write_wrapped_field(
    fmt: &mut Formatter<'_>,
    prefix: &str,
    text: &str,
    width: usize,
) -> io::Result<()> {
    let prefix_width = prefix.chars().count();
    let available = width.saturating_sub(prefix_width).max(1);
    let text = output_text_for_locale(fmt, text);
    for (index, line) in wrap_report_output(&text, available).into_iter().enumerate() {
        if index == 0 {
            fmt.write_raw(prefix)?;
        } else {
            fmt.write_raw(&" ".repeat(prefix_width))?;
        }
        fmt.write_text(&line)?;
        fmt.newline()?;
    }
    Ok(())
}

fn write_wrapped_warning(fmt: &mut Formatter<'_>, warning: &str, width: usize) -> io::Result<()> {
    let mark = Verdict::Warning.label(fmt.glyphs());
    let prefix_width = 2 + mark.chars().count() + 1;
    let available = width.saturating_sub(prefix_width).max(1);
    let warning = output_text_for_locale(fmt, warning);
    for (index, line) in wrap_report_output(&warning, available)
        .into_iter()
        .enumerate()
    {
        if index == 0 {
            fmt.write_raw("  ")?;
            fmt.mark(Verdict::Warning)?;
            fmt.write_raw(" ")?;
        } else {
            fmt.write_raw(&" ".repeat(prefix_width))?;
        }
        fmt.write_text(&line)?;
        fmt.newline()?;
    }
    Ok(())
}

/// The sources line for the release receipt.
pub(super) fn receipt_reference_line(reference: Option<&ReceiptReference>) -> String {
    match reference {
        Some(ReceiptReference::ArtifactsRootRelative { root_label, path }) => {
            format!("Release receipt (relative to `{root_label}`): `{path}`.\n\n")
        }
        Some(ReceiptReference::StandaloneInput) => {
            "Standalone release receipt supplied; its parsed measurements are shown below.\n\n"
                .to_string()
        }
        None => "Release receipt: unavailable.\n\n".to_string(),
    }
}

impl ReleaseEvidence {
    fn request_timing(&self) -> String {
        match (
            self.request_to_published_seconds,
            self.request_source.as_deref(),
        ) {
            (Some(seconds), Some("cut-start")) => {
                format!(
                    "{} — from the first cut; no request time recorded",
                    format_duration(seconds)
                )
            }
            (Some(seconds), _) => format_duration(seconds),
            (None, _) => "unavailable".to_string(),
        }
    }

    fn blocker_summary(&self) -> String {
        let Some(count) = self.blocker_count else {
            return "unavailable".to_string();
        };
        if count == 0 {
            return "0".to_string();
        }
        if self.blocker_costs.is_empty() {
            return format!("{count} — time cost unavailable");
        }
        let total: i64 = self
            .blocker_costs
            .iter()
            .map(|(_, seconds, _)| seconds)
            .sum();
        let each = self
            .blocker_costs
            .iter()
            .map(|(stage, seconds, resolved)| {
                format!(
                    "{stage} {}{}",
                    format_duration(*seconds),
                    if *resolved {
                        ""
                    } else {
                        " (unresolved at publication)"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!("{count} — {} blocked: {each}", format_duration(total))
    }

    fn publication_timing(&self) -> String {
        let Some(seconds) = self.publication_latency_seconds else {
            return "unavailable".to_string();
        };
        let timing = format_duration(seconds);
        match self.publication_budget_seconds {
            Some(budget) => format!(
                "{timing} — {} ({} budget)",
                if seconds <= budget {
                    "within budget"
                } else {
                    "over budget"
                },
                format_duration(budget)
            ),
            None => format!("{timing} — budget unavailable"),
        }
    }

    pub(super) fn publication_endpoint(&self) -> Option<(&'static str, &'static str)> {
        match self.publication_start_kind.as_deref() {
            Some("main-landed") => Some((
                "Main to published",
                "Release PR merge time to publication when merge-queue green evidence is unavailable; measured budget result",
            )),
            Some("gate-green") => None,
            _ => Some((
                "Tag to published",
                "First tag workflow to publication; measured budget result",
            )),
        }
    }
}

/// The report's latency section (cas-2bef): each stage against its versioned
/// budget with the earlier releases' times, FAILED naming every overrun.
pub(super) fn pipeline_latency_section(evidence: &ReleaseEvidence) -> String {
    let mut output = String::from("### Pipeline latency\n\n");
    if evidence.stage_seconds.is_empty() {
        output.push_str(if evidence.latency_receipt_read {
            "Stage timings are unavailable: the latency receipt records no STAGE_SECS.\n\n"
        } else {
            "Stage timings are unavailable: no latency receipt was found for this release.\n\n"
        });
        return output;
    }
    let budget = |stage: &str| {
        evidence
            .stage_budgets
            .iter()
            .find(|(name, _)| name == stage)
            .map(|(_, seconds)| *seconds)
    };
    let over: Vec<&(String, i64)> = evidence
        .stage_seconds
        .iter()
        .filter(|(stage, seconds)| budget(stage).is_some_and(|limit| *seconds > limit))
        .collect();
    match &evidence.budget_breaches {
        None => output.push_str(
            "Budgets are unavailable: this receipt predates scripts/release-stage-budgets.json.\n\n",
        ),
        Some(_) if over.is_empty() => output.push_str(
            "Within budget: every measured stage met its budget in scripts/release-stage-budgets.json.\n\n",
        ),
        Some(_) => output.push_str(&format!(
            "FAILED: {} over budget. {}. Misses are reported in the nightly scorecard; no tasks are auto-filed.\n\n",
            over.len(),
            over.iter()
                .map(|(stage, seconds)| format!(
                    "{stage} took {} against a {} budget",
                    format_duration(*seconds),
                    format_duration(budget(stage).unwrap_or_default())
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )),
    }
    if let Some((tasks, median, task, worst)) = &evidence.commit_to_main {
        output.push_str(&format!(
            "Commit to main, from each task's park to the main commit that landed it: {tasks} tasks, median {}, worst {task} at {}. The worst task is budgeted as commit-to-main.\n\n",
            format_duration(*median),
            format_duration(*worst)
        ));
    }
    for (stage, seconds) in &evidence.stage_seconds {
        let limit = budget(stage);
        let status = match limit {
            Some(limit) if *seconds > limit => format!("FAILED, budget {}", format_duration(limit)),
            Some(limit) => format!("ok, budget {}", format_duration(limit)),
            None => "no budget".to_string(),
        };
        let trend = evidence
            .stage_trend
            .iter()
            .filter_map(|(tag, stages)| {
                stages
                    .iter()
                    .find(|(name, _)| name == stage)
                    .map(|(_, seconds)| format!("{tag} {}", format_duration(*seconds)))
            })
            .collect::<Vec<_>>();
        output.push_str(&format!(
            "- {stage}: {} ({status}); earlier releases, oldest first: {}\n",
            format_duration(*seconds),
            if trend.is_empty() {
                "unavailable".to_string()
            } else {
                trend.join(" · ")
            }
        ));
    }
    output.push('\n');
    output
}

fn date_from_timestamp(value: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.date_naive().to_string())
        .or_else(|| {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .ok()
                .map(|date| date.to_string())
        })
}

/// `16 October 2026 · 1:04 AM ET`, dated in Eastern time.
pub(super) fn eastern_date_time(instant: DateTime<Utc>) -> String {
    format!(
        "{} · {}",
        eastern(instant).format("%-d %B %Y"),
        eastern_time(instant)
    )
}

/// An RFC 3339 timestamp as Eastern date and time; other text is kept.
pub(super) fn eastern_date_time_text(value: &str) -> String {
    parse_utc(Some(value))
        .map(eastern_date_time)
        .unwrap_or_else(|| value.to_string())
}

pub(super) fn format_publication_line(value: &str) -> String {
    match parse_utc(Some(value)) {
        Some(published) => format!("Published {}", eastern_date_time(published)),
        None => format!("Published {value}"),
    }
}

fn format_verdict(value: &str) -> String {
    let value = value.trim();
    let mut chars = value.chars();
    let mut verdict = chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>())
        .unwrap_or_default();
    verdict.push_str(chars.as_str());
    if !(verdict.ends_with('.') || verdict.ends_with('!') || verdict.ends_with('?')) {
        verdict.push('.');
    }
    verdict
}

fn format_duration(seconds: i64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

fn escape_table(value: &str) -> String {
    value.replace('|', "&#124;").replace('\n', " ")
}
