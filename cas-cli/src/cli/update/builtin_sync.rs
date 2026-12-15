//! Project and user-level synchronization of builtins and managed harness files.

use std::io;
use std::path::{Path, PathBuf};

use super::{capture_user_violet_warnings, findings};
use crate::builtins::{
    SyncResult, harness_installed_for_user, mark_missing_owned_references_for_replacement,
    prune_stale_user_skills_for_harness, sync_all_builtins_for_harness,
};
use crate::cli::Cli;
use crate::cli::factory_tooling;
use crate::cli::hook::{
    configure_claude_hooks_from, configure_mcp_server, provision_codex_user_config,
};
use crate::cli::init::{generate_cas_skill, update_agents_md, update_claude_md};
use crate::store::{open_rule_store, open_skill_store};
use crate::sync::{SkillSyncer, Syncer};
use crate::ui::components::{Formatter, Verdict};
use crate::ui::theme::ActiveTheme;

/// Wrap the warning's prose without dropping words or adding elision. The
/// caller has already written the first prefix; continuation lines align to it.
fn write_reference_warning_prose(
    fmt: &mut Formatter<'_>,
    text: &str,
    prefix_cells: usize,
) -> io::Result<()> {
    // UpdateStepTracker::phase replays captured lines with two more cells.
    let limit = usize::from(fmt.width().min(80)).saturating_sub(2);
    let mut cells = prefix_cells;
    for word in text.split_whitespace() {
        let word_cells = ratatui::text::Line::from(word).width();
        if cells > prefix_cells && cells + 1 + word_cells > limit {
            fmt.newline()?;
            fmt.write_raw(&" ".repeat(prefix_cells))?;
            cells = prefix_cells;
        }
        if cells > prefix_cells {
            fmt.write_raw(" ")?;
            cells += 1;
        }
        fmt.write_raw(word)?;
        cells += word_cells;
    }
    fmt.newline()
}

fn report_modified_builtin_references(
    result: &SyncResult,
    location: &str,
    refresh_command: &str,
    theme: &ActiveTheme,
) -> std::io::Result<()> {
    for warning in &result.warnings {
        report_builtin_advisory(warning, theme)?;
    }
    if !result.has_modified_references() {
        return Ok(());
    }

    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, theme.clone());
    let prefix_cells =
        2 + ratatui::text::Line::from(Verdict::Warning.label(fmt.glyphs())).width() + 1;
    fmt.write_raw("  ")?;
    fmt.mark(Verdict::Warning)?;
    fmt.write_raw(" ")?;
    write_reference_warning_prose(
        &mut fmt,
        &format!(
            "{} locally modified builtin reference file(s) in {location} were preserved \
             (content matches no version Cassy has shipped):",
            result.modified_reference_files.len()
        ),
        prefix_cells,
    )?;
    for file in &result.modified_reference_files {
        fmt.write_raw(&format!("    ! {file}"))?;
        fmt.newline()?;
    }
    fmt.write_raw("    ")?;
    write_reference_warning_prose(
        &mut fmt,
        "Review each file; to accept the Cassy version, delete it and rerun",
        4,
    )?;
    // Keep the command together on its own copyable line.
    fmt.write_raw(&format!("    `{refresh_command}`."))?;
    fmt.newline()
}

fn builtin_prune_reason(file: &str) -> &'static str {
    if file == "skills/finish/SKILL.md" {
        "personal finish takes precedence; removed"
    } else {
        "no longer shipped; removed"
    }
}

/// Wrap without losing path characters, including tokens wider than a row.
fn wrap_builtin_receipt(message: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in message.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() { line.push(' '); }
        for ch in word.chars() {
            if line.chars().count() == width {
                lines.push(std::mem::take(&mut line));
            }
            line.push(ch);
        }
    }
    if !line.is_empty() { lines.push(line); }
    lines
}

fn report_builtin_advisory(message: &str, theme: &ActiveTheme) -> io::Result<()> {
    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, theme.clone());
    let message = match dirs::home_dir() {
        Some(home) => message.replace(&format!("{}/", home.display()), "~/"),
        None => message.to_string(),
    };
    // The surrounding update phase indents captured output by two more cells.
    let lines = wrap_builtin_receipt(&message, usize::from(fmt.width()).saturating_sub(11));
    for (index, line) in lines.iter().enumerate() {
        if index == 0 {
            fmt.write_raw("  ")?;
            fmt.warning(line)?;
        } else {
            fmt.write_raw(&format!("         {line}\n"))?;
        }
    }
    Ok(())
}

/// Report one harness's builtin sync result, attributed to the harness
/// directory it actually wrote to (cas-27bf).
///
/// This MUST be called immediately after that harness's
/// `sync_all_builtins_for_harness` call, inside the same `Syncing <dir> files`
/// section. Previously the Claude result was rendered in a trailing block that
/// ran after the `.codex` / `.grok` subheadings had already been printed, so a
/// Claude-only write was displayed as though Codex had performed it — a
/// claimed-green/did-nothing shape — while the Codex and Grok counts were never
/// printed in human mode at all. Every count and `+ path` line emitted here is
/// derived from `SyncResult`, whose counters only advance after a successful
/// `std::fs::write` (see `builtins::sync_all_builtins_inner`); IO failures
/// propagate as errors and abort the run non-zero.
pub(super) fn report_builtin_sync(
    result: &SyncResult,
    location: &str,
    theme: &ActiveTheme,
) -> std::io::Result<()> {
    {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme.clone());

        if result.total_updated() > 0 {
            fmt.write_raw("  ")?;
            fmt.success(&format!(
                "{location}: updated {} built-in files ({} agents, {} skills)",
                result.total_updated(),
                result.agents_updated,
                result.skills_updated
            ))?;
            for file in &result.updated_files {
                fmt.write_raw(&format!("    + {location}/{file}"))?;
                fmt.newline()?;
            }
        } else {
            fmt.write_raw("  ")?;
            fmt.success(&format!("{location}: built-ins up to date"))?;
        }
        for file in &result.pruned_files {
            fmt.write_raw(&format!("    - {location}/{file} ({})", builtin_prune_reason(file)))?;
            fmt.newline()?;
        }

        // cas-4900: surface silent skips so stale destinations stop
        // accumulating invisibly. Each entry here is a file whose
        // on-disk content differs from the source but lacks
        // `managed_by: cas` in either frontmatter, so the gate refused
        // to overwrite. Pre-9362ee0 this whole class of files was
        // silently skipped with no signal whatsoever; now the user
        // sees the list and can decide.
        if result.has_silent_skips() {
            fmt.write_raw("  ")?;
            fmt.warning(&format!(
                "{} file(s) at {location} differ from source but were NOT updated \
                 because neither side carries `managed_by: cas` frontmatter (cas-4900):",
                result.skipped_files.len()
            ))?;
            for file in &result.skipped_files {
                fmt.write_raw(&format!("    ! {location}/{file}"))?;
                fmt.newline()?;
            }
            fmt.write_raw("    ")?;
            fmt.write_raw("(add `managed_by: cas` to the source frontmatter to enable updates)")?;
            fmt.newline()?;
        }
    }

    report_modified_builtin_references(result, location, "cas update --sync", theme)
}

/// Sync rules, skills, and configuration to .claude/.codex directories
pub(super) fn sync_claude_files(
    cli: &Cli,
    cas_root_param: Option<&Path>,
) -> anyhow::Result<crate::cli::project_files::Report> {
    sync_claude_files_into(cli, cas_root_param, None)
}

pub(super) fn linked_sync_checkout(cas_root: &Path) -> Option<PathBuf> {
    use crate::worktree::GitOperations;

    let project = cas_root.parent()?;
    let checkout = GitOperations::detect_repo_root(&std::env::current_dir().ok()?).ok()?;
    if checkout.canonicalize().ok()? == project.canonicalize().ok()? {
        return None;
    }
    let project_key = GitOperations::new(project.to_path_buf()).canonical_repo_key().ok()?;
    let checkout_key = GitOperations::new(checkout.clone()).canonical_repo_key().ok()?;
    (project_key == checkout_key).then_some(checkout)
}

/// [`sync_claude_files`] writing the harness files under `project_root`
/// instead of `cas_root.parent()` (cas-49c0: a worker's own worktree).
pub(super) fn sync_claude_files_into(
    cli: &Cli,
    cas_root_param: Option<&Path>,
    project_root: Option<&Path>,
) -> anyhow::Result<crate::cli::project_files::Report> {
    // cas_root is optional - if not provided and Cassy is not initialized, nothing to sync
    let cas_root = match cas_root_param {
        Some(path) => path.to_path_buf(),
        None => {
            // Not initialized, nothing to sync
            return Ok(crate::cli::project_files::Report {
                outcome: "skipped",
                ..Default::default()
            });
        }
    };

    let _refresh_host_integration = project_root.is_none();
    let project_root = project_root.unwrap_or_else(|| cas_root.parent().unwrap_or(&cas_root));
    if let Some(report) = crate::cli::project_files::deferred_sync(project_root, &cas_root) {
        report_managed_files(cli, &report)?;
        return Ok(report);
    }
    let claude_dir = project_root.join(".claude");
    let codex_dir = project_root.join(".codex");
    let codex_enabled = codex_dir.exists();
    let grok_dir = project_root.join(".grok");
    // cas-6b97 (audit M39/M40): an installed Grok or OpenCode ranks the
    // project's own `.grok/skills` / `.opencode/skills` above `.claude/skills`,
    // so write their projection whenever they are installed. Without it they
    // load the Claude-spelled copies, whose tool names do not resolve for them.
    let grok_enabled =
        grok_dir.exists() || harness_installed_for_user(cas_mux::SupervisorCli::Grok);
    let opencode_dir = project_root.join(".opencode");
    let opencode_enabled =
        opencode_dir.exists() || harness_installed_for_user(cas_mux::SupervisorCli::OpenCode);
    // agy reads project skills from `.agents/skills`, a directory Codex and
    // Grok also create, so only an installed agy turns the sync on.
    let agy_dir = project_root.join(".agents");
    let agy_enabled = harness_installed_for_user(cas_mux::SupervisorCli::Agy);

    let theme = ActiveTheme::default();

    // Builtin files are generated into consumer projects and should not be
    // committed there. The authoring checkout is exempted inside the helper
    // because its rendered files are intentional tracked fixtures.
    let builtin_harnesses = crate::cli::project_files::harnesses(project_root);
    let reconciliation =
        crate::cli::project_files::Reconcile::begin(project_root, &cas_root, &builtin_harnesses)?;
    // A worker's worktree sync shares this store; only the project's own sync
    // owns the conflict record that SessionStart reports.
    if _refresh_host_integration {
        let conflicts = reconciliation.as_ref().map(|plan| plan.report.conflicts.as_slice());
        crate::cli::project_files::record_conflicts(&cas_root, conflicts.unwrap_or_default())?;
    }
    let excluded = reconciliation.as_ref().map(|plan| plan.exclusions()).unwrap_or_default();
    let allowed = |path: &str| !excluded.iter().any(|conflict| project_root.join(path).starts_with(conflict));
    // A worktree-scoped sync (cas-49c0) leaves host-level installs alone.
    #[cfg(feature = "mcp-proxy")]
    if _refresh_host_integration {
        crate::cli::integrate::violet_retirement::retire_installed_hub(Some(
            &cas_root.join("proxy.toml"),
        ))?;
        crate::cli::integrate::violet_retirement::repair_proxy_credentials_on_update(Some(
            &cas_root.join("proxy.toml"),
        ));
    }
    let mut builtin_gitignore = if allowed(".gitignore") { crate::cli::project_files::ensure_builtin_gitignore(project_root, &builtin_harnesses)? } else { Default::default() };

    if !cli.json {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme.clone());
        fmt.subheading("Syncing .claude files")?;
        if builtin_gitignore.updated {
            fmt.write_raw("  ")?;
            fmt.success("Updated .gitignore with Cassy-managed builtin paths")?;
        }
    }

    // Track what was updated for JSON output
    let mut config_updated = Vec::new();
    let mut codex_config_updated = Vec::new();

    // Update configuration files
    // 1. Claude Code hooks (.claude/settings.json)
    match if allowed(".claude/settings.json") {
        configure_claude_hooks_from(project_root, &cas_root, false, None)
    } else {
        Ok(false)
    } {
        Ok(true) => {
            config_updated.push("settings.json");
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.success("Updated .claude/settings.json")?;
            }
        }
        Ok(false) => {} // No changes needed
        Err(e) => {
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.warning(&format!("Could not update settings.json: {e}"))?;
            }
        }
    }

    // 2. MCP server configuration (.mcp.json)
    match if allowed(".mcp.json") { configure_mcp_server(project_root) } else { Ok(false) } {
        Ok(true) => {
            config_updated.push(".mcp.json");
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.success("Updated .mcp.json")?;
            }
        }
        Ok(false) => {} // No changes needed
        Err(e) => {
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.warning(&format!("Could not update .mcp.json: {e}"))?;
            }
        }
    }

    // 3. CLAUDE.md directive
    match if allowed("CLAUDE.md") { update_claude_md(project_root) } else { Ok(false) } {
        Ok(true) => {
            config_updated.push("CLAUDE.md");
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.success("Updated CLAUDE.md")?;
            }
        }
        Ok(false) => {} // No changes needed
        Err(e) => {
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.warning(&format!("Could not update CLAUDE.md: {e}"))?;
            }
        }
    }

    // 3b. AGENTS.md directive: the harness-neutral block CLAUDE.md imports
    // and Codex/Grok read directly (audit D3, M66).
    match if allowed("AGENTS.md") { update_agents_md(project_root) } else { Ok(false) } {
        Ok(true) => {
            config_updated.push("AGENTS.md");
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.success("Updated AGENTS.md")?;
            }
        }
        Ok(false) => {}
        Err(e) => {
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.warning(&format!("Could not update AGENTS.md: {e}"))?;
            }
        }
    }

    // 4. Main Cassy skill (.claude/skills/cas/SKILL.md)
    match if allowed(".claude/skills/cas/SKILL.md") { generate_cas_skill(project_root) } else { Ok(false) } {
        Ok(true) => {
            config_updated.push("skills/cas/SKILL.md");
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.success("Updated .claude/skills/cas/SKILL.md")?;
            }
        }
        Ok(false) => {} // No changes needed or user-customized
        Err(e) => {
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.warning(&format!("Could not update Cassy skill: {e}"))?;
            }
        }
    }

    // Sync database rules
    let rule_store = open_rule_store(&cas_root)?;
    let mut rules = rule_store.list()?;
    // cas-caae (skills audit M27): keep rules naming another registered
    // project out of this project's Claude Code rules.
    crate::store::foreign_project_guard::ForeignProjectGuard::for_project_root(project_root)
        .retain_syncable_rules(&mut rules);
    let rule_syncer = Syncer::with_defaults(project_root);
    let mut excluded_rules = std::collections::HashSet::new();
    if allowed(".claude/rules/cas") {
        for id in rule_syncer.list_synced()?.into_iter().chain(rules.iter().map(|rule| rule.id.clone())) {
            if !allowed(&format!(".claude/rules/cas/{id}.md")) { excluded_rules.insert(id); }
        }
    }
    let rule_report = if allowed(".claude/rules/cas") {
        rule_syncer.sync_all_excluding(&rules, &excluded_rules)?
    } else { Default::default() };

    // Capture explicit reference deletions before database skill sync can
    // rehydrate an older stored copy. Builtin sync consumes these one-shot
    // markers below and installs the current embedded reference.
    mark_missing_owned_references_for_replacement(cas_mux::SupervisorCli::Claude, &claude_dir)?;
    if codex_enabled {
        mark_missing_owned_references_for_replacement(cas_mux::SupervisorCli::Codex, &codex_dir)?;
    }
    if grok_enabled {
        mark_missing_owned_references_for_replacement(cas_mux::SupervisorCli::Grok, &grok_dir)?;
    }
    if opencode_enabled {
        mark_missing_owned_references_for_replacement(
            cas_mux::SupervisorCli::OpenCode,
            &opencode_dir,
        )?;
    }

    if agy_enabled {
        mark_missing_owned_references_for_replacement(cas_mux::SupervisorCli::Agy, &agy_dir)?;
    }

    // Sync database skills (this may remove stale dirs)
    let skill_store = open_skill_store(&cas_root)?;
    let skills = skill_store.list(None)?;
    let skill_syncer = SkillSyncer::with_defaults(project_root);
    // Preserve project-authored cas-* siblings; builtin pruning already
    // belongs to its own writer. Explicit disabled database
    // skills are still handled by sync_skill inside this operation.
    let retained = if allowed(".claude/skills") { skill_syncer.list_synced()?.into_iter().collect() } else { Default::default() };
    let excluded_skills = skills.iter().map(|skill| crate::sync::skills::skill_dir_name(&skill.name))
        .filter(|name| !allowed(&format!(".claude/skills/{name}/SKILL.md"))).collect();
    let skill_report = if allowed(".claude/skills") {
        skill_syncer.sync_all_preserving_excluding(&skills, &retained, &excluded_skills)?
    } else { Default::default() };

    // Sync built-in agents, skills, and commands AFTER database sync
    // (so they don't get removed as "stale" by the skill syncer)
    let builtin_result =
        crate::builtins::sync_all_builtins_for_project_excluding(cas_mux::SupervisorCli::Claude, project_root, &excluded)?;
    if !cli.json {
        report_builtin_sync(&builtin_result, ".claude", &theme)?;
    }

    // After all skill writes complete, refresh the skill-sync sentinel so that
    // live sessions can detect the new content and emit `reloadSkills: true`
    // on their next SessionStart (cas-f9ad). Best-effort: failure to write the
    // sentinel is non-fatal; the hot-reload feature simply won't fire.
    write_skill_sync_sentinel(&cas_root);

    // Sync factory tooling helper templates.
    let factory_tooling_result = match factory_tooling::setup_factory_tooling_excluding(project_root, &excluded) {
        Ok(summary) => {
            if !cli.json && !summary.is_empty() {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.success(&format!("Factory tooling: {summary}"))?;
            }
            summary
        }
        Err(e) => {
            if !cli.json {
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                fmt.write_raw("  ")?;
                fmt.warning(&format!("Could not update factory tooling: {e}"))?;
            }
            String::new()
        }
    };

    // Codex config + built-ins
    let mut codex_modified_references = 0;
    let codex_builtins_updated = if codex_enabled {
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.subheading("Syncing .codex files")?;
        }

        match crate::cli::hook::config_gen::provision_codex_project_excluding(project_root, !allowed(".codex/config.toml"), !allowed(".codex/hooks.json")) {
            Ok(true) => {
                codex_config_updated.push("config.toml");
                codex_config_updated.push("hooks.json");
                if !cli.json {
                    let mut out = io::stdout();
                    let mut fmt = Formatter::stdout(&mut out, theme.clone());
                    fmt.write_raw("  ")?;
                    fmt.success("Updated .codex/config.toml and .codex/hooks.json")?;
                    fmt.write_raw("  ")?;
                    fmt.warning("Review the new Codex hook with /hooks before it can run")?;
                }
            }
            Ok(false) => {} // No changes needed
            Err(e) => {
                if !cli.json {
                    let mut out = io::stdout();
                    let mut fmt = Formatter::stdout(&mut out, theme.clone());
                    fmt.write_raw("  ")?;
                    fmt.warning(&format!("Could not update config.toml: {e}"))?;
                }
            }
        }

        let codex_result =
            crate::builtins::sync_all_builtins_for_project_excluding(cas_mux::SupervisorCli::Codex, project_root, &excluded)?;
        codex_modified_references = codex_result.modified_reference_files.len();
        if !cli.json {
            report_builtin_sync(&codex_result, ".codex", &theme)?;
        }
        codex_result.total_updated()
    } else {
        0
    };

    // Grok built-ins (EPIC cas-8888, Phase 5). No separate config writer:
    // `.mcp.json` is already kept current by the unconditional
    // configure_mcp_server call above, which Grok reads directly.
    let mut grok_modified_references = 0;
    let grok_builtins_updated = if grok_enabled {
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.subheading("Syncing .grok files")?;
        }

        let grok_result =
            crate::builtins::sync_all_builtins_for_project_excluding(cas_mux::SupervisorCli::Grok, project_root, &excluded)?;
        grok_modified_references = grok_result.modified_reference_files.len();
        if !cli.json {
            report_builtin_sync(&grok_result, ".grok", &theme)?;
        }
        grok_result.total_updated()
    } else {
        0
    };

    let opencode_builtins_updated = if opencode_enabled {
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.subheading("Syncing .opencode files")?;
        }
        let opencode_result =
            crate::builtins::sync_all_builtins_for_project_excluding(cas_mux::SupervisorCli::OpenCode, project_root, &excluded)?;
        if !cli.json {
            report_builtin_sync(&opencode_result, ".opencode", &theme)?;
        }
        opencode_result.total_updated()
    } else {
        0
    };

    // agy reads the project's AGENTS.md block written above natively; its MCP
    // server and hooks are user-level (`cas update --user`), because agy does
    // not read the project's `.mcp.json`.
    let agy_builtins_updated = if agy_enabled {
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.subheading("Syncing .agents files")?;
        }
        let agy_result =
            crate::builtins::sync_all_builtins_for_project_excluding(cas_mux::SupervisorCli::Agy, project_root, &excluded)?;
        if !cli.json {
            report_builtin_sync(&agy_result, ".agents", &theme)?;
        }
        agy_result.total_updated()
    } else {
        0
    };

    let managed_files = if let Some(plan) = reconciliation {
        let pending_rule_paths = rule_report
            .pending_deletions
            .iter()
            .map(|(_, deletion)| deletion.path.as_path())
            .collect();
        let report = plan.finish(&builtin_harnesses, &cas_root, &pending_rule_paths)?;
        builtin_gitignore.tracked_paths.clear();
        report
    } else {
        crate::cli::project_files::Report {
            outcome: "skipped",
            ..Default::default()
        }
    };
    if !cli.json {
        report_managed_files(cli, &managed_files)?;
    }

    if cli.json {
        let config_json: Vec<String> = config_updated.iter().map(|s| format!("\"{s}\"")).collect();
        let codex_config_json: Vec<String> = codex_config_updated
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect();
        println!(
            r#"{{"config_updated":[{}],"builtins_updated":{},"builtin_reference_conflicts":{},"codex_config_updated":[{}],"codex_builtins_updated":{},"codex_builtin_reference_conflicts":{},"grok_builtins_updated":{},"grok_builtin_reference_conflicts":{},"opencode_builtins_updated":{},"agy_builtins_updated":{},"rules_synced":{},"rules_removed":{},"rules_pending_deletions":{},"skills_synced":{},"skills_removed":{},"factory_tooling":"{}","builtin_gitignore_updated":{},"builtin_gitignore_tracked":{},"managed_files":{}}}"#,
            config_json.join(","),
            builtin_result.total_updated(),
            builtin_result.modified_reference_files.len(),
            codex_config_json.join(","),
            codex_builtins_updated,
            codex_modified_references,
            grok_builtins_updated,
            grok_modified_references,
            opencode_builtins_updated,
            agy_builtins_updated,
            rule_report.synced,
            rule_report.removed,
            rule_report.pending_deletions.len(),
            skill_report.synced,
            skill_report.removed,
            factory_tooling_result,
            builtin_gitignore.updated,
            serde_json::to_string(&builtin_gitignore.tracked_paths)?,
            serde_json::to_string(&managed_files)?
        );
    } else {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);

        // Built-in sync results are reported per harness, inline under each
        // `Syncing <dir> files` heading (cas-27bf) — see report_builtin_sync.

        // Report database rule sync
        if rule_report.synced > 0 || rule_report.removed > 0 {
            fmt.write_raw("  ")?;
            fmt.success(&format!(
                "Synced {} rules, removed {}",
                rule_report.synced, rule_report.removed
            ))?;
        } else if rule_report.pending_deletions.is_empty() {
            fmt.write_raw("  ")?;
            fmt.success("Database rules up to date")?;
        }
        if !rule_report.pending_deletions.is_empty() {
            fmt.write_raw("  ")?;
            fmt.warning(&format!("{} tracked rule deletions await a decision. Review them with rule action=drift.", rule_report.pending_deletions.len()))?;
        }

        for name in &skill_report.shadowed_names {
            fmt.write_raw("  ")?;
            fmt.warning(&format!(
                "Database skill '{name}' not synced: a built-in skill owns that directory. \
                 Archive the database skill to silence this."
            ))?;
        }

        // Report database skill sync
        if skill_report.synced > 0 || skill_report.removed > 0 {
            fmt.write_raw("  ")?;
            fmt.success(&format!(
                "Synced {} skills, removed {}",
                skill_report.synced, skill_report.removed
            ))?;
        } else {
            fmt.write_raw("  ")?;
            fmt.success("Database skills up to date")?;
        }
    }

    Ok(managed_files)
}

/// Distribute embedded built-in skills/agents/commands to user-level dirs
/// (`~/.claude` for Claude Code, `~/.codex` for Codex if present).
///
/// Why this exists: factory worker worktrees that don't ship `.claude/skills/`
/// in their tracked tree fall back to user-level skills. Without a user-level
/// refresh path, those workers silently consume stale skill prompts after a
/// `cas update` because `--sync` only writes into the current project. This is
/// the user-level analogue of `--sync`: it refreshes builtins and, for an
/// existing Codex install, its global MCP configuration and trusted hook state.
/// It never writes project-scoped settings, CLAUDE.md, or db-backed rules/skills.
pub(super) fn sync_user_builtins(cli: &Cli) -> anyhow::Result<()> {
    sync_user_builtins_with_violet(cli, || {
        #[cfg(feature = "mcp-proxy")]
        crate::cli::integrate::violet_retirement::migrate_installed_hub_on_update()?;
        Ok(())
    })
}

pub(super) fn sync_user_builtins_with_violet(
    cli: &Cli,
    violet: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    sync_user_builtins_with_discovery(cli, violet, crate::accounts::discover)
}

pub(super) fn sync_user_builtins_with_discovery(
    cli: &Cli,
    violet: impl FnOnce() -> anyhow::Result<()>,
    mut discover: impl FnMut(crate::accounts::Provider, &Path) -> io::Result<Vec<crate::accounts::AccountDir>>,
) -> anyhow::Result<()> {
    let violet_warnings = capture_user_violet_warnings(cli, violet);
    let home = dirs::home_dir().ok_or_else(|| {
        anyhow::anyhow!("could not resolve user home directory; set $HOME and retry")
    })?;
    let claude_dir = home.join(".claude");
    let codex_dir = home.join(".codex");
    let grok_dir = home.join(".grok");
    // agy keeps everything Cassy installs under `~/.gemini/config`; its parent
    // `~/.gemini` also holds the operator's own instruction files, which are
    // never written here.
    let agy_dir = home.join(".gemini").join("config");
    // cas-fcdb: the retired personal /finish command would list beside the builtin skill.
    crate::builtins::remove_legacy_opencode_finish()?;

    let theme = ActiveTheme::default();

    if !cli.json {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme.clone());
        fmt.subheading("Distributing built-ins to user-level")?;
    }

    // Claude: gated on dir existence — if a user has no ~/.claude, they're
    // not using Claude Code globally and we don't want to materialize an
    // empty dir for them.
    let mut claude_pruned: Vec<String> = Vec::new();
    let mut codex_pruned: Vec<String> = Vec::new();
    let mut grok_pruned: Vec<String> = Vec::new();
    let mut agy_pruned: Vec<String> = Vec::new();
    let mut agy_config_updated = false;
    let mut agy_warnings: Vec<String> = Vec::new();

    let claude_result = if claude_dir.exists() {
        let r = sync_all_builtins_for_harness(cas_mux::SupervisorCli::Claude, &claude_dir)?;
        // Prune legacy non-managed cas-* orphans (e.g. a retired, unmarked skill
        // dir) the project-level sync already drops but the user-level path
        // historically never did (cas-e0d1). The old unmarked
        // cas-playwright-debug copy is now overwritten by the managed builtin
        // of the same name (cas-5e54) instead of being pruned.
        claude_pruned =
            prune_stale_user_skills_for_harness(cas_mux::SupervisorCli::Claude, &claude_dir)?;
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.write_raw("  ")?;
            if r.total_updated() > 0 {
                fmt.success(&format!(
                    "~/.claude: updated {} files ({} agents, {} skills)",
                    r.total_updated(),
                    r.agents_updated,
                    r.skills_updated
                ))?;
                for file in &r.updated_files {
                    fmt.write_raw(&format!("    + {file}"))?;
                    fmt.newline()?;
                }
            } else {
                fmt.success("~/.claude: built-ins up to date")?;
            }
            for name in &claude_pruned {
                fmt.write_raw(&format!("    - skills/{name} (removed stale orphan)"))?;
                fmt.newline()?;
            }
            for file in &r.pruned_files {
                fmt.write_raw(&format!("    - {file} ({})", builtin_prune_reason(file)))?;
                fmt.newline()?;
            }
            drop(fmt);
            report_modified_builtin_references(&r, "~/.claude", "cas update --user", &theme)?;
        }
        Some(r)
    } else {
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.write_raw("  ")?;
            fmt.warning("~/.claude does not exist; skipping (Claude Code not installed?)")?;
        }
        None
    };

    let codex_result = if codex_dir.exists() {
        let codex_config_updated = provision_codex_user_config(&codex_dir)?;
        let r = sync_all_builtins_for_harness(cas_mux::SupervisorCli::Codex, &codex_dir)?;
        codex_pruned =
            prune_stale_user_skills_for_harness(cas_mux::SupervisorCli::Codex, &codex_dir)?;
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.write_raw("  ")?;
            if r.total_updated() > 0 || codex_config_updated {
                fmt.success(&format!(
                    "~/.codex: updated {} files ({} agents, {} skills; config/hooks refreshed)",
                    r.total_updated() + usize::from(codex_config_updated),
                    r.agents_updated,
                    r.skills_updated
                ))?;
            } else {
                fmt.success("~/.codex: built-ins up to date")?;
            }
            for name in &codex_pruned {
                fmt.write_raw(&format!("    - skills/{name} (removed stale orphan)"))?;
                fmt.newline()?;
            }
            for file in &r.pruned_files {
                fmt.write_raw(&format!("    - {file} ({})", builtin_prune_reason(file)))?;
                fmt.newline()?;
            }
            drop(fmt);
            report_modified_builtin_references(&r, "~/.codex", "cas update --user", &theme)?;
        }
        Some(r)
    } else {
        // No nag for absent ~/.codex — Codex is opt-in and most users won't
        // have it. Silent skip.
        None
    };

    let grok_result = if grok_dir.exists() {
        let r = sync_all_builtins_for_harness(cas_mux::SupervisorCli::Grok, &grok_dir)?;
        grok_pruned = prune_stale_user_skills_for_harness(cas_mux::SupervisorCli::Grok, &grok_dir)?;
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.write_raw("  ")?;
            if r.total_updated() > 0 {
                fmt.success(&format!(
                    "~/.grok: updated {} files ({} agents, {} skills)",
                    r.total_updated(),
                    r.agents_updated,
                    r.skills_updated
                ))?;
            } else {
                fmt.success("~/.grok: built-ins up to date")?;
            }
            for name in &grok_pruned {
                fmt.write_raw(&format!("    - skills/{name} (removed stale orphan)"))?;
                fmt.newline()?;
            }
            for file in &r.pruned_files {
                fmt.write_raw(&format!("    - {file} ({})", builtin_prune_reason(file)))?;
                fmt.newline()?;
            }
            drop(fmt);
            report_modified_builtin_references(&r, "~/.grok", "cas update --user", &theme)?;
        }
        Some(r)
    } else {
        // No nag for absent ~/.grok — Grok is opt-in and most users won't
        // have it. Silent skip.
        None
    };

    // agy (EPIC cas-1314): skills, MCP registration and hooks all live under
    // `~/.gemini/config`, the one location agy 1.5.27 loads for every project
    // (measured: its project `.mcp.json` is not read). Gated on `~/.gemini`,
    // like Codex and Grok. A hooks or MCP file Cassy must not rewrite (not a
    // JSON object) is a warning, never a failed update.
    let agy_present = home.join(".gemini").is_dir();
    let agy_result = if agy_present {
        match cas_pty::ensure_agy_cas_config_in(&agy_dir) {
            Ok(changed) => agy_config_updated = changed,
            Err(error) => {
                let warning = format!("agy hooks and MCP server not installed: {error}. Retry: cas update --user");
                if !cli.json {
                    report_builtin_advisory(&warning, &theme)?;
                }
                agy_warnings.push(warning);
            }
        }
        let r = sync_all_builtins_for_harness(cas_mux::SupervisorCli::Agy, &agy_dir)?;
        agy_pruned = prune_stale_user_skills_for_harness(cas_mux::SupervisorCli::Agy, &agy_dir)?;
        if !cli.json {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme.clone());
            fmt.write_raw("  ")?;
            if r.total_updated() > 0 || agy_config_updated {
                fmt.success(&format!(
                    "~/.gemini/config: updated {} files ({} skills; MCP server and hooks refreshed)",
                    r.total_updated() + usize::from(agy_config_updated),
                    r.skills_updated
                ))?;
            } else {
                fmt.success("~/.gemini/config: built-ins up to date")?;
            }
            for name in &agy_pruned {
                fmt.write_raw(&format!("    - skills/{name} (removed stale orphan)"))?;
                fmt.newline()?;
            }
            for file in &r.pruned_files {
                fmt.write_raw(&format!("    - {file} ({})", builtin_prune_reason(file)))?;
                fmt.newline()?;
            }
            drop(fmt);
            report_modified_builtin_references(&r, "~/.gemini/config", "cas update --user", &theme)?;
        }
        Some(r)
    } else {
        // No nag for absent ~/.gemini — agy is opt-in. Silent skip.
        None
    };

    // Named accounts and linked shared bases can outlive the retired default
    // dirs. Every account profile links `skills` (and agents) to its shared
    // base, and personal skills outrank project skills, so the bases get the
    // full catalog (cas-3199: they sat frozen while only ~/.claude, which no
    // account reads, was refreshed). Named accounts still get only finish;
    // their other configuration stays local.
    let mut finish_accounts = Vec::new();
    let mut account_discovery_warnings = Vec::new();
    for (provider, harness) in [
        (
            crate::accounts::Provider::Claude,
            cas_mux::SupervisorCli::Claude,
        ),
        (
            crate::accounts::Provider::Codex,
            cas_mux::SupervisorCli::Codex,
        ),
    ] {
        let default_dir = home.join(format!(".{}", provider.name()));
        let discovered = match discover(provider, &home) {
            Ok(accounts) => accounts,
            Err(error) => {
                let warning = format!("{} account discovery failed: {error}; continuing default and shared-base sync. Retry: cas update --user", provider.name());
                if !cli.json {
                    report_builtin_advisory(&warning, &theme)?;
                }
                account_discovery_warnings.push(warning);
                Vec::new()
            }
        };
        let mut accounts: Vec<_> = discovered
            .into_iter()
            .map(|account| account.path)
            .filter(|path| *path != default_dir)
            .collect();
        let base = provider.base_dir(&home);
        if base.is_dir() {
            accounts.push(base.clone());
        }
        for account in accounts {
            let shared_base = account == base;
            let mut result = if shared_base {
                crate::builtins::sync_all_builtins_for_harness(harness, &account)?
            } else {
                crate::builtins::sync_finish_builtins(harness, &account)?
            };
            if shared_base {
                let orphans = prune_stale_user_skills_for_harness(harness, &account)?;
                result.pruned_files.extend(orphans.into_iter().map(|name| format!("skills/{name}")));
            }
            let preserved: Vec<_> = result.modified_reference_files.iter()
                .chain(&result.skipped_files).map(String::as_str)
                .chain((!result.warnings.is_empty()).then_some("skills/finish/SKILL.md"))
                .collect();
            if !cli.json {
                let location = format!("~/{}", account.strip_prefix(&home).unwrap_or(&account).display());
                let scope = if shared_base { "built-ins" } else { "finish" };
                let receipt = format!("{location}: {scope} {} updated, {} preserved, {} removed", result.total_updated(), preserved.len(), result.pruned_files.len());
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme.clone());
                let lines = wrap_builtin_receipt(&receipt, usize::from(fmt.width()).saturating_sub(4));
                for line in lines { fmt.write_raw(&format!("  {line}\n"))?; }
                drop(fmt);
                for warning in &result.warnings { report_builtin_advisory(warning, &theme)?; }
            }
            finish_accounts.push(serde_json::json!({
                "path": account, "full_catalog": shared_base, "updated": result.total_updated(), "preserved": preserved,
                "removed": result.pruned_files, "warnings": result.warnings,
            }));
        }
    }

    if cli.json {
        let claude_total = claude_result
            .as_ref()
            .map(|r| r.total_updated())
            .unwrap_or(0);
        let codex_total = codex_result
            .as_ref()
            .map(|r| r.total_updated())
            .unwrap_or(0);
        let grok_total = grok_result.as_ref().map(|r| r.total_updated()).unwrap_or(0);
        let agy_total = agy_result.as_ref().map(|r| r.total_updated()).unwrap_or(0);
        let claude_present = claude_dir.exists();
        let codex_present = codex_dir.exists();
        let grok_present = grok_dir.exists();
        let claude_pruned_n = claude_pruned.len();
        let codex_pruned_n = codex_pruned.len();
        let grok_pruned_n = grok_pruned.len();
        let agy_pruned_n = agy_pruned.len();
        let claude_conflicts = claude_result
            .as_ref()
            .map(|r| r.modified_reference_files.len())
            .unwrap_or(0);
        let codex_conflicts = codex_result
            .as_ref()
            .map(|r| r.modified_reference_files.len())
            .unwrap_or(0);
        let grok_conflicts = grok_result
            .as_ref()
            .map(|r| r.modified_reference_files.len())
            .unwrap_or(0);
        let agy_conflicts = agy_result
            .as_ref()
            .map(|r| r.modified_reference_files.len())
            .unwrap_or(0);
        let files_pruned = |result: &Option<SyncResult>| {
            result.as_ref().map(|r| r.pruned_files.len()).unwrap_or(0)
        };
        let claude_files_pruned = files_pruned(&claude_result);
        let codex_files_pruned = files_pruned(&codex_result);
        let grok_files_pruned = files_pruned(&grok_result);
        let agy_files_pruned = files_pruned(&agy_result);
        let builtin_warnings: Vec<_> = [&claude_result, &codex_result, &grok_result, &agy_result].into_iter()
            .filter_map(Option::as_ref).flat_map(|result| &result.warnings)
            .chain(&agy_warnings).collect();
        let finish_accounts = serde_json::to_string(&finish_accounts)?;
        let account_discovery_warnings = serde_json::to_string(&account_discovery_warnings)?;
        let builtin_warnings = serde_json::to_string(&builtin_warnings)?;
        let violet_warnings_json = serde_json::to_string(&violet_warnings)?;
        println!(
            r#"{{"claude_present":{claude_present},"claude_builtins_updated":{claude_total},"claude_builtin_reference_conflicts":{claude_conflicts},"claude_skills_pruned":{claude_pruned_n},"claude_files_pruned":{claude_files_pruned},"codex_present":{codex_present},"codex_builtins_updated":{codex_total},"codex_builtin_reference_conflicts":{codex_conflicts},"codex_skills_pruned":{codex_pruned_n},"codex_files_pruned":{codex_files_pruned},"grok_present":{grok_present},"grok_builtins_updated":{grok_total},"grok_builtin_reference_conflicts":{grok_conflicts},"grok_skills_pruned":{grok_pruned_n},"grok_files_pruned":{grok_files_pruned},"agy_present":{agy_present},"agy_builtins_updated":{agy_total},"agy_builtin_reference_conflicts":{agy_conflicts},"agy_skills_pruned":{agy_pruned_n},"agy_files_pruned":{agy_files_pruned},"agy_config_updated":{agy_config_updated},"finish_accounts":{finish_accounts},"account_discovery_warnings":{account_discovery_warnings},"builtin_warnings":{builtin_warnings},"warnings":{violet_warnings_json}}}"#
        );
    }

    Ok(())
}

/// Write (or refresh) the skill-sync sentinel file in `<cas_root>`.
///
/// The sentinel stores a nanosecond-resolution UNIX timestamp token that
/// changes on every successful `cas update --sync` run. `handle_session_start`
/// compares this token against a per-session marker file to decide whether to
/// emit `reloadSkills: true` (cas-f9ad).
///
/// Failures are silently ignored — the hot-reload feature simply won't fire
/// when the sentinel is unwritable.
fn write_skill_sync_sentinel(cas_root: &std::path::Path) {
    use std::time::{SystemTime, UNIX_EPOCH};

    let token = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().to_string())
        .unwrap_or_else(|_| "0".to_string());

    let _ = std::fs::write(cas_root.join("skill_sync_sentinel"), token.as_bytes());
}

fn report_managed_files(
    cli: &Cli,
    report: &crate::cli::project_files::Report,
) -> anyhow::Result<()> {
    if cli.json {
        println!("{}", serde_json::json!({"managed_files": report}));
    } else {
        let message = if report.commit_error.is_some() {
            "Managed files: commit failed (details below)".to_string()
        } else if !report.conflicts.is_empty() {
            format!(
                "Managed files: {} conflicts preserved; cas update --sync --json for paths",
                report.conflicts.len()
            )
        } else if report.outcome == "staged" {
            "Managed files: staged; review with git diff --cached".to_string()
        } else if report.outcome == "deferred" {
            "Managed files: deferred; no changes written".to_string()
        } else {
            format!(
                "Managed files: {} ({} untracked, {} staged)",
                report.outcome, report.untracked, report.staged
            )
        };
        println!("{message}");
        if let Some(warning) = &report.commit_warning {
            let (lines, _) = findings::wrap(warning, 80 - "WARN: ".len(), false);
            println!("WARN: {}", lines.join("\n      "));
        }
        if report.outcome == "committed" {
            println!("Next: commit is local-only; push to origin and open a PR.");
        }
    }
    Ok(())
}
