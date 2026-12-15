//! Acquire and aggregate changelog, GitHub, and release receipt data.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;

use crate::bounded_process::{Command, Deadline, run_command};
use crate::config::Config;

use super::{
    AcquiredSources, AreaCount, ChangelogEntry, ChangelogSection, ClosureWindow, GithubIssue,
    LessonRecurrence, ReceiptReference, ReleaseAsset, ReleaseEvidence, ReleaseMetadata,
    ReleaseNoteArticle, ReleasePr, ShippedChange, bounded_error, clean_markdown_text,
    command_output_detail, count_issues_in_source, heading_from_entry, normalize_version, parse_utc,
};

const GH_TIMEOUT: Duration = Duration::from_secs(20);

/// Issues are closed by hand a few minutes after the release PR merges
/// (6–7 minutes in the October 2026 releases). A closure up to this long after
/// the merge belongs to the release.
pub(super) const CLOSURE_WINDOW_MINUTES: i64 = 15;
const CLOSURE_POLL: Duration = Duration::from_secs(30);

/// The pause between issue-state reads; `CAS_RELEASE_REPORT_POLL_SECS`
/// shortens it for fixtures.
fn closure_poll() -> Duration {
    std::env::var("CAS_RELEASE_REPORT_POLL_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map(Duration::from_secs)
        .unwrap_or(CLOSURE_POLL)
}

pub(super) fn closure_window() -> chrono::Duration {
    chrono::Duration::minutes(CLOSURE_WINDOW_MINUTES)
}

#[derive(Debug, Clone, Default)]
pub(super) struct ReleaseNoteDraft {
    pub(super) articles: Vec<ReleaseNoteArticle>,
    pub(super) user_punch: Option<String>,
}

/// One issue-state snapshot, split by what it means for this release.
#[derive(Debug, Clone, Default)]
pub(super) struct ClosureSnapshot {
    pub(super) closed: Vec<GithubIssue>,
    pub(super) still_open: Vec<u64>,
    pub(super) closed_outside: Vec<u64>,
    missing: Vec<u64>,
}

impl AcquiredSources {
    pub(super) fn from_existing(path: &Path, source: &str, tag: &str, project: String) -> Self {
        let issue_count = count_issues_in_source(source);
        Self {
            project,
            changes: Vec::new(),
            release_pr: None,
            closure_window: None,
            issues_still_open: Vec::new(),
            issues_closed_outside: Vec::new(),
            changelog: None,
            changelog_path: None,
            release_notes: None,
            release_note_articles: Vec::new(),
            release_note_user_punch: None,
            release: None,
            issues: Vec::new(),
            assets: Vec::new(),
            release_evidence: ReleaseEvidence::default(),
            github_repo: None,
            issue_count: 0,
            warnings: vec![format!(
                "source preserved: {} is authoritative for {tag}",
                path.display()
            )],
            retrieved_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
        .with_issue_count(issue_count)
    }

    fn with_issue_count(mut self, issue_count: usize) -> Self {
        // Existing Markdown is rendered as-is. Keep its count available to
        // JSON without pretending that its ledger is newly fetched.
        self.issue_count = issue_count;
        self
    }
}

pub(super) fn acquire_sources(
    project_root: &Path,
    version: &str,
    tag: &str,
    config: &Config,
    project: String,
    latency_receipt: Option<&Path>,
) -> anyhow::Result<AcquiredSources> {
    let retrieved_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut warnings = Vec::new();

    let (changelog, changelog_path) = match find_changelog(project_root) {
        Some(path) => {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("could not read {}", path.display()))?;
            match parse_changelog_section(&content, version) {
                Some(section) => (Some(section), Some(path)),
                None => {
                    warnings.push(format!(
                        "CHANGELOG: no Keep-a-Changelog section for {tag}; add `## [{version}] - YYYY-MM-DD`"
                    ));
                    (None, Some(path))
                }
            }
        }
        None => {
            warnings.push("CHANGELOG: CHANGELOG.md is unavailable".to_string());
            (None, None)
        }
    };

    let release_notes = find_release_notes(project_root, version);
    let release_note_draft = release_notes
        .as_ref()
        .map(|(_, notes)| parse_release_note_draft(notes))
        .unwrap_or_default();
    if release_notes.is_none() {
        warnings.push(format!(
            "release notes: no draft matching {tag} under docs/release-notes/"
        ));
    }

    let github_repo = config.issue_repo_registry_for_project(project_root).project;
    let mut release = None;
    let mut assets = Vec::new();
    let mut release_pr = None;
    let mut counting_window = None;
    let mut closures = ClosureSnapshot::default();

    if let Some(repo) = &github_repo {
        match gh_json(
            project_root,
            &[
                "release",
                "view",
                tag,
                "--repo",
                repo,
                "--json",
                "name,url,body,publishedAt,isDraft,assets",
            ],
        ) {
            Ok(value) => {
                let metadata = parse_release_metadata(&value, repo);
                assets = metadata.assets.clone();
                release = Some(metadata);
            }
            Err(error) => warnings.push(format!(
                "GitHub release: {error}; remedy `gh release view {tag} --repo {repo}`"
            )),
        }

        let mut referenced = BTreeSet::new();
        if let Some(section) = &changelog {
            referenced.extend(extract_issue_numbers(&section.body));
        }
        if let Some((_, notes)) = &release_notes {
            referenced.extend(extract_issue_numbers(notes));
        }
        if let Some(metadata) = &release {
            if let Some(body) = &metadata.body {
                // Release bodies commonly mention the release PR itself.  A
                // URL explicitly under /issues/ is unambiguously an issue;
                // closing issues from the PR are acquired below.
                referenced.extend(extract_issue_url_numbers(body));
            }
        }

        match fetch_release_pr(project_root, repo, version) {
            Ok(pr) => release_pr = pr,
            Err(error) => warnings.push(format!(
                "GitHub release PRs: {error}; remedy `gh pr list --repo {repo} --state merged`"
            )),
        }
        match &release_pr {
            Some(pr) => referenced.extend(pr.referenced.iter().copied()),
            None => warnings.push(format!(
                "GitHub release PR: no merged PR titled for {tag}; issue closures are counted without a time window"
            )),
        }
        counting_window = release_pr.as_ref().map(|pr| ClosureWindow {
            opened: pr.created_at,
            closes: pr.merged_at + closure_window(),
        });

        let mut announced = false;
        let fetch = || {
            gh_json(
                project_root,
                &[
                    "issue",
                    "list",
                    "--repo",
                    repo,
                    "--state",
                    "all",
                    "--limit",
                    "1000",
                    "--json",
                    "number,title,url,state,closedAt,labels,body",
                ],
            )
        };
        let sleep = |pause: Duration| {
            if !announced {
                announced = true;
                eprintln!(
                    "release report: waiting up to {CLOSURE_WINDOW_MINUTES} minutes after the release PR merge for referenced issues to close"
                );
            }
            std::thread::sleep(pause);
        };
        match gather_closures(fetch, &referenced, counting_window.as_ref(), repo, Utc::now, sleep) {
            Ok(snapshot) => closures = snapshot,
            Err(error) => warnings.push(format!(
                "GitHub issues: {error}; remedy `gh issue list --repo {repo} --state all`"
            )),
        }
        if let Some(metadata) = &release
            && metadata.is_draft != Some(true)
            && let Some(published) = parse_utc(metadata.published_at.as_deref())
        {
            let comment_closures =
                fetch_release_comment_closures(project_root, repo, tag, published, &mut warnings);
            let numbers: BTreeSet<_> = comment_closures.iter().map(|issue| issue.number).collect();
            closures
                .closed
                .retain(|issue| !numbers.contains(&issue.number));
            closures.still_open.retain(|number| !numbers.contains(number));
            closures
                .closed_outside
                .retain(|number| !numbers.contains(number));
            closures.missing.retain(|number| !numbers.contains(number));
            closures.closed.extend(comment_closures);
            closures.closed.sort_by_key(|issue| issue.number);
            closures.closed.dedup_by_key(|issue| issue.number);
        }
        if !closures.missing.is_empty() {
            warnings.push(format!(
                "GitHub issues: referenced issues not found: {}",
                closures
                    .missing
                    .iter()
                    .map(|number| format!("#{number}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for issue in &mut closures.closed {
            issue.theme = classify_area(&issue.title, "");
        }
    } else {
        warnings.push(
            "GitHub sources: issues.repo is unset; remedy `cas config set issues.repo owner/name`"
                .to_string(),
        );
    }

    let release_evidence = find_release_evidence(tag, &release, latency_receipt, config);
    if release_evidence
        .budget_breaches
        .as_ref()
        .is_some_and(|breaches| !breaches.is_empty())
    {
        warnings.push(format!(
            "pipeline latency: FAILED, over budget: {}",
            release_evidence
                .budget_breaches
                .as_deref()
                .unwrap_or_default()
                .join(", ")
        ));
    }
    if !release_evidence.has_reportable_publication_timing() {
        warnings.push(format!(
            "release receipts: green-to-published latency is unavailable under {}/release/; pass --latency-receipt <run-dir>/release-latency.receipt for a standalone measurement",
            release_artifacts_root(config).1.trim_end_matches('/')
        ));
    }

    let issue_count = closures.closed.len();
    let changes = changelog
        .as_ref()
        .map(|section| changelog_changes(&section.body))
        .unwrap_or_default();
    Ok(AcquiredSources {
        project,
        changes,
        release_pr,
        closure_window: counting_window,
        issues_still_open: closures.still_open,
        issues_closed_outside: closures.closed_outside,
        changelog,
        changelog_path,
        release_notes,
        release_note_articles: release_note_draft.articles,
        release_note_user_punch: release_note_draft.user_punch,
        release,
        issues: closures.closed,
        assets,
        release_evidence,
        github_repo,
        issue_count,
        warnings,
        retrieved_at,
    })
}

pub(super) fn parse_changelog_section(content: &str, version: &str) -> Option<ChangelogSection> {
    let wanted = version.trim_start_matches('v');
    let lines = content.lines().collect::<Vec<_>>();
    let start = lines.iter().position(|line| {
        let heading = line.trim();
        if !heading.starts_with("## ") {
            return false;
        }
        let rest = heading.trim_start_matches("## ").trim();
        let candidate = rest
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .map(|(value, _)| value)
            .unwrap_or_else(|| rest.split_whitespace().next().unwrap_or(rest));
        candidate.trim_start_matches('v') == wanted
    })?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, line)| line.trim_start().starts_with("## "))
        .map(|(index, _)| index)
        .unwrap_or(lines.len());
    let heading = lines[start].trim().trim_start_matches("## ").to_string();
    let date = Regex::new(r"\b(20\d{2}-\d{2}-\d{2})\b")
        .ok()
        .and_then(|regex| regex.captures(&heading))
        .and_then(|capture| capture.get(1).map(|match_| match_.as_str().to_string()));
    let body = lines[start + 1..end].join("\n").trim().to_string();
    let mut category = String::new();
    let mut entries = Vec::new();
    let mut current = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("### ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            category = value
                .split_once(" — ")
                .map(|(kind, _)| kind)
                .unwrap_or(value)
                .trim()
                .to_string();
        } else if let Some(value) = line.strip_prefix("- ") {
            // Only a column-zero bullet starts an entry; an indented bullet is
            // a sub-point of the entry above and joins its text below.
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            let text = value.trim();
            if !text.is_empty() {
                current = Some(ChangelogEntry {
                    category: if category.is_empty() {
                        "Changes".to_string()
                    } else {
                        category.clone()
                    },
                    text: text.to_string(),
                });
            }
        } else if let Some(entry) = current.as_mut() {
            // Keep-a-Changelog permits a bullet's prose to wrap onto indented
            // lines. Preserve the complete entry for issue extraction and the
            // report's Was/Now fallback instead of silently truncating it.
            let continuation = trimmed;
            if !continuation.is_empty() {
                entry.text.push(' ');
                entry.text.push_str(continuation);
            }
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    Some(ChangelogSection {
        heading,
        date,
        body,
        entries,
    })
}

/// Product areas in their fixed page-one order, with the words that place a
/// change in each. A change goes to the area with the most matching words in
/// its title, then in its full text; ties go to the earlier area.
const AREAS: [(&str, &[&str]); 8] = [
    ("Commander", &["commander", "hub", "rail", "browser", "phone"]),
    ("Sessions", &[
        "session", "worker", "supervisor", "factory", "agent", "heartbeat", "relay",
        "alert", "spawn", "daemon", "typing", "keystroke", "tool call", "cas serve",
        "peer", "prompt", "nudge", "respawn", "stall",
    ]),
    ("Tasks", &[
        "task", "delivery", "deliveries", "merge request", "merges", "parked", "close gate",
        "qa", "verification", "epic", "review", "proof", "receipt",
    ]),
    ("Messages", &["message", "reminder", "inbox", "reply", "replies", "notice"]),
    ("Releases", &[
        "release", "merge queue", "ci", "install", "update", "changelog", "publish",
        "publication",
        "build", "gate", "runner", "journey",
    ]),
    ("Memory", &["memory", "recall", "search", "index", "briefing", "lesson"]),
    ("Slack and Cloud", &["slack", "violet", "cloud", "sync", "pairing"]),
    ("Safety", &[
        "permission", "operator-authenticated", "operator-policy", "security", "secret",
        "credential", "allowlist", "authenticated",
    ]),
];
pub(super) const OTHER_AREA: &str = "Other";

fn area_score(text: &str, words: &[&str]) -> usize {
    words
        .iter()
        .filter(|word| {
            Regex::new(&format!(
                r"(^|[^a-z0-9]){}(s|es|d|ed|ing)?([^a-z0-9]|$)",
                regex::escape(&word.replace('-', " "))
            ))
                .is_ok_and(|regex| regex.is_match(text))
        })
        .count()
}

pub(super) fn classify_area(title: &str, body: &str) -> String {
    // "merge-queue" and "merge queue" are the same words.
    for text in [title.to_string(), format!("{title} {body}")] {
        let text = text.to_ascii_lowercase().replace('-', " ");
        let mut best: Option<(&str, usize)> = None;
        for (area, words) in AREAS {
            let score = area_score(&text, words);
            if score > 0 && best.is_none_or(|(_, top)| score > top) {
                best = Some((area, score));
            }
        }
        if let Some((area, _)) = best {
            return area.to_string();
        }
    }
    OTHER_AREA.to_string()
}

/// Non-shipped CHANGELOG categories remain in report prose, but do not
/// contribute to change totals or the change map. Classify by source heading.
/// Upgrade, migration and operator-guidance notes instruct readers about
/// changes already counted under their own headings.
pub(super) fn is_non_shipped_category(category: &str) -> bool {
    let category = category.to_ascii_lowercase();
    [
        "test",
        "doc",
        "known limit",
        "upgrade",
        "migration",
        "operator guidance",
    ]
    .iter()
    .any(|prefix| category.starts_with(prefix))
}

/// Strip trailing reference lists such as `(#1203, cas-d697)` from a title.
fn plain_change_title(title: &str) -> String {
    let references = Regex::new(r"\s*\([^()]*(#\d+|cas-[0-9a-f]+)[^()]*\)\s*$")
        .expect("reference suffix regex");
    let mut title = clean_markdown_text(title).replace("&#124;", "/");
    while let Some(found) = references.find(&title) {
        title.truncate(found.start());
    }
    let title = title
        .trim()
        .trim_matches('*')
        .trim()
        .replace(';', ",");
    // A first word with its own capitals (`macOS`, `iOS`) is a name as written.
    let first_word = title.split_whitespace().next().unwrap_or_default();
    if first_word.chars().any(char::is_uppercase) {
        return title;
    }
    let mut chars = title.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Release change".to_string(),
    }
}

/// The shipped changes in one CHANGELOG section. A titled heading
/// (`### Fixed — what changed (refs)`) is one change unless top-level
/// bold-titled entries starting with the first entry identify it as a group.
/// Under a group or an untitled heading each bullet is one change, titled
/// by its bold lead-in.
pub(super) fn changelog_changes(body: &str) -> Vec<ShippedChange> {
    let mut changes = Vec::new();
    let mut kind = "Changes".to_string();
    let mut titled: Option<(String, String)> = None;
    let mut titled_has_entry = false;
    let mut bullet: Option<String> = None;
    let bold_title = Regex::new(r"^\*\*([^*]+)\*\*").expect("bold change title regex");
    let flush_bullet = |bullet: &mut Option<String>, kind: &str, changes: &mut Vec<ShippedChange>| {
        if let Some(text) = bullet.take() {
            let title = bold_title.captures(&text)
                .and_then(|capture| capture.get(1))
                .map(|lead| lead.as_str().to_string())
                .unwrap_or_else(|| heading_from_entry(&clean_markdown_text(&text)));
            changes.push(ShippedChange {
                kind: kind.to_string(),
                area: classify_area(&title, &text),
                title: plain_change_title(&title),
            });
        }
    };
    let flush_titled = |titled: &mut Option<(String, String)>, kind: &str, changes: &mut Vec<ShippedChange>| {
        if let Some((title, text)) = titled.take() {
            changes.push(ShippedChange {
                kind: kind.to_string(),
                area: classify_area(&plain_change_title(&title), &text),
                title: plain_change_title(&title),
            });
        }
    };
    for line in body.lines() {
        let trimmed = line.trim();
        // A group's title is context, not an extra shipped change. Only the
        // first top-level entry can switch modes; a later bold detail retains
        // the legacy single-change heading and its earlier plain entries.
        if titled.is_some()
            && !titled_has_entry
            && line.strip_prefix("- ").is_some_and(|entry| bold_title.is_match(entry))
        {
            titled = None;
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            flush_bullet(&mut bullet, &kind, &mut changes);
            flush_titled(&mut titled, &kind, &mut changes);
            let (category, title) = heading
                .split_once(" — ")
                .map(|(category, title)| (category.trim(), Some(title.trim())))
                .unwrap_or((heading.trim(), None));
            kind = category.to_string();
            if is_non_shipped_category(&kind) {
                continue;
            }
            titled = title.map(|title| (title.to_string(), String::new()));
            titled_has_entry = false;
        } else if is_non_shipped_category(&kind) {
            continue;
        } else if let Some((_, text)) = titled.as_mut() {
            titled_has_entry |= line.starts_with("- ");
            text.push(' ');
            text.push_str(trimmed);
        } else if let Some(value) = line.strip_prefix("- ") {
            // Column-zero bullets are changes; indented ones are sub-points of
            // the bullet above and fall through to its continuation text.
            flush_bullet(&mut bullet, &kind, &mut changes);
            bullet = Some(value.trim().to_string());
        } else if let Some(text) = bullet.as_mut() {
            if !trimmed.is_empty() {
                text.push(' ');
                text.push_str(trimmed);
            }
        }
    }
    flush_bullet(&mut bullet, &kind, &mut changes);
    flush_titled(&mut titled, &kind, &mut changes);
    changes
}

pub(super) fn area_counts(changes: &[ShippedChange]) -> Vec<AreaCount> {
    AREAS
        .iter()
        .map(|(area, _)| *area)
        .chain([OTHER_AREA])
        .filter_map(|area| {
            let titles = changes
                .iter()
                .filter(|change| change.area == area)
                .map(|change| change.title.clone())
                .collect::<Vec<_>>();
            (!titles.is_empty()).then(|| AreaCount {
                area: area.to_string(),
                changes: titles.len(),
                titles,
            })
        })
        .collect()
}

pub(super) fn parse_issues(value: &Value, referenced: &BTreeSet<u64>, repo: &str) -> Vec<GithubIssue> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|raw| {
            let number = raw.get("number").and_then(Value::as_u64)?;
            if !referenced.contains(&number) {
                return None;
            }
            let title = raw
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_else(|| "Issue")
                .trim()
                .to_string();
            let url = raw
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("https://github.com/{repo}/issues/{number}"));
            let labels = raw
                .get("labels")
                .and_then(Value::as_array)
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(|label| {
                            label
                                .get("name")
                                .and_then(Value::as_str)
                                .or_else(|| label.as_str())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(GithubIssue {
                number,
                title,
                url,
                state: raw
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("CLOSED")
                    .to_string(),
                closed_at: raw
                    .get("closedAt")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                labels,
                body: raw
                    .get("body")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                theme: String::new(),
            })
        })
        .collect()
}

pub(super) fn parse_release_metadata(value: &Value, repo: &str) -> ReleaseMetadata {
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| {
            assets
                .iter()
                .filter_map(|asset| {
                    Some(ReleaseAsset {
                        name: asset.get("name")?.as_str()?.to_string(),
                        size: asset.get("size").and_then(Value::as_u64),
                        url: asset
                            .get("url")
                            .or_else(|| asset.get("apiUrl"))
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        digest: asset
                            .get("digest")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        content_type: asset
                            .get("contentType")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    ReleaseMetadata {
        name: value
            .get("name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        url: value
            .get("url")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| Some(format!("https://github.com/{repo}/releases"))),
        body: value
            .get("body")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        published_at: value
            .get("publishedAt")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        is_draft: value.get("isDraft").and_then(Value::as_bool),
        assets,
    }
}

pub(super) fn collect_pr_issue_references(value: &Value, referenced: &mut BTreeSet<u64>) {
    let Some(prs) = value.as_array() else {
        return;
    };
    for pr in prs {
        if let Some(closures) = pr.get("closingIssuesReferences").and_then(Value::as_array) {
            for issue in closures {
                if let Some(number) = issue.get("number").and_then(Value::as_u64) {
                    referenced.insert(number);
                }
            }
        }
        if let Some(body) = pr.get("body").and_then(Value::as_str) {
            referenced.extend(extract_issue_numbers(body));
        }
    }
}

/// Pick the merged release PR whose title names this version.
pub(super) fn select_release_pr(value: &Value, version: &str) -> Option<ReleasePr> {
    let title_pattern = Regex::new(&format!(
        r"(?i)(^|[^0-9.])v?{}($|[^0-9])",
        regex::escape(version)
    ))
    .ok()?;
    value
        .as_array()?
        .iter()
        .filter(|pr| {
            pr.get("title")
                .and_then(Value::as_str)
                .is_some_and(|title| {
                    title.to_ascii_lowercase().contains("release") && title_pattern.is_match(title)
                })
        })
        .filter_map(|pr| {
            let merged_at = parse_utc(pr.get("mergedAt").and_then(Value::as_str))?;
            let mut referenced = BTreeSet::new();
            collect_pr_issue_references(&Value::Array(vec![pr.clone()]), &mut referenced);
            Some(ReleasePr {
                number: pr.get("number").and_then(Value::as_u64)?,
                head_ref: pr.get("headRefName").and_then(Value::as_str).map(ToOwned::to_owned),
                url: pr.get("url").and_then(Value::as_str).map(ToOwned::to_owned),
                created_at: parse_utc(pr.get("createdAt").and_then(Value::as_str)),
                merged_at,
                referenced,
            })
        })
        .min_by_key(|pr| pr.merged_at)
}

/// The same version-bound merged PR drives report evidence and upload ownership.
pub(super) fn fetch_release_pr(project_root: &Path, repo: &str, version: &str) -> anyhow::Result<Option<ReleasePr>> {
    let tag = format!("v{version}");
    for search in [tag.as_str(), version] {
        let value = gh_json(project_root, &[
            "pr", "list", "--repo", repo, "--state", "merged", "--search", search,
            "--limit", "30", "--json",
            "number,title,body,url,closingIssuesReferences,createdAt,mergedAt,headRefName",
        ])?;
        if let Some(pr) = select_release_pr(&value, version) {
            return Ok(Some(pr));
        }
    }
    Ok(None)
}

fn fetch_release_comment_closures(
    project_root: &Path,
    repo: &str,
    tag: &str,
    published: DateTime<Utc>,
    warnings: &mut Vec<String>,
) -> Vec<GithubIssue> {
    let release_url = format!("https://github.com/{repo}/releases/tag/{tag}");
    let url = Regex::new(r#"https://[^\s<>()\[\]"'`]+"#).expect("comment URL regex");
    let link_search = format!(
        "\"{release_url}\" in:comments closed:>={}",
        published.date_naive()
    );
    let linked = fetch_comment_closures(project_root, repo, &link_search, published.., |comment| {
        comment.get("body").and_then(Value::as_str).is_some_and(|body| {
            url.find_iter(body).any(|link| {
                link.as_str()
                    .trim_end_matches(['.', ',', ';', ':', '!'])
                    .split(['?', '#'])
                    .next()
                    == Some(release_url.as_str())
            })
        })
    });

    let deadline = published + closure_window();
    let window = published..=deadline;
    let stamp = |time: DateTime<Utc>| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let date_search = format!("closed:{}..{}", stamp(published), stamp(deadline));
    let version = Regex::new(&format!(
        r"(?i)(?:^|[^\w.+-])v?{}(?:$|[^\w.+-]|\.+(?:$|[^\w.+-]))",
        regex::escape(tag.trim_start_matches('v'))
    ))
    .expect("comment version regex");
    let named = fetch_comment_closures(
        project_root,
        repo,
        &date_search,
        window.clone(),
        |comment| {
            parse_utc(comment.get("createdAt").and_then(Value::as_str))
                .is_some_and(|created| window.contains(&created))
                && comment.get("body").and_then(Value::as_str).is_some_and(|body| {
                    url.split(body).any(|text| version.is_match(text))
                })
        },
    );

    let mut issues = Vec::new();
    for (relation, result) in [("linking", linked), ("naming", named)] {
        match result {
            Ok(closed) => issues.extend(closed),
            Err(error) => warnings.push(format!("GitHub issues {relation} {tag}: {error}")),
        }
    }
    issues
}

fn fetch_comment_closures(
    project_root: &Path,
    repo: &str,
    search: &str,
    window: impl std::ops::RangeBounds<DateTime<Utc>>,
    matches_comment: impl Fn(&Value) -> bool,
) -> anyhow::Result<Vec<GithubIssue>> {
    let value = gh_json(
        project_root,
        &[
            "issue",
            "list",
            "--repo",
            repo,
            "--state",
            "closed",
            "--search",
            search,
            "--limit",
            "1000",
            "--json",
            "number,title,url,state,closedAt,labels,body,comments",
        ],
    )?;
    let numbers = value
        .as_array()
        .context("expected a GitHub issue list")?
        .iter()
        .filter_map(|issue| {
            let closed = parse_utc(issue.get("closedAt").and_then(Value::as_str))?;
            if !window.contains(&closed) {
                return None;
            }
            let comments = issue.get("comments")?.as_array()?;
            comments
                .iter()
                .any(&matches_comment)
                .then_some(issue.get("number")?.as_u64()?)
        })
        .collect();
    Ok(classify_closures(&value, &numbers, None, repo).closed)
}

/// Split one snapshot of issue states into this release's closures.
fn classify_closures(
    value: &Value,
    candidates: &BTreeSet<u64>,
    window: Option<&ClosureWindow>,
    repo: &str,
) -> ClosureSnapshot {
    let mut snapshot = ClosureSnapshot::default();
    for issue in parse_issues(value, candidates, repo) {
        if !issue.state.eq_ignore_ascii_case("closed") {
            snapshot.still_open.push(issue.number);
            continue;
        }
        // Without a release PR there is no window; keep the referenced
        // closure and let Evidence and scope say so.
        let inside = window.is_none_or(|window| {
            parse_utc(issue.closed_at.as_deref()).is_some_and(|closed| {
                closed <= window.closes && window.opened.is_none_or(|opened| closed >= opened)
            })
        });
        if inside {
            snapshot.closed.push(issue);
        } else {
            snapshot.closed_outside.push(issue.number);
        }
    }
    snapshot.closed.sort_by_key(|issue| issue.number);
    snapshot.still_open.sort_unstable();
    snapshot.closed_outside.sort_unstable();
    snapshot.missing = candidates
        .iter()
        .filter(|number| {
            !snapshot.closed.iter().any(|issue| issue.number == **number)
                && !snapshot.still_open.contains(number)
                && !snapshot.closed_outside.contains(number)
        })
        .copied()
        .collect();
    snapshot
}

/// Read issue states and classify this release's closures.
///
/// Referenced issues are closed by hand a few minutes after the release PR
/// merges, usually after a report run has started. While the closure window
/// is still open and a referenced issue is still open, re-read the states
/// until it closes or the window ends, so the count needs no hand correction.
pub(super) fn gather_closures(
    mut fetch: impl FnMut() -> anyhow::Result<Value>,
    candidates: &BTreeSet<u64>,
    window: Option<&ClosureWindow>,
    repo: &str,
    mut now: impl FnMut() -> DateTime<Utc>,
    mut sleep: impl FnMut(Duration),
) -> anyhow::Result<ClosureSnapshot> {
    loop {
        let snapshot = classify_closures(&fetch()?, candidates, window, repo);
        let Some(window) = window else {
            return Ok(snapshot);
        };
        let remaining = window.closes - now();
        if snapshot.still_open.is_empty() || remaining <= chrono::Duration::zero() {
            return Ok(snapshot);
        }
        sleep(remaining.to_std().unwrap_or_default().min(closure_poll()));
    }
}

pub(super) fn parse_release_note_draft(content: &str) -> ReleaseNoteDraft {
    // Violet drafts store the exact payload. Its text is authoritative; blocks
    // repeat it, while replies carry separate messages in the same thread.
    let json_fences = Regex::new(r"(?ms)^[ \t]*```json[ \t]*\r?\n(.*?)^[ \t]*```[ \t]*\r?$")
        .expect("JSON draft fence regex");
    let content = json_fences.replace_all(content, |capture: &regex::Captures<'_>| {
        serde_json::from_str::<Value>(&capture[1]).ok().map(|payload| {
            std::iter::once(&payload)
                .chain(payload.get("replies").and_then(Value::as_array).into_iter().flatten())
                .filter_map(|message| message.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n\n")
        }).unwrap_or_default()
    });
    let mut draft = ReleaseNoteDraft::default();
    let mut audience = None;
    let mut group = None;
    let mut block: Vec<String> = Vec::new();

    let flush = |block: &mut Vec<String>,
                 draft: &mut ReleaseNoteDraft,
                 audience: Option<bool>,
                 group: Option<String>| {
        if block.is_empty() {
            return;
        }
        let text = block.join(" ");
        if is_release_note_top_level(&text) {
            if audience == Some(true) && draft.user_punch.is_none() {
                draft.user_punch = parse_release_note_values(&text).map(|(_, now)| now);
            }
        } else if let Some(article) = parse_release_note_article(&text, audience, group.as_deref())
        {
            draft.articles.push(article);
        }
        block.clear();
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut block, &mut draft, audience, group.clone());
            continue;
        }
        if let Some(next_audience) = release_note_audience(trimmed) {
            if is_release_note_section_label(trimmed) {
                flush(&mut block, &mut draft, audience, group.clone());
                audience = Some(next_audience);
                group = None;
                continue;
            }
            if is_release_note_top_level(trimmed) {
                flush(&mut block, &mut draft, audience, group.clone());
                audience = Some(next_audience);
            }
        }
        if let Some(next_group) = release_note_group_label(trimmed) {
            flush(&mut block, &mut draft, audience, group.clone());
            group = Some(next_group);
            continue;
        }
        let starts_bullet =
            trimmed.starts_with('•') || trimmed.starts_with("- ") || trimmed.starts_with("* ");
        if starts_bullet && block.iter().any(|line| contains_marker(line, "was:")) {
            flush(&mut block, &mut draft, audience, group.clone());
        }
        block.push(trimmed.to_string());
    }
    flush(&mut block, &mut draft, audience, group);
    draft
}

fn parse_release_note_article(
    text: &str,
    audience: Option<bool>,
    group: Option<&str>,
) -> Option<ReleaseNoteArticle> {
    if is_release_note_top_level(text) {
        return None;
    }
    let user_facing = audience?;
    let (was, now, was_start) = parse_release_note_values_with_offset(text)?;
    Some(ReleaseNoteArticle {
        title: release_note_title(&text[..was_start]),
        was,
        now,
        user_facing,
        group: group.map(ToOwned::to_owned),
    })
}

pub(super) fn parse_release_note_values(text: &str) -> Option<(String, String)> {
    let (was, now, _) = parse_release_note_values_with_offset(text)?;
    Some((was, now))
}

fn parse_release_note_values_with_offset(text: &str) -> Option<(String, String, usize)> {
    let was_start = find_marker(text, "was:")?;
    let after_was = was_start + "was:".len();
    let now_relative = find_marker(&text[after_was..], "now:")?;
    let now_start = after_was + now_relative;
    let was = clean_release_note_value(&text[after_was..now_start])
        .trim_end_matches('→').trim_end().to_string();
    let now = clean_release_note_value(&text[now_start + "now:".len()..]);
    if was.is_empty() || now.is_empty() {
        return None;
    }
    Some((was, now, was_start))
}

fn release_note_title(value: &str) -> String {
    let mut title = value
        .trim()
        .trim_start_matches(['•', '-', '*'])
        .trim()
        .trim_end_matches(['—', ':'])
        .trim()
        .trim_matches('*')
        .trim()
        .to_string();
    if title.is_empty() {
        title = "Release change".to_string();
    }
    title
}

fn release_note_group_label(line: &str) -> Option<String> {
    let value = line.trim();
    let value = value.strip_prefix("### ").unwrap_or(value);
    let value = value
        .strip_prefix("**")
        .and_then(|value| value.strip_suffix("**"))
        .or_else(|| {
            value
                .strip_prefix('*')
                .and_then(|value| value.strip_suffix('*'))
        })?
        .trim();
    let normalized = value.trim_end_matches(':').trim();
    if normalized.is_empty()
        || normalized.eq_ignore_ascii_case("Top-level")
        || normalized.eq_ignore_ascii_case("Reply (Was → Now)")
        || normalized.contains("Was:")
        || normalized.contains("Now:")
        || is_release_note_top_level(normalized)
    {
        return None;
    }
    Some(normalized.to_string())
}

fn is_release_note_top_level(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("live on production")
        && (lower.contains("— user —") || lower.contains("— dev —"))
}

fn clean_release_note_value(value: &str) -> String {
    value
        .trim()
        .trim_start_matches('*')
        .trim_end_matches('*')
        .trim()
        .to_string()
}

fn contains_marker(value: &str, marker: &str) -> bool {
    find_marker(value, marker).is_some()
}

fn find_marker(value: &str, marker: &str) -> Option<usize> {
    value.to_ascii_lowercase().find(marker)
}

fn release_note_audience(line: &str) -> Option<bool> {
    let lower = line
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_matches('*')
        .trim()
        .to_ascii_lowercase();
    if lower.contains("— user —") || lower == "user thread" {
        Some(true)
    } else if lower.contains("— dev —") || lower == "dev thread" {
        Some(false)
    } else if lower.starts_with("user top-level") || lower.starts_with("user reply") {
        Some(true)
    } else if lower.starts_with("dev top-level") || lower.starts_with("dev reply") {
        Some(false)
    } else {
        None
    }
}

fn is_release_note_section_label(line: &str) -> bool {
    let lower = line
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_ascii_lowercase();
    lower == "user thread"
        || lower == "dev thread"
        || lower.starts_with("user top-level")
        || lower.starts_with("user reply")
        || lower.starts_with("dev top-level")
        || lower.starts_with("dev reply")
}

#[track_caller]
fn gh_json(project_root: &Path, args: &[&str]) -> anyhow::Result<Value> {
    let binary = std::env::var_os("GH_BIN").unwrap_or_else(|| "gh".into());
    let mut command = Command::new(binary);
    command.current_dir(project_root).args(args);
    let output = run_command(&mut command, Deadline::after(GH_TIMEOUT), GH_TIMEOUT)
        .map_err(|error| anyhow::anyhow!(bounded_error("gh", error)))?;
    if !output.status.success() {
        bail!("{}", command_output_detail(&output));
    }
    serde_json::from_slice(&output.stdout).context("gh returned malformed JSON")
}

fn find_changelog(root: &Path) -> Option<PathBuf> {
    ["CHANGELOG.md", "CHANGELOG.markdown", "CHANGELOG"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file())
}

fn find_release_notes(root: &Path, version: &str) -> Option<(PathBuf, String)> {
    let directory = root.join("docs/release-notes");
    let mut candidates = Vec::new();
    let wanted = version.to_ascii_lowercase();
    let bare = wanted.trim_start_matches('v');
    collect_files(&directory, &mut candidates);
    candidates.sort();
    candidates.into_iter().find_map(|path| {
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            return None;
        }
        let filename = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if !filename.contains(&wanted) && !filename.contains(bare) {
            return None;
        }
        fs::read_to_string(&path)
            .ok()
            .map(|content| (path, content))
    })
}

pub(super) fn collect_files(directory: &Path, output: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, output);
        } else if path.is_file() {
            output.push(path);
        }
    }
}

/// cas-1a83: resolve and check `--latency-receipt` before any source is
/// fetched. The receipt must exist and name this release's tag.
pub(super) fn standalone_latency_receipt(
    project_root: &Path,
    path: &Path,
    tag: &str,
) -> anyhow::Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_root.join(path)
    };
    let content = fs::read_to_string(&path)
        .with_context(|| format!("could not read latency receipt {}", path.display()))?;
    let receipt_tag = parse_key_values(&content).get("TAG").cloned();
    if receipt_tag
        .as_deref()
        .map(|value| value.trim_start_matches('v'))
        != Some(tag.trim_start_matches('v'))
    {
        anyhow::bail!(
            "latency receipt {} is for {}, not {tag}",
            path.display(),
            receipt_tag.as_deref().unwrap_or("no TAG")
        );
    }
    Ok(path)
}

pub(super) fn find_release_evidence(
    tag: &str,
    release: &Option<ReleaseMetadata>,
    latency_receipt: Option<&Path>,
    config: &Config,
) -> ReleaseEvidence {
    let (artifacts_root, root_label) = release_artifacts_root(config);
    find_release_evidence_in(
        tag,
        release,
        &artifacts_root.join("release"),
        latency_receipt.and_then(Path::parent),
        &artifacts_root,
        &root_label,
    )
}

/// cas-0dd1: the `[factory] artifacts_root` that release runs write under,
/// and how the report names it: the configured value as written, or
/// `~/.cas/artifacts` when unset.
pub(super) fn release_artifacts_root(config: &Config) -> (PathBuf, String) {
    let configured = config.factory().artifacts_root;
    let configured = configured.as_deref().map(str::trim).filter(|value| !value.is_empty());
    (
        crate::config::resolved_factory_artifacts_root(configured),
        configured
            .unwrap_or(crate::config::FACTORY_ARTIFACTS_ROOT_DEFAULT)
            .to_string(),
    )
}

/// Release evidence under an artifacts root laid out as release runs write
/// it, `<root>/release/<run>/`.
#[cfg(test)]
pub(super) fn find_release_evidence_under(
    tag: &str,
    release: &Option<ReleaseMetadata>,
    artifacts_root: &Path,
) -> ReleaseEvidence {
    find_release_evidence_in(
        tag,
        release,
        &artifacts_root.join("release"),
        None,
        artifacts_root,
        crate::config::FACTORY_ARTIFACTS_ROOT_DEFAULT,
    )
}

/// Files under `root` count when their path names the tag. A standalone
/// run directory is this release's by the checked receipt, so all of its
/// files count; they are read last and win over the shared root.
fn find_release_evidence_in(
    tag: &str,
    release: &Option<ReleaseMetadata>,
    root: &Path,
    run_dir: Option<&Path>,
    artifacts_root: &Path,
    root_label: &str,
) -> ReleaseEvidence {
    let wanted = tag.to_ascii_lowercase();
    let bare = wanted.trim_start_matches('v');
    let mut files = Vec::new();
    collect_files(&root, &mut files);
    files.sort();
    let mut run_files = Vec::new();
    if let Some(dir) = run_dir {
        collect_files(dir, &mut run_files);
        run_files.sort();
    }
    let run_file_count = run_files.len();
    files.extend(run_files);
    let first_run_file = files.len() - run_file_count;
    let mut evidence = ReleaseEvidence {
        stage_trend: stage_trend(&files, tag, 5),
        ..ReleaseEvidence::default()
    };
    let mut green_epoch = None;
    let mut main_landed_epoch = None;
    let mut published_at = release
        .as_ref()
        .and_then(|release| release.published_at.clone());
    for (index, path) in files.into_iter().enumerate() {
        let path_text = path.to_string_lossy().to_ascii_lowercase();
        if index < first_run_file && !path_text.contains(&wanted) && !path_text.contains(bare) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if path.file_name().and_then(|name| name.to_str()) == Some("gate.green.epoch") {
            green_epoch = content.trim().parse::<i64>().ok();
        }
        if path.file_name().and_then(|name| name.to_str()) == Some("main.landed.epoch") {
            main_landed_epoch = content.trim().parse::<i64>().ok();
        }
        let values = parse_key_values(&content);
        if let Some(value) = values.get("GATE_GREEN_EPOCH") {
            green_epoch = value.parse::<i64>().ok();
        }
        if let Some(value) = values.get("MAIN_LANDED_EPOCH") {
            main_landed_epoch = value.parse::<i64>().ok();
        }
        if let Some(value) = values.get("PUBLISHED_AT") {
            published_at = Some(value.clone());
        }
        if values.contains_key("PUBLISH_LATENCY_SECONDS") {
            evidence.record_latency(&values);
        }
        if path.file_name().and_then(|name| name.to_str()) == Some("lesson-recurrence.json") {
            evidence.lesson_recurrence = serde_json::from_str::<LessonRecurrence>(&content)
                .ok()
                .map(|recurrence| recurrence.summary());
        }
        if values.contains_key("PUBLISH_LATENCY_SECONDS") || path_text.contains("published.receipt")
        {
            evidence.receipt_reference = Some(match path.strip_prefix(artifacts_root) {
                Ok(relative) => ReceiptReference::ArtifactsRootRelative {
                    root_label: root_label.to_string(),
                    path: relative.to_string_lossy().replace('\\', "/"),
                },
                Err(_) => ReceiptReference::StandaloneInput,
            });
        }
    }
    if evidence.publication_start_kind.as_deref() == Some("main-landed") {
        // In the fallback case, a local release-train gate file is not
        // merge-queue evidence. Keep this interval explicitly main-based.
        green_epoch = None;
    } else if evidence.publication_start_kind.as_deref() != Some("gate-green") {
        main_landed_epoch = None;
    }
    evidence.tag_published_at = published_at.clone();
    if let (Some(epoch), Some(published)) = (green_epoch, published_at.as_deref()) {
        if let Ok(published) = DateTime::parse_from_rfc3339(published) {
            let seconds = published.timestamp() - epoch;
            if seconds >= 0 {
                evidence.green_to_published_seconds = Some(seconds);
                evidence.green_at =
                    DateTime::<Utc>::from_timestamp(epoch, 0).map(|value| value.to_rfc3339());
            }
        }
    }
    if let (Some(epoch), Some(published)) = (main_landed_epoch, published_at.as_deref()) {
        if let Ok(published) = DateTime::parse_from_rfc3339(published) {
            let seconds = published.timestamp() - epoch;
            if seconds >= 0 {
                evidence.main_to_published_seconds = Some(seconds);
            }
        }
    }
    evidence
}

impl ReleaseEvidence {
    pub(super) fn record_latency(&mut self, values: &HashMap<String, String>) {
        self.latency_receipt_read = true;
        let seconds = |key: &str| {
            values
                .get(key)
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|seconds| *seconds >= 0)
        };
        self.request_to_published_seconds = seconds("REQUEST_TO_PUBLISHED_SECS");
        self.cut_to_published_seconds = seconds("CUT_TO_PUBLISHED_SECS");
        self.request_source = values
            .get("REQUEST_SOURCE")
            .filter(|source| matches!(source.as_str(), "recorded" | "cut-start"))
            .cloned();
        self.blocker_count = values
            .get("BLOCKER_COUNT")
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse().ok());
        self.blocker_costs = values
            .get("BLOCKER_COSTS")
            .map(|costs| parse_blocker_costs(costs))
            .unwrap_or_default();
        self.stage_seconds = values
            .get("STAGE_SECS")
            .map(|pairs| parse_stage_pairs(pairs))
            .unwrap_or_default();
        self.stage_budgets = values
            .get("STAGE_BUDGETS")
            .map(|pairs| parse_stage_pairs(pairs))
            .unwrap_or_default();
        self.budget_breaches = values
            .get("BUDGET_BREACHES")
            .filter(|value| value.as_str() != "unavailable")
            .map(|value| {
                value
                    .split(',')
                    .filter_map(|item| item.split_once(':').map(|(stage, _)| stage.to_string()))
                    .collect()
            });
        self.commit_to_main = values.get("COMMIT_TO_MAIN").and_then(|value| {
            let fields: HashMap<&str, &str> = value
                .split(',')
                .filter_map(|item| item.split_once(':'))
                .collect();
            let (task, worst) = fields.get("worst")?.split_once(':')?;
            Some((
                fields.get("tasks")?.parse().ok()?,
                fields.get("median")?.parse().ok()?,
                task.to_string(),
                worst.parse().ok()?,
            ))
        });
        self.interventions = values
            .get("INTERVENTIONS")
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse().ok());
        self.publication_latency_seconds = values
            .get("PUBLISH_LATENCY_SECONDS")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|seconds| *seconds >= 0);
        self.publication_start_kind = values.get("PUBLISH_START_KIND").cloned();
        self.publication_budget_seconds = values
            .get("BUDGET_SECONDS")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|budget| *budget >= 0)
            .filter(|budget| {
                self.publication_latency_seconds.is_some_and(|seconds| {
                    values.get("WITHIN_BUDGET").map(String::as_str)
                        == Some(if seconds <= *budget { "true" } else { "false" })
                })
            });
    }

    pub(super) fn has_reportable_publication_timing(&self) -> bool {
        self.green_to_published_seconds.is_some() || self.main_to_published_seconds.is_some()
    }
}

/// `stage:secs,…` from the latency receipt's STAGE_SECS or STAGE_BUDGETS.
fn parse_stage_pairs(pairs: &str) -> Vec<(String, i64)> {
    pairs
        .split(',')
        .filter_map(|item| {
            let (stage, seconds) = item.trim().rsplit_once(':')?;
            let seconds = seconds
                .parse::<i64>()
                .ok()
                .filter(|seconds| *seconds >= 0)?;
            (!stage.is_empty()).then(|| (stage.to_string(), seconds))
        })
        .collect()
}

/// Earlier releases' STAGE_SECS from their latency receipts, oldest first.
pub(super) fn stage_trend(files: &[PathBuf], tag: &str, limit: usize) -> Vec<(String, Vec<(String, i64)>)> {
    let version = |tag: &str| -> Option<(u64, u64, u64)> {
        let mut parts = tag
            .trim_start_matches('v')
            .split('.')
            .map(|part| part.parse().ok());
        Some((parts.next()??, parts.next()??, parts.next()??))
    };
    let Some(current) = version(tag) else {
        return Vec::new();
    };
    let mut releases: Vec<((u64, u64, u64), String, Vec<(String, i64)>)> = files
        .iter()
        .filter(|path| {
            path.file_name().and_then(|name| name.to_str()) == Some("release-latency.receipt")
        })
        .filter_map(|path| {
            let values = parse_key_values(&fs::read_to_string(path).ok()?);
            let tag = values.get("TAG")?.clone();
            let stages = parse_stage_pairs(values.get("STAGE_SECS")?);
            let version = version(&tag).filter(|version| *version < current)?;
            (!stages.is_empty()).then_some((version, tag, stages))
        })
        .collect();
    releases.sort_by(|left, right| left.0.cmp(&right.0));
    releases.dedup_by(|left, right| left.0 == right.0);
    let skip = releases.len().saturating_sub(limit);
    releases
        .into_iter()
        .skip(skip)
        .map(|(_, tag, stages)| (tag, stages))
        .collect()
}

/// `stage:secs[+],…` from the latency receipt's BLOCKER_COSTS; a trailing `+`
/// marks a blocker still open at publication.
fn parse_blocker_costs(costs: &str) -> Vec<(String, i64, bool)> {
    costs
        .split(',')
        .filter_map(|item| {
            let (stage, seconds) = item.trim().rsplit_once(':')?;
            let (seconds, resolved) = match seconds.strip_suffix('+') {
                Some(open) => (open, false),
                None => (seconds, true),
            };
            let seconds = seconds
                .parse::<i64>()
                .ok()
                .filter(|seconds| *seconds >= 0)?;
            (!stage.is_empty()).then(|| (stage.to_string(), seconds, resolved))
        })
        .collect()
}

pub(super) fn parse_key_values(content: &str) -> HashMap<String, String> {
    content
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

pub(super) fn extract_issue_numbers(text: &str) -> Vec<u64> {
    // First, find all PR-style references and mark their numbers for exclusion
    let pr_numbers = extract_pr_numbers(text);

    let regex = Regex::new(r"#([0-9]+)\b").expect("issue reference regex");
    regex
        .captures_iter(text)
        .filter_map(|capture| {
            let number_str = capture.get(1)?;
            let number: u64 = number_str.as_str().parse().ok()?;

            // Skip if this number is in the PR list
            if pr_numbers.contains(&number) {
                return None;
            }

            Some(number)
        })
        .collect()
}

fn extract_pr_numbers(text: &str) -> Vec<u64> {
    let mut pr_numbers = Vec::new();
    let text_lower = text.to_lowercase();

    // Match "PR #N, #M..." or "PRs #N, #M..." or "pull request #N, #M..."
    // This regex finds PR/PRs/pull request followed by one or more # numbers separated by commas
    let pattern = Regex::new(r"(?i)(?:^|\s)(?:pr|prs|pull\s+request(?:\(s\))?)\s*(?:#[0-9]+(?:\s*,\s*)?)+")
        .expect("PR context regex");

    for mat in pattern.find_iter(&text_lower) {
        let pr_section = mat.as_str();
        // Extract all numbers from this PR section
        let number_regex = Regex::new(r"#([0-9]+)").expect("number extraction regex");
        for num_match in number_regex.captures_iter(pr_section) {
            if let Some(num_str) = num_match.get(1) {
                if let Ok(num) = num_str.as_str().parse() {
                    pr_numbers.push(num);
                }
            }
        }
    }

    pr_numbers
}

fn extract_issue_url_numbers(text: &str) -> Vec<u64> {
    let regex = Regex::new(r"/issues/([0-9]+)\b").expect("issue URL regex");
    regex
        .captures_iter(text)
        .filter_map(|capture| capture.get(1)?.as_str().parse().ok())
        .collect()
}
