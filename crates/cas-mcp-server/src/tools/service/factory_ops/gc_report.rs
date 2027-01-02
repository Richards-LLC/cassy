//! Target-cache and GC report rendering, paging and summaries.

use super::*;

/// Both ordinary and explicitly named GC use this one inventory/admission/
/// quarantine pipeline. The caller decides whether unrelated GC is in scope.
pub(super) fn cleanup_target_cache_report(
    cas_root: &std::path::Path,
    config: &crate::config::Config,
    agents: &dyn cas_store::AgentStore,
    worktrees: &dyn cas_store::WorktreeStore,
    live: &[std::path::PathBuf],
    authorized: bool,
    unknown: Option<&std::path::Path>,
) -> std::io::Result<crate::factory_target_cache::TargetCacheReport> {
    let policy = crate::factory_target_cache::TargetCachePolicy::from(config.factory());
    let terminal_required = cfg!(target_os = "macos") && unknown.is_some();
    let authorized = authorized && !terminal_required;
    let mut report = if let Some(path) = unknown {
        crate::factory_target_cache::inspect_named(cas_root, policy, path, live, !authorized)?
    } else {
        let known = known_target_cache_worktrees(cas_root, config, agents, worktrees);
        crate::factory_target_cache::inspect(cas_root, policy, &known, live, !authorized)?
    };
    if authorized || unknown.is_some() {
        crate::factory_target_cache::cleanup_selected_with_opt_in(cas_root, &mut report, policy, live, unknown)?;
    }
    if terminal_required {
        let command = crate::factory_target_cache::TERMINAL_RECLAIM_COMMAND;
        report.terminal_reclaim_command = Some(command.to_string());
        report.remediation = format!("Named target-cache reclaim is preview-only here on macOS. In a terminal, run {command}; it may trigger macOS privacy prompts.");
    }
    Ok(report)
}

pub(super) fn render_target_cache_report(report: &crate::factory_target_cache::TargetCacheReport) -> String {
    let mut output = format!(
        "\n\nCargo target caches: mode={} candidates={} bytes={} selected_bytes={} reclaimed_bytes={} incomplete={}",
        if report.dry_run { "dry-run" } else { "cleanup" }, report.caches.len(),
        report.candidate_bytes, report.selected_bytes, report.reclaimed_bytes, !report.inventory_complete,
    );
    for cache in &report.caches {
        output.push_str(&format!("\n  - {} bytes={} scan_ms={} state={:?} reason={}",
            cache.path.display(), cache.bytes, cache.scan_elapsed_ms, cache.disposition, cache.reason));
    }
    output.push_str(&format!("\nFilesystem: {} ({}% used; pressure={}; reserved builders={})\n{}\nTARGET_CACHE_STATUS_JSON={}", report.filesystem_path.display(), report.filesystem.used_percent, report.filesystem.pressure, report.reserved_builders, report.remediation, report.machine_json()));
    output
}

/// A registration's PID denotes its MCP child, not the harness. Verify its
/// start time on both sides of the RSS read, and count aliases only once.
pub(super) fn serve_memory_report(agents: &[cas_types::Agent]) -> String {
    let machine = cas_types::Agent::get_or_generate_machine_id();
    let mut seen = std::collections::BTreeSet::new();
    let mut rows = String::new();
    let mut total = 0;
    let mut unavailable = 0;
    for agent in agents {
        if agent.machine_id.as_ref().is_some_and(|id| id != &machine) {
            continue;
        }
        let Some(pid) = agent.pid else { continue };
        let expected = agent.pid_starttime.or_else(|| {
            agent
                .metadata
                .get(crate::daemon::PID_STARTTIME_KEY)
                .and_then(|value| value.parse().ok())
        });
        let Some(expected) = expected else { continue };
        if !crate::daemon::pid_matches_fingerprint(pid, expected) || !seen.insert(pid) {
            continue;
        }
        let rss = serve_rss_bytes(pid)
            .filter(|_| crate::daemon::pid_matches_fingerprint(pid, expected));
        let rss = match rss {
            Some(bytes) => {
                total += bytes;
                bytes.to_string()
            }
            None => {
                unavailable += 1;
                "unavailable".into()
            }
        };
        rows.push_str(&format!(
            "  session={} pid={pid} rss_bytes={rss}\n",
            agent.cc_session_id.as_deref().unwrap_or(&agent.id)
        ));
    }
    format!(
        "\nServe memory (registered project sessions)\n  processes={} rss_bytes={total} unavailable={unavailable} incomplete={}\n{rows}",
        seen.len(),
        unavailable > 0,
    )
}

pub(in crate::tools::service) fn bounded_tool_summary(summary: &str, detail: &str) -> String {
    let footer = format!("\nFull: {detail}");
    let budget = 1499usize.saturating_sub(footer.len());
    let mut end = summary.len().min(budget);
    if end < summary.len() {
        // The cut marker gets its own line: appended, it widens a fitted line.
        end = end.saturating_sub(4);
        while !summary.is_char_boundary(end) { end -= 1; }
        format!("{}\n...{footer}", summary[..end].trim_end())
    } else {
        format!("{}{footer}", summary.trim_end())
    }
}

pub(super) const GC_REPORT_PAGE_SIZE: usize = 100;
pub(super) const GC_REPORT_PAGE_MAX: usize = 100;
pub(super) const GC_REPORT_PAGE_MAX_BYTES: usize = 32 * 1024;
pub(super) const GC_REPORT_SAMPLE_ITEMS: usize = 3;
pub(super) const GC_REPORT_SAMPLE_CHARS: usize = 180;
pub(super) const GC_REPORT_CATEGORY_HEADING_MAX_CHARS: usize = 60;
pub(super) const GC_REPORT_HUMAN_WIDTH: usize = 79;

#[derive(Clone, Copy)]
pub enum GcReportView {
    Summary,
    Page { limit: usize, offset: usize },
    Full,
    Json,
}

impl GcReportView {
    pub(super) fn from_request(req: &FactoryRequest) -> Result<Self, &'static str> {
        if req.limit == Some(0) {
            return Err("gc_report limit must be positive");
        }
        let json = req.json.unwrap_or(false);
        let full = req.full.unwrap_or(false);
        let paging = req.limit.is_some() || req.offset.is_some();
        if (json || full) && paging {
            return Err("gc_report: use full/json or limit/offset separately");
        }
        Ok(if json {
            Self::Json
        } else if full {
            Self::Full
        } else if paging {
            Self::Page {
                limit: req.limit.unwrap_or(GC_REPORT_PAGE_SIZE),
                offset: req.offset.unwrap_or(0),
            }
        } else {
            Self::Summary
        })
    }
}

/// Keep the default tool result compact while preserving every original line
/// behind explicit, zero-based `limit`/`offset` pages.
pub fn render_gc_report_response(full_report: &str, view: GcReportView) -> String {
    const HEADER: &str = "Factory GC Report\n=================\n";
    const CLEANUP_HEADER: &str = "Factory GC cleanup complete.\n";
    let cleanup = full_report.starts_with(CLEANUP_HEADER) || full_report.starts_with("Named ");
    let detail = full_report
        .strip_prefix(HEADER)
        .or_else(|| full_report.strip_prefix(CLEANUP_HEADER))
        .unwrap_or(full_report)
        .trim_start_matches('\n');

    if let GcReportView::Page { limit, offset } = view {
        let lines = detail.lines().collect::<Vec<_>>();
        let page_size = limit.min(GC_REPORT_PAGE_MAX);
        let start = offset.min(lines.len());
        return render_gc_report_page(&lines, start, page_size, limit);
    }
    match view {
        GcReportView::Full => full_report.to_owned(),
        GcReportView::Json => {
            // These are existing machine wire payloads, before any human
            // projection. Keep malformed producer output explicit as well.
            let machine_status: serde_json::Map<String, serde_json::Value> = full_report
                .lines()
                .filter(|line| gc_report_is_machine_status_line(line))
                .filter_map(|line| line.split_once('='))
                .map(|(key, raw)| {
                    (
                        key.to_owned(),
                        serde_json::from_str(raw).unwrap_or_else(
                            |error| serde_json::json!({"raw": raw, "error": error.to_string()}),
                        ),
                    )
                })
                .collect();
            format!(
                "{}\n",
                serde_json::json!({
                    "schema_version": 1,
                    "report_text": render_gc_report_response(full_report, GcReportView::Summary),
                    "full_report": full_report,
                    "machine_status": machine_status,
                })
            )
        }
        _ if !cleanup => bounded_tool_summary(
            &summarize_gc_report(full_report, detail, cleanup),
            "factory action=gc_report full=true",
        ),
        _ => summarize_gc_report(full_report, detail, cleanup),
    }
}

pub(super) fn summarize_gc_report(full_report: &str, detail: &str, cleanup: bool) -> String {
    let mut sections = detail
        .split("\n\n")
        .map(|section| section.trim_matches('\n'))
        .filter(|section| !section.trim().is_empty());
    let metrics = sections.next().unwrap_or_default();
    let category_count = sections.clone().filter(|section| {
        !section.lines().next().is_some_and(gc_report_is_machine_status_line)
            && !section.starts_with("Note:")
    }).count();
    let mut summary = if full_report.starts_with("Named cache reclaim refused") {
        "[WARN] GC cleanup refused: named cache preserved\nReview cleanup tiers: cas factory gc cleanup --help\n\n".to_owned()
    } else if full_report.starts_with("Named target-cache preview") {
        "[INFO] GC cleanup preview: named cache preserved\n\n".to_owned()
    } else if cleanup {
        format!("[INFO] GC cleanup complete: {category_count} inventory categories\nReview cleanup tiers: cas factory gc cleanup --help\n\n")
    } else {
        format!("[INFO] GC review: {category_count} inventory categories\nReview cleanup tiers: cas factory gc cleanup --help\n\n")
    };
    // Limits lead the summary: section samples and the size cap can drop them.
    let limits = gc_report_limits(detail);
    if !limits.is_empty() {
        summary.push_str("[WARN] Inventory incomplete: counts are minimums\n");
        for limit in limits {
            summary.push_str(&format!("- {limit}\n"));
        }
        summary.push_str("Retry (read-only): cas factory gc report --full\n\n");
    }
    if !metrics.is_empty() {
        for line in metrics.lines() {
            if !gc_report_is_machine_status_line(line) {
                summary.push_str(line);
                summary.push('\n');
            }
        }
        summary.push_str(if cleanup {
            "\nInventory (up to 3 largest byte-counted items per category):\n"
        } else {
            "\nInventory (first up to 3 items per category):\n"
        });
    }

    for section in sections {
        let lines = section.lines().collect::<Vec<_>>();
        let Some(heading) = lines.first() else {
            continue;
        };
        if gc_report_is_machine_status_line(heading) {
            continue;
        }
        if heading.starts_with("Note:") {
            summary.push('\n');
            summary.push_str(section);
            summary.push('\n');
            continue;
        }
        // Keep actionable artifact counts independent of the potentially long
        // root. Full/JSON/pages retain the producer's complete original heading.
        // Split from the right so a root containing the marker stays opaque.
        let (label, artifact_counts) = if let Some((_, counts)) = heading
            .strip_prefix("Durable task artifacts: root=")
            .and_then(|values| values.rsplit_once(" closed-task candidates="))
        {
            ("Durable task artifacts".to_owned(), Some(counts))
        } else if cleanup && heading.starts_with("Cargo target caches:") {
            ("Cargo target caches".to_owned(), None)
        } else {
            (gc_report_category_label(heading), None)
        };
        let detail_lines = lines
            .iter()
            .skip(1)
            .copied()
            .filter(|line| !line.is_empty() && !gc_report_is_machine_status_line(line))
            .collect::<Vec<_>>();
        let mut item_lines = detail_lines
            .iter()
            .copied()
            .filter(|line| gc_report_is_inventory_item(line))
            .collect::<Vec<_>>();
        if cleanup {
            item_lines.sort_by_key(|line| std::cmp::Reverse(line.split_whitespace().rev()
                .find_map(|word| word.strip_prefix("bytes=")?.parse::<u64>().ok()).unwrap_or(0)));
        }
        let item_count = item_lines.len();
        if cleanup && item_count == 0 && artifact_counts.is_none()
            && !heading.starts_with("Cargo target caches:")
        {
            summary.push_str(&format!("- {}\n", gc_report_short_line(heading)));
        } else {
            summary.push_str(&format!("- {label}: {item_count} items\n"));
        }

        if let Some(counts) = artifact_counts {
            summary.push_str(&format!("  Counts: closed-task candidates={counts}\n"));
        }
        if cleanup && let Some(counts) = heading.strip_prefix("Cargo target caches: ") {
            summary.push_str(&format!("  Counts: {counts}\n"));
        }
        if let Some(context) = detail_lines
            .iter()
            .copied()
            .find(|line| !gc_report_is_inventory_item(line))
        {
            summary.push_str(&format!(
                "  Context: {}\n",
                gc_report_short_line(context)
            ));
        }
        for item in item_lines.iter().take(GC_REPORT_SAMPLE_ITEMS) {
            // Shorten opaque path tokens before shortening the whole sample,
            // so a long cache root cannot hide its byte count or disposition.
            let item = if cleanup {
                gc_report_ascii(item).split_whitespace().map(|word| gc_report_shorten_token(word, 50)).collect::<Vec<_>>().join(" ")
            } else { (*item).to_owned() };
            summary.push_str(&format!("  Sample: {}\n", gc_report_short_line(&item)));
        }
    }
    // Every hint is read-only: repeating a cleanup command would mutate again.
    let details = if full_report.starts_with("Named ") {
        "Details: same reclaim_unknown_target with dry_run=true full=true\nJSON: same reclaim_unknown_target with dry_run=true json=true"
    } else {
        "Details: cas factory gc report --full\nJSON: cas factory gc report --json\nMCP pages: factory action=gc_report limit=100 offset=0"
    };
    summary.push_str(&format!(
        "\n{details}\nReport: {} bytes; full text and status are opt-in.\n",
        full_report.len(),
    ));
    gc_report_fit_human(&summary)
}

/// One line per section whose producer could not finish its scan. The last
/// match wins: inventory-wide limits follow the per-entry ones.
fn gc_report_limits(detail: &str) -> Vec<String> {
    const MARKERS: [&str; 7] = [
        "inventory incomplete",
        "partial inventory",
        "inventory complete: false",
        " incomplete=true",
        "inventory unavailable",
        "invalid inventory",
        ": unavailable (",
    ];
    detail
        .split("\n\n")
        .filter_map(|section| {
            let section = section.trim_matches('\n');
            let line = section.lines().rfind(|line| {
                let lower = line.to_ascii_lowercase();
                !gc_report_is_machine_status_line(line)
                    && MARKERS.iter().any(|marker| lower.contains(marker))
            })?;
            // Indented lines rely on their heading to say what was scanned.
            let text = if line.starts_with(' ') {
                let heading = section.lines().next().unwrap_or_default();
                let label = heading.split(':').next().unwrap_or_default();
                format!("{}: {}", gc_report_category_label(label), line.trim_start())
            } else {
                line.to_owned()
            };
            Some(gc_report_short_line(&text))
        })
        .collect()
}

/// A shared, destination-independent preview: printable ASCII, hanging
/// indents and whole tokens. Full/JSON views retain every original value.
pub(super) fn gc_report_ascii(text: &str) -> String {
    let mut ascii = String::new();
    for character in text.chars() {
        if character.is_ascii() && !character.is_control() {
            ascii.push(character);
        } else {
            ascii.extend(character.escape_default());
        }
    }
    ascii
}

pub(super) fn gc_report_shorten_token(word: &str, width: usize) -> String {
    if word.len() <= width {
        return word.to_owned();
    }
    let keep = width.saturating_sub(3);
    let head = keep / 3;
    format!(
        "{}...{}",
        &word[..head],
        &word[word.len() - (keep - head)..]
    )
}

pub(super) fn gc_report_fit_human(text: &str) -> String {
    let mut output = String::new();
    for original in text.lines() {
        let ascii = gc_report_ascii(original);
        let (prefix, body) = ["  Counts: ", "  Context: ", "  Sample: "]
            .into_iter()
            .find_map(|prefix| ascii.strip_prefix(prefix).map(|body| (prefix, body)))
            .unwrap_or(("", ascii.as_str()));
        let indent = if prefix.is_empty() { 2 } else { prefix.len() };
        let mut line = prefix.to_owned();
        let mut has_word = false;
        for word in body.split_whitespace() {
            let word = gc_report_shorten_token(word, GC_REPORT_HUMAN_WIDTH - indent);
            let needed = word.len() + usize::from(has_word);
            if has_word && line.len() + needed > GC_REPORT_HUMAN_WIDTH {
                output.push_str(line.trim_end());
                output.push('\n');
                line = " ".repeat(indent);
                has_word = false;
            }
            if has_word {
                line.push(' ');
            }
            line.push_str(&word);
            has_word = true;
        }
        output.push_str(line.trim_end());
        output.push('\n');
    }
    output
}

pub(super) fn render_gc_report_page(
    lines: &[&str],
    start: usize,
    page_size: usize,
    requested_limit: usize,
) -> String {
    let max_end = start.saturating_add(page_size).min(lines.len());
    let mut end = start;
    for candidate_end in start.saturating_add(1)..=max_end {
        if gc_report_page_text(lines, start, candidate_end, requested_limit).len()
            > GC_REPORT_PAGE_MAX_BYTES
        {
            break;
        }
        end = candidate_end;
    }
    if end == start && start < lines.len() {
        // Keep a single unusually long row from exceeding the tool-result cap.
        let mut page = gc_report_page_text(lines, start, start + 1, requested_limit);
        let row_text = format!("{}\n", lines[start]);
        if let Some(position) = page.rfind(&row_text) {
            page.replace_range(
                position..,
                &format!(
                    "[line {start} omitted: {} bytes exceeds the {} byte page cap]\n",
                    lines[start].len(),
                    GC_REPORT_PAGE_MAX_BYTES
                ),
            );
        }
        return page;
    }
    gc_report_page_text(lines, start, end, requested_limit)
}

pub(super) fn gc_report_page_text(
    lines: &[&str],
    start: usize,
    end: usize,
    requested_limit: usize,
) -> String {
    let mut page = format!(
        "Factory GC Report\n=================\nDetail page: zero-based lines {start}..{end} of {} (max {GC_REPORT_PAGE_MAX} lines, {GC_REPORT_PAGE_MAX_BYTES} bytes).\n",
        lines.len()
    );
    if requested_limit > GC_REPORT_PAGE_MAX {
        page.push_str(&format!(
            "Requested limit {requested_limit} was capped at {GC_REPORT_PAGE_MAX}.\n"
        ));
    }
    if end < lines.len() {
        page.push_str(&format!("Next offset: {end}\n"));
    }
    page.push('\n');
    for line in &lines[start..end] {
        page.push_str(line);
        page.push('\n');
    }
    page
}

pub(super) fn gc_report_category_label(heading: &str) -> String {
    let heading = gc_report_ascii(heading.trim().trim_end_matches(':').trim());
    if heading.len() <= GC_REPORT_CATEGORY_HEADING_MAX_CHARS {
        heading
    } else {
        format!("{}...", &heading[..GC_REPORT_CATEGORY_HEADING_MAX_CHARS - 3])
    }
}

pub(super) fn gc_report_is_inventory_item(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("- ")
        || line.starts_with("session=")
        || line.starts_with("[")
}

pub(super) fn gc_report_is_machine_status_line(line: &str) -> bool {
    let Some((key, _)) = line.split_once("_STATUS_JSON=") else {
        return false;
    };
    !key.is_empty()
        && key.chars().all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
        })
}

pub(super) fn gc_report_short_line(line: &str) -> String {
    let line = gc_report_ascii(line);
    if line.len() <= GC_REPORT_SAMPLE_CHARS {
        line
    } else {
        format!("{}...", &line[..GC_REPORT_SAMPLE_CHARS - 3])
    }
}

/// cas-d1e0: who a context-reset resume brief says it is from.
/// cas-e13c: `live_agents` is the handler's active agent list, so naming
/// the session's supervisor costs no second, unfiltered registry load.
pub(super) fn resume_brief_sender(
    caller: Option<&cas_types::Agent>,
    live_agents: &[cas_types::Agent],
    factory_session: Option<&str>,
) -> String {
    if let Some(agent) = caller {
        return agent.name.clone();
    }
    let Some(session) = factory_session else {
        return "supervisor".to_string();
    };
    live_agents
        .iter()
        .filter(|agent| {
            agent.role == cas_types::AgentRole::Supervisor
                && agent.factory_session.as_deref() == Some(session)
        })
        .max_by_key(|agent| agent.last_heartbeat)
        .map(|agent| agent.name.clone())
        .unwrap_or_else(|| format!("supervisor (factory session {session})"))
}
