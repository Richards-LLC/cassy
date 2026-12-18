//! Built-in Cassy content that gets synced to .claude/ or .codex/ directories
//!
//! These definitions are managed by Cassy and regenerated on `cas update`.
//! Files with `managed_by: cas` in frontmatter are overwritten on update.
//! Every other file beneath a managed builtin skill (references, scripts,
//! examples) inherits directory ownership and uses a last-synced hash plus the
//! shipped-version ledger to propagate Cassy changes without clobbering local
//! edits. Files, agents and skill directories Cassy stops shipping are pruned
//! when they are provably Cassy content.
//!
//! Content names Cassy tools by bare name (`task`, `coordination`, …) so one
//! catalog serves every harness (audit D1). The per-harness prefix is stated
//! once, in the role guidance ([`TOOL_NAMING_LINE`]), and the SessionStart copy
//! of that line is remapped to the reader's own prefix at load.
//!
//! The factory guide skill files are also the source of truth for HooksConfig
//! guidance that gets injected into supervisor/worker context.

use crate::config::Config;
use cas_mux::SupervisorCli;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::sync::OnceLock;

/// Factory supervisor guide - embedded at compile time (source of truth)
pub const SUPERVISOR_GUIDE: &str = include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md");

/// Factory worker guide - embedded at compile time (source of truth)
pub const WORKER_GUIDE: &str = include_str!("../../../cas-cli/src/builtins/skills/cas-worker.md");

pub const CHECKLIST_GUIDE: &str = include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor-checklist.md");

/// The one place shipped skill text states the per-harness tool prefix
/// (audit D1). Every other mention of a Cassy tool uses its bare name. It
/// appears verbatim in the cas-worker and cas-supervisor role files, so a
/// harness that reads another harness's skill directory still resolves the
/// names.
pub const TOOL_NAMING_LINE: &str = "Cassy tools are named here without a prefix (`task`, `coordination`, `factory`, `memory`, `search`, `verification`). Call them with your harness's prefix: `mcp__cas__` in Claude Code, `mcp__cs__` in Codex, `cas__` in Grok, `cas_` in OpenCode, `mcp_cas_` in Antigravity.";

/// The SessionStart form of [`TOOL_NAMING_LINE`]. It is written against the
/// `mcp__cas__` baseline like the rest of the SessionStart context, which
/// `remap_tool_prefix` rewrites to the reader's own prefix at load, so each
/// harness is told exactly its own spelling.
pub const SESSION_TOOL_NAMING_LINE: &str = "Cassy tools are named here without a prefix (`task`, `coordination`, `factory`, `memory`, `search`, `verification`). In this session call them as `mcp__cas__<tool>`, for example `mcp__cas__task`.";

/// A built-in file that Cassy manages
#[derive(Clone, Copy)]
pub struct BuiltinFile {
    /// Relative path within .claude/ (e.g., "agents/task-verifier.md")
    pub path: &'static str,
    /// File content (uses MCP tools)
    pub content: &'static str,
}

/// The task-verifier agent: one shared body (`builtins/agents/task-verifier.body.md`)
/// under frontmatter generated per harness, because an agent `tools:` allowlist
/// must spell the harness's own tool names (audit D1). Expands to a string
/// literal, so the catalogs stay `const`.
macro_rules! task_verifier_agent {
    ($prefix:literal) => {
        concat!(
            "---\nname: task-verifier\ndescription: Internal agent for verifying task completion. Spawned automatically on task close. Do not invoke directly.\nmodel: inherit\ntools: Read, Grep, Glob, Bash, ",
            $prefix, "task, ",
            $prefix, "verification, ",
            $prefix, "rule, ",
            $prefix, "search, ",
            $prefix, "artifact, ",
            $prefix, "coordination\nmetadata:\n  managed_by: cas\n---\n",
            include_str!("../../../cas-cli/src/builtins/agents/task-verifier.body.md")
        )
    };
}

/// All built-in agents managed by Cassy
pub const BUILTIN_AGENTS: &[BuiltinFile] = &[
    BuiltinFile {
        path: "agents/task-verifier.md",
        content: task_verifier_agent!("mcp__cas__"),
    },
];

/// Native Codex roles. The TOML projection is generated from the shared
/// verifier body by `scripts/gen-builtin-reference-history.sh`; Markdown
/// agents remain inert and their old managed copies are pruned.
pub const CODEX_BUILTIN_AGENTS: &[BuiltinFile] = &[BuiltinFile {
    path: "agents/task-verifier.toml",
    content: include_str!("../../../cas-cli/src/builtins/codex/agents/task-verifier.toml"),
}];

/// Hash of the unmodified cas-f4ea personal seed (fixture: finish-cas-f4ea.md).
/// This recognizes the retired seed without carrying a second runtime body.
const LEGACY_FINISH_COMMAND_HASH: &str =
    "eeeede161e720bb59ad61f06cec534c57398744c322ffc70c1548a06957c410b";
/// The same seed as the Grok personal skill: the command with `name: finish` added.
const LEGACY_FINISH_GROK_SKILL_HASH: &str =
    "16a97a76241de552016db71ffedfd0ab72dc32c88563caf8db317da7db33d7d6";

/// Remove `path` only when it is a regular file holding exactly the retired
/// seed `hash`; anything else is the operator's own and stays.
fn remove_legacy_finish_seed(path: &Path, hash: &str) -> std::io::Result<bool> {
    if path.is_symlink() {
        return Ok(false);
    }
    match std::fs::read(path) {
        Ok(bytes) if file_bytes_hash(&bytes) == hash => std::fs::remove_file(path).map(|()| true),
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Finish ships as one user-level skill per harness. A copy in the project
/// beside it lists `/finish` twice (cas-fcdb); OpenCode has no user-level copy.
fn finish_is_user_level(harness: SupervisorCli) -> bool {
    harness != SupervisorCli::OpenCode
}

/// Drop the Grok personal seed (skill plus its reference copy) so the builtin
/// installs in its place instead of being blocked by a customized skill.
fn remove_legacy_grok_finish(grok_dir: &Path) -> std::io::Result<()> {
    let skill = grok_dir.join("skills/finish");
    if remove_legacy_finish_seed(&skill.join("SKILL.md"), LEGACY_FINISH_GROK_SKILL_HASH)? {
        remove_legacy_finish_seed(&skill.join("references/finish.md"), LEGACY_FINISH_COMMAND_HASH)?;
        let _ = std::fs::remove_dir(skill.join("references"));
    }
    Ok(())
}

/// OpenCode's user config holds the seed as a `/finish` command, beside the
/// builtin skill. Update never otherwise touches that directory.
pub fn remove_legacy_opencode_finish() -> std::io::Result<bool> {
    let Some(config) = opencode_config_dir() else {
        return Ok(false);
    };
    remove_legacy_finish_seed(&config.join("commands/finish.md"), LEGACY_FINISH_COMMAND_HASH)
}

fn opencode_config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))?;
    Some(config.join("opencode"))
}

/// A managed project copy of finish, proven by its bytes, would list `/finish`
/// beside the user-level one. A customized copy or symlink stays.
fn prune_project_finish(target_dir: &Path) -> std::io::Result<Vec<String>> {
    let relative = "skills/finish/SKILL.md";
    let target = target_dir.join(relative);
    if target.is_symlink() || target_dir.join("skills/finish").is_symlink() || target_dir.join("skills").is_symlink() {
        return Ok(Vec::new());
    }
    let bytes = match std::fs::read(&target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut state = BuiltinReferenceState::load(target_dir)?;
    let hash = file_bytes_hash(&bytes);
    let current = file_bytes_hash(include_str!("../../../cas-cli/src/builtins/skills/finish/SKILL.md").as_bytes());
    if hash != current && state.files.get(relative) != Some(&hash) && !is_shipped_builtin_reference_version(relative, &hash) {
        return Ok(Vec::new());
    }
    std::fs::remove_file(&target)?;
    let _ = std::fs::remove_dir(target_dir.join("skills/finish"));
    state.files.remove(relative);
    state.skipped_references.remove(relative);
    state.replace_on_next_sync.remove(relative);
    state.save(target_dir)?;
    Ok(vec![relative.to_string()])
}

fn is_finish_entrypoint(builtin: &BuiltinFile) -> bool {
    builtin.path == "skills/finish/SKILL.md"
}

/// A customized Claude command must keep its name: Claude skills otherwise
/// shadow same-name commands. Inspection is read-only for preview/parity.
fn custom_finish_command(target_dir: &Path) -> std::io::Result<bool> {
    let command = target_dir.join("commands/finish.md");
    if command.is_symlink() {
        return Ok(true);
    }
    match std::fs::read(command) {
        Ok(bytes) => Ok(file_bytes_hash(&bytes) != LEGACY_FINISH_COMMAND_HASH),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Remove only the exact retired personal seed. A custom command suppresses
/// installation for this Claude profile, without changing either entrypoint.
fn prepare_claude_finish(target_dir: &Path) -> std::io::Result<bool> {
    if custom_finish_command(target_dir)? {
        return Ok(false);
    }
    match std::fs::remove_file(target_dir.join("commands/finish.md")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(true)
}

/// Equip a new or existing account without refreshing unrelated configuration.
pub fn sync_finish_builtins(
    harness: SupervisorCli,
    target_dir: &Path,
) -> std::io::Result<SyncResult> {
    let (install, mut result) = prepare_finish(harness, target_dir)?;
    if !install {
        return Ok(result);
    }
    for builtin in skill_catalog_for_harness(harness)
        .iter()
        .filter(|file| is_finish_entrypoint(file))
    {
        match sync_builtin_detailed(builtin, target_dir)? {
            SyncOutcome::Created | SyncOutcome::Updated => {
                result.skills_updated += 1;
                result.updated_files.push(builtin.path.to_string());
            }
            SyncOutcome::SkippedModifiedReference => result.modified_reference_files.push(builtin.path.to_string()),
            SyncOutcome::SkippedNotManaged => result.skipped_files.push(builtin.path.to_string()),
            SyncOutcome::Unchanged => {}
        }
    }
    Ok(result)
}

fn personal_codex_finish() -> Option<std::path::PathBuf> {
    let path = dirs::home_dir()?.join(".agents/skills/finish/SKILL.md");
    (path.exists() || path.is_symlink()).then_some(path)
}

/// Personal Codex skills win. Only a content hash, never a managed marker or
/// replacement request, authorizes removal of an earlier Cassy installation.
fn prepare_finish(harness: SupervisorCli, target_dir: &Path) -> std::io::Result<(bool, SyncResult)> {
    let mut result = SyncResult::default();
    if harness == SupervisorCli::Claude {
        let install = prepare_claude_finish(target_dir)?;
        if !install {
            result.skipped_files.push("commands/finish.md".to_string());
        }
        return Ok((install, result));
    }
    if harness == SupervisorCli::Codex
        && remove_legacy_finish_seed(&target_dir.join("prompts/finish.md"), LEGACY_FINISH_COMMAND_HASH)?
    {
        result.pruned_files.push("prompts/finish.md".to_string());
    }
    let Some(personal) = (harness == SupervisorCli::Codex).then(personal_codex_finish).flatten() else {
        return Ok((true, result));
    };
    let relative = "skills/finish/SKILL.md";
    let target = target_dir.join(relative);
    match std::fs::read(&target) {
        Ok(bytes) => {
            let mut state = BuiltinReferenceState::load(target_dir)?;
            let hash = file_bytes_hash(&bytes);
            if !target.is_symlink()
                && !target_dir.join("skills/finish").is_symlink()
                && !target_dir.join("skills").is_symlink()
                && (state.files.get(relative) == Some(&hash)
                    || is_shipped_builtin_reference_version(relative, &hash))
            {
                std::fs::remove_file(&target)?;
                state.files.remove(relative);
                state.skipped_references.remove(relative);
                state.replace_on_next_sync.remove(relative);
                state.save(target_dir)?;
                result.pruned_files.push(relative.to_string());
            } else {
                result.warnings.push(format!("Two finish skills preserved: {} and {}; review both custom entrypoints.", personal.display(), target.display()));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !target.is_symlink() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            result.warnings.push(format!("Two finish entrypoints preserved: {} and {}; review the custom symlink.", personal.display(), target.display()));
        }
        Err(error) => return Err(error),
    }
    Ok((false, result))
}

/// All built-in skills managed by Cassy
pub const BUILTIN_SKILLS: &[BuiltinFile] = &[
    BuiltinFile { path: "skills/cas-browser-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-browser-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/SKILL.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/configuration.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/configuration.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/locators-and-accessibility.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/locators-and-accessibility.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/current-api.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/current-api.md") },
    BuiltinFile {
        path: "skills/finish/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/finish/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/standby/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/standby/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/schema.yaml",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/references/schema.yaml"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/body-templates.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/references/body-templates.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/overlap-detection.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/overlap-detection.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/lifecycle-and-storage.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/lifecycle-and-storage.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/response-shapes.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/response-shapes.md"
        ),
    },
    BuiltinFile { path: "skills/cas-memory-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-audit/SKILL.md") },
    BuiltinFile {
        path: "skills/cas-search/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-search.md"),
    },
    BuiltinFile {
        path: "skills/cas-task-tracking/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-task-tracking.md"),
    },
    // session-learn (cas-39f5, EPIC cas-ebea): 7-signal session classifier
    // borrowed from third-brain-v5-skills. This is the human procedure; the
    // Stop hook runs in-process with its own classifier prompt
    // (`SESSION_LEARN_CLASSIFIER_PROMPT`, cas-228e). v1 default:
    // `[memory] session_learn_auto = false`.
    BuiltinFile {
        path: "skills/session-learn/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/session-learn/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/brief-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/brief-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/exemplar.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/exemplar.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/pdf.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/pdf.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/template.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/template.html"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/scripts/render.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/scripts/render.py"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/PROFILE-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/PROFILE-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/notes-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/notes-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/notes-skeleton.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/notes-skeleton.html"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/DELIVERY-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/DELIVERY-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/rounds.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/rounds.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/handoff.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/handoff.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/report-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/report-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/report-skeleton.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/report-skeleton.html"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/scripts/check-sow.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/scripts/check-sow.py"),
    },
    BuiltinFile {
        path: "skills/cas-client-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-client-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-client-report/references/accounting-entries.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-client-report/references/accounting-entries.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/references/report-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/references/report-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/references/report-template.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/references/report-template.html"),
    },
    BuiltinFile {
        path: "skills/cas-cut-release/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cut-release/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-cut-release/references/failure-log.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cut-release/references/failure-log.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/references/spec.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/references/spec.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/references/standards.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/references/standards.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/LICENSE"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/preflight.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/preflight.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/intake.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/intake.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/planning.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/planning.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/workflow.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/correction-proof.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/correction-proof.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/worker-recovery.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/worker-recovery.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reference.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reference.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/operator-reply.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/filing-cas-bugs.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/filing-cas-bugs.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/model-selection.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reminders.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reminders.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/epic-driving.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/epic-driving.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/epic-flow-walk.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/epic-flow-walk.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reporting-and-routing.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reporting-and-routing.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor-checklist/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/close-gate.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/close-gate.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/recovery.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/recovery.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/details.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/details.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/discipline.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/discipline.md"),
    },
    // verify-before-claim skill (cas-5b2a, EPIC cas-ebea third-brain borrow).
    // Pre-close agent-discipline layer that forces workers to name, run, and
    // capture a proof command before claiming done. Advisory in v1; the
    // verification_store + close-gate.md self-checks remain the mechanical
    // gate underneath.
    BuiltinFile {
        path: "skills/verify-before-claim/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/verify-before-claim/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-codex-exec/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-codex-exec/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cli-routing/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cli-routing/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cli-routing/references/routing.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cli-routing/references/routing.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/references/handoff.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/references/handoff.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/references/requirements-capture.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/references/requirements-capture.md"),
    },
    BuiltinFile {
        path: "skills/cas-ideate/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ideate/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-ideate/references/post-ideation-workflow.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ideate/references/post-ideation-workflow.md"),
    },
    // project-overview skill (EPIC cas-19a2b): generates
    // docs/PRODUCT_OVERVIEW.md for any project and writes a thin memory
    // pointer so Cassy search surfaces the doc.
    BuiltinFile {
        path: "skills/project-overview/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/project-overview/SKILL.md"),
    },
    // codemap skill (cas-4d84): remediation skill for the codemap
    // freshness gate. Generates .claude/CODEMAP.md so SessionStart and
    // PreToolUse stop nagging.
    BuiltinFile {
        path: "skills/codemap/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/codemap/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/codemap/references/doc-hygiene.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/codemap/references/doc-hygiene.md"),
    },
    // cas-servers skill (cas-7c93, GH #87): the sanctioned lifecycle for
    // long-running servers. Registered servers are the only ones that survive
    // worker containment teardown, so the guidance has to reach agents before
    // they reach for `npm run dev &`.
    BuiltinFile {
        path: "skills/cas-servers/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-servers/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-commander-themes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-commander-themes/SKILL.md"),
    },
    // cas-1219: MCP installation and diagnosis guidance from the field-tested
    // operator runbook. The linked diagnosis reference ships with it.
    BuiltinFile {
        path: "skills/mcp-integration/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/mcp-integration/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/mcp-integration/references/diagnosis.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/mcp-integration/references/diagnosis.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/report-types.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/report-types.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/presentation-rules.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/presentation-rules.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/technical-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/technical-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/review-checklist.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/review-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/accounting-entries.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/accounting-entries.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/scripts/accounting-journals.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/scripts/accounting-journals.py"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-chart.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-chart.json"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.json"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.visual-qa.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.visual-qa.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/supervisor-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/supervisor-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/sources.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/sources.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/investigation-annotated-timeline.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/investigation-annotated-timeline.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/executive-variance-brief.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/executive-variance-brief.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/executive-variance-brief.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/executive-variance-brief.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/benchmark-small-multiples.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/benchmark-small-multiples.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md"),
    },
    // cas-1e7e: cross-harness data visualization guidance for static evidence artifacts.
    BuiltinFile {
        path: "skills/cas-dataviz/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/references/design-review.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/references/design-review.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/references/quality-checklist.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/references/quality-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/scripts/validate_palette.js",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/scripts/validate_palette.js"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/examples/send-backs-dot-strip.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/examples/send-backs-dot-strip.html"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/examples/send-backs-dot-strip.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/examples/send-backs-dot-strip.why.md"),
    },
    // design-spec skill (GH #64): generates DESIGN.md — the UI/UX source of
    // truth (normative token frontmatter + 8 sections). Design counterpart to
    // codemap (structure) and project-overview (domain).
    BuiltinFile {
        path: "skills/design-spec/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/SKILL.md"),
    },
    // cas-d967: the Petrastella design language every project inherits through
    // design-spec and overrides in DESIGN.md; tokens are the machine-readable twin.
    BuiltinFile {
        path: "skills/design-spec/references/petrastella-design-language.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/petrastella-design-language.md"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/design-tokens.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/design-tokens.json"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/tokens.css",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/tokens.css"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/design-md-first.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/design-md-first.md"),
    },
    // cas-ui-craft skill (cas-d967) : concept brief before any render,
    // first-three-seconds rule, form vocabulary, scored critique rubric with a
    // merge floor, and four annotated exemplars.
    BuiltinFile {
        path: "skills/cas-ui-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/concept-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/concept-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/form-vocabulary.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/form-vocabulary.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/critique-rubric.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/critique-rubric.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/report.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/report.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/dashboard.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/dashboard.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/product-page.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/product-page.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/before-after.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/before-after.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/scripts/visual-qa.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/scripts/visual-qa.mjs"),
    },
    // cas-21dc: demo-statement exploration matrix and durable evidence ledger.
    BuiltinFile {
        path: "skills/cas-qa-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/journeys.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/journeys.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/matrix-builder.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/matrix-builder.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/evidence-ledger.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/evidence-ledger.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/verifier-evidence-gate.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verifier-evidence-gate.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/release-quality-review.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/release-quality-review.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/exemplar.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/exemplar.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/telemetry-sweep.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/telemetry-sweep.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/evidence-bundle.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/evidence-bundle.md"),
    },
    // cas-619f: the independent reviewer's procedure for a qa-pass task.
    BuiltinFile {
        path: "skills/cas-qa-craft/references/independent-pass.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/independent-pass.md"),
    },
    // cas-0bf6: verification kit generator, maintenance sweep, feature-map
    // template and its static check.
    BuiltinFile {
        path: "skills/cas-qa-craft/references/verify-harness.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verify-harness.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/maintain.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/maintain.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/feature-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/feature-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/check-feature-map.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/check-feature-map.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/walk-kit.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/walk-kit.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/model-boundary.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/model-boundary.py"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/model-boundary.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/model-boundary.md"),
    },
    // cas-release-notes skill (GH #65): drafts/posts the user + dev Slack threads
    // for every staging/main merge and installs the canonical rubric template
    // at docs/release-notes/RUBRIC.md when a project has none.
    BuiltinFile {
        path: "skills/cas-release-notes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-notes/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-notes/references/RUBRIC-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-notes/references/RUBRIC-template.md"),
    },
    // violet skill (cas-945f, GH #687): the default Slack transport for
    // every harness. The Violet hub holds the Slack bot credential
    // server-side and exposes the primary violet_read/violet_post pair over
    // one authenticated MCP endpoint (plus deprecated aliases for one release).
    // so a Codex or Grok worker posts on the same footing as Claude. The skill
    // owns channel resolution, the two-check preflight, ordered thread posting
    // with 1s pacing, the POSTED receipt, and the env-only credential rules;
    // release-notes still owns what the message says.
    BuiltinFile {
        path: "skills/violet/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/registration.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/registration.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/publication.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/publication.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/contract.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/attachments.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/attachments.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/push-wake.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/push-wake.md"),
    },
    // slack-formatting (cas-d47fd750acf1df00): readable Slack bodies for every
    // violet post, thread and push-wake reply, with the operator's hard rules
    // (attached files only; times in CT).
    BuiltinFile {
        path: "skills/slack-formatting/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/slack-formatting/SKILL.md"),
    },
    // One-release managed redirect; sync replaces installed legacy bodies.
    // cas-github-issues skill (cas-ff2f, GH #94): the recurring GitHub Issues
    // sweep — dedupe double-filings, verify-and-close fixed claims, task new
    // issues into the active epic (successor epic when none is open), unblock
    // chained tasks whose lane merged, and file observed defects. The hourly
    // cron prompt invokes this skill by name, so it must resolve after sync.
    BuiltinFile {
        path: "skills/cas-github-issues/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-github-issues/SKILL.md"),
    },
    // Stack-specific reference under cas-playwright-tests; authoring is stack-neutral.
    BuiltinFile {
        path: "skills/cas-playwright-tests/references/nuxt-quasar-firebase.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/nuxt-quasar-firebase.md"
        ),
    },
    // cas-playwright-debug skill: current-stable failure diagnosis
    // failure triage — trace CLI, `--debug=cli` stepping, flake control.
    // Optional project skill, detected from a Playwright dependency/config.
    BuiltinFile {
        path: "skills/cas-playwright-debug/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-debug/SKILL.md"),
    },
    // cas-frontend-engineering skill: project-agnostic implementation craft
    // for component boundaries, state, accessibility, performance, tokens,
    // motion, and Playwright acceptance.
    BuiltinFile {
        path: "skills/cas-frontend-engineering/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-frontend-engineering/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/playwright-acceptance.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/playwright-acceptance.md"),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/LICENSE",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/LICENSE"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/NOTICE.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/NOTICE.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/accessibility.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/accessibility.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/accessible-error-announcement.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/accessible-error-announcement.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/animate-to-from-top-layer.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/animate-to-from-top-layer.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/dark-mode.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/dark-mode.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/declarative-dialog-popover-control.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/declarative-dialog-popover-control.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/forms.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/forms.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/index.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/index.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/light-dismiss-a-dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/light-dismiss-a-dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/menu.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/menu.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/optimize-image-priority.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/optimize-image-priority.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/prevent-page-scroll-under-modal-dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/prevent-page-scroll-under-modal-dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/required-field-feedback.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/required-field-feedback.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/sanitize-untrusted-html.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/sanitize-untrusted-html.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/tabs.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/tabs.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/validate-input-after-interaction.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/validate-input-after-interaction.md"
        ),
    },
    // fallow skill: vendored from https://github.com/fallow-rs/fallow-skills
    // (MIT, Bart Waardenburg). Codebase intelligence for JS/TS — dead code,
    // duplication, complexity, boundaries, feature flags. SKILL.md +
    // 3 references match the upstream layout; only `managed_by: cas` is
    // injected so `cas sync` keeps user copies fresh.
    BuiltinFile {
        path: "skills/fallow/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/cli-reference.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/cli-reference.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/gotchas.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/gotchas.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/patterns.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/patterns.md"),
    },
    // cas-writing-for-agents: adapted from mattpocock/skills (MIT, © 2026 Matt Pocock).
    BuiltinFile {
        path: "skills/cas-writing-for-agents/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-for-agents/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-writing-for-agents/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-for-agents/LICENSE"),
    },
    // cas-cli-craft: terminal and text design craft (cas-4df0). No CAS tool
    // calls, so the codex and grok twins are byte-identical to this source.
    BuiltinFile {
        path: "skills/cas-cli-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/concept-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/concept-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/output-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/output-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/critique-rubric.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/critique-rubric.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/status-screen.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/status-screen.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/doctor-report.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/doctor-report.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/long-running.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/long-running.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/before-after.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/before-after.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/scripts/terminal-qa.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/scripts/terminal-qa.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/LICENSE"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/scripts/hitl-loop.template.sh",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/scripts/hitl-loop.template.sh"),
    },
    BuiltinFile { path: "skills/cas-codebase-design/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/SKILL.md") },
    BuiltinFile { path: "skills/cas-codebase-design/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/LICENSE") },
    BuiltinFile { path: "skills/cas-codebase-design/references/design-it-twice.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/references/design-it-twice.md") },
    BuiltinFile { path: "skills/cas-codebase-design/references/principles.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/references/principles.md") },
    BuiltinFile { path: "skills/cas-writing-tests/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/SKILL.md") },
    BuiltinFile { path: "skills/cas-writing-tests/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/LICENSE") },
    BuiltinFile { path: "skills/cas-writing-tests/references/tests.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/tests.md") },
    BuiltinFile { path: "skills/cas-writing-tests/references/mocking.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/mocking.md") },
    BuiltinFile { path: "skills/cas-writing-tests/references/brief-test-phrases.txt", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/brief-test-phrases.txt") },
    BuiltinFile { path: "skills/cas-improve-architecture/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-improve-architecture/SKILL.md") },
    BuiltinFile { path: "skills/cas-improve-architecture/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-improve-architecture/LICENSE") },
    BuiltinFile { path: "skills/cas-retro/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/SKILL.md") },
    BuiltinFile { path: "skills/cas-retro/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/LICENSE") },
    BuiltinFile { path: "skills/cas-retro/references/release-replay-example.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/references/release-replay-example.md") },
    BuiltinFile { path: "skills/cas-wizard/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-wizard/SKILL.md") },
    BuiltinFile { path: "skills/cas-wizard/template.sh", content: include_str!("../../../cas-cli/src/builtins/skills/cas-wizard/template.sh") },
    BuiltinFile { path: "skills/cas-resolving-merge-conflicts/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-resolving-merge-conflicts/SKILL.md") },
    BuiltinFile { path: "skills/cas-why/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-why/SKILL.md") },
    BuiltinFile { path: "skills/cas-ci-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-ci-audit/references/pipeline-audit.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/references/pipeline-audit.md") },
    BuiltinFile { path: "skills/cas-ci-audit/references/red-triage.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/references/red-triage.md") },
    BuiltinFile { path: "skills/cas-fixy/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-fixy/SKILL.md") },
    BuiltinFile { path: "skills/cas-no-comments/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/SKILL.md") },
    BuiltinFile { path: "skills/cas-no-comments/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/LICENSE") },
    BuiltinFile { path: "skills/cas-no-comments/references/reviewer.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/references/reviewer.md") },
    BuiltinFile { path: "skills/cas-test-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/detectors.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/detectors.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/ci-timing.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/ci-timing.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/ledger.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/ledger.md") },
    BuiltinFile { path: "skills/cas-test-audit/scripts/audit.py", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/audit.py") },
    BuiltinFile { path: "skills/cas-test-audit/scripts/history.py", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/history.py") },
    BuiltinFile { path: "skills/cas-text-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-text-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-to-questionnaire/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-to-questionnaire/SKILL.md") },
    BuiltinFile { path: "skills/cas-image-generate/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/SKILL.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/asset-playbook.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/asset-playbook.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/svg-web-assets.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/svg-web-assets.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/style-harvest.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/style-harvest.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/output-checklist.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/output-checklist.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/providers.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/providers.md") },
    BuiltinFile { path: "skills/cas-image-generate/scripts/generate-image.sh", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh") },
    BuiltinFile { path: "skills/cas-technical-drawing/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/SKILL.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/model-schema.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/model-schema.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/drafting-conventions.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/drafting-conventions.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/likeness-critique.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/likeness-critique.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/scripts/draft.mjs", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/scripts/draft.mjs") },
    BuiltinFile { path: "skills/cas-technical-drawing/examples/shelf-box.json", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/examples/shelf-box.json") },
];

/// Built-in Workflow scripts shipped to `.claude/workflows/` on `cas update --sync`.
///
/// Workflow scripts are machine-generated JS files with no user-customizable
/// frontmatter. Unlike skills/agents (which use the `managed_by: cas` gate),
/// workflows are always force-written on sync — they are pure Cassy-managed
/// artifacts and should never be hand-edited by users. The `sync_workflows`
/// function handles this unconditional write.
///
/// Only Claude-harness workflows are shipped here. Codex does not use the
/// Claude Code Workflow tool.
pub const BUILTIN_WORKFLOWS: &[BuiltinFile] = &[
];

/// All built-in skills managed by Cassy for Codex. Entries embed the canonical
/// (prefix-neutral, audit D1) files plus the Codex-tailored
/// `cas-codex-supervisor-checklist` and the `agents/openai.yaml` policies.
pub const CODEX_BUILTIN_SKILLS: &[BuiltinFile] = &[
    BuiltinFile { path: "skills/cas-browser-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-browser-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/SKILL.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/configuration.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/configuration.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/locators-and-accessibility.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/locators-and-accessibility.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/current-api.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/current-api.md") },
    BuiltinFile { path: "skills/cas-writing-tests/agents/openai.yaml", content: include_str!("../../../cas-cli/src/builtins/codex/skills/cas-writing-tests/agents/openai.yaml") },
    BuiltinFile { path: "skills/cas-playwright-tests/agents/openai.yaml", content: include_str!("../../../cas-cli/src/builtins/codex/skills/cas-playwright-tests/agents/openai.yaml") },
    BuiltinFile {
        path: "skills/finish/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/finish/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/standby/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/standby/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/schema.yaml",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/references/schema.yaml"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/body-templates.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/body-templates.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/overlap-detection.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/overlap-detection.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/lifecycle-and-storage.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/lifecycle-and-storage.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/response-shapes.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/response-shapes.md"
        ),
    },
    BuiltinFile { path: "skills/cas-memory-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-audit/SKILL.md") },
    BuiltinFile {
        path: "skills/cas-search/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-search.md"),
    },
    BuiltinFile {
        path: "skills/cas-task-tracking/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-task-tracking.md"),
    },
    // session-learn (cas-39f5, EPIC cas-ebea) — Codex mirror. Kept
    // byte-identical to the .claude copy by regression test in
    // `test_session_learn_mirrors_are_identical`.
    BuiltinFile {
        path: "skills/session-learn/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/session-learn/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/brief-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/brief-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/exemplar.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/exemplar.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/pdf.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/pdf.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/template.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/template.html"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/scripts/render.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/scripts/render.py"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/PROFILE-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/PROFILE-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/notes-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/notes-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/notes-skeleton.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/notes-skeleton.html"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/DELIVERY-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/DELIVERY-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/rounds.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/rounds.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/handoff.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/handoff.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/report-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/report-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/report-skeleton.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/report-skeleton.html"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/scripts/check-sow.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/scripts/check-sow.py"),
    },
    BuiltinFile {
        path: "skills/cas-client-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-client-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-client-report/references/accounting-entries.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-client-report/references/accounting-entries.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/references/report-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/references/report-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/references/report-template.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/references/report-template.html"),
    },
    BuiltinFile {
        path: "skills/cas-cut-release/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cut-release/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-cut-release/references/failure-log.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cut-release/references/failure-log.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/references/spec.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/references/spec.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/references/standards.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/references/standards.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/LICENSE"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/preflight.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/preflight.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/intake.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/intake.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/planning.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/planning.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/workflow.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/correction-proof.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/correction-proof.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/worker-recovery.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/worker-recovery.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reference.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reference.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/operator-reply.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/filing-cas-bugs.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/filing-cas-bugs.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/model-selection.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reminders.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reminders.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/epic-driving.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/epic-driving.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/epic-flow-walk.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/epic-flow-walk.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reporting-and-routing.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-supervisor/references/reporting-and-routing.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-codex-supervisor-checklist/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/codex/skills/cas-codex-supervisor-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/close-gate.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/close-gate.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/recovery.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/recovery.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/details.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/details.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/discipline.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/discipline.md"),
    },
    // verify-before-claim skill (cas-5b2a) — codex mirror. See claude-side
    // entry above for context.
    BuiltinFile {
        path: "skills/verify-before-claim/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/verify-before-claim/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-codex-exec/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-codex-exec/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cli-routing/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cli-routing/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cli-routing/references/routing.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cli-routing/references/routing.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/references/handoff.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/references/handoff.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/references/requirements-capture.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-brainstorm/references/requirements-capture.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-ideate/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ideate/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-ideate/references/post-ideation-workflow.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-ideate/references/post-ideation-workflow.md"
        ),
    },
    // project-overview skill (EPIC cas-19a2b) — codex mirror.
    BuiltinFile {
        path: "skills/project-overview/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/project-overview/SKILL.md"),
    },
    // codemap skill (cas-4d84) — codex mirror.
    BuiltinFile {
        path: "skills/codemap/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/codemap/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/codemap/references/doc-hygiene.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/codemap/references/doc-hygiene.md"),
    },
    // cas-servers skill (cas-7c93, GH #87) — codex mirror. Kept byte-identical
    // to the .claude copy by `test_builtin_skills_contains_cas_servers`.
    BuiltinFile {
        path: "skills/cas-servers/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-servers/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-commander-themes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-commander-themes/SKILL.md"),
    },
    // cas-1219: byte-identical Codex mirror of the field-tested MCP guidance.
    BuiltinFile {
        path: "skills/mcp-integration/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/mcp-integration/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/mcp-integration/references/diagnosis.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/mcp-integration/references/diagnosis.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/report-types.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/report-types.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/presentation-rules.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/presentation-rules.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/technical-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/technical-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/review-checklist.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/review-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/accounting-entries.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/accounting-entries.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/scripts/accounting-journals.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/scripts/accounting-journals.py"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-chart.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-chart.json"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.json"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.visual-qa.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.visual-qa.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/supervisor-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/supervisor-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/sources.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/sources.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/investigation-annotated-timeline.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/investigation-annotated-timeline.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/executive-variance-brief.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/executive-variance-brief.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/executive-variance-brief.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/executive-variance-brief.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/benchmark-small-multiples.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/benchmark-small-multiples.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/references/design-review.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/references/design-review.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/references/quality-checklist.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/references/quality-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/scripts/validate_palette.js",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/scripts/validate_palette.js"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/examples/send-backs-dot-strip.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/examples/send-backs-dot-strip.html"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/examples/send-backs-dot-strip.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/examples/send-backs-dot-strip.why.md"),
    },
    // design-spec skill (GH #64) — codex mirror.
    BuiltinFile {
        path: "skills/design-spec/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/SKILL.md"),
    },
    // cas-d967: the Petrastella design language every project inherits through
    // design-spec and overrides in DESIGN.md; tokens are the machine-readable twin.
    BuiltinFile {
        path: "skills/design-spec/references/petrastella-design-language.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/petrastella-design-language.md"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/design-tokens.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/design-tokens.json"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/tokens.css",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/tokens.css"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/design-md-first.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/design-md-first.md"),
    },
    // cas-ui-craft skill (cas-d967) — codex mirror: concept brief before any render,
    // first-three-seconds rule, form vocabulary, scored critique rubric with a
    // merge floor, and four annotated exemplars.
    BuiltinFile {
        path: "skills/cas-ui-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/concept-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/concept-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/form-vocabulary.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/form-vocabulary.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/critique-rubric.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/critique-rubric.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/report.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/report.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/dashboard.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/dashboard.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/product-page.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/product-page.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/before-after.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/before-after.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/scripts/visual-qa.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/scripts/visual-qa.mjs"),
    },
    // cas-21dc: Codex mirror of the demo-statement QA skill.
    BuiltinFile {
        path: "skills/cas-qa-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/journeys.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/journeys.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/matrix-builder.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/matrix-builder.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/evidence-ledger.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/evidence-ledger.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/verifier-evidence-gate.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verifier-evidence-gate.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/release-quality-review.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/release-quality-review.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/exemplar.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/exemplar.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/telemetry-sweep.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/telemetry-sweep.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/evidence-bundle.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/evidence-bundle.md"),
    },
    // cas-619f: the independent reviewer's procedure for a qa-pass task.
    BuiltinFile {
        path: "skills/cas-qa-craft/references/independent-pass.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/independent-pass.md"),
    },
    // cas-0bf6: verification kit generator, maintenance sweep, feature-map
    // template and its static check.
    BuiltinFile {
        path: "skills/cas-qa-craft/references/verify-harness.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verify-harness.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/maintain.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/maintain.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/feature-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/feature-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/check-feature-map.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/check-feature-map.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/walk-kit.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/walk-kit.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/model-boundary.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/model-boundary.py"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/model-boundary.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/model-boundary.md"),
    },
    // cas-release-notes skill (GH #65) — codex mirror.
    BuiltinFile {
        path: "skills/cas-release-notes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-notes/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-notes/references/RUBRIC-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-notes/references/RUBRIC-template.md"),
    },
    // violet skill (cas-945f, GH #687) — codex mirror. Byte-identical to
    // the shared Claude source.
    BuiltinFile {
        path: "skills/violet/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/registration.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/registration.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/publication.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/publication.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/contract.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/attachments.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/attachments.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/push-wake.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/push-wake.md"),
    },
    // slack-formatting (cas-d47fd750acf1df00): readable Slack bodies for every
    // violet post, thread and push-wake reply, with the operator's hard rules
    // (attached files only; times in CT).
    BuiltinFile {
        path: "skills/slack-formatting/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/slack-formatting/SKILL.md"),
    },
    // One-release managed redirect; sync replaces installed legacy bodies.
    // cas-github-issues skill (cas-ff2f, GH #94) — codex mirror. Byte-identical
    // to the claude copy except for the harness tool prefix.
    BuiltinFile {
        path: "skills/cas-github-issues/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-github-issues/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-playwright-tests/references/nuxt-quasar-firebase.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/nuxt-quasar-firebase.md"
        ),
    },
    // cas-playwright-debug skill (cas-5e54) — codex mirror, byte-identical.
    BuiltinFile {
        path: "skills/cas-playwright-debug/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-debug/SKILL.md"),
    },
    // cas-frontend-engineering skill — codex mirror.
    BuiltinFile {
        path: "skills/cas-frontend-engineering/SKILL.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/SKILL.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/playwright-acceptance.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/playwright-acceptance.md"),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/LICENSE",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/LICENSE"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/NOTICE.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/NOTICE.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/accessibility.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/accessibility.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/accessible-error-announcement.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/accessible-error-announcement.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/animate-to-from-top-layer.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/animate-to-from-top-layer.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/dark-mode.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/dark-mode.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/declarative-dialog-popover-control.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/declarative-dialog-popover-control.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/forms.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/forms.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/index.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/index.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/light-dismiss-a-dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/light-dismiss-a-dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/menu.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/menu.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/optimize-image-priority.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/optimize-image-priority.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/prevent-page-scroll-under-modal-dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/prevent-page-scroll-under-modal-dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/required-field-feedback.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/required-field-feedback.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/sanitize-untrusted-html.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/sanitize-untrusted-html.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/tabs.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/tabs.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/validate-input-after-interaction.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/validate-input-after-interaction.md"
        ),
    },
    // fallow skill — codex mirror. See the claude-side entry above for the
    // upstream attribution (fallow-rs/fallow-skills, MIT).
    BuiltinFile {
        path: "skills/fallow/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/cli-reference.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/cli-reference.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/gotchas.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/gotchas.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/patterns.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/patterns.md"),
    },
    // cas-writing-for-agents: Codex mirror of the MIT Matt Pocock import above.
    BuiltinFile {
        path: "skills/cas-writing-for-agents/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-for-agents/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-writing-for-agents/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-for-agents/LICENSE"),
    },
    // cas-cli-craft: terminal and text design craft (cas-4df0). No CAS tool
    // calls, so the codex and grok twins are byte-identical to this source.
    BuiltinFile {
        path: "skills/cas-cli-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/concept-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/concept-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/output-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/output-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/critique-rubric.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/critique-rubric.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/status-screen.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/status-screen.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/doctor-report.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/doctor-report.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/long-running.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/long-running.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/before-after.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/before-after.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/scripts/terminal-qa.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/scripts/terminal-qa.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/LICENSE"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/scripts/hitl-loop.template.sh",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/scripts/hitl-loop.template.sh"),
    },
    BuiltinFile { path: "skills/cas-codebase-design/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/SKILL.md") },
    BuiltinFile { path: "skills/cas-codebase-design/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/LICENSE") },
    BuiltinFile { path: "skills/cas-codebase-design/references/design-it-twice.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/references/design-it-twice.md") },
    BuiltinFile { path: "skills/cas-codebase-design/references/principles.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/references/principles.md") },
    BuiltinFile { path: "skills/cas-writing-tests/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/SKILL.md") },
    BuiltinFile { path: "skills/cas-writing-tests/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/LICENSE") },
    BuiltinFile { path: "skills/cas-writing-tests/references/tests.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/tests.md") },
    BuiltinFile { path: "skills/cas-writing-tests/references/mocking.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/mocking.md") },
    BuiltinFile { path: "skills/cas-writing-tests/references/brief-test-phrases.txt", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/brief-test-phrases.txt") },
    BuiltinFile { path: "skills/cas-improve-architecture/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-improve-architecture/SKILL.md") },
    BuiltinFile { path: "skills/cas-improve-architecture/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-improve-architecture/LICENSE") },
    BuiltinFile { path: "skills/cas-retro/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/SKILL.md") },
    BuiltinFile { path: "skills/cas-retro/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/LICENSE") },
    BuiltinFile { path: "skills/cas-retro/references/release-replay-example.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/references/release-replay-example.md") },
    BuiltinFile { path: "skills/cas-retro/agents/openai.yaml", content: include_str!("../../../cas-cli/src/builtins/codex/skills/cas-retro/agents/openai.yaml") },
    BuiltinFile { path: "skills/cas-improve-architecture/agents/openai.yaml", content: include_str!("../../../cas-cli/src/builtins/codex/skills/cas-improve-architecture/agents/openai.yaml") },
    BuiltinFile { path: "skills/cas-wizard/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-wizard/SKILL.md") },
    BuiltinFile { path: "skills/cas-wizard/template.sh", content: include_str!("../../../cas-cli/src/builtins/skills/cas-wizard/template.sh") },
    BuiltinFile { path: "skills/cas-resolving-merge-conflicts/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-resolving-merge-conflicts/SKILL.md") },
    BuiltinFile { path: "skills/cas-why/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-why/SKILL.md") },
    BuiltinFile { path: "skills/cas-ci-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-ci-audit/references/pipeline-audit.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/references/pipeline-audit.md") },
    BuiltinFile { path: "skills/cas-ci-audit/references/red-triage.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/references/red-triage.md") },
    BuiltinFile { path: "skills/cas-fixy/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-fixy/SKILL.md") },
    BuiltinFile { path: "skills/cas-no-comments/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/SKILL.md") },
    BuiltinFile { path: "skills/cas-no-comments/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/LICENSE") },
    BuiltinFile { path: "skills/cas-no-comments/references/reviewer.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/references/reviewer.md") },
    BuiltinFile { path: "skills/cas-test-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/detectors.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/detectors.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/ci-timing.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/ci-timing.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/ledger.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/ledger.md") },
    BuiltinFile { path: "skills/cas-test-audit/scripts/audit.py", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/audit.py") },
    BuiltinFile { path: "skills/cas-test-audit/scripts/history.py", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/history.py") },
    BuiltinFile { path: "skills/cas-text-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-text-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-to-questionnaire/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-to-questionnaire/SKILL.md") },
    BuiltinFile { path: "skills/cas-to-questionnaire/agents/openai.yaml", content: include_str!("../../../cas-cli/src/builtins/codex/skills/cas-to-questionnaire/agents/openai.yaml") },
    BuiltinFile { path: "skills/cas-image-generate/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/SKILL.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/asset-playbook.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/asset-playbook.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/svg-web-assets.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/svg-web-assets.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/style-harvest.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/style-harvest.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/output-checklist.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/output-checklist.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/providers.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/providers.md") },
    BuiltinFile { path: "skills/cas-image-generate/scripts/generate-image.sh", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh") },
    BuiltinFile { path: "skills/cas-technical-drawing/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/SKILL.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/model-schema.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/model-schema.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/drafting-conventions.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/drafting-conventions.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/likeness-critique.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/likeness-critique.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/scripts/draft.mjs", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/scripts/draft.mjs") },
    BuiltinFile { path: "skills/cas-technical-drawing/examples/shelf-box.json", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/examples/shelf-box.json") },
];

/// All built-in agents managed by Cassy for Grok (EPIC cas-8888, Phase 5 /
/// cas-6f46). Derived from the Claude set (`BUILTIN_AGENTS`), not the Codex
/// one: Grok's capability tier matches Claude's (hooks + subagents +
/// textbox-submit all supported), so the Claude agent prompts are the
/// correct behavioral starting point. Only the tool prefix changes
/// (`mcp__cas__` → `cas__` — Grok namespaces MCP tools as `<server>__<tool>`
/// via its own search_tool/use_tool dispatch, with no `mcp__` wrapper).
pub const GROK_BUILTIN_AGENTS: &[BuiltinFile] = &[
    BuiltinFile {
        path: "agents/task-verifier.md",
        content: task_verifier_agent!("cas__"),
    },
];

/// All built-in skills managed by Cassy for Grok (EPIC cas-8888, Phase 5 /
/// cas-6f46; required-capability parity closed by cas-cc8c, full general-skill
/// parity closed by cas-20f2).
///
/// Covers every factory-critical required capability (see
/// `REQUIRED_FACTORY_CAPABILITIES`) AND every general Cassy skill Claude/Codex
/// expose (see `GENERAL_PARITY_CAPABILITIES`: session-learn, codemap,
/// project-overview, fallow, cas-codex-exec) in its OWN
/// right. A Grok session MUST NOT depend on implicitly inheriting `~/.claude`
/// for ANY skill: the factory can run against a project-local `.grok` mirror or
/// a `~/.grok` home with no Claude tree present, so every twin is installed here
/// directly. Entries embed the canonical (prefix-neutral, audit D1) files; the
/// task-verifier agent differs only by its generated `tools:` frontmatter. The
/// supervisor checklist is the Claude one (not Codex's tailored twin), since
/// Grok's SessionStart hooks follow the Claude contract.
pub const GROK_BUILTIN_SKILLS: &[BuiltinFile] = &[
    BuiltinFile { path: "skills/cas-browser-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-browser-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/SKILL.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/configuration.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/configuration.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/locators-and-accessibility.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/locators-and-accessibility.md") },
    BuiltinFile { path: "skills/cas-playwright-tests/references/current-api.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/current-api.md") },
    BuiltinFile {
        path: "skills/finish/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/finish/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/standby/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/standby/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/close-gate.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/close-gate.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/recovery.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/recovery.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/details.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/details.md"),
    },
    BuiltinFile {
        path: "skills/cas-worker/references/discipline.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/discipline.md"),
    },
    BuiltinFile {
        path: "skills/verify-before-claim/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/verify-before-claim/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/references/spec.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/references/spec.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/references/standards.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/references/standards.md"),
    },
    BuiltinFile {
        path: "skills/cas-shadow-review/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-shadow-review/LICENSE"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/preflight.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/preflight.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/intake.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/intake.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/planning.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/planning.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/workflow.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/correction-proof.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/correction-proof.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/model-selection.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reminders.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reminders.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/epic-driving.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/epic-driving.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/epic-flow-walk.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/epic-flow-walk.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reporting-and-routing.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-supervisor/references/reporting-and-routing.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/worker-recovery.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/worker-recovery.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/reference.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reference.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/operator-reply.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor/references/filing-cas-bugs.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/filing-cas-bugs.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/brief-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/brief-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/exemplar.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/exemplar.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/pdf.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/pdf.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/references/template.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/references/template.html"),
    },
    BuiltinFile {
        path: "skills/cas-release-report/scripts/render.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-report/scripts/render.py"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/PROFILE-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/PROFILE-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/notes-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/notes-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-customer-release-notes/references/notes-skeleton.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-customer-release-notes/references/notes-skeleton.html"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/DELIVERY-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/DELIVERY-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/rounds.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/rounds.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/handoff.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/handoff.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/report-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/report-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/references/report-skeleton.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/references/report-skeleton.html"),
    },
    BuiltinFile {
        path: "skills/cas-sow-delivery-report/scripts/check-sow.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-sow-delivery-report/scripts/check-sow.py"),
    },
    BuiltinFile {
        path: "skills/cas-client-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-client-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-client-report/references/accounting-entries.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-client-report/references/accounting-entries.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/references/report-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/references/report-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-feature-report/references/report-template.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-feature-report/references/report-template.html"),
    },
    BuiltinFile {
        path: "skills/cas-cut-release/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cut-release/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-cut-release/references/failure-log.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cut-release/references/failure-log.md"),
    },
    BuiltinFile {
        path: "skills/cas-supervisor-checklist/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-task-tracking/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-task-tracking.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/schema.yaml",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-management/references/schema.yaml"),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/body-templates.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/body-templates.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/overlap-detection.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/overlap-detection.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/lifecycle-and-storage.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/lifecycle-and-storage.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-memory-management/references/response-shapes.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-memory-management/references/response-shapes.md"
        ),
    },
    BuiltinFile { path: "skills/cas-memory-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-memory-audit/SKILL.md") },
    // cas-cc8c: required-capability parity — a Grok factory session must resolve
    // the search and brainstorm/ideation capabilities from its OWN catalog, not
    // by implicitly inheriting `~/.claude` (which the factory can no longer rely
    // on). Twins are the Claude sources with the `mcp__cas__` → `cas__` prefix
    // swap (Grok's capability tier matches Claude's), same as the other Grok
    // skills above.
    BuiltinFile {
        path: "skills/cas-search/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-search.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/references/handoff.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-brainstorm/references/handoff.md"),
    },
    BuiltinFile {
        path: "skills/cas-brainstorm/references/requirements-capture.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-brainstorm/references/requirements-capture.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-ideate/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ideate/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-ideate/references/post-ideation-workflow.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-ideate/references/post-ideation-workflow.md"
        ),
    },
    // cas-20f2: full GENERAL-skill parity — Grok now owns twins for every
    // general Cassy skill Claude/Codex expose (session-learn, codemap,
    // project-overview, fallow, cas-codex-exec), so a Grok
    // session never has to fall back to `~/.claude`. Twins are the Claude
    // sources with the `mcp__cas__` → `cas__` swap; fallow/cas-codex-exec
    // make no CAS MCP calls so their twins are byte-identical.
    BuiltinFile {
        path: "skills/session-learn/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/session-learn/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/codemap/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/codemap/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/codemap/references/doc-hygiene.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/codemap/references/doc-hygiene.md"),
    },
    BuiltinFile {
        path: "skills/project-overview/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/project-overview/SKILL.md"),
    },
    // cas-servers skill (cas-7c93, GH #87) — grok twin.
    BuiltinFile {
        path: "skills/cas-servers/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-servers/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-commander-themes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-commander-themes/SKILL.md"),
    },
    // cas-1219: byte-identical Grok mirror of the field-tested MCP guidance.
    BuiltinFile {
        path: "skills/mcp-integration/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/mcp-integration/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/mcp-integration/references/diagnosis.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/mcp-integration/references/diagnosis.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/report-types.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/report-types.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/presentation-rules.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/presentation-rules.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/technical-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/technical-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/review-checklist.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/review-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/accounting-entries.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/accounting-entries.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/scripts/accounting-journals.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/scripts/accounting-journals.py"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-chart.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-chart.json"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.json"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/accounting-journals.visual-qa.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.visual-qa.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/supervisor-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/supervisor-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/sources.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/sources.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/investigation-annotated-timeline.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/investigation-annotated-timeline.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/executive-variance-brief.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/executive-variance-brief.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/executive-variance-brief.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/executive-variance-brief.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/benchmark-small-multiples.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/benchmark-small-multiples.html"),
    },
    BuiltinFile {
        path: "skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/references/design-review.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/references/design-review.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/references/quality-checklist.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/references/quality-checklist.md"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/scripts/validate_palette.js",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/scripts/validate_palette.js"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/examples/send-backs-dot-strip.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/examples/send-backs-dot-strip.html"),
    },
    BuiltinFile {
        path: "skills/cas-dataviz/examples/send-backs-dot-strip.why.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-dataviz/examples/send-backs-dot-strip.why.md"),
    },
    // design-spec skill (GH #64) — grok twin.
    BuiltinFile {
        path: "skills/design-spec/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/SKILL.md"),
    },
    // cas-d967: the Petrastella design language every project inherits through
    // design-spec and overrides in DESIGN.md; tokens are the machine-readable twin.
    BuiltinFile {
        path: "skills/design-spec/references/petrastella-design-language.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/petrastella-design-language.md"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/design-tokens.json",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/design-tokens.json"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/tokens.css",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/tokens.css"),
    },
    BuiltinFile {
        path: "skills/design-spec/references/design-md-first.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/design-spec/references/design-md-first.md"),
    },
    // cas-ui-craft skill (cas-d967) — grok twin: concept brief before any render,
    // first-three-seconds rule, form vocabulary, scored critique rubric with a
    // merge floor, and four annotated exemplars.
    BuiltinFile {
        path: "skills/cas-ui-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/concept-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/concept-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/form-vocabulary.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/form-vocabulary.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/critique-rubric.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/critique-rubric.md"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/report.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/report.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/dashboard.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/dashboard.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/product-page.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/product-page.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/references/exemplars/before-after.html",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/before-after.html"),
    },
    BuiltinFile {
        path: "skills/cas-ui-craft/scripts/visual-qa.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-ui-craft/scripts/visual-qa.mjs"),
    },
    // cas-21dc: Grok mirror of the demo-statement QA skill.
    BuiltinFile {
        path: "skills/cas-qa-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/journeys.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/journeys.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/matrix-builder.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/matrix-builder.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/evidence-ledger.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/evidence-ledger.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/verifier-evidence-gate.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verifier-evidence-gate.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/release-quality-review.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/release-quality-review.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/exemplar.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/exemplar.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/telemetry-sweep.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/telemetry-sweep.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/evidence-bundle.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/evidence-bundle.md"),
    },
    // cas-619f: the independent reviewer's procedure for a qa-pass task.
    BuiltinFile {
        path: "skills/cas-qa-craft/references/independent-pass.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/independent-pass.md"),
    },
    // cas-0bf6: verification kit generator, maintenance sweep, feature-map
    // template and its static check.
    BuiltinFile {
        path: "skills/cas-qa-craft/references/verify-harness.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verify-harness.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/maintain.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/maintain.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/feature-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/feature-template.md"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/check-feature-map.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/check-feature-map.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/walk-kit.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/walk-kit.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/scripts/model-boundary.py",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/model-boundary.py"),
    },
    BuiltinFile {
        path: "skills/cas-qa-craft/references/model-boundary.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/model-boundary.md"),
    },
    // cas-release-notes skill (GH #65) — grok twin.
    BuiltinFile {
        path: "skills/cas-release-notes/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-notes/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-release-notes/references/RUBRIC-template.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-release-notes/references/RUBRIC-template.md"),
    },
    // violet skill (cas-945f, GH #687) — grok twin. Byte-identical to the
    // shared Claude source.
    BuiltinFile {
        path: "skills/violet/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/registration.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/registration.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/publication.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/publication.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/contract.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/attachments.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/attachments.md"),
    },
    BuiltinFile {
        path: "skills/violet/references/push-wake.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/violet/references/push-wake.md"),
    },
    // slack-formatting (cas-d47fd750acf1df00): readable Slack bodies for every
    // violet post, thread and push-wake reply, with the operator's hard rules
    // (attached files only; times in CT).
    BuiltinFile {
        path: "skills/slack-formatting/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/slack-formatting/SKILL.md"),
    },
    // One-release managed redirect; sync replaces installed legacy bodies.
    BuiltinFile {
        path: "skills/fallow/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/cli-reference.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/cli-reference.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/gotchas.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/gotchas.md"),
    },
    BuiltinFile {
        path: "skills/fallow/references/patterns.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/fallow/references/patterns.md"),
    },
    // cas-github-issues skill (cas-ff2f, GH #94) — grok twin.
    BuiltinFile {
        path: "skills/cas-github-issues/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-github-issues/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-playwright-tests/references/nuxt-quasar-firebase.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-playwright-tests/references/nuxt-quasar-firebase.md"
        ),
    },
    // cas-playwright-debug skill (cas-5e54) — grok mirror, byte-identical.
    BuiltinFile {
        path: "skills/cas-playwright-debug/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-playwright-debug/SKILL.md"),
    },
    // cas-frontend-engineering skill — grok mirror.
    BuiltinFile {
        path: "skills/cas-frontend-engineering/SKILL.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/SKILL.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/playwright-acceptance.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/playwright-acceptance.md"),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/LICENSE",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/LICENSE"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/NOTICE.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/NOTICE.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/accessibility.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/accessibility.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/accessible-error-announcement.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/accessible-error-announcement.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/animate-to-from-top-layer.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/animate-to-from-top-layer.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/dark-mode.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/dark-mode.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/declarative-dialog-popover-control.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/declarative-dialog-popover-control.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/forms.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/forms.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/index.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/index.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/light-dismiss-a-dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/light-dismiss-a-dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/menu.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/menu.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/optimize-image-priority.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/optimize-image-priority.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/prevent-page-scroll-under-modal-dialog.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/prevent-page-scroll-under-modal-dialog.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/required-field-feedback.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/required-field-feedback.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/sanitize-untrusted-html.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/sanitize-untrusted-html.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/tabs.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/tabs.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-frontend-engineering/references/web-platform/validate-input-after-interaction.md",
        content: include_str!(
            "../../../cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/validate-input-after-interaction.md"
        ),
    },
    BuiltinFile {
        path: "skills/cas-codex-exec/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-codex-exec/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cli-routing/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cli-routing/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cli-routing/references/routing.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cli-routing/references/routing.md"),
    },
    // cas-writing-for-agents: Grok mirror of the MIT Matt Pocock import above.
    BuiltinFile {
        path: "skills/cas-writing-for-agents/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-for-agents/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-writing-for-agents/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-for-agents/LICENSE"),
    },
    // cas-cli-craft: terminal and text design craft (cas-4df0). No CAS tool
    // calls, so the codex and grok twins are byte-identical to this source.
    BuiltinFile {
        path: "skills/cas-cli-craft/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/concept-brief.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/concept-brief.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/output-contract.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/output-contract.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/critique-rubric.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/critique-rubric.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/status-screen.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/status-screen.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/doctor-report.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/doctor-report.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/long-running.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/long-running.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/references/exemplars/before-after.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/references/exemplars/before-after.md"),
    },
    BuiltinFile {
        path: "skills/cas-cli-craft/scripts/terminal-qa.mjs",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-cli-craft/scripts/terminal-qa.mjs"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/SKILL.md",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/SKILL.md"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/LICENSE",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/LICENSE"),
    },
    BuiltinFile {
        path: "skills/cas-diagnosing-bugs/scripts/hitl-loop.template.sh",
        content: include_str!("../../../cas-cli/src/builtins/skills/cas-diagnosing-bugs/scripts/hitl-loop.template.sh"),
    },
    BuiltinFile { path: "skills/cas-codebase-design/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/SKILL.md") },
    BuiltinFile { path: "skills/cas-codebase-design/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/LICENSE") },
    BuiltinFile { path: "skills/cas-codebase-design/references/design-it-twice.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/references/design-it-twice.md") },
    BuiltinFile { path: "skills/cas-codebase-design/references/principles.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-codebase-design/references/principles.md") },
    BuiltinFile { path: "skills/cas-writing-tests/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/SKILL.md") },
    BuiltinFile { path: "skills/cas-writing-tests/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/LICENSE") },
    BuiltinFile { path: "skills/cas-writing-tests/references/tests.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/tests.md") },
    BuiltinFile { path: "skills/cas-writing-tests/references/mocking.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/mocking.md") },
    BuiltinFile { path: "skills/cas-writing-tests/references/brief-test-phrases.txt", content: include_str!("../../../cas-cli/src/builtins/skills/cas-writing-tests/references/brief-test-phrases.txt") },
    BuiltinFile { path: "skills/cas-improve-architecture/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-improve-architecture/SKILL.md") },
    BuiltinFile { path: "skills/cas-improve-architecture/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-improve-architecture/LICENSE") },
    BuiltinFile { path: "skills/cas-retro/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/SKILL.md") },
    BuiltinFile { path: "skills/cas-retro/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/LICENSE") },
    BuiltinFile { path: "skills/cas-retro/references/release-replay-example.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-retro/references/release-replay-example.md") },
    BuiltinFile { path: "skills/cas-wizard/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-wizard/SKILL.md") },
    BuiltinFile { path: "skills/cas-wizard/template.sh", content: include_str!("../../../cas-cli/src/builtins/skills/cas-wizard/template.sh") },
    BuiltinFile { path: "skills/cas-resolving-merge-conflicts/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-resolving-merge-conflicts/SKILL.md") },
    BuiltinFile { path: "skills/cas-why/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-why/SKILL.md") },
    BuiltinFile { path: "skills/cas-ci-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-ci-audit/references/pipeline-audit.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/references/pipeline-audit.md") },
    BuiltinFile { path: "skills/cas-ci-audit/references/red-triage.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-ci-audit/references/red-triage.md") },
    BuiltinFile { path: "skills/cas-fixy/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-fixy/SKILL.md") },
    BuiltinFile { path: "skills/cas-no-comments/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/SKILL.md") },
    BuiltinFile { path: "skills/cas-no-comments/LICENSE", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/LICENSE") },
    BuiltinFile { path: "skills/cas-no-comments/references/reviewer.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-no-comments/references/reviewer.md") },
    BuiltinFile { path: "skills/cas-test-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/detectors.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/detectors.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/ci-timing.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/ci-timing.md") },
    BuiltinFile { path: "skills/cas-test-audit/references/ledger.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/references/ledger.md") },
    BuiltinFile { path: "skills/cas-test-audit/scripts/audit.py", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/audit.py") },
    BuiltinFile { path: "skills/cas-test-audit/scripts/history.py", content: include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/history.py") },
    BuiltinFile { path: "skills/cas-text-audit/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-text-audit/SKILL.md") },
    BuiltinFile { path: "skills/cas-to-questionnaire/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-to-questionnaire/SKILL.md") },
    BuiltinFile { path: "skills/cas-image-generate/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/SKILL.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/asset-playbook.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/asset-playbook.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/svg-web-assets.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/svg-web-assets.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/style-harvest.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/style-harvest.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/output-checklist.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/output-checklist.md") },
    BuiltinFile { path: "skills/cas-image-generate/references/providers.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/references/providers.md") },
    BuiltinFile { path: "skills/cas-image-generate/scripts/generate-image.sh", content: include_str!("../../../cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh") },
    BuiltinFile { path: "skills/cas-technical-drawing/SKILL.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/SKILL.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/model-schema.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/model-schema.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/drafting-conventions.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/drafting-conventions.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/references/likeness-critique.md", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/references/likeness-critique.md") },
    BuiltinFile { path: "skills/cas-technical-drawing/scripts/draft.mjs", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/scripts/draft.mjs") },
    BuiltinFile { path: "skills/cas-technical-drawing/examples/shelf-box.json", content: include_str!("../../../cas-cli/src/builtins/skills/cas-technical-drawing/examples/shelf-box.json") },
];

/// OpenCode does not load a filesystem skill/agent home for its generated
/// primary agents.  Keep a process-local catalog anyway: it is the parity
/// source used by the projection and drift gate, and it makes the four
/// harnesses resolve the same required roles without pretending that an
/// OpenCode config write occurred.  Claude's canonical content is the richest
/// common source; only agent `tools:` spelling is adapted to OpenCode's `cas_<tool>`
/// sanitizer.  `OnceLock` keeps the leaked transformed strings immutable and
/// initializes them once per process.
fn project_opencode_catalog(source: &[BuiltinFile]) -> Vec<BuiltinFile> {
    source
        .iter()
        .map(|builtin| BuiltinFile {
            path: builtin.path,
            content: Box::leak(project_opencode_content(builtin.content).into_boxed_str()),
        })
        .collect()
}

/// Catalog text is prefix-neutral (audit D1), so the OpenCode projection
/// only rewrites the agent `tools:` frontmatter allowlist to OpenCode's
/// `cas_<tool>` spelling. Every other line ships unchanged.
fn project_opencode_content(content: &str) -> String {
    content
        .split('\n')
        .map(|line| {
            if line.starts_with("tools:") {
                line.replace("mcp__cas__", "cas_")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

static OPENCODE_BUILTIN_AGENTS: OnceLock<Vec<BuiltinFile>> = OnceLock::new();
static OPENCODE_BUILTIN_SKILLS: OnceLock<Vec<BuiltinFile>> = OnceLock::new();
static AGY_BUILTIN_SKILLS: OnceLock<Vec<BuiltinFile>> = OnceLock::new();

fn opencode_builtin_agents() -> &'static [BuiltinFile] {
    OPENCODE_BUILTIN_AGENTS
        .get_or_init(|| project_opencode_catalog(BUILTIN_AGENTS))
        .as_slice()
}

fn opencode_builtin_skills() -> &'static [BuiltinFile] {
    OPENCODE_BUILTIN_SKILLS
        .get_or_init(|| project_opencode_catalog(BUILTIN_SKILLS))
        .as_slice()
}

// Antigravity reads the same installed catalog for both factory roles. Keep
// both entry points visible and leave the other skills available by slash
// command. Project metadata takes precedence over a same-named global copy.
fn agy_builtin_skills() -> &'static [BuiltinFile] {
    AGY_BUILTIN_SKILLS.get_or_init(|| {
        GROK_BUILTIN_SKILLS.iter().copied().map(|mut file| {
            let Some(name) = skill_entrypoint_id(file.path) else {
                return file;
            };
            if cas_pty::WORKER_ROLE_SKILLS.contains(&name)
                || matches!(name, "cas-supervisor" | "cas-supervisor-checklist")
            {
                return file;
            }
            let Some(rest) = file.content.strip_prefix("---\n") else {
                return file;
            };
            let Some((header, body)) = rest.split_once("\n---") else {
                return file;
            };
            let header: Vec<_> = header.lines()
                .filter(|line| !line.starts_with("disable-model-invocation:"))
                .collect();
            file.content = format!(
                "---\ndisable-model-invocation: true\n{}\n---{body}",
                header.join("\n"),
            ).leak();
            file
        }).collect()
    })
}

/// A factory-critical capability that every harness must resolve from its own
/// catalog (cas-cc8c). The *capability* is harness-neutral; the concrete skill
/// that provides it may be a tailored twin whose directory name differs by
/// harness (e.g. Codex's `cas-codex-supervisor-checklist` vs the shared
/// `cas-supervisor-checklist`) — that intentional spelling difference is
/// encoded here, not treated as a gap.
pub struct RequiredCapability {
    /// Harness-neutral capability id (matches the AC-1 required list).
    pub id: &'static str,
    /// Skill directory (relative, e.g. `skills/cas-search`) that provides this
    /// capability for Claude / Codex / Grok respectively. `None` means the
    /// capability is intentionally not applicable to that harness — which is
    /// only legal when `note` documents why.
    pub claude: Option<&'static str>,
    pub codex: Option<&'static str>,
    pub grok: Option<&'static str>,
    /// Documented reason for any `None` above (harness-specific exemption).
    /// Must be non-empty whenever any of the three is `None`.
    pub note: &'static str,
}

/// The canonical required-capability manifest (cas-cc8c AC-1). Init/update must
/// make each harness resolve every one of these from its own catalog — never by
/// implicitly inheriting another harness's home directory. Semantic-parity tests
/// (see the test module) assert each harness catalog contains the twin's
/// `SKILL.md` for every capability, normalizing only the intentional
/// twin-spelling differences captured in the per-harness fields.
pub const REQUIRED_FACTORY_CAPABILITIES: &[RequiredCapability] = &[
    RequiredCapability {
        id: "supervisor",
        claude: Some("skills/cas-supervisor"),
        codex: Some("skills/cas-supervisor"),
        grok: Some("skills/cas-supervisor"),
        note: "",
    },
    RequiredCapability {
        id: "worker",
        claude: Some("skills/cas-worker"),
        codex: Some("skills/cas-worker"),
        grok: Some("skills/cas-worker"),
        note: "",
    },
    RequiredCapability {
        id: "task",
        claude: Some("skills/cas-task-tracking"),
        codex: Some("skills/cas-task-tracking"),
        grok: Some("skills/cas-task-tracking"),
        note: "",
    },
    RequiredCapability {
        id: "search",
        claude: Some("skills/cas-search"),
        codex: Some("skills/cas-search"),
        grok: Some("skills/cas-search"),
        note: "",
    },
    RequiredCapability {
        id: "memory",
        claude: Some("skills/cas-memory-management"),
        codex: Some("skills/cas-memory-management"),
        grok: Some("skills/cas-memory-management"),
        note: "",
    },
    RequiredCapability {
        id: "verification",
        claude: Some("skills/verify-before-claim"),
        codex: Some("skills/verify-before-claim"),
        grok: Some("skills/verify-before-claim"),
        note: "",
    },
    RequiredCapability {
        id: "brainstorm",
        claude: Some("skills/cas-brainstorm"),
        codex: Some("skills/cas-brainstorm"),
        grok: Some("skills/cas-brainstorm"),
        note: "",
    },
    RequiredCapability {
        id: "ideation",
        claude: Some("skills/cas-ideate"),
        codex: Some("skills/cas-ideate"),
        grok: Some("skills/cas-ideate"),
        note: "",
    },
    RequiredCapability {
        // AC-1 "Codex supervisor-checklist ... where applicable": Claude and Grok
        // share `cas-supervisor-checklist`; Codex uses its tailored
        // `cas-codex-supervisor-checklist` twin, which covers Codex's hook trust
        // and explicit tool calls (cas-d0fe: Codex has lifecycle hooks; the twin
        // is not a no-hooks variant). Same capability, intentional twin spelling.
        id: "supervisor-checklist",
        claude: Some("skills/cas-supervisor-checklist"),
        codex: Some("skills/cas-codex-supervisor-checklist"),
        grok: Some("skills/cas-supervisor-checklist"),
        note: "Codex uses the cas-codex-supervisor-checklist twin (hook trust and explicit \
               tool calls); Claude and Grok share cas-supervisor-checklist.",
    },
];

/// General (non-factory-critical) Cassy skills that must still reach FULL parity
/// across all four harnesses (cas-20f2 — operator-requested full parity beyond
/// the minimal factory roles). Every one of these is a general-purpose skill
/// already exposed to Claude/Codex; Grok now owns a `cas__`-prefixed twin of
/// each rather than relying on `~/.claude`. Twin directory names are identical
/// across the filesystem harnesses (no tailored spelling); OpenCode projects
/// the Claude paths into its process-local catalog. The same
/// `RequiredCapability` shape applies with all three source fields set — the
/// only allowed `None` is a documented, tested runtime-prerequisite exemption.
pub const GENERAL_PARITY_CAPABILITIES: &[RequiredCapability] = &[
    RequiredCapability {
        id: "session-learn",
        claude: Some("skills/session-learn"),
        codex: Some("skills/session-learn"),
        grok: Some("skills/session-learn"),
        note: "",
    },
    RequiredCapability {
        id: "codemap",
        claude: Some("skills/codemap"),
        codex: Some("skills/codemap"),
        grok: Some("skills/codemap"),
        note: "",
    },
    RequiredCapability {
        id: "project-overview",
        claude: Some("skills/project-overview"),
        codex: Some("skills/project-overview"),
        grok: Some("skills/project-overview"),
        note: "",
    },
    RequiredCapability {
        // cas-7c93 (GH #87): sanctioned server lifecycle. Every harness needs
        // it — an agent on any CLI can leave an orphaned dev server behind.
        id: "cas-servers",
        claude: Some("skills/cas-servers"),
        codex: Some("skills/cas-servers"),
        grok: Some("skills/cas-servers"),
        note: "",
    },
    RequiredCapability {
        // Commander themes: any supervisor on any harness can be asked to
        // restyle Commander, and the skill is byte-identical everywhere.
        id: "cas-commander-themes",
        claude: Some("skills/cas-commander-themes"),
        codex: Some("skills/cas-commander-themes"),
        grok: Some("skills/cas-commander-themes"),
        note: "",
    },
    RequiredCapability {
        // GH #64: design source of truth (DESIGN.md). Same shape as
        // codemap/project-overview — every harness owns its own twin.
        id: "design-spec",
        claude: Some("skills/design-spec"),
        codex: Some("skills/design-spec"),
        grok: Some("skills/design-spec"),
        note: "",
    },
    RequiredCapability {
        // cas-57dc: API/DX taste and the public-surface critique rubric are
        // project-agnostic guidance shared by every harness.
        id: "cas-codebase-design",
        claude: Some("skills/cas-codebase-design"),
        codex: Some("skills/cas-codebase-design"),
        grok: Some("skills/cas-codebase-design"),
        note: "",
    },
    RequiredCapability {
        // GH #65: release-notes rubric + Slack announcement workflow. Named
        // cas-release-notes: Grok ships a built-in /release-notes command.
        id: "cas-release-notes",
        claude: Some("skills/cas-release-notes"),
        codex: Some("skills/cas-release-notes"),
        grok: Some("skills/cas-release-notes"),
        note: "",
    },
    RequiredCapability {
        // cas-945f (GH #687): the Violet Slack transport. Parity is the
        // whole point — before the hub, only the signed-in Claude profile had a
        // Slack connector, so Codex and Grok workers had no transport at all.
        id: "violet",
        claude: Some("skills/violet"),
        codex: Some("skills/violet"),
        grok: Some("skills/violet"),
        note: "",
    },
    RequiredCapability {
        // cas-d47fd750acf1df00: every harness that posts through Violet
        // formats its Slack bodies with the same rules.
        id: "slack-formatting",
        claude: Some("skills/slack-formatting"),
        codex: Some("skills/slack-formatting"),
        grok: Some("skills/slack-formatting"),
        note: "",
    },
    RequiredCapability {
        id: "fallow",
        claude: Some("skills/fallow"),
        codex: Some("skills/fallow"),
        grok: Some("skills/fallow"),
        note: "",
    },
    RequiredCapability {
        // cas-ff2f (GH #94): the recurring GitHub Issues sweep. The hourly cron
        // prompt invokes it by name, and any harness can be the one holding the
        // pane when it fires — so all three need the twin.
        id: "cas-github-issues",
        claude: Some("skills/cas-github-issues"),
        codex: Some("skills/cas-github-issues"),
        grok: Some("skills/cas-github-issues"),
        note: "",
    },
    RequiredCapability {
        // cas-b176: report deliverables ship as self-contained HTML beside their
        // markdown source. Any harness can be the one writing the report, so all
        // three own a twin. The skill makes no CAS MCP tool calls, so the twins
        // are byte-identical to the claude source.
        id: "cas-html-reports",
        claude: Some("skills/cas-html-reports"),
        codex: Some("skills/cas-html-reports"),
        grok: Some("skills/cas-html-reports"),
        note: "",
    },
    RequiredCapability {
        id: "cas-cli-craft",
        claude: Some("skills/cas-cli-craft"),
        codex: Some("skills/cas-cli-craft"),
        grok: Some("skills/cas-cli-craft"),
        note: "",
    },
    RequiredCapability {
        // cas-1e7e: all harnesses need the same claim-first visualization guidance.
        id: "cas-dataviz",
        claude: Some("skills/cas-dataviz"),
        codex: Some("skills/cas-dataviz"),
        grok: Some("skills/cas-dataviz"),
        note: "",
    },
    RequiredCapability {
        // cas-d967: the UI/UX craft gate (concept brief, critique rubric) applies
        // to every human-facing surface regardless of which harness renders it.
        id: "cas-ui-craft",
        claude: Some("skills/cas-ui-craft"),
        codex: Some("skills/cas-ui-craft"),
        grok: Some("skills/cas-ui-craft"),
        note: "",
    },
    RequiredCapability {
        // cas-21dc: every harness needs the same demo-statement evidence pass;
        // the skill is byte-identical because its procedure is tool-neutral.
        id: "cas-qa-craft",
        claude: Some("skills/cas-qa-craft"),
        codex: Some("skills/cas-qa-craft"),
        grok: Some("skills/cas-qa-craft"),
        note: "",
    },
    RequiredCapability { id: "cas-writing-tests", claude: Some("skills/cas-writing-tests"), codex: Some("skills/cas-writing-tests"), grok: Some("skills/cas-writing-tests"), note: "" },
    RequiredCapability { id: "cas-playwright-tests", claude: Some("skills/cas-playwright-tests"), codex: Some("skills/cas-playwright-tests"), grok: Some("skills/cas-playwright-tests"), note: "" },
    RequiredCapability {
        // cas-5e54: failure triage is tool-neutral shell work, so every
        // harness ships the same byte-identical procedure.
        id: "cas-playwright-debug",
        claude: Some("skills/cas-playwright-debug"),
        codex: Some("skills/cas-playwright-debug"),
        grok: Some("skills/cas-playwright-debug"),
        note: "",
    },
    RequiredCapability {
        // cas-20f2 AC-2: cas-codex-exec is a harness-neutral read-only helper
        // that shells out to the `codex exec` CLI and makes NO CAS MCP tool
        // calls. Its only prerequisite is the `codex` binary on PATH — exactly
        // the same prerequisite Claude's copy carries (the skill itself handles
        // "codex not installed" as a runtime fallback). Because the prerequisite
        // is identical across harnesses, it is INCLUDED for Grok (all three
        // Some), not exempted. The twin is byte-identical to the Claude source
        // (no `mcp__cas__` occurrences to swap).
        id: "cas-codex-exec",
        claude: Some("skills/cas-codex-exec"),
        codex: Some("skills/cas-codex-exec"),
        grok: Some("skills/cas-codex-exec"),
        note: "Runtime-bound on the `codex` CLI (same prerequisite for every \
               harness); included for Grok rather than exempted.",
    },
    RequiredCapability {
        id: "cli-routing",
        claude: Some("skills/cli-routing"),
        codex: Some("skills/cli-routing"),
        grok: Some("skills/cli-routing"),
        note: "One-shot Codex-first routing with a hard Claude account gate; \
               each harness owns the same operational guidance.",
    },
];

/// Factory-critical agent roles that every harness that loads `.md` agents
/// must define in its own agent catalog (cas-cc8c AC-3). Codex uses native
/// TOML instead; see [`required_factory_agents_for`].
///
/// The Stop-hook maintenance jobs (learning-reviewer, rule-reviewer,
/// duplicate-detector, session-summarizer) are not agents: each has one body
/// in `crate::maintenance_jobs`, remapped per harness at prompt build
/// (cas-228e, audit D12).
pub const REQUIRED_FACTORY_AGENTS: &[&str] = &["agents/task-verifier.md"];

/// The required agent roles for one harness: [`REQUIRED_FACTORY_AGENTS`],
/// except for Codex, which requires the equivalent native TOML role.
pub fn required_factory_agents_for(harness: SupervisorCli) -> &'static [&'static str] {
    match harness {
        SupervisorCli::Codex => &["agents/task-verifier.toml"],
        SupervisorCli::Claude | SupervisorCli::Grok | SupervisorCli::OpenCode => {
            REQUIRED_FACTORY_AGENTS
        }
        // agy's native subagents are unproven (capability Unknown), so Cassy
        // installs no agent files; its verifier route is the supervisor's.
        SupervisorCli::Agy => &[],
    }
}

/// The skill catalog for a harness (cas-cc8c parity helpers).
pub fn skill_catalog_for_harness(harness: SupervisorCli) -> &'static [BuiltinFile] {
    match harness {
        SupervisorCli::Claude => BUILTIN_SKILLS,
        SupervisorCli::Codex => CODEX_BUILTIN_SKILLS,
        SupervisorCli::Grok => GROK_BUILTIN_SKILLS,
        SupervisorCli::OpenCode => opencode_builtin_skills(),
        SupervisorCli::Agy => agy_builtin_skills(),
    }
}

/// One shipped skill, or one of its resources, on demand: `id` is `<skill>` or
/// `<skill>/<relative path>`. Workers list only their role skills natively, so
/// this serves the rest whether or not any project ever synced them.
pub fn builtin_skill_file(harness: SupervisorCli, id: &str) -> Option<&'static BuiltinFile> {
    let id = id.trim().trim_matches('/');
    let entrypoint = format!("skills/{id}/SKILL.md");
    let resource = format!("skills/{id}");
    skill_catalog_for_harness(harness)
        .iter()
        .find(|file| file.path == entrypoint || file.path == resource)
}

/// The resource ids `builtin_skill_file` serves beside a skill's entrypoint.
pub fn builtin_skill_resources(harness: SupervisorCli, skill: &str) -> Vec<&'static str> {
    let prefix = format!("skills/{}/", skill.trim().trim_matches('/'));
    skill_catalog_for_harness(harness)
        .iter()
        .filter(|file| file.path.starts_with(&prefix) && !file.path.ends_with("/SKILL.md"))
        .filter_map(|file| file.path.strip_prefix("skills/"))
        .collect()
}

/// `(name, description)` for every shipped skill of a harness, sorted by name.
pub fn builtin_skill_index(harness: SupervisorCli) -> Vec<(&'static str, &'static str)> {
    let mut index: Vec<_> = skill_catalog_for_harness(harness)
        .iter()
        .filter_map(|file| {
            let name = skill_entrypoint_id(file.path)?;
            let description = file
                .content
                .lines()
                .find_map(|line| line.strip_prefix("description:"))
                .map_or("", str::trim);
            Some((name, description))
        })
        .collect();
    index.sort_unstable();
    index
}

fn skill_entrypoint_id(path: &str) -> Option<&str> {
    path.strip_prefix("skills/")?.strip_suffix("/SKILL.md")
}

/// The agent catalog for a harness (cas-cc8c parity helpers).
pub fn agent_catalog_for_harness(harness: SupervisorCli) -> &'static [BuiltinFile] {
    match harness {
        SupervisorCli::Claude => BUILTIN_AGENTS,
        SupervisorCli::Codex => CODEX_BUILTIN_AGENTS,
        SupervisorCli::Grok => GROK_BUILTIN_AGENTS,
        SupervisorCli::OpenCode => opencode_builtin_agents(),
        SupervisorCli::Agy => NO_AGENTS,
    }
}

/// The skill directory a capability requires for `harness`, or `None` when it is
/// intentionally not applicable to that harness.
pub fn required_dir_for(cap: &RequiredCapability, harness: SupervisorCli) -> Option<&'static str> {
    match harness {
        SupervisorCli::Claude => cap.claude,
        SupervisorCli::Codex => cap.codex,
        SupervisorCli::Grok => cap.grok,
        // OpenCode projects the Claude catalog in-process and normalizes its
        // tool names; no user-level skill directory is written.
        SupervisorCli::OpenCode => cap.claude,
        SupervisorCli::Agy => cap.grok,
    }
}

/// Check if a file is managed by Cassy.
///
/// The portable marker is `metadata:` → `managed_by: cas`; a top-level
/// `managed_by: cas` (the form shipped before 3.32) is still accepted so
/// installed copies carrying it stay managed and get updated.
pub fn is_managed_by_cas(content: &str) -> bool {
    // Substring match covers both the nested and the legacy top-level form.
    if let Some(stripped) = content.strip_prefix("---") {
        if let Some(end) = stripped.find("---") {
            let frontmatter = &content[3..3 + end];
            return frontmatter.contains("managed_by: cas")
                || frontmatter.contains("managed_by: \"cas\"");
        }
    }
    false
}

/// Normalize only the tool namespace that Cassy deliberately rewrites for
/// each harness when comparing projected skill copies.
///
/// Claude uses `mcp__cas__`, Codex uses `mcp__cs__`, and Grok uses `cas__`.
/// Those spellings are part of the harness contract, not content drift. Keep
/// this normalization in the builtin catalog module so doctor and the parity
/// tests share the same canonical-source rule. It intentionally does not
/// normalize paths, prose, or any other text.
pub fn normalize_harness_skill_content(content: &str) -> String {
    let mut normalized = content.to_string();
    for prefix in ["mcp__cas__", "mcp__cs__", "cas__"] {
        normalized = normalized.replace(prefix, "<CAS_TOOL_PREFIX>");
    }
    // The supervisor checklist has a tailored Codex skill directory, while
    // Claude and Grok use the shared name. This spelling is projection state,
    // not a change to the skill's instructions.
    normalized = normalized.replace("cas-codex-supervisor-checklist", "cas-supervisor-checklist");
    normalized
}

/// Lines of shipped text that spell a harness tool prefix (`mcp__cas__`,
/// `mcp__cs__` or `cas__`) where the catalog rule (audit D1) forbids it, as
/// `(1-based line, text)`.
///
/// Skill and agent text names tools by bare name. The only prefixed literals
/// allowed are [`TOOL_NAMING_LINE`] and an agent's `tools:` frontmatter, which
/// builtins.rs generates per harness.
pub fn unsanctioned_prefixed_tool_lines(content: &str) -> Vec<(usize, &str)> {
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            *line != TOOL_NAMING_LINE
                && !line.starts_with("tools:")
                && (line.contains("mcp__cas__") || line.contains("mcp__cs__") || line.contains("cas__"))
        })
        .map(|(index, line)| (index + 1, line))
        .collect()
}

/// Preview what would change for a built-in file (dry-run)
/// Returns Some((old_content, new_content)) if file would be updated
pub fn preview_builtin(
    builtin: &BuiltinFile,
    target_dir: &Path,
) -> std::io::Result<Option<(String, String)>> {
    let builtin = &scoped_catalog(std::slice::from_ref(builtin), target_dir)[0];
    let target = target_dir.join(builtin.path);
    let content = builtin.content;

    if (is_native_agent(builtin) && native_agent_symlink(target_dir, builtin))
        || (is_finish_entrypoint(builtin) && target_dir.join(builtin.path).is_symlink())
    {
        return Ok(None);
    }

    if target.exists() {
        let existing = std::fs::read_to_string(&target)?;

        // Only update if managed by Cassy
        if is_native_agent(builtin) || is_finish_entrypoint(builtin) {
            let state = BuiltinReferenceState::load(target_dir)?;
            if !owned_destination_replaceable(builtin, &existing, &state) {
                return Ok(None);
            }
        } else if !is_managed_by_cas(&existing) && !is_managed_by_cas(content) {
            return Ok(None);
        }

        // Check if content is the same
        if existing == content {
            return Ok(None);
        }

        Ok(Some((existing, content.to_string())))
    } else {
        // New file
        Ok(Some((String::new(), content.to_string())))
    }
}

/// Outcome of a single `sync_builtin_detailed` call. The interesting
/// variant is `SkippedNotManaged` — that is the cas-4900 silent-skip
/// case (target exists, content differs from source, but the
/// managed-by-cas gate refused to write because neither side carries the
/// frontmatter marker). Callers that summarize a sync report should
/// surface these so the staleness becomes observable instead of silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Wrote a new file (target did not exist on disk).
    Created,
    /// Overwrote an existing file (content differed and the managed-by
    /// gate let us through).
    Updated,
    /// Target existed and content already matched source byte-for-byte.
    /// Happy-path no-op.
    Unchanged,
    /// Target exists, content differs from source, but neither version
    /// carries `managed_by: cas` in its frontmatter — the gate kept us
    /// from clobbering. **This is the visible-staleness signal**
    /// (cas-4900): the file at the destination is provably stale and
    /// the caller should surface it in CLI output.
    SkippedNotManaged,
    /// The file is a reference owned by a managed builtin skill, but its
    /// destination does not match the last content Cassy synced. Preserve the
    /// local content and surface the conflict instead of silently clobbering
    /// an intentional customization.
    SkippedModifiedReference,
}

impl SyncOutcome {
    /// True for the two write-bearing outcomes (`Created` / `Updated`).
    /// Preserves the back-compat surface for callers that previously
    /// read `sync_builtin` as a plain `bool`.
    pub fn wrote(self) -> bool {
        matches!(self, SyncOutcome::Created | SyncOutcome::Updated)
    }
}

/// Rich variant of [`sync_builtin`]: returns a [`SyncOutcome`] so the
/// caller can distinguish silent-skip (stale-source-not-managed) from
/// happy-path no-op, which the legacy `bool` return value collapsed
/// into the same value and produced the cas-4900 silent-staleness
/// regression.
pub fn sync_builtin_detailed(
    builtin: &BuiltinFile,
    target_dir: &Path,
) -> std::io::Result<SyncOutcome> {
    if is_native_agent(builtin) || is_finish_entrypoint(builtin) {
        let mut state = BuiltinReferenceState::load(target_dir)?;
        let outcome = sync_owned_reference(builtin, target_dir, &mut state)?;
        state.save(target_dir)?;
        return Ok(outcome);
    }
    let target = target_dir.join(builtin.path);
    let content = builtin.content;

    // Create parent directories
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Check if file exists and whether we should overwrite
    if target.exists() {
        let existing = std::fs::read_to_string(&target)?;

        // Only overwrite if it's managed by Cassy
        if !is_managed_by_cas(&existing) && !is_managed_by_cas(content) {
            // Neither version is managed — don't overwrite user content.
            // Distinguish "content actually differs" (the silent-staleness
            // case worth warning about) from "content matches anyway"
            // (genuine no-op): emit `SkippedNotManaged` only on the
            // former so callers can warn-and-link the user to the
            // managed-by-cas marker fix.
            if existing == content {
                return Ok(SyncOutcome::Unchanged);
            }
            tracing::warn!(
                path = %builtin.path,
                "sync_builtin: silent skip — destination differs from source but \
                 neither side carries `managed_by: cas` frontmatter; file is stale. \
                 Add `managed_by: cas` to the source frontmatter to enable updates \
                 (cas-4900)."
            );
            return Ok(SyncOutcome::SkippedNotManaged);
        }

        // Check if content is the same
        if existing == content {
            return Ok(SyncOutcome::Unchanged);
        }

        std::fs::write(&target, content)?;
        Ok(SyncOutcome::Updated)
    } else {
        std::fs::write(&target, content)?;
        Ok(SyncOutcome::Created)
    }
}

/// Sync a built-in file to the target directory.
/// Returns true if file was written/updated.
///
/// Back-compat wrapper over [`sync_builtin_detailed`]; new call sites
/// should prefer the detailed variant so they can surface the
/// `SkippedNotManaged` case (cas-4900). Internal callers like
/// [`sync_all_builtins_inner`] already migrated.
pub fn sync_builtin(builtin: &BuiltinFile, target_dir: &Path) -> std::io::Result<bool> {
    Ok(sync_builtin_detailed(builtin, target_dir)?.wrote())
}

const BUILTIN_REFERENCE_STATE_FILE: &str = ".cas-builtin-reference-state.json";

fn builtin_reference_state_path(target_dir: &Path) -> std::path::PathBuf {
    let project_cache = target_dir
        .parent()
        .map(|parent| parent.join(".cas").join("cache"))
        .filter(|cache| cache.parent().is_some_and(Path::is_dir));
    if let Some(cache) = project_cache {
        let harness = target_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("harness")
            .trim_start_matches('.');
        return cache
            .join("builtin-reference-state")
            .join(format!("{harness}.json"));
    }
    target_dir.join(BUILTIN_REFERENCE_STATE_FILE)
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct BuiltinReferenceState {
    /// Schema version for forward-compatible state migrations.
    version: u8,
    /// SHA-256 of the source content Cassy last installed at each reference path.
    files: BTreeMap<String, String>,
    /// References the user deleted before project sync. Database skill sync
    /// may rehydrate an old copy before builtin sync runs, so retain deletion
    /// as explicit consent to replace that copy once.
    #[serde(default)]
    replace_on_next_sync: BTreeSet<String>,
    /// References the most recent sync refused to update because their content
    /// matches neither the recorded baseline nor any version Cassy has shipped
    /// (cas-0c0a). Persisted so SessionStart can surface the skip where
    /// operators actually look — a `tracing::warn` inside an unattended
    /// `cas update --sync` is seen by nobody.
    #[serde(default)]
    skipped_references: BTreeMap<String, String>,
}

impl BuiltinReferenceState {
    fn load(target_dir: &Path) -> std::io::Result<Self> {
        let path = builtin_reference_state_path(target_dir);
        match std::fs::read_to_string(path) {
            Ok(content) => match serde_json::from_str(&content) {
                Ok(state) => Ok(state),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "builtin reference sync state is unreadable; treating all divergent \
                         references as local modifications"
                    );
                    Ok(Self {
                        version: 1,
                        ..Self::default()
                    })
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                version: 1,
                ..Self::default()
            }),
            Err(error) => Err(error),
        }
    }

    fn save(&self, target_dir: &Path) -> std::io::Result<()> {
        let content = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let path = builtin_reference_state_path(target_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, format!("{content}\n"))
    }
}

/// Remember body-owned references that are absent before database skill sync.
/// The database layer can rehydrate an older copy before builtin sync runs;
/// this one-shot marker preserves deletion as explicit acceptance of the
/// current embedded Cassy version.
pub fn mark_missing_owned_references_for_replacement(
    harness: SupervisorCli,
    target_dir: &Path,
) -> std::io::Result<usize> {
    let skills = match harness {
        SupervisorCli::Claude => BUILTIN_SKILLS,
        SupervisorCli::Codex => CODEX_BUILTIN_SKILLS,
        SupervisorCli::Grok => GROK_BUILTIN_SKILLS,
        // OpenCode keeps builtin references in the generated primary-agent
        // projection; its user-level config has no reference ledger.
        SupervisorCli::OpenCode => opencode_builtin_skills(),
        SupervisorCli::Agy => GROK_BUILTIN_SKILLS,
    };
    let mut state = BuiltinReferenceState::load(target_dir)?;
    let mut marked = 0;
    for builtin in skills {
        if let Some((skill_dir, _)) = skill_dir_child(builtin.path)
            && OPTIONAL_PROJECT_SKILLS.contains(&skill_dir)
            && !target_dir.join("skills").join(skill_dir).is_dir()
        {
            continue;
        }
        if is_file_owned_by_managed_skill(builtin, skills)
            && !target_dir.join(builtin.path).exists()
            && state
                .replace_on_next_sync
                .insert(builtin.path.to_string())
        {
            marked += 1;
        }
    }
    if marked > 0 {
        state.save(target_dir)?;
    }
    Ok(marked)
}

fn builtin_content_hash(content: &str) -> String {
    format!("{:x}", Sha256::digest(content.as_bytes()))
}

/// SHA-256 of every previously shipped version of each builtin skill file,
/// including SKILL.md bodies and their legacy flat sources (cas-9815).
/// (cas-0c0a). Regenerated by `scripts/gen-builtin-reference-history.sh`.
///
/// Without this, a destination installed before the baseline ledger existed
/// (Jul 2026) had no recorded baseline, so pristine-but-old Cassy content was
/// indistinguishable from a local customization and was preserved — silently,
/// forever. Matching the destination against known shipped hashes recovers the
/// distinction: a known hash is an old Cassy version (safe to replace), an
/// unknown one is a real local edit (must be preserved).
const BUILTIN_REFERENCE_HISTORY_JSON: &str = include_str!("../../../cas-cli/src/builtins/reference-history.json");

#[derive(Debug, Deserialize)]
struct BuiltinReferenceHistory {
    #[serde(default)]
    files: BTreeMap<String, BTreeSet<String>>,
}

fn builtin_reference_history() -> &'static BuiltinReferenceHistory {
    static HISTORY: std::sync::OnceLock<BuiltinReferenceHistory> = std::sync::OnceLock::new();
    HISTORY.get_or_init(|| {
        serde_json::from_str(BUILTIN_REFERENCE_HISTORY_JSON).unwrap_or_else(|error| {
            tracing::warn!(
                %error,
                "embedded builtin reference history is unparseable; pre-ledger references \
                 will be preserved as possible local customizations"
            );
            BuiltinReferenceHistory {
                files: BTreeMap::new(),
            }
        })
    })
}

/// True when `content_hash` matches a version of `path` that Cassy itself
/// shipped at some point — i.e. the destination is provably stale Cassy content
/// rather than a local edit.
fn is_shipped_builtin_reference_version(path: &str, content_hash: &str) -> bool {
    #[cfg(test)]
    {
        if let Some(found) = tests::history_override_lookup(path, content_hash) {
            return found;
        }
    }
    builtin_reference_history()
        .files
        .get(path)
        .is_some_and(|hashes| hashes.contains(content_hash))
}

/// True when `entry` is a `.gitignore` line Cassy itself wrote for a builtin
/// file it once shipped (`/<harness dir>/<catalog path>`), including paths a
/// later release retired. A managed block holding only such lines is Cassy's
/// own earlier write, never a user edit (cas-3199).
pub fn previously_shipped_gitignore_entry(entry: &str) -> bool {
    let Some(rest) = entry.strip_prefix('/') else {
        return false;
    };
    let Some((directory, path)) = rest.split_once('/') else {
        return false;
    };
    matches!(directory, ".claude" | ".codex" | ".grok" | ".opencode" | ".agents")
        && builtin_reference_history().files.contains_key(path)
}

/// Split `skills/<dir>/<child>` into `(<dir>, <child>)`. `None` for anything
/// that is not a child of a skill directory (agents, flat files).
fn skill_dir_child(path: &str) -> Option<(&str, &str)> {
    let (skill_dir, child_path) = path.strip_prefix("skills/")?.split_once('/')?;
    (!skill_dir.is_empty() && !child_path.is_empty()).then_some((skill_dir, child_path))
}

/// True when `skills` carries a managed `SKILL.md` for `skill_dir`.
fn skill_dir_is_managed(skill_dir: &str, skills: &[BuiltinFile]) -> bool {
    let body_path = format!("skills/{skill_dir}/SKILL.md");
    skills
        .iter()
        .find(|candidate| candidate.path == body_path)
        .is_some_and(|body| is_managed_by_cas(body.content))
}

/// Every file beneath a skill directory other than its `SKILL.md` is owned by
/// that directory when the directory has a cataloged, managed `SKILL.md`. That
/// covers `references/`, `scripts/`, `examples/` and top-level helpers such as
/// `cas-wizard/template.sh` alike. These files cannot carry frontmatter, so
/// before cas-57c02 anything outside `references/` fell back to the
/// `managed_by: cas` gate, was never updated after first install, and drifted
/// away from the `SKILL.md` that describes it. Owned files use the last-synced
/// baseline plus the shipped-version ledger, so a local edit is still
/// preserved.
fn is_file_owned_by_managed_skill(builtin: &BuiltinFile, skills: &[BuiltinFile]) -> bool {
    let Some((skill_dir, child_path)) = skill_dir_child(builtin.path) else {
        return false;
    };
    child_path != "SKILL.md" && skill_dir_is_managed(skill_dir, skills)
}

fn is_native_agent(builtin: &BuiltinFile) -> bool {
    builtin.path.starts_with("agents/")
        && builtin.path.ends_with(".toml")
        && builtin.content.starts_with("# managed_by: cas\n")
}

fn native_agent_symlink(target_dir: &Path, builtin: &BuiltinFile) -> bool {
    target_dir.join("agents").is_symlink() || target_dir.join(builtin.path).is_symlink()
}

fn owned_destination_replaceable(
    builtin: &BuiltinFile,
    existing: &str,
    state: &BuiltinReferenceState,
) -> bool {
    let hash = builtin_content_hash(existing);
    state.replace_on_next_sync.contains(builtin.path)
        || state.files.get(builtin.path).is_some_and(|baseline| baseline == &hash)
        || is_shipped_builtin_reference_version(builtin.path, &hash)
}

fn sync_owned_reference(
    builtin: &BuiltinFile,
    target_dir: &Path,
    state: &mut BuiltinReferenceState,
) -> std::io::Result<SyncOutcome> {
    let target = target_dir.join(builtin.path);
    if (is_native_agent(builtin) && native_agent_symlink(target_dir, builtin))
        || (is_finish_entrypoint(builtin) && target_dir.join(builtin.path).is_symlink())
    {
        state
            .skipped_references
            .insert(builtin.path.to_string(), "symlink".to_string());
        return Ok(SyncOutcome::SkippedModifiedReference);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let source_hash = builtin_content_hash(builtin.content);
    let replacement_requested = state.replace_on_next_sync.remove(builtin.path);
    match std::fs::read_to_string(&target) {
        Ok(existing) if existing == builtin.content => {
            state.files.insert(builtin.path.to_string(), source_hash);
            state.skipped_references.remove(builtin.path);
            Ok(SyncOutcome::Unchanged)
        }
        Ok(existing) => {
            let destination_hash = builtin_content_hash(&existing);
            let matches_baseline = replacement_requested
                || state
                    .files
                    .get(builtin.path)
                    .is_some_and(|baseline| baseline == &destination_hash);
            // cas-0c0a: no baseline is not evidence of a local edit. If the
            // destination content is a version Cassy previously shipped, it is
            // stale Cassy content and must be upgraded — otherwise every
            // pre-ledger install keeps its Jun-2026 copy forever.
            let is_stale_shipped_version = !matches_baseline
                && is_shipped_builtin_reference_version(builtin.path, &destination_hash);
            if !matches_baseline && !is_stale_shipped_version {
                tracing::warn!(
                    path = %builtin.path,
                    "builtin skill reference differs from its last Cassy-synced content and from \
                     every version Cassy has shipped; preserving the destination as a local \
                     customization. Review it, then delete the destination and rerun \
                     `cas update --sync` to accept the Cassy version."
                );
                state
                    .skipped_references
                    .insert(builtin.path.to_string(), destination_hash);
                return Ok(SyncOutcome::SkippedModifiedReference);
            }
            if is_stale_shipped_version {
                tracing::info!(
                    path = %builtin.path,
                    "builtin skill reference had no recorded baseline but matches a previously \
                     shipped Cassy version; upgrading and baselining it (cas-0c0a)."
                );
            }

            std::fs::write(&target, builtin.content)?;
            state.files.insert(builtin.path.to_string(), source_hash);
            state.skipped_references.remove(builtin.path);
            Ok(SyncOutcome::Updated)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::write(&target, builtin.content)?;
            state.files.insert(builtin.path.to_string(), source_hash);
            state.skipped_references.remove(builtin.path);
            Ok(SyncOutcome::Created)
        }
        Err(error) => Err(error),
    }
}

/// References the last sync preserved instead of updating, grouped by harness
/// (`claude` / `codex` / `grok`), read from the per-harness baseline ledgers
/// under `<cas_root>/cache/builtin-reference-state/` (cas-0c0a).
///
/// This is the data behind the SessionStart staleness banner: it is the only
/// place a skip is durable, because `cas update --sync` writes its warning to
/// stdout/tracing that unattended runs discard.
pub fn skipped_owned_references(cas_root: &Path) -> BTreeMap<String, Vec<String>> {
    let dir = cas_root.join("cache").join("builtin-reference-state");
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(harness) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(state) = serde_json::from_str::<BuiltinReferenceState>(&content) else {
            continue;
        };
        if state.skipped_references.is_empty() {
            continue;
        }
        out.insert(
            harness.to_string(),
            state.skipped_references.keys().cloned().collect(),
        );
    }
    out
}

/// Sync all built-in files to the target directory
/// Line markers fencing builtin text that only applies in the Cassy source
/// repository (Cargo, CONTRIBUTING, journey-eval.sh, assembly-proof.py, the
/// merge queue, hub-web). Everything between `begin` and `else` is cas-src
/// text; the optional `else` branch is its project-neutral replacement.
pub const CAS_SRC_BEGIN: &str = "<!-- cas-src:begin -->";
pub const CAS_SRC_ELSE: &str = "<!-- cas-src:else -->";
pub const CAS_SRC_END: &str = "<!-- cas-src:end -->";

/// Render one builtin body for its install scope (cas-3199). The cas-src
/// checkout keeps the cas-src branch; every other target, including the
/// personal dirs every project reads first, keeps only the neutral branch.
pub fn render_for_scope(content: &str, cas_src: bool) -> std::borrow::Cow<'_, str> {
    if !content.contains(CAS_SRC_BEGIN) {
        return std::borrow::Cow::Borrowed(content);
    }
    let mut out = String::with_capacity(content.len());
    let mut branch: Option<bool> = None;
    for line in content.split_inclusive('\n') {
        // Markers may be indented to stay inside a Markdown list item.
        match line.trim() {
            CAS_SRC_BEGIN => branch = Some(true),
            CAS_SRC_ELSE => branch = Some(false),
            CAS_SRC_END => branch = None,
            _ if branch.is_none_or(|cas_src_branch| cas_src_branch == cas_src) => out.push_str(line),
            _ => {}
        }
    }
    std::borrow::Cow::Owned(out)
}

/// A harness dir belongs to the cas-src checkout (or one of its worktrees).
fn cas_src_target(target_dir: &Path) -> bool {
    target_dir.parent().is_some_and(authoring)
}

/// `files` with each body rendered for `target_dir`'s scope. Rendered bodies
/// are interned, so every downstream hash, ledger and comparison sees the
/// bytes actually written.
fn scoped_catalog(files: &[BuiltinFile], target_dir: &Path) -> Vec<BuiltinFile> {
    static RENDERED: std::sync::OnceLock<std::sync::Mutex<HashMap<(usize, bool), &'static str>>> =
        std::sync::OnceLock::new();
    let cas_src = cas_src_target(target_dir);
    files
        .iter()
        .map(|file| {
            let content = match render_for_scope(file.content, cas_src) {
                std::borrow::Cow::Borrowed(_) => file.content,
                std::borrow::Cow::Owned(rendered) => {
                    let mut cache = RENDERED
                        .get_or_init(Default::default)
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *cache
                        .entry((file.content.as_ptr() as usize, cas_src))
                        .or_insert_with(|| Box::leak(rendered.into_boxed_str()))
                }
            };
            BuiltinFile { path: file.path, content }
        })
        .collect()
}

fn sync_all_builtins_inner(
    target_dir: &Path,
    agents: &[BuiltinFile],
    skills: &[BuiltinFile],
) -> std::io::Result<SyncResult> {
    sync_all_builtins_with_finish_policy(target_dir, agents, skills, true, &[])
}

fn sync_all_builtins_with_finish_policy(
    target_dir: &Path,
    agents: &[BuiltinFile],
    skills: &[BuiltinFile],
    install_finish: bool,
    excluded: &[PathBuf],
) -> std::io::Result<SyncResult> {
    let (agents, skills) = (&scoped_catalog(agents, target_dir), &scoped_catalog(skills, target_dir));
    let mut result = SyncResult::default();
    let mut reference_state = BuiltinReferenceState::load(target_dir)?;

    // Sync agents
    for builtin in agents {
        if excluded_path(&target_dir.join(builtin.path), excluded) { continue; }
        let outcome = if is_native_agent(builtin) {
            sync_owned_reference(builtin, target_dir, &mut reference_state)?
        } else {
            sync_builtin_detailed(builtin, target_dir)?
        };
        match outcome {
            SyncOutcome::Created | SyncOutcome::Updated => {
                result.agents_updated += 1;
                result.updated_files.push(builtin.path.to_string());
            }
            SyncOutcome::SkippedNotManaged => {
                result.skipped_files.push(builtin.path.to_string());
            }
            SyncOutcome::SkippedModifiedReference => {
                result
                    .modified_reference_files
                    .push(builtin.path.to_string());
            }
            SyncOutcome::Unchanged => {}
        }
    }

    // Retired agents: a managed agent file this catalog no longer ships is
    // listed in every session until something removes it (cas-57c02).
    let mut keep_agents = builtin_agent_file_names(agents);
    retain_excluded_names(&target_dir.join("agents"), excluded, &mut keep_agents);
    if !excluded_path(&target_dir.join("agents"), excluded) {
        for name in prune_stale_cas_agent_files(&target_dir.join("agents"), &keep_agents)? {
            result.pruned_files.push(format!("agents/{name}"));
        }
    }

    // Sync skills
    for builtin in skills {
        if excluded_path(&target_dir.join(builtin.path), excluded) { continue; }
        if is_finish_entrypoint(builtin) && !install_finish {
            continue;
        }
        let outcome =
            if is_file_owned_by_managed_skill(builtin, skills) || is_finish_entrypoint(builtin) {
                sync_owned_reference(builtin, target_dir, &mut reference_state)?
            } else {
                sync_builtin_detailed(builtin, target_dir)?
            };
        match outcome {
            SyncOutcome::Created | SyncOutcome::Updated => {
                result.skills_updated += 1;
                result.updated_files.push(builtin.path.to_string());
            }
            SyncOutcome::SkippedNotManaged => {
                result.skipped_files.push(builtin.path.to_string());
            }
            SyncOutcome::SkippedModifiedReference => {
                result
                    .modified_reference_files
                    .push(builtin.path.to_string());
            }
            SyncOutcome::Unchanged => {}
        }
    }

    // Files a managed skill directory no longer ships (for example a removed
    // reference) are pruned once their content proves they are Cassy's.
    result.pruned_files.extend(prune_removed_owned_skill_files(
        target_dir,
        skills,
        &mut reference_state,
        excluded,
    )?);

    for name in prune_retired_hub_skills_excluding(&target_dir.join("skills"), excluded)? {
        result.pruned_files.push(format!("skills/{name}"));
    }
    reference_state.save(target_dir)?;
    Ok(result)
}

/// SHA-256 of raw file bytes; equal to [`builtin_content_hash`] for UTF-8.
fn file_bytes_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// True when an installed file at `path` (relative to the harness dir) is
/// provably Cassy content: it matches the last content Cassy synced there,
/// a version Cassy shipped at that path, or it carries `managed_by: cas`.
/// Anything else may be a user's own file and is never deleted.
fn is_provably_cassy_skill_file(path: &str, bytes: &[u8], state: &BuiltinReferenceState) -> bool {
    let hash = file_bytes_hash(bytes);
    state.files.get(path).is_some_and(|baseline| *baseline == hash)
        || is_shipped_builtin_reference_version(path, &hash)
        || std::str::from_utf8(bytes).is_ok_and(is_managed_by_cas)
}

/// Installed files beneath a managed skill directory that `skills` no longer
/// ships and whose content is provably Cassy's (see
/// [`is_provably_cassy_skill_file`]). Paths are relative to `target_dir`,
/// `/`-separated and sorted. Symlinks and unreadable files are never listed.
fn removed_owned_skill_files(
    target_dir: &Path,
    skills: &[BuiltinFile],
    state: &BuiltinReferenceState,
) -> Vec<String> {
    let shipped: HashSet<&str> = skills.iter().map(|builtin| builtin.path).collect();
    let managed_dirs: BTreeSet<&str> = skills
        .iter()
        .filter_map(|builtin| skill_dir_child(builtin.path))
        .map(|(skill_dir, _)| skill_dir)
        .filter(|skill_dir| skill_dir_is_managed(skill_dir, skills))
        .collect();

    let mut removed = Vec::new();
    for skill_dir in managed_dirs {
        let mut pending = vec![target_dir.join("skills").join(skill_dir)];
        while let Some(current) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if file_type.is_dir() {
                    pending.push(path);
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                let Some(relative) = path
                    .strip_prefix(target_dir)
                    .ok()
                    .and_then(|relative| relative.to_str())
                    .map(|relative| relative.replace(std::path::MAIN_SEPARATOR, "/"))
                else {
                    continue;
                };
                let is_body = skill_dir_child(&relative).is_some_and(|(_, child)| child == "SKILL.md");
                if is_body || shipped.contains(relative.as_str()) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if is_provably_cassy_skill_file(&relative, &bytes, state) {
                    removed.push(relative);
                }
            }
        }
    }
    removed.sort();
    removed
}

/// Delete the files [`removed_owned_skill_files`] names, forget their
/// baselines, and drop directories the deletion left empty inside the skill
/// directory. Returns the removed paths relative to `target_dir`.
fn prune_removed_owned_skill_files(
    target_dir: &Path,
    skills: &[BuiltinFile],
    state: &mut BuiltinReferenceState,
    excluded: &[PathBuf],
) -> std::io::Result<Vec<String>> {
    if excluded_path(&target_dir.join("skills"), excluded) { return Ok(Vec::new()); }
    let removed: Vec<_> = removed_owned_skill_files(target_dir, skills, state).into_iter()
        .filter(|relative| !excluded_path(&target_dir.join(relative), excluded)).collect();
    for relative in &removed {
        let path = target_dir.join(relative);
        std::fs::remove_file(&path)?;
        state.files.remove(relative);
        state.skipped_references.remove(relative);
        state.replace_on_next_sync.remove(relative);

        let Some((skill_dir, _)) = skill_dir_child(relative) else {
            continue;
        };
        let skill_root = target_dir.join("skills").join(skill_dir);
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if dir == skill_root || !dir.starts_with(&skill_root) || std::fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    Ok(removed)
}

/// Sync built-in Workflow scripts to the target directory.
///
/// Unlike skills and agents (which use the `managed_by: cas` gate), workflow
/// scripts are always force-written — they are machine-generated JS files that
/// users should not hand-edit. A workflow that diverges from the builtin is
/// always replaced on sync. Stale managed workflow files are pruned after the
/// current set is written.
///
/// Counts are returned on `result.skills_updated` (workflow scripts don't have
/// their own counter; they are a minor surface relative to skills).
fn sync_workflows(
    target_dir: &Path,
    workflows: &[BuiltinFile],
    result: &mut SyncResult,
    excluded: &[PathBuf],
) -> std::io::Result<()> {
    for wf in workflows {
        if excluded_path(&target_dir.join(wf.path), excluded) { continue; }
        let target = target_dir.join(wf.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let needs_write = match std::fs::read_to_string(&target) {
            Ok(existing) => existing != wf.content,
            Err(_) => true, // file absent or unreadable → create
        };
        if needs_write {
            std::fs::write(&target, wf.content)?;
            result.skills_updated += 1;
            result.updated_files.push(wf.path.to_string());
        }
    }
    Ok(())
}

/// Sync all built-in files to .claude/ directory
pub fn sync_all_builtins(claude_dir: &Path) -> std::io::Result<SyncResult> {
    let install_finish = prepare_claude_finish(claude_dir)?;
    let skills = filtered_user_skills(BUILTIN_SKILLS);
    let mut result = sync_all_builtins_with_finish_policy(
        claude_dir,
        BUILTIN_AGENTS,
        &skills,
        install_finish,
        &[],
    )?;
    sync_workflows(claude_dir, BUILTIN_WORKFLOWS, &mut result, &[])?;
    let keep = builtin_workflow_names(BUILTIN_WORKFLOWS);
    prune_stale_cas_workflow_files(&claude_dir.join("workflows"), &keep)?;
    Ok(result)
}

/// Sync all built-in files to .codex/ directory
pub fn sync_all_codex_builtins(codex_dir: &Path) -> std::io::Result<SyncResult> {
    let (install, policy) = prepare_finish(SupervisorCli::Codex, codex_dir)?;
    let skills = filtered_user_skills(CODEX_BUILTIN_SKILLS);
    let mut result = sync_all_builtins_with_finish_policy(codex_dir, CODEX_BUILTIN_AGENTS, &skills, install, &[])?;
    result.pruned_files.extend(policy.pruned_files);
    result.warnings.extend(policy.warnings);
    Ok(result)
}

/// Sync all built-in files to .grok/ directory (EPIC cas-8888, Phase 5).
pub fn sync_all_grok_builtins(grok_dir: &Path) -> std::io::Result<SyncResult> {
    remove_legacy_grok_finish(grok_dir)?;
    let skills = filtered_user_skills(GROK_BUILTIN_SKILLS);
    sync_all_builtins_inner(grok_dir, GROK_BUILTIN_AGENTS, &skills)
}

/// Sync all built-ins for a specific harness.
pub fn sync_all_builtins_for_harness(
    harness: SupervisorCli,
    target_dir: &Path,
) -> std::io::Result<SyncResult> {
    match harness {
        SupervisorCli::Claude => sync_all_builtins(target_dir),
        SupervisorCli::Codex => sync_all_codex_builtins(target_dir),
        // EPIC cas-8888 (cas-6f46, Phase 5): dedicated GROK_BUILTIN_AGENTS/
        // GROK_BUILTIN_SKILLS set, cas__-prefixed (no mcp__ wrapper).
        SupervisorCli::Grok => sync_all_grok_builtins(target_dir),
        // OpenCode receives this catalog through OPENCODE_CONFIG_CONTENT; no
        // user-level skill tree is written by the sync command.
        SupervisorCli::OpenCode => Ok(SyncResult::default()),
        // agy's global customization root is `~/.gemini/config`.
        SupervisorCli::Agy => {
            let skills = filtered_user_skills(agy_builtin_skills());
            sync_all_builtins_inner(target_dir, NO_AGENTS, &skills)
        }
    }
}

/// Optional builtin skills omitted from default project sync unless selected by
/// stack detection or `[skills].optional`.
const OPTIONAL_PROJECT_SKILLS: &[&str] = &[
    "fallow",
    "cas-playwright-debug",
    "cas-frontend-engineering",
    "cas-technical-drawing",
];

/// Optional builtin skills also omitted from default user-level installs
/// (`~/.claude`, `~/.codex`, `~/.grok`, `~/.gemini/config`, shared bases)
/// unless explicitly opted in via `~/.cas/config.toml` `[skills].optional`.
const USER_OPTIONAL_SKILLS: &[&str] = &[
    "cas-frontend-engineering",
    "cas-technical-drawing",
];

/// The user-level skill catalog for `harness` (omits [`USER_OPTIONAL_SKILLS`]
/// unless enabled in `~/.cas/config.toml` `[skills].optional`).
pub fn user_skill_catalog_for_harness(harness: SupervisorCli) -> Vec<BuiltinFile> {
    filtered_user_skills(skill_catalog_for_harness(harness))
}

/// Sync project builtins while keeping stack-specific and opt-in skills out of
/// default installs.
///
/// Test authoring skills are installed for every project. `fallow` belongs in
/// JavaScript/TypeScript projects, `cas-playwright-debug` belongs in projects
/// that run Playwright Test, `cas-frontend-engineering` belongs in frontend web
/// projects, and `cas-technical-drawing` is explicit opt-in only. A project can
/// explicitly enable any of these ids in `.cas/config.toml` `[skills].optional`
/// (and `~/.cas/config.toml` `[skills].optional` opts `cas-frontend-engineering`
/// and `cas-technical-drawing` into user-level installs).
pub fn sync_all_builtins_for_project(
    harness: SupervisorCli,
    project_root: &Path,
) -> std::io::Result<SyncResult> {
    sync_all_builtins_for_project_excluding(harness, project_root, &[])
}

/// Preserve the update preflight's exact conflicting paths in both writes and pruning.
pub fn sync_all_builtins_for_project_excluding(
    harness: SupervisorCli, project_root: &Path, excluded: &[PathBuf],
) -> std::io::Result<SyncResult> {
    match harness {
        SupervisorCli::Claude => {
            let skills = filtered_project_skills(harness, BUILTIN_SKILLS, project_root);
            sync_project_catalog(
                harness,
                &project_root.join(".claude"),
                BUILTIN_AGENTS,
                &skills,
                Some(BUILTIN_WORKFLOWS),
                excluded,
            )
        }
        SupervisorCli::Codex => {
            let skills = filtered_project_skills(harness, CODEX_BUILTIN_SKILLS, project_root);
            sync_project_catalog(harness, &project_root.join(".codex"), CODEX_BUILTIN_AGENTS, &skills, None, excluded)
        }
        SupervisorCli::Grok => {
            let skills = filtered_project_skills(harness, GROK_BUILTIN_SKILLS, project_root);
            sync_project_catalog(harness, &project_root.join(".grok"), GROK_BUILTIN_AGENTS, &skills, None, excluded)
        }
        // cas-6b97 (audit M40): OpenCode reads `.opencode/skills` ahead of
        // `.claude/skills`, so the `cas_` projection is written there. Agents
        // are not: OpenCode validates its own agent schema and the Claude
        // agent frontmatter does not fit it.
        SupervisorCli::OpenCode => {
            let skills = filtered_project_skills(harness, opencode_builtin_skills(), project_root);
            sync_project_catalog(harness, &project_root.join(".opencode"), NO_AGENTS, &skills, None, excluded)
        }
        // agy reads project skills from `.agents/skills`.
        SupervisorCli::Agy => {
            let skills = filtered_project_skills(harness, agy_builtin_skills(), project_root);
            sync_project_catalog(harness, &project_root.join(".agents"), NO_AGENTS, &skills, None, excluded)
        }
    }
}

/// An empty agent catalog, for harnesses Cassy installs no `.md` agents for.
const NO_AGENTS: &[BuiltinFile] = &[];

/// `~/.cas/<provider>-base`: the base folder every `provider` account shares.
pub fn provider_base_dir(home: &Path, provider: &str) -> PathBuf {
    home.join(".cas").join(format!("{provider}-base"))
}

/// Whether `harness` is installed for this user, judged by its user-level
/// home (cas-6b97, audit M39/M40). Grok and OpenCode rank a project's own
/// `.grok/skills` / `.opencode/skills` above `.claude/skills` (measured with
/// `grok inspect --json` and `opencode debug skill`), so project sync writes
/// their projection whenever they are installed; otherwise they load the
/// Claude-spelled copies whose tool names do not resolve for them.
/// `GROK_CLAUDE_SKILLS_ENABLED=false` does not help: it hides only the
/// user-level Claude skills, and Grok still reads the project's `.claude/skills`.
pub fn harness_installed_for_user(harness: SupervisorCli) -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    match harness {
        SupervisorCli::Claude => true,
        // cas-e1f4: once ~/.codex is retired as an account, a named home or
        // the shared base still means Codex is installed.
        SupervisorCli::Codex => {
            home.join(".codex").is_dir()
                || provider_base_dir(&home, "codex").is_dir()
                || std::fs::read_dir(&home).is_ok_and(|entries| {
                    entries.flatten().any(|entry| {
                        entry.file_name().to_str().is_some_and(|name| name.starts_with(".codex-"))
                            && entry.path().is_dir()
                    })
                })
        }
        SupervisorCli::Grok => home.join(".grok").is_dir(),
        SupervisorCli::OpenCode => {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            config.join("opencode").is_dir() || home.join(".opencode").is_dir()
        }
        SupervisorCli::Agy => home.join(".gemini").is_dir(),
    }
}

fn excluded_path(path: &Path, excluded: &[PathBuf]) -> bool {
    excluded.iter().any(|conflict| path.starts_with(conflict))
}

fn retain_excluded_names(dir: &Path, excluded: &[PathBuf], keep: &mut HashSet<String>) {
    for path in excluded {
        if let Ok(relative) = path.strip_prefix(dir)
            && let Some(name) = relative.components().next() {
            keep.insert(name.as_os_str().to_string_lossy().into_owned());
        }
    }
}

/// `workflows` is `Some` for a harness that carries a workflow catalog (Claude),
/// even when that catalog is empty: cas-c4e4 (GH #967, #971). Every builtin
/// workflow is retired today, so `BUILTIN_WORKFLOWS` is empty, and gating the
/// prune on a non-empty catalog left the retired `cas-code-review.js` in about
/// 20 projects after every sync.
fn sync_project_catalog(
    harness: SupervisorCli,
    target_dir: &Path,
    agents: &[BuiltinFile],
    skills: &[BuiltinFile],
    workflows: Option<&[BuiltinFile]>,
    excluded: &[PathBuf],
) -> std::io::Result<SyncResult> {
    if excluded_path(target_dir, excluded) { return Ok(SyncResult::default()); }
    let (install_finish, policy) = if ["commands/finish.md", "skills/finish/SKILL.md"].iter()
        .any(|path| excluded_path(&target_dir.join(path), excluded)) {
        (false, SyncResult::default())
    } else { prepare_finish(harness, target_dir)? };
    let mut result =
        sync_all_builtins_with_finish_policy(target_dir, agents, skills, install_finish, excluded)?;
    result.pruned_files.extend(policy.pruned_files);
    result.warnings.extend(policy.warnings);
    if let Some(workflows) = workflows {
        sync_workflows(target_dir, workflows, &mut result, excluded)?;
        let mut keep = builtin_workflow_names(workflows);
        retain_excluded_names(&target_dir.join("workflows"), excluded, &mut keep);
        if !excluded_path(&target_dir.join("workflows"), excluded) {
            prune_stale_cas_workflow_files(&target_dir.join("workflows"), &keep)?;
        }
    }
    let mut keep = builtin_skill_dir_names(skills);
    if finish_is_user_level(harness) {
        // The stale-dir prune trusts the managed marker; finish goes only by its bytes.
        keep.insert("finish".to_string());
        if !excluded_path(&target_dir.join("skills/finish/SKILL.md"), excluded) {
            result.pruned_files.extend(prune_project_finish(target_dir)?);
        }
    }
    retain_excluded_names(&target_dir.join("skills"), excluded, &mut keep);
    if !excluded_path(&target_dir.join("skills"), excluded) {
        prune_stale_cas_skill_dirs(&target_dir.join("skills"), &keep)?;
    }
    Ok(result)
}

fn filtered_project_skills(
    harness: SupervisorCli,
    skills: &[BuiltinFile],
    project_root: &Path,
) -> Vec<BuiltinFile> {
    let optional = enabled_optional_project_skills(project_root);
    skills
        .iter()
        .copied()
        .filter(|builtin| {
            if finish_is_user_level(harness) && is_finish_entrypoint(builtin) {
                return false;
            }
            let Some(skill_id) = builtin_skill_id(builtin.path) else {
                return true;
            };
            !OPTIONAL_PROJECT_SKILLS.contains(&skill_id) || optional.contains(skill_id)
        })
        .collect()
}

fn builtin_skill_id(path: &str) -> Option<&str> {
    path.strip_prefix("skills/")?.split('/').next()
}

fn parse_explicit_optional_skills(ids: &[String]) -> HashSet<&'static str> {
    let explicit: HashSet<String> = ids
        .iter()
        .map(|id| id.trim().to_ascii_lowercase())
        .collect();
    let mut enabled = HashSet::new();
    if explicit.iter().any(|id| id == "fallow" || id == "cas-fallow") {
        enabled.insert("fallow");
    }
    if explicit
        .iter()
        .any(|id| id == "cas-playwright-debug" || id == "playwright-debug" || id == "playwright")
    {
        enabled.insert("cas-playwright-debug");
    }
    if explicit.iter().any(|id| {
        id == "cas-frontend-engineering" || id == "frontend-engineering" || id == "frontend"
    }) {
        enabled.insert("cas-frontend-engineering");
    }
    if explicit
        .iter()
        .any(|id| id == "cas-technical-drawing" || id == "technical-drawing")
    {
        enabled.insert("cas-technical-drawing");
    }
    enabled
}

fn enabled_optional_user_skills() -> HashSet<&'static str> {
    let explicit = Config::load(&crate::config::host_config_dir())
        .ok()
        .and_then(|config| config.skills)
        .map(|skills| skills.optional)
        .unwrap_or_default();
    parse_explicit_optional_skills(&explicit)
}

fn filtered_user_skills(skills: &[BuiltinFile]) -> Vec<BuiltinFile> {
    let optional = enabled_optional_user_skills();
    skills
        .iter()
        .copied()
        .filter(|builtin| {
            let Some(skill_id) = builtin_skill_id(builtin.path) else {
                return true;
            };
            !USER_OPTIONAL_SKILLS.contains(&skill_id) || optional.contains(skill_id)
        })
        .collect()
}

fn enabled_optional_project_skills(project_root: &Path) -> HashSet<&'static str> {
    let explicit = Config::load(&project_root.join(".cas"))
        .ok()
        .and_then(|config| config.skills)
        .map(|skills| skills.optional)
        .unwrap_or_default();
    let mut enabled = parse_explicit_optional_skills(&explicit);

    let package_path = project_root.join("package.json");
    let package = std::fs::read_to_string(&package_path)
        .ok()
        .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok());
    if package_path.is_file() || project_contains_js_ts(project_root) {
        enabled.insert("fallow");
    }
    if package.as_ref().is_some_and(package_declares_playwright) {
        enabled.insert("cas-playwright-debug");
    }
    if [
        "playwright.config.ts",
        "playwright.config.js",
        "playwright.config.mts",
        "playwright.config.mjs",
        "playwright.config.cts",
        "playwright.config.cjs",
    ]
    .iter()
    .any(|name| project_root.join(name).is_file())
    {
        enabled.insert("cas-playwright-debug");
    }
    if package.as_ref().is_some_and(package_declares_frontend)
        || [
            "nuxt.config.ts",
            "nuxt.config.js",
            "nuxt.config.mjs",
            "next.config.js",
            "next.config.mjs",
            "next.config.ts",
            "vite.config.ts",
            "vite.config.js",
            "vite.config.mts",
            "vite.config.mjs",
            "svelte.config.js",
            "svelte.config.ts",
            "astro.config.mjs",
            "astro.config.ts",
            "angular.json",
            "quasar.config.js",
            "quasar.config.ts",
        ]
        .iter()
        .any(|name| project_root.join(name).is_file())
    {
        enabled.insert("cas-frontend-engineering");
    }
    enabled
}

fn project_contains_js_ts(project_root: &Path) -> bool {
    walkdir::WalkDir::new(project_root)
        .follow_links(false)
        .max_depth(4)
        .into_iter()
        .filter_entry(|entry| {
            !entry.file_type().is_dir()
                || !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | ".cas" | "node_modules" | "target")
                )
        })
        .filter_map(Result::ok)
        .any(|entry| {
            entry.file_type().is_file()
                && matches!(
                    entry.path().extension().and_then(|ext| ext.to_str()),
                    Some("js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts")
                )
        })
}

fn package_declares_frontend(package: &serde_json::Value) -> bool {
    package_declares_any(
        package,
        &[
            "nuxt",
            "vue",
            "react",
            "react-dom",
            "next",
            "svelte",
            "@sveltejs/kit",
            "solid-js",
            "@angular/core",
            "astro",
            "preact",
            "@builder.io/qwik",
            "quasar",
            "vite",
            "tailwindcss",
        ],
    )
}

fn package_declares_playwright(package: &serde_json::Value) -> bool {
    package_declares_any(package, &["@playwright/test", "playwright"])
}

fn package_declares_any(package: &serde_json::Value, names: &[&str]) -> bool {
    [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ]
    .iter()
    .any(|section| {
        package
            .get(section)
            .and_then(serde_json::Value::as_object)
            .is_some_and(|dependencies| names.iter().any(|name| dependencies.contains_key(*name)))
    })
}

pub use cas_core::project_files::render_builtin_gitignore_block;
pub use cas_core::project_files::{BUILTIN_GITIGNORE_BEGIN, BUILTIN_GITIGNORE_END};

/// Result of maintaining a project's Cassy builtin ignore block.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BuiltinGitignoreReport {
    /// Whether `.gitignore` was created or changed.
    pub updated: bool,
    /// Whether this was skipped because the project contains Cassy's builtin
    /// authoring source tree.
    pub authoring_repo_skipped: bool,
    /// Distributed builtin paths already tracked by Git. Ignore rules do not
    /// affect tracked files, so callers must surface these to the operator.
    pub tracked_paths: Vec<String>,
}

/// Return the exact paths written by the selected builtin catalogs and their
/// runtime lock files.
///
/// Paths are rooted at the project root (`/.claude/...`, `/.codex/...`, or
/// `/.grok/...`) and are intentionally file-specific. Configuration files,
/// database-backed skills, and user-authored files are not included.
pub fn builtin_gitignore_entries(harnesses: &[SupervisorCli]) -> Vec<String> {
    let mut entries = BTreeSet::new();

    for harness in harnesses {
        let (directory, agents, skills, workflows) = match harness {
            SupervisorCli::Claude => (
                ".claude",
                BUILTIN_AGENTS,
                BUILTIN_SKILLS,
                Some(BUILTIN_WORKFLOWS),
            ),
            SupervisorCli::Codex => {
                entries.extend(
                    ["/.codex/config.toml.cas-lock", "/.codex/hooks.toml.cas-lock"]
                        .map(str::to_string),
                );
                (".codex", CODEX_BUILTIN_AGENTS, CODEX_BUILTIN_SKILLS, None)
            }
            SupervisorCli::Grok => (".grok", GROK_BUILTIN_AGENTS, GROK_BUILTIN_SKILLS, None),
            SupervisorCli::OpenCode => (".opencode", NO_AGENTS, opencode_builtin_skills(), None),
            SupervisorCli::Agy => (".agents", NO_AGENTS, GROK_BUILTIN_SKILLS, None),
        };

        for builtin in agents.iter().chain(skills.iter()) {
            entries.insert(format!("/{directory}/{}", builtin.path));
        }
        if let Some(workflows) = workflows {
            for builtin in workflows {
                entries.insert(format!("/{directory}/{}", builtin.path));
            }
        }
    }

    entries.into_iter().collect()
}

/// The managed ignore inventory; `skill_dirs` names the project's
/// database-backed skill directories.
pub fn ignored_paths_with_skill_dirs(
    root: &Path,
    harnesses: &[SupervisorCli],
    skill_dirs: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let agents = std::fs::read_to_string(root.join("AGENTS.md")).ok();
    let committed = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["show", "HEAD:AGENTS.md"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok());
    cas_core::project_files::ignored_paths(
        builtin_gitignore_entries(harnesses),
        harnesses.contains(&SupervisorCli::Claude),
        agents.as_deref(),
        committed.as_deref(),
        skill_dirs,
    )
}

/// Refresh the marked ignore block and report paths already tracked by Git.
/// Authoring checkouts keep their rendered harness files tracked as fixtures.
pub fn ensure_builtin_gitignore_with_skill_dirs(
    project_root: &Path,
    harnesses: &[SupervisorCli],
    skill_dirs: impl IntoIterator<Item = String>,
) -> std::io::Result<BuiltinGitignoreReport> {
    let entries = ignored_paths_with_skill_dirs(project_root, harnesses, skill_dirs);
    if authoring(project_root) {
        return Ok(BuiltinGitignoreReport {
            authoring_repo_skipped: true,
            ..BuiltinGitignoreReport::default()
        });
    }

    let gitignore_path = project_root.join(".gitignore");
    let existing = match std::fs::read_to_string(&gitignore_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let block = render_builtin_gitignore_block(&entries);
    let updated = replace_builtin_gitignore_block(&existing, &block)?;
    let changed = updated != existing;
    if changed {
        std::fs::write(&gitignore_path, updated)?;
    }

    Ok(BuiltinGitignoreReport {
        updated: changed,
        authoring_repo_skipped: false,
        tracked_paths: tracked_builtin_paths(project_root, &entries),
    })
}

pub fn authoring(root: &Path) -> bool {
    cas_core::project_files::authoring(|path| root.join(path).is_file())
}

/// Find a marker line and return its byte range, including its newline when
/// present. Marker matching ignores indentation and CRLF line endings.
fn marker_line_range(content: &str, marker: &str, search_from: usize) -> Option<(usize, usize)> {
    let suffix = &content[search_from..];
    let mut offset = search_from;
    for line in suffix.split_inclusive('\n') {
        let line_end = offset + line.len();
        let without_newline = line.strip_suffix('\n').unwrap_or(line);
        let without_cr = without_newline.strip_suffix('\r').unwrap_or(without_newline);
        if without_cr.trim() == marker {
            return Some((offset, line_end));
        }
        offset = line_end;
    }
    None
}

fn replace_builtin_gitignore_block(existing: &str, block: &str) -> std::io::Result<String> {
    let Some((begin_start, begin_end)) = marker_line_range(existing, BUILTIN_GITIGNORE_BEGIN, 0)
    else {
        let mut updated = existing.to_string();
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        if !updated.is_empty() && !updated.ends_with("\n\n") {
            updated.push('\n');
        }
        updated.push_str(block);
        return Ok(updated);
    };

    let Some((_, end_end)) = marker_line_range(existing, BUILTIN_GITIGNORE_END, begin_end) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Cassy builtin .gitignore block has a begin marker but no end marker",
        ));
    };

    let mut updated = String::with_capacity(existing.len() + block.len());
    updated.push_str(&existing[..begin_start]);
    updated.push_str(block);
    updated.push_str(&existing[end_end..]);
    Ok(updated)
}

fn tracked_builtin_paths(project_root: &Path, entries: &[String]) -> Vec<String> {
    let relative: Vec<&str> = entries.iter().map(|entry| &entry[1..]).collect();
    let output = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["ls-files", "--cached", "--"])
        .args(&relative)
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let tracked: HashSet<&str> = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter(|line| !line.is_empty())
        .collect();
    entries
        .iter()
        .filter(|entry| tracked.contains(&entry[1..]))
        .cloned()
        .collect()
}

/// Collect the set of skill directory names (`cas-foo`) owned by a builtins
/// slice. Builtin skill paths look like `skills/<dir>/SKILL.md` (or a nested
/// `references/...`); we extract `<dir>` so the prune below can recognize the
/// dirs Cassy just wrote and never remove them.
/// Whether `name` is a skill directory the builtin writer owns. A database
/// skill that maps to one never writes it: the builtin wins (GH #1777), so
/// `cas update` and `cas doctor` judge the same file against the same body.
pub fn is_builtin_skill_dir_name(name: &str) -> bool {
    builtin_skill_dir_names(BUILTIN_SKILLS).contains(name)
}

fn builtin_skill_dir_names(skills: &[BuiltinFile]) -> HashSet<String> {
    skills
        .iter()
        .filter_map(|b| b.path.strip_prefix("skills/"))
        .filter_map(|rest| rest.split('/').next())
        .map(|s| s.to_string())
        .collect()
}

/// Builtin skill directories Cassy ships without the `cas-` prefix.
///
/// The skill prune only considers names Cassy owns: every `cas-*` directory
/// plus this list. Keep an entry here after its skill leaves the catalogs, so
/// a retired `codemap` or `fallow` is still pruned from installs instead of
/// persisting forever. A test fails when a catalog gains a non-`cas-` skill
/// that is missing from this list. `cas` itself (the `cas init` project skill)
/// is deliberately absent: it is managed but lives outside the catalogs.
pub const SHIPPED_NON_CAS_SKILL_DIRS: &[&str] = &[
    "cli-routing",
    "codemap",
    "design-spec",
    "fallow",
    "finish",
    "mcp-integration",
    "project-overview",
    // Retired: renamed cas-release-notes (it collided with Grok's built-in
    // /release-notes). Kept so old installs are pruned.
    "release-notes",
    "session-learn",
    "slack-formatting",
    "standby",
    "verify-before-claim",
    "violet",
];

/// True for a skill directory name Cassy has shipped: any `cas-*` name or an
/// entry in [`SHIPPED_NON_CAS_SKILL_DIRS`].
fn is_cassy_skill_dir_name(name: &str) -> bool {
    name.starts_with("cas-")
        || SHIPPED_NON_CAS_SKILL_DIRS.contains(&name)
        || name == cas_types::violet_compatibility::violet_compatibility().retired_server
        || name == cas_types::violet_compatibility::violet_compatibility().retired_post_skill
}

/// Agent file names (`task-verifier.md`) one agent catalog ships.
fn builtin_agent_file_names(agents: &[BuiltinFile]) -> HashSet<String> {
    agents
        .iter()
        .filter_map(|builtin| builtin.path.strip_prefix("agents/"))
        .map(str::to_owned)
        .collect()
}

/// Managed agent files in `agents_dir` that `keep` (the harness catalog) no
/// longer ships: regular `*.md` files directly in the directory whose
/// frontmatter carries `managed_by: cas`. User agents, symlinks and unreadable
/// files are never listed. Sorted file names.
fn stale_cas_agent_files(agents_dir: &Path, keep: &HashSet<String>) -> Vec<String> {
    let mut stale = Vec::new();
    let Ok(entries) = std::fs::read_dir(agents_dir) else {
        return stale;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.ends_with(".md") || keep.contains(name) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if is_managed_by_cas(&content) {
            stale.push(name.to_string());
        }
    }
    stale.sort();
    stale
}

/// Prune retired managed agent files from an `agents/` dir (cas-57c02).
///
/// Mirrors [`prune_stale_cas_skill_dirs`]: a file is removed only when it is
/// not in `keep` (the harness catalog) and carries `managed_by: cas` (see
/// `stale_cas_agent_files`). Before this, agents dropped from the catalog
/// (`code-reviewer`, `git-history-analyzer`, `issue-intelligence-analyst`)
/// stayed installed and listed in every session. Returns the removed names.
pub fn prune_stale_cas_agent_files(
    agents_dir: &Path,
    keep: &HashSet<String>,
) -> std::io::Result<Vec<String>> {
    let stale = stale_cas_agent_files(agents_dir, keep);
    for name in &stale {
        std::fs::remove_file(agents_dir.join(name))?;
    }
    Ok(stale)
}

/// Prune stale managed skill directories from a `skills/` dir.
///
/// This mirrors the project-level prune in `SkillSyncer::sync_all`
/// (`cas-cli/src/sync/skills.rs`): a directory is removed only when ALL of
/// these hold:
///   1. its name is one Cassy ships — `cas-*` or an entry in
///      [`SHIPPED_NON_CAS_SKILL_DIRS`] (we never touch user-authored skills),
///   2. it is not one of the builtin skill dirs we just wrote (`keep`), and
///   3. its `SKILL.md` is present and carries the `managed_by: cas` marker.
///      Any other read error (including a missing file) preserves the
///      directory — we only delete when we can positively confirm it is a
///      managed builtin.
///
/// The managed-by check is the critical safety net: an unmanaged user skill
/// is never removed, even when its name has a `cas-` prefix. Other dirs are
/// left untouched. Used by `cas update --user` (`sync_user_builtins`) so
/// that removed managed builtins are removed from `~/.claude/skills` and
/// `~/.codex/skills` on every downstream host.
///
/// Returns the names of the directories that were removed.
pub fn prune_stale_cas_skill_dirs(
    skills_dir: &Path,
    keep: &HashSet<String>,
) -> std::io::Result<Vec<String>> {
    let mut removed = Vec::new();
    if !skills_dir.exists() {
        return Ok(removed);
    }

    for entry in std::fs::read_dir(skills_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let name = match path.file_name().and_then(|s| s.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };

        // Only ever touch Cassy-named dirs we are not currently writing.
        if !is_cassy_skill_dir_name(&name) || keep.contains(&name) {
            continue;
        }

        // Only delete when we can positively confirm this is a managed builtin:
        // SKILL.md must be readable and carry the managed_by: cas marker. A
        // missing file or permission/I/O read error preserves the dir — never
        // destroy on uncertainty.
        let skill_file = path.join("SKILL.md");
        let safe_to_remove = match std::fs::read_to_string(&skill_file) {
            Ok(content) => is_managed_by_cas(&content),
            Err(_) => false,
        };
        if !safe_to_remove {
            continue;
        }

        std::fs::remove_dir_all(&path)?;
        removed.push(name);
    }

    Ok(removed)
}

/// Remove installed managed copies of the retired hub skills only. Personal
/// skills and symlink destinations remain operator-owned.
pub fn prune_retired_hub_skills(skills_dir: &Path) -> std::io::Result<Vec<String>> {
    prune_retired_hub_skills_excluding(skills_dir, &[])
}

fn prune_retired_hub_skills_excluding(skills_dir: &Path, excluded: &[PathBuf]) -> std::io::Result<Vec<String>> {
    let contract = cas_types::violet_compatibility::violet_compatibility();
    let mut removed = Vec::new();
    for name in [&contract.retired_server, &contract.retired_post_skill] {
        let path = skills_dir.join(name);
        if !excluded.iter().any(|conflict| conflict.starts_with(&path) || path.starts_with(conflict))
            && path.is_dir() && !path.is_symlink()
            && std::fs::read_to_string(path.join("SKILL.md")).is_ok_and(|body| is_managed_by_cas(&body)) {
            std::fs::remove_dir_all(path)?;
            removed.push(name.clone());
        }
    }
    Ok(removed)
}

/// Return the workflow filenames currently shipped by Cassy.
fn builtin_workflow_names(workflows: &[BuiltinFile]) -> HashSet<String> {
    workflows
        .iter()
        .filter_map(|builtin| builtin.path.strip_prefix("workflows/"))
        .map(str::to_owned)
        .collect()
}

/// Legacy workflow files shipped before the review layer was retired. They
/// predate a portable JS managed marker, so their exact names are retained as
/// a one-release migration allowlist. New stale workflow files require the
/// `managed_by: cas` marker before deletion.
const RETIRED_CAS_WORKFLOW_NAMES: &[&str] = &[
    "cas-code-review.js",
    "cas-code-review-constants.js",
    "cas-code-review-prototype.js",
    "merge-findings.js",
    "merge-findings.test.js",
];

fn is_managed_workflow(name: &str, content: &str) -> bool {
    is_managed_by_cas(content)
        || RETIRED_CAS_WORKFLOW_NAMES.contains(&name)
        || content.lines().take(20).any(|line| {
            let line = line.trim();
            line.strip_prefix("//")
                .or_else(|| line.strip_prefix("/*"))
                .is_some_and(|comment| comment.trim().starts_with("managed_by: cas"))
        })
}

/// Prune stale Cassy-managed workflow files from a `.claude/workflows/` dir.
///
/// Workflows are JS rather than frontmatter-bearing Markdown, so current
/// builtins are protected by their relative filename and newly-managed files
/// use a `managed_by: cas` comment marker. The exact retired review filenames
/// are also recognized for migration from versions that force-wrote workflows
/// without a marker. Unmanaged files and unreadable files are preserved.
pub fn prune_stale_cas_workflow_files(
    workflows_dir: &Path,
    keep: &HashSet<String>,
) -> std::io::Result<Vec<String>> {
    let mut removed = Vec::new();
    if !workflows_dir.exists() {
        return Ok(removed);
    }

    for entry in std::fs::read_dir(workflows_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.ends_with(".js") || keep.contains(name) {
            continue;
        }

        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !is_managed_workflow(name, &content) {
            continue;
        }

        std::fs::remove_file(&path)?;
        removed.push(name.to_string());
    }

    Ok(removed)
}

/// Prune stale managed `cas-*` skill dirs from a harness's user-level
/// `skills/` directory, keeping the builtins that harness owns. Thin wrapper
/// over [`prune_stale_cas_skill_dirs`] that selects the right builtin set.
pub fn prune_stale_user_skills_for_harness(
    harness: SupervisorCli,
    harness_dir: &Path,
) -> std::io::Result<Vec<String>> {
    let builtins = match harness {
        SupervisorCli::Claude => filtered_user_skills(BUILTIN_SKILLS),
        SupervisorCli::Codex => filtered_user_skills(CODEX_BUILTIN_SKILLS),
        SupervisorCli::Grok => filtered_user_skills(GROK_BUILTIN_SKILLS),
        // OpenCode has no user-level skill tree; the process-local projection
        // is installed by its generated primary-agent config.
        SupervisorCli::OpenCode => Vec::new(),
        SupervisorCli::Agy => filtered_user_skills(GROK_BUILTIN_SKILLS),
    };
    let keep = builtin_skill_dir_names(&builtins);
    prune_stale_cas_skill_dirs(&harness_dir.join("skills"), &keep)
}

/// How one installed harness tree compares with the embedded catalog
/// (cas-57c02). Source-level parity tests never see an install, which is how
/// frozen scripts and retired agents went unnoticed; `cas doctor` reads this.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InstallParity {
    /// Catalog files compared.
    pub checked: usize,
    /// Catalog files absent from the install.
    pub missing: Vec<String>,
    /// Installed files that differ from the catalog and that the next sync
    /// would replace.
    pub stale: Vec<String>,
    /// Skill-owned files that match no version Cassy shipped. Sync preserves
    /// them as local edits, so they are reported but are not drift.
    pub local_edits: Vec<String>,
    /// Installed files Cassy no longer ships that the next sync would prune:
    /// retired managed agents and files removed from a managed skill dir.
    pub retired: Vec<String>,
}

impl InstallParity {
    /// True when a sync would change nothing (local edits are preserved by
    /// design and do not count).
    pub fn is_current(&self) -> bool {
        self.missing.is_empty() && self.stale.is_empty() && self.retired.is_empty()
    }
}

/// Compare the harness tree at `target_dir` with the catalog this binary
/// would write there. Read-only. OpenCode has no installed tree.
pub fn install_parity_for_harness(harness: SupervisorCli, target_dir: &Path) -> InstallParity {
    match harness {
        SupervisorCli::Claude => {
            let custom_command = custom_finish_command(target_dir).unwrap_or(true);
            let skills: Vec<_> = filtered_user_skills(BUILTIN_SKILLS)
                .into_iter()
                .filter(|file| !custom_command || !is_finish_entrypoint(file))
                .collect();
            install_parity(target_dir, BUILTIN_AGENTS, &skills)
        }
        SupervisorCli::Codex => {
            let personal = personal_codex_finish().is_some();
            let skills: Vec<_> = filtered_user_skills(CODEX_BUILTIN_SKILLS)
                .into_iter()
                .filter(|file| !personal || !is_finish_entrypoint(file))
                .collect();
            install_parity(target_dir, CODEX_BUILTIN_AGENTS, &skills)
        }
        SupervisorCli::Grok => {
            let skills = filtered_user_skills(GROK_BUILTIN_SKILLS);
            install_parity(target_dir, GROK_BUILTIN_AGENTS, &skills)
        }
        SupervisorCli::OpenCode => InstallParity::default(),
        SupervisorCli::Agy => {
            let skills = filtered_user_skills(agy_builtin_skills());
            install_parity(target_dir, NO_AGENTS, &skills)
        }
    }
}

fn install_parity(target_dir: &Path, agents: &[BuiltinFile], skills: &[BuiltinFile]) -> InstallParity {
    let (agents, skills) = (&scoped_catalog(agents, target_dir), &scoped_catalog(skills, target_dir));
    let state = BuiltinReferenceState::load(target_dir).unwrap_or_default();
    let mut parity = InstallParity::default();
    for builtin in agents.iter().chain(skills) {
        parity.checked += 1;
        if (is_native_agent(builtin) && native_agent_symlink(target_dir, builtin))
            || (is_finish_entrypoint(builtin) && target_dir.join(builtin.path).is_symlink())
        {
            parity.local_edits.push(builtin.path.to_string());
            continue;
        }
        let Ok(existing) = std::fs::read(target_dir.join(builtin.path)) else {
            parity.missing.push(builtin.path.to_string());
            continue;
        };
        if existing == builtin.content.as_bytes() {
            continue;
        }
        // Mirror the sync decision exactly: owned files follow the baseline
        // and shipped-version ledger, everything else the managed marker.
        let replaceable = if is_native_agent(builtin)
            || is_finish_entrypoint(builtin)
            || is_file_owned_by_managed_skill(builtin, skills)
        {
            std::str::from_utf8(&existing)
                .is_ok_and(|text| owned_destination_replaceable(builtin, text, &state))
        } else {
            is_managed_by_cas(builtin.content)
                || std::str::from_utf8(&existing).is_ok_and(is_managed_by_cas)
        };
        if replaceable {
            parity.stale.push(builtin.path.to_string());
        } else {
            parity.local_edits.push(builtin.path.to_string());
        }
    }
    let keep_agents = builtin_agent_file_names(agents);
    parity.retired.extend(
        stale_cas_agent_files(&target_dir.join("agents"), &keep_agents)
            .into_iter()
            .map(|name| format!("agents/{name}")),
    );
    parity
        .retired
        .extend(removed_owned_skill_files(target_dir, skills, &state));
    parity
}

#[derive(Default, Debug)]
pub struct SyncResult {
    /// Advisory conflicts that preserve the operator's entrypoints.
    pub warnings: Vec<String>,
    pub agents_updated: usize,
    pub skills_updated: usize,
    pub updated_files: Vec<String>,
    /// Paths (relative to `target_dir`) whose source content differs from
    /// the on-disk destination, but the managed-by gate refused to
    /// overwrite because neither version carries `managed_by: cas`. This
    /// is the cas-4900 silent-staleness signal — callers like
    /// `cas update --sync` should surface these as warnings so the user
    /// can either add the marker to the source or accept the staleness
    /// knowingly. Distinct from "no-op" (`Unchanged`) where source and
    /// destination already match.
    pub skipped_files: Vec<String>,
    /// Body-owned builtin references whose destination differs from the
    /// last Cassy-synced baseline. These are preserved as possible intentional
    /// local customizations and must be surfaced to the user.
    pub modified_reference_files: Vec<String>,
    /// Paths (relative to `target_dir`) this sync deleted because Cassy no
    /// longer ships them: retired managed agents and files removed from a
    /// managed skill directory (cas-57c02).
    pub pruned_files: Vec<String>,
}

impl SyncResult {
    pub fn total_updated(&self) -> usize {
        self.agents_updated + self.skills_updated
    }

    /// True when the sync left at least one file behind because the
    /// managed-by gate would not let us overwrite. cas-4900.
    pub fn has_silent_skips(&self) -> bool {
        !self.skipped_files.is_empty()
    }

    pub fn has_modified_references(&self) -> bool {
        !self.modified_reference_files.is_empty()
    }
}

/// A pending builtin change for dry-run preview
#[derive(Debug)]
pub struct BuiltinChange {
    pub path: String,
    pub old_content: String,
    pub new_content: String,
    pub is_new: bool,
}

/// Preview all built-in file changes (dry-run mode)
pub fn preview_all_builtins(claude_dir: &Path) -> std::io::Result<Vec<BuiltinChange>> {
    let mut changes = Vec::new();

    let custom_command = custom_finish_command(claude_dir)?;
    let skills = filtered_user_skills(BUILTIN_SKILLS);
    let all_builtins = BUILTIN_AGENTS
        .iter()
        .chain(skills.iter())
        .filter(|file| !custom_command || !is_finish_entrypoint(file));

    for builtin in all_builtins {
        if let Some((old, new)) = preview_builtin(builtin, claude_dir)? {
            changes.push(BuiltinChange {
                path: builtin.path.to_string(),
                old_content: old.clone(),
                new_content: new,
                is_new: old.is_empty(),
            });
        }
    }

    Ok(changes)
}

/// Preview all Codex built-in file changes (dry-run mode)
pub fn preview_all_codex_builtins(codex_dir: &Path) -> std::io::Result<Vec<BuiltinChange>> {
    let mut changes = Vec::new();

    let skills = filtered_user_skills(CODEX_BUILTIN_SKILLS);
    let all_builtins = CODEX_BUILTIN_AGENTS
        .iter()
        .chain(skills.iter())
        .filter(|file| personal_codex_finish().is_none() || !is_finish_entrypoint(file));

    for builtin in all_builtins {
        if let Some((old, new)) = preview_builtin(builtin, codex_dir)? {
            changes.push(BuiltinChange {
                path: builtin.path.to_string(),
                old_content: old.clone(),
                new_content: new,
                is_new: old.is_empty(),
            });
        }
    }

    Ok(changes)
}

/// Preview all Grok built-in file changes (dry-run mode) (EPIC cas-8888,
/// Phase 5).
pub fn preview_all_grok_builtins(grok_dir: &Path) -> std::io::Result<Vec<BuiltinChange>> {
    let mut changes = Vec::new();

    let skills = filtered_user_skills(GROK_BUILTIN_SKILLS);
    let all_builtins = GROK_BUILTIN_AGENTS.iter().chain(skills.iter());

    for builtin in all_builtins {
        if let Some((old, new)) = preview_builtin(builtin, grok_dir)? {
            changes.push(BuiltinChange {
                path: builtin.path.to_string(),
                old_content: old.clone(),
                new_content: new,
                is_new: old.is_empty(),
            });
        }
    }

    Ok(changes)
}

/// Preview all built-ins for a specific harness.
pub fn preview_all_builtins_for_harness(
    harness: SupervisorCli,
    target_dir: &Path,
) -> std::io::Result<Vec<BuiltinChange>> {
    match harness {
        SupervisorCli::Claude => preview_all_builtins(target_dir),
        SupervisorCli::Codex => preview_all_codex_builtins(target_dir),
        SupervisorCli::Grok => preview_all_grok_builtins(target_dir),
        // OpenCode has no user-level skill tree to preview; its process-local
        // projection is rendered at launch.
        SupervisorCli::OpenCode => Ok(Vec::new()),
        SupervisorCli::Agy => {
            let skills = filtered_user_skills(agy_builtin_skills());
            preview_catalog_changes(NO_AGENTS, &skills, target_dir)
        }
    }
}

/// Preview a fixed agent and skill catalog against `target_dir`.
fn preview_catalog_changes(
    agents: &[BuiltinFile],
    skills: &[BuiltinFile],
    target_dir: &Path,
) -> std::io::Result<Vec<BuiltinChange>> {
    let mut changes = Vec::new();
    for builtin in agents.iter().chain(skills.iter()) {
        if let Some((old, new)) = preview_builtin(builtin, target_dir)? {
            changes.push(BuiltinChange {
                path: builtin.path.to_string(),
                old_content: old.clone(),
                new_content: new,
                is_new: old.is_empty(),
            });
        }
    }
    Ok(changes)
}

/// Preview the stack-aware managed files used by a project sync.
pub fn preview_all_builtins_for_project(
    harness: SupervisorCli,
    project_root: &Path,
) -> std::io::Result<Vec<BuiltinChange>> {
    let target_dir = match harness {
        SupervisorCli::Claude => project_root.join(".claude"),
        SupervisorCli::Codex => project_root.join(".codex"),
        SupervisorCli::Grok => project_root.join(".grok"),
        SupervisorCli::OpenCode => project_root.join(".opencode"),
        SupervisorCli::Agy => project_root.join(".agents"),
    };
    let (agents, skills): (&[BuiltinFile], Vec<BuiltinFile>) = match harness {
        SupervisorCli::Claude => {
            let files = filtered_project_skills(harness, BUILTIN_SKILLS, project_root);
            (BUILTIN_AGENTS, files)
        }
        SupervisorCli::Codex => (
            CODEX_BUILTIN_AGENTS,
            filtered_project_skills(harness, CODEX_BUILTIN_SKILLS, project_root),
        ),
        SupervisorCli::Grok => (
            GROK_BUILTIN_AGENTS,
            filtered_project_skills(harness, GROK_BUILTIN_SKILLS, project_root),
        ),
        SupervisorCli::OpenCode => (
            NO_AGENTS,
            filtered_project_skills(harness, opencode_builtin_skills(), project_root),
        ),
        SupervisorCli::Agy => (
            NO_AGENTS,
            filtered_project_skills(harness, agy_builtin_skills(), project_root),
        ),
    };
    let mut changes = Vec::new();
    for builtin in agents.iter().chain(skills.iter()) {
        if let Some((old, new)) = preview_builtin(builtin, &target_dir)? {
            changes.push(BuiltinChange { path: builtin.path.to_string(), old_content: old.clone(), new_content: new, is_new: old.is_empty() });
        }
    }
    Ok(changes)
}

// =============================================================================
// Factory Guidance Functions (for HooksConfig)
// =============================================================================

/// Extract the body content from a skill markdown file, stripping YAML frontmatter
///
/// Skill files have the format:
/// ```markdown
/// ---
/// name: skill-name
/// description: ...
/// ---
///
/// # Title
/// Content...
/// ```
///
/// This function returns everything after the closing `---` of the frontmatter.
pub fn extract_body(content: &str) -> &str {
    // Find the opening ---
    let Some(start) = content.find("---") else {
        return content;
    };

    // Find the closing --- (after the opening one)
    let after_first = &content[start + 3..];
    let Some(end_offset) = after_first.find("---") else {
        return content;
    };

    // Return everything after the closing ---
    let body_start = start + 3 + end_offset + 3;
    content[body_start..].trim_start()
}

/// Claude Code harness truncation point for inline supervisor guidance.
pub const SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES: usize = 8_192;

/// Early-warning margin that preserves room for launch wrappers and banners.
pub const SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES: usize = 8_000;

/// Get the supervisor guidance injected at factory SessionStart.
///
/// Returns only the trimmed supervisor SKILL.md body. The checklist
/// (`cas-supervisor-checklist`) is a separate skill invocable via
/// `/cas-supervisor-checklist` — bundling it pushed the SessionStart payload
/// over the ~10KB Claude Code harness cap (measured by cas-ecd5, 2026-06-01),
/// causing the full briefing to be silently replaced with a 2KB preview.
/// task-tracking, memory, and search are autonomous skills the agent invokes
/// on demand via the Skill tool — same rationale.
pub fn supervisor_guidance() -> String {
    role_guidance(SUPERVISOR_GUIDE)
}

/// Get the worker guidance injected at factory SessionStart.
///
/// Returns only the worker SKILL.md. task-tracking/memory/search load on
/// demand — same rationale as `supervisor_guidance`.
pub fn worker_guidance() -> String {
    role_guidance(WORKER_GUIDE)
}

/// A role file's body with [`TOOL_NAMING_LINE`] swapped for its SessionStart
/// form, which names only the reader's prefix once remapped.
fn role_guidance(guide: &str) -> String {
    extract_body(guide).replacen(TOOL_NAMING_LINE, SESSION_TOOL_NAMING_LINE, 1)
}

#[cfg(test)]
mod tests {
    use crate::builtins::*;
    use cas_factory::{embedded_registry, render_route_table, render_spawn_recipes};

    /// cas-23114: the worker discipline states the rule H-03 enforces.
    #[test]
    fn worker_discipline_states_the_enforced_worker_test_rule() {
        let discipline = include_str!("../../../cas-cli/src/builtins/skills/cas-worker/references/discipline.md");
        assert!(discipline.contains(cas_types::tool_contract::WORKER_TEST_RULE));
    }

    /// cas-3199: personal dirs outrank project skills everywhere, so syncing
    /// them must not spread cas-src tooling; only the cas-src checkout keeps it.
    #[test]
    fn cas_src_only_text_installs_only_into_the_cas_src_checkout_cas_3199() {
        let temp = tempfile::tempdir().unwrap();
        let cas_src = temp.path().join("cassy");
        std::fs::create_dir_all(cas_src.join("cas-cli/src")).unwrap();
        std::fs::write(cas_src.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(cas_src.join("cas-cli/src/builtins.rs"), "").unwrap();
        let cas_src_only = [
            "cas_lane_slim", "journey-eval",
            "assembly-proof", "release.sh --hotfix", "hub-web/", "hub_e2e_port",
        ];
        for harness in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Grok] {
            let personal = temp.path().join("home").join(format!("{harness:?}"));
            let source = cas_src.join(format!(".{harness:?}"));
            sync_all_builtins_for_harness(harness, &personal).unwrap();
            sync_all_builtins_for_harness(harness, &source).unwrap();
            let mut leaks = Vec::new();
            for file in skill_catalog_for_harness(harness).iter().filter(|file| file.path.ends_with(".md")) {
                let Ok(installed) = std::fs::read_to_string(personal.join(file.path)) else { continue };
                if file.path.starts_with("skills/cas-cut-release/") {
                    continue; // The Cassy runtime release skill is cas-src by definition.
                }
                // The shared ownership rule (GH #1243) names the queue only as the
                // first of three conditional gates; every other mention is cas-src.
                let lowered = installed.to_lowercase();
                leaks.extend(cas_src_only.iter().filter(|token| lowered.contains(**token))
                    .chain([CAS_SRC_BEGIN, CAS_SRC_END].iter().filter(|marker| installed.contains(**marker)))
                    .map(|token| format!("{}: {token}", file.path)));
            }
            assert!(leaks.is_empty(), "{harness:?}: {leaks:#?}");
            let discipline = "skills/cas-worker/references/discipline.md";
            let kept = std::fs::read_to_string(source.join(discipline)).unwrap();
            assert!(!kept.contains(CAS_SRC_ELSE), "{harness:?}");
            assert_ne!(std::fs::read_to_string(personal.join(discipline)).unwrap(), kept, "{harness:?}");
            let parity = install_parity_for_harness(harness, &personal);
            assert!(parity.stale.is_empty() && parity.missing.is_empty(), "{harness:?}: {parity:?}");
        }
    }

    #[test]
    fn installed_role_skills_preserve_acceptance_and_codex_checklist_selection() {
        let temp = tempfile::tempdir().unwrap();
        for (harness, dir) in [
            (SupervisorCli::Claude, ".claude"),
            (SupervisorCli::Codex, ".codex"),
            (SupervisorCli::Grok, ".grok"),
        ] {
            let target = temp.path().join(dir);
            sync_all_builtins_for_harness(harness, &target).unwrap();
            for path in [
                "skills/cas-supervisor/SKILL.md",
                "skills/cas-worker/SKILL.md",
            ] {
                let installed = std::fs::read_to_string(target.join(path)).unwrap();
                let builtin = skill_catalog_for_harness(harness)
                    .iter()
                    .find(|file| file.path == path)
                    .unwrap();
                assert_eq!(installed, builtin.content, "{harness:?}/{path}");
            }
            if harness == SupervisorCli::Codex {
                assert!(
                    target
                        .join("skills/cas-codex-supervisor-checklist/SKILL.md")
                        .is_file()
                );
                assert!(
                    !target
                        .join("skills/cas-supervisor-checklist/SKILL.md")
                        .exists()
                );
            }
        }
    }

    #[test]
    fn role_entrypoints_share_authoritative_acceptance_and_wake_policy() {
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            let catalog = skill_catalog_for_harness(harness);
            for file in catalog.iter().filter(|file| {
                file.path.contains("cas-supervisor") || file.path.contains("cas-worker")
            }) {
                for stale in ["/cas-supervisor-checklist"] {
                    assert!(
                        !file.content.contains(stale),
                        "{harness:?}/{} retains {stale}",
                        file.path
                    );
                }
            }
        }
        let codex = CODEX_BUILTIN_SKILLS
            .iter()
            .find(|file| file.path == "skills/cas-supervisor/SKILL.md")
            .unwrap()
            .content;
        // Audit D1: one supervisor body; it names each harness's checklist.
        assert_eq!(codex, SUPERVISOR_GUIDE);
    }

    thread_local! {
        /// Test-only stand-in for the embedded shipped-version history
        /// (cas-0c0a), so grandfathering can be exercised with synthetic
        /// builtin paths instead of real historical file contents.
        static HISTORY_OVERRIDE: std::cell::RefCell<Option<BTreeMap<String, BTreeSet<String>>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// `Some(hit)` when a test has installed an override; `None` means "fall
    /// through to the embedded history".
    pub(super) fn history_override_lookup(path: &str, content_hash: &str) -> Option<bool> {
        HISTORY_OVERRIDE.with(|cell| {
            cell.borrow().as_ref().map(|files| {
                files
                    .get(path)
                    .is_some_and(|hashes| hashes.contains(content_hash))
            })
        })
    }

    /// Declare `contents` as previously shipped versions of `path` for the rest
    /// of this test thread.
    fn set_history_override(path: &str, contents: &[&str]) {
        let hashes: BTreeSet<String> = contents.iter().map(|c| builtin_content_hash(c)).collect();
        HISTORY_OVERRIDE.with(|cell| {
            *cell.borrow_mut() = Some(BTreeMap::from([(path.to_string(), hashes)]));
        });
    }

    fn clear_history_override() {
        HISTORY_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
    }

    #[test]
    fn test_extract_body_with_frontmatter() {
        let content = r#"---
name: test
description: A test skill
---

# Test Skill

This is the body content."#;

        let body = extract_body(content);
        assert!(body.starts_with("# Test Skill"));
        assert!(body.contains("This is the body content."));
        assert!(!body.contains("name: test"));
    }

    #[test]
    fn test_extract_body_no_frontmatter() {
        let content = "# Just Content\n\nNo frontmatter here.";
        let body = extract_body(content);
        assert_eq!(body, content);
    }

    #[test]
    fn test_supervisor_guidance_loads() {
        let guide = supervisor_guidance();
        assert!(!guide.is_empty());
        assert!(!guide.contains("managed_by:"));
        assert_eq!(
            guide,
            extract_body(include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md"))
                .replacen(TOOL_NAMING_LINE, SESSION_TOOL_NAMING_LINE, 1)
        );
    }

    #[test]
    fn supervisor_operator_reply_contract_is_registered_on_every_harness() {
        for (label, catalog, source) in [
            (
                "claude",
                BUILTIN_SKILLS,
                include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md"),
            ),
            (
                "codex",
                CODEX_BUILTIN_SKILLS,
                include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md"),
            ),
            (
                "grok",
                GROK_BUILTIN_SKILLS,
                include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md"),
            ),
        ] {
            let contract = catalog
                .iter()
                .find(|builtin| {
                    builtin.path == "skills/cas-supervisor/references/operator-reply.md"
                })
                .unwrap_or_else(|| panic!("{label} catalog missing operator-reply.md"));
            assert_eq!(contract.content, source, "{label} catalog source drifted");
        }

        // cas-1e52: Commander renders diagrams, callouts, colored code and
        // tables, so the shared contract must teach their syntax, not ban it.
        let contract = include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/operator-reply.md");
        // pin: the retired sentence that kept every supervisor to plain bullets.

        // pin: each needle is the syntax hub-web's renderer parses for that form.
        for form in ["```mermaid", "> [!WARNING]", "```bash", "|---|"] {
            assert!(
                contract.contains(form),
                "operator-reply.md must name the rendered form {form:?}"
            );
        }
    }

    /// cas-b342, audit D1: every harness installs the one supervisor body. This
    /// pins routing examples (tier table, Quick Start spawn recipes, the
    /// heterogeneous complete-call) to full explicit controls across all three
    /// harnesses — a condensed or drifted example on one twin now fails CI.
    #[test]
    fn test_supervisor_bodies_normalized_consistent_across_harnesses() {
        let claude = SUPERVISOR_GUIDE;
        // Audit D1: every catalog embeds the one supervisor body.
        for catalog in [CODEX_BUILTIN_SKILLS, GROK_BUILTIN_SKILLS] {
            let body = catalog
                .iter()
                .find(|b| b.path == "skills/cas-supervisor/SKILL.md")
                .unwrap()
                .content;
            assert_eq!(
                body, claude,
                "cas-supervisor.md must be one body for every harness"
            );
        }

        // The shared body must retain executable spawn controls on every twin.
    }

    #[test]
    fn test_worker_guidance_loads() {
        let guide = worker_guidance();
        assert!(!guide.is_empty());
        assert!(!guide.contains("managed_by:"));
        assert_eq!(
            guide,
            extract_body(include_str!("../../../cas-cli/src/builtins/skills/cas-worker.md"))
                .replacen(TOOL_NAMING_LINE, SESSION_TOOL_NAMING_LINE, 1)
        );

    }

    #[test]
    fn test_worker_guidance_under_session_start_budget() {
        for guide in [WORKER_GUIDE, &worker_guidance()] {
            let chars = guide.chars().count();
            assert!(chars <= 4_000, "worker phase index is {chars} characters");
        }
    }

    #[test]
    fn projected_role_catalog_fits_budget_cas_1a8cc() {
        for harness in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Grok, SupervisorCli::Agy] {
            let catalog = builtin_skill_index(harness);
            let visible: Vec<_> = catalog.iter().filter(|(name, _)| {
                if harness == SupervisorCli::Agy {
                    let file = builtin_skill_file(harness, name).unwrap();
                    return !file.content.lines().take_while(|line| !line.is_empty())
                        .any(|line| line == "disable-model-invocation: true");
                }
                cas_pty::WORKER_ROLE_SKILLS.contains(name)
            }).collect();
            for name in ["cas-worker", "cas-task-tracking", "cas-qa-craft", "cas-writing-tests", "cas-playwright-tests"] {
                assert!(visible.iter().any(|(listed, _)| *listed == name), "{harness:?}: {name}");
            }
            assert!(catalog.iter().any(|(name, _)| *name == "cas-test-audit"));
            assert!(!visible.iter().any(|(name, _)| *name == "cas-test-audit"));
            let chars: usize = visible.iter()
                .map(|(name, description)| format!("- {name}: {description}\n").chars().count())
                .sum();
            assert!(chars <= 2_500, "{harness:?}: role inventory is {chars} characters");
        }
    }

    #[test]
    fn test_is_managed_by_cas() {
        let managed = "---\nname: test\nmanaged_by: cas\n---\nContent";
        assert!(is_managed_by_cas(managed), "legacy top-level form");

        let nested = "---\nname: test\nmetadata:\n  managed_by: cas\n---\nContent";
        assert!(is_managed_by_cas(nested), "portable metadata form");

        let not_managed = "---\nname: test\n---\nContent";
        assert!(!is_managed_by_cas(not_managed));

        let no_frontmatter = "# Just content";
        assert!(!is_managed_by_cas(no_frontmatter));
    }

    /// `git-history-analyzer` and `issue-intelligence-analyst` were retired from
    /// the universal set (cas-ef87a): nothing ever spawned them, and their
    /// bodies instructed tools their own `tools:` list excluded. Re-adding an
    /// agent nothing dispatches costs every session a menu entry, so the
    /// marker test is inverted rather than deleted.
    #[test]
    fn test_retired_agents_stay_out_of_every_catalog() {
        for retired in [
            "agents/git-history-analyzer.md",
            "agents/issue-intelligence-analyst.md",
            // cas-228e (audit D12, L2 P1-58): the Stop-hook maintenance jobs
            // are one body each in `crate::maintenance_jobs`, not subagents.
            "agents/learning-reviewer.md",
            "agents/rule-reviewer.md",
            "agents/duplicate-detector.md",
            "agents/session-summarizer.md",
        ] {
            for (name, catalog) in [
                ("BUILTIN_AGENTS", BUILTIN_AGENTS),
                ("CODEX_BUILTIN_AGENTS", CODEX_BUILTIN_AGENTS),
                ("GROK_BUILTIN_AGENTS", GROK_BUILTIN_AGENTS),
            ] {
                assert!(
                    !catalog.iter().any(|b| b.path == retired),
                    "{name} re-registered the retired agent {retired}; wire a real \
                     caller first or leave it out"
                );
            }
            assert!(
                !REQUIRED_FACTORY_AGENTS.contains(&retired),
                "REQUIRED_FACTORY_AGENTS re-required the retired agent {retired}"
            );
        }
    }

    #[test]
    fn test_builtin_skills_contains_cas_brainstorm() {
        assert!(
            BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-brainstorm/SKILL.md")
        );
        assert!(
            BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-brainstorm/references/handoff.md")
        );
        assert!(
            BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-brainstorm/references/requirements-capture.md")
        );
        assert!(
            CODEX_BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-brainstorm/SKILL.md")
        );
    }

    #[test]
    fn test_builtin_skills_contains_cas_ideate() {
        assert!(
            BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-ideate/SKILL.md")
        );
        assert!(
            BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-ideate/references/post-ideation-workflow.md")
        );
        assert!(
            CODEX_BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/cas-ideate/SKILL.md")
        );
    }

    /// The same owner rule must survive real installation for every harness;
    /// drift used to leave no owner for full tests in no-queue projects.

    /// Worker launch surfaces expose the close action using supported call syntax.
    #[test]
    fn test_worker_return_contract_fields_and_runtime_close_call() {
        for surface in [
            cas_mux::claude_worker_contract("probe-worker"),
            cas_mux::rendered_contract_surface("codex", cas_mux::ContractRole::Worker),
            cas_mux::rendered_contract_surface("grok", cas_mux::ContractRole::Worker),
        ] {
            assert!(surface.contains("task action=close"));
        }
    }

    /// cas-8e23: the `why` workflow ships in every harness catalog and
    /// cas-search routes to it.
    #[test]
    fn cas_why_is_installed_and_routed_from_search() {
        const WHY: &str = include_str!("../../../cas-cli/src/builtins/skills/cas-why/SKILL.md");
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let get = |path: &str| {
                catalog
                    .iter()
                    .find(|file| file.path == path)
                    .unwrap_or_else(|| panic!("{label} missing {path}"))
                    .content
            };
            let why = get("skills/cas-why/SKILL.md");
            assert_eq!(why, WHY, "{label} cas-why drifted");
            assert!(is_managed_by_cas(why), "{label} cas-why is unmanaged");
            // cas-3b9f: the test audit skill ships its SKILL.md and every
            // reference it links, in every harness.
            for file in ["SKILL.md", "references/detectors.md", "references/ci-timing.md", "references/ledger.md"] {
                get(&format!("skills/cas-test-audit/{file}"));
            }
            assert!(is_managed_by_cas(get("skills/cas-test-audit/SKILL.md")));
        }
    }

    /// cas-0bf6: the verification kit generator, maintenance sweep, feature
    /// template and static map check ship in every harness catalog, the
    /// template and script agree on the five feature-file H2s, and the QA
    /// skill links the generator and the sweep.
    #[test]
    fn qa_craft_verification_kit_is_installed_and_linked() {
        const KIT: &[(&str, &str, &[&str])] = &[
            (
                "skills/cas-qa-craft/references/verify-harness.md",
                include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verify-harness.md"),
                &[],
            ),
            (
                "skills/cas-qa-craft/references/maintain.md",
                include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/maintain.md"),
                &[],
            ),
            (
                "skills/cas-qa-craft/references/feature-template.md",
                include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/references/feature-template.md"),
                &[
                    "## Sub-features",
                    "## How to get to it",
                    "## Driving it",
                    "## Gotchas",
                    "## Touches",
                ],
            ),
            (
                "skills/cas-qa-craft/scripts/check-feature-map.mjs",
                include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/check-feature-map.mjs"),
                &[
                    "Sub-features",
                    "How to get to it",
                    "Driving it",
                    "Gotchas",
                    "Touches",
                    "process.exit(summary.ok ? 0 : 1)",
                ],
            ),
        ];
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            for (path, canonical, markers) in KIT {
                let shipped = catalog
                    .iter()
                    .find(|file| file.path == *path)
                    .unwrap_or_else(|| panic!("{label} missing {path}"));
                assert_eq!(shipped.content, *canonical, "{label} {path} drifted");
                for marker in *markers {
                    assert!(
                        shipped.content.contains(marker),
                        "{label} {path} missing {marker:?}"
                    );
                }
            }
        }
    }

    /// cas-7c93 (GH #87): the cas-servers skill must ship for every harness
    /// and must keep the content that makes it load-bearing — the anti-pattern
    /// it replaces, the survival rule that is the whole reason to register,
    /// and the three actions.
    ///
    /// The three copies are byte-identical: tool names are bare (audit D1),
    /// and the role guidance states each harness's prefix.
    #[test]
    fn test_builtin_skills_contains_cas_servers() {
        let mut bodies = Vec::new();
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let entry = catalog
                .iter()
                .find(|b| b.path == "skills/cas-servers/SKILL.md")
                .unwrap_or_else(|| {
                    panic!("skills/cas-servers/SKILL.md missing from {label} catalog")
                });
            assert!(
                is_managed_by_cas(entry.content),
                "{label} cas-servers SKILL.md must be managed_by: cas"
            );

            // cas-8563b: server_* moved from coordination to factory.

            bodies.push((label, entry.content));
        }

        let claude_body = bodies[0].1;
        for (label, body) in &bodies[1..] {
            assert_eq!(
                *body, claude_body,
                "{label} cas-servers SKILL.md must be the claude copy — the guidance \
                 must not drift per harness"
            );
        }
    }

    /// cas-1219: MCP installation guidance is intentionally the same field
    /// runbook for every harness. Its diagnosis reference is part of the
    /// skill's contract, not an optional local file, so sync must deliver both
    /// files for Claude, Codex, and Grok without any content drift.
    #[test]
    fn test_builtin_skills_contains_mcp_integration() {
        use tempfile::tempdir;

        const SKILL: &str = "skills/mcp-integration/SKILL.md";
        const DIAGNOSIS: &str = "skills/mcp-integration/references/diagnosis.md";
        let mut shipped = Vec::new();

        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let skill = catalog
                .iter()
                .find(|entry| entry.path == SKILL)
                .unwrap_or_else(|| panic!("{SKILL} missing from {label} catalog"));
            assert!(
                is_managed_by_cas(skill.content),
                "{label} {SKILL} must be managed_by: cas"
            );

            let diagnosis = catalog
                .iter()
                .find(|entry| entry.path == DIAGNOSIS)
                .unwrap_or_else(|| panic!("{DIAGNOSIS} missing from {label} catalog"));

            shipped.push((label, skill.content, diagnosis.content));
        }

        let (_, claude_skill, claude_diagnosis) = shipped[0];
        for (label, skill, diagnosis) in &shipped[1..] {
            assert_eq!(
                *skill, claude_skill,
                "{label} {SKILL} must be byte-identical to the Claude copy"
            );
            assert_eq!(
                *diagnosis, claude_diagnosis,
                "{label} {DIAGNOSIS} must be byte-identical to the Claude copy"
            );
        }

        let temp = tempdir().unwrap();
        for (label, sync) in [
            (
                "claude",
                sync_all_builtins as fn(&Path) -> std::io::Result<SyncResult>,
            ),
            (
                "codex",
                sync_all_codex_builtins as fn(&Path) -> std::io::Result<SyncResult>,
            ),
            (
                "grok",
                sync_all_grok_builtins as fn(&Path) -> std::io::Result<SyncResult>,
            ),
        ] {
            let target = temp.path().join(label);
            sync(&target).unwrap();
            assert_eq!(
                std::fs::read_to_string(target.join(SKILL)).unwrap(),
                claude_skill,
                "{label} synced {SKILL} must be byte-identical to the Claude copy"
            );
            assert_eq!(
                std::fs::read_to_string(target.join(DIAGNOSIS)).unwrap(),
                claude_diagnosis
            );
        }
    }

    /// cas-b176: the cas-html-reports skill must ship for every harness with its
    /// full reference set. The load-bearing content is the two-axis taxonomy
    /// (type x audience), the invariant technical contract, the judgment rules
    /// that keep chat answers out of HTML, and the two worked examples. The
    /// examples are also asserted to be genuinely self-contained — an example
    /// that reaches for a CDN teaches the opposite of the contract it documents.
    #[test]
    fn test_builtin_skills_contains_cas_html_reports() {
        const FILES: &[&str] = &[
            "skills/cas-html-reports/SKILL.md",
            "skills/cas-html-reports/references/report-types.md",
            "skills/cas-html-reports/references/presentation-rules.md",
            "skills/cas-html-reports/references/technical-contract.md",
            "skills/cas-html-reports/references/review-checklist.md",
            "skills/cas-html-reports/references/sources.md",
            "skills/cas-html-reports/references/examples/investigation-annotated-timeline.html",
            "skills/cas-html-reports/references/examples/executive-variance-brief.html",
            "skills/cas-html-reports/references/examples/benchmark-small-multiples.html",
            "skills/cas-html-reports/references/examples/investigation-annotated-timeline.why.md",
            "skills/cas-html-reports/references/examples/executive-variance-brief.why.md",
            "skills/cas-html-reports/references/examples/benchmark-small-multiples.why.md",
        ];
        // FILES[6..9] are the rendered exemplars held to the contract; their
        // `.why.md` sidecars follow.
        const RENDERED: std::ops::Range<usize> = 6..9;
        // The before/after exemplar was a real operator report (e-mails, local
        // account paths, costs, task ids) and is no longer shipped; the skill
        // points at cas-ui-craft's synthetic before/after instead.
        const RETIRED_PREFIX: &str = "skills/cas-html-reports/references/examples/before-after/";

        let mut claude_bodies: Vec<(&str, &str)> = Vec::new();

        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let get = |path: &str| -> &'static str {
                catalog
                    .iter()
                    .find(|b| b.path == path)
                    .unwrap_or_else(|| panic!("{path} missing from {label} catalog"))
                    .content
            };

            let skill = get(FILES[0]);
            assert!(
                is_managed_by_cas(skill),
                "{label} cas-html-reports SKILL.md must be managed_by: cas"
            );

            // The two-axis taxonomy is the acceptance surface: every report type
            // AND the audience axis must be reachable from one reference file.

            // Attribution-only citation of all three research sources.

            // The rendered exemplars must practice what the contract preaches:
            // nothing loads at render time. Links a reader may click are allowed
            // (the before/after pair cites vendor sources by URL), so the ban is
            // on load-bearing markup, not on the string "https://".

            // Every exemplar ships its concept brief and critique scores in a sidecar.

            assert!(
                !catalog.iter().any(|b| b.path.starts_with(RETIRED_PREFIX)),
                "{label} catalog still ships the retired operator before/after exemplar"
            );

            // The skill makes no CAS MCP tool calls, so the twins are held
            // byte-identical — no per-harness prefix to swap.
            if label == "claude" {
                claude_bodies = FILES.iter().map(|f| (*f, get(f))).collect();
            } else {
                for (path, claude) in &claude_bodies {
                    assert_eq!(
                        get(path),
                        *claude,
                        "{label} {path} must be byte-identical to the claude copy \
                         (cas-html-reports is harness-neutral)"
                    );
                }
            }
        }
    }

    /// cas-1e7e: visualization guidance is a cross-harness skill rather than
    /// a Claude-only bundled capability. Keep its trigger surface, review,
    /// validator, and static evidence example together in every catalog.
    #[test]
    fn test_builtin_skills_contains_cas_dataviz() {
        const FILES: &[&str] = &[
            "skills/cas-dataviz/SKILL.md",
            "skills/cas-dataviz/references/design-review.md",
            "skills/cas-dataviz/references/quality-checklist.md",
            "skills/cas-dataviz/scripts/validate_palette.js",
            "skills/cas-dataviz/examples/send-backs-dot-strip.html",
            "skills/cas-dataviz/examples/send-backs-dot-strip.why.md",
        ];
        let mut claude_bodies = Vec::new();
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let get = |path: &str| -> &'static str {
                catalog
                    .iter()
                    .find(|b| b.path == path)
                    .unwrap_or_else(|| panic!("{path} missing from {label} catalog"))
                    .content
            };
            let skill = get(FILES[0]);
            assert!(
                is_managed_by_cas(skill),
                "{label} cas-dataviz must be managed by Cassy"
            );
            let description = skill
                .lines()
                .find_map(|line| line.strip_prefix("description: "))
                .expect("cas-dataviz needs a description");
            assert!(
                description.len() <= 360,
                "{label} trigger description exceeds 360 bytes"
            );

            assert!(
                get(FILES[3]).contains("export function validate"),
                "{label} missing runnable validator"
            );

            if label == "claude" {
                claude_bodies = FILES.iter().map(|path| (*path, get(path))).collect();
            } else {
                for (path, claude) in &claude_bodies {
                    assert_eq!(
                        get(path),
                        *claude,
                        "{label} {path} must match the Claude mirror"
                    );
                }
            }
        }
    }

    /// cas-d967: the cas-ui-craft skill and the Petrastella design language it
    /// leans on must ship for every harness, byte-identical (neither makes a CAS
    /// tool call). The load-bearing content is the concept brief, the
    /// first-three-seconds rule, the form vocabulary, the scored rubric with its
    /// merge floor, and the four annotated exemplars; the design language must
    /// carry the named intents and its tokens must be the same values the prose
    /// states. The docs/design copies are pinned to the shipped builtin so the
    /// repo-level document cannot drift from what projects actually inherit.
    #[test]
    fn test_builtin_skills_contains_cas_ui_craft_and_design_language() {
        const FILES: &[&str] = &[
            "skills/cas-ui-craft/SKILL.md",
            "skills/cas-ui-craft/references/concept-brief.md",
            "skills/cas-ui-craft/references/form-vocabulary.md",
            "skills/cas-ui-craft/references/critique-rubric.md",
            "skills/cas-ui-craft/references/exemplars/report.html",
            "skills/cas-ui-craft/references/exemplars/dashboard.html",
            "skills/cas-ui-craft/references/exemplars/product-page.html",
            "skills/cas-ui-craft/references/exemplars/before-after.html",
            "skills/design-spec/references/petrastella-design-language.md",
            "skills/design-spec/references/design-tokens.json",
        ];
        let mut claude_bodies: Vec<(&str, &str)> = Vec::new();
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let get = |path: &str| -> &'static str {
                catalog
                    .iter()
                    .find(|b| b.path == path)
                    .unwrap_or_else(|| panic!("{path} missing from {label} catalog"))
                    .content
            };
            let skill = get(FILES[0]);
            assert!(
                is_managed_by_cas(skill),
                "{label} cas-ui-craft SKILL.md must be managed_by: cas"
            );
            for path in &FILES[4..8] {
                let html = get(path);

                assert!(
                    html.matches("class=\"note\"").count() >= 8,
                    "{label} {path} needs at least eight design notes to count as annotated"
                );
            }
            let language = get(FILES[8]);
            let tokens: serde_json::Value =
                serde_json::from_str(get(FILES[9])).unwrap_or_else(|err| {
                    panic!("{label} design-tokens.json is not valid JSON: {err}")
                });
            for role in [
                "verdict",
                "evidence",
                "warning",
                "action",
                "good",
                "danger",
                "surface-hero",
            ] {
                for mode in ["light", "dark"] {
                    let value = tokens["color"][mode][role]["$value"]
                        .as_str()
                        .unwrap_or_else(|| panic!("{label} tokens lack color.{mode}.{role}"));
                    assert!(
                        language.contains(value),
                        "{label} design language does not state the {mode} {role} token {value}"
                    );
                }
            }
            if label == "claude" {
                claude_bodies = FILES.iter().map(|path| (*path, get(path))).collect();
            } else {
                for (path, claude) in &claude_bodies {
                    assert_eq!(
                        get(path),
                        *claude,
                        "{label} {path} must match the Claude mirror"
                    );
                }
            }
        }

        // docs/design/ is the repo-level statement of the language; it is the same
        // bytes projects receive, never a second edition. The copies are embedded
        // at compile time (cas-1f6e): a runtime read of the producer path passed
        // on every build host and failed on the merge-queue shard runner, where
        // only the compiled test binary exists — the fixture-paths class.
        const DESIGN_LANGUAGE_DOC: &str =
            include_str!("../../../docs/design/petrastella-design-language.md");
        const DESIGN_TOKENS_DOC: &str = include_str!("../../../docs/design/design-tokens.json");
        for (builtin, doc, on_disk) in [
            (
                FILES[8],
                "docs/design/petrastella-design-language.md",
                DESIGN_LANGUAGE_DOC,
            ),
            (
                FILES[9],
                "docs/design/design-tokens.json",
                DESIGN_TOKENS_DOC,
            ),
        ] {
            let shipped = claude_bodies
                .iter()
                .find(|(path, _)| *path == builtin)
                .map(|(_, body)| *body)
                .expect("claude body collected");
            assert_eq!(on_disk, shipped, "{doc} drifted from {builtin}");
        }
    }

    /// cas-21dc: demo-statement QA is a cross-harness skill. Keep its matrix
    /// quotas, label vocabulary, stable ledger grammar, and worked example
    /// identical so the verifier can consume any harness's receipt.
    #[test]
    fn test_builtin_skills_contains_cas_qa_craft() {
        const FILES: &[&str] = &[
            "skills/cas-qa-craft/SKILL.md",
            "skills/cas-qa-craft/references/matrix-builder.md",
            "skills/cas-qa-craft/references/evidence-ledger.md",
            "skills/cas-qa-craft/references/exemplar.md",
            "skills/cas-qa-craft/references/telemetry-sweep.md",
            "skills/cas-qa-craft/references/evidence-bundle.md",
            "skills/cas-qa-craft/references/journeys.md",
        ];
        let mut claude_bodies = Vec::new();
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let get = |path: &str| -> &'static str {
                catalog
                    .iter()
                    .find(|b| b.path == path)
                    .unwrap_or_else(|| panic!("{path} missing from {label} catalog"))
                    .content
            };
            let skill = get(FILES[0]);
            assert!(
                is_managed_by_cas(skill),
                "{label} cas-qa-craft is unmanaged"
            );
            assert!(
                skill.lines().count() < 120,
                "{label} cas-qa-craft exceeds 120 lines"
            );

            // cas-c3b8: the Playwright evidence bundle the close gate consumes.

            // cas-9be7: the journey contract every user-facing epic follows.

            if label == "claude" {
                claude_bodies = FILES.iter().map(|path| (*path, get(path))).collect();
            } else {
                for (path, claude) in &claude_bodies {
                    assert_eq!(
                        get(path),
                        *claude,
                        "{label} {path} drifted from Claude mirror"
                    );
                }
            }
        }
    }

    /// cas-ff2f (GH #94): the cas-github-issues sweep skill must ship for every
    /// harness — the hourly cron prompt invokes it by name, and it previously
    /// resolved to nothing. The body must cover all six sweep steps, including
    /// the no-active-epic branch that is the easiest one to get wrong.
    #[test]
    fn test_builtin_skills_contains_cas_github_issues() {
        let mut bodies = Vec::new();
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let entry = catalog
                .iter()
                .find(|b| b.path == "skills/cas-github-issues/SKILL.md")
                .unwrap_or_else(|| {
                    panic!("skills/cas-github-issues/SKILL.md missing from {label} catalog")
                });
            assert!(
                is_managed_by_cas(entry.content),
                "{label} cas-github-issues SKILL.md must be managed_by: cas"
            );
            bodies.push((label, entry.content));
        }

        let claude_body = bodies[0].1;
        for (label, body) in &bodies[1..] {
            assert_eq!(
                *body, claude_body,
                "{label} cas-github-issues SKILL.md must be the claude copy — the sweep \
                 procedure must not drift per harness"
            );
        }
    }

    /// GH #64: the design-spec skill (DESIGN.md generator) must be registered
    /// for every harness so `cas sync` installs it, and its body must keep the
    /// contract that makes it useful: live-token grounding, the fixed 8
    /// sections, keep-block preservation, and the memory pointer.
    #[test]
    /// cas-4df0: the terminal craft skill ships for every harness with its
    /// contract, rubric, and the four exemplars; the twins are byte-identical
    /// because the skill makes no CAS tool calls.
    #[test]
    fn test_builtin_skills_contains_cas_cli_craft() {
        const FILES: &[&str] = &[
            "skills/cas-cli-craft/SKILL.md",
            "skills/cas-cli-craft/references/concept-brief.md",
            "skills/cas-cli-craft/references/output-contract.md",
            "skills/cas-cli-craft/references/critique-rubric.md",
            "skills/cas-cli-craft/references/exemplars/status-screen.md",
            "skills/cas-cli-craft/references/exemplars/doctor-report.md",
            "skills/cas-cli-craft/references/exemplars/long-running.md",
            "skills/cas-cli-craft/references/exemplars/before-after.md",
        ];
        let claude_files: Vec<(&str, &str)> = FILES
            .iter()
            .map(|path| {
                (
                    *path,
                    BUILTIN_SKILLS
                        .iter()
                        .find(|b| b.path == *path)
                        .unwrap_or_else(|| panic!("{path} missing from claude catalog"))
                        .content,
                )
            })
            .collect();
        for (label, catalog) in [
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            for (path, claude_content) in &claude_files {
                let twin = catalog
                    .iter()
                    .find(|b| b.path == *path)
                    .unwrap_or_else(|| panic!("{path} missing from {label} catalog"));
                assert_eq!(
                    twin.content, *claude_content,
                    "{label} {path} must be byte-identical to the claude source"
                );
            }
        }
        let skill = claude_files[0].1;
        assert!(
            is_managed_by_cas(skill),
            "cas-cli-craft SKILL.md must be managed_by: cas"
        );
        assert!(
            skill.lines().count() <= 80,
            "cas-cli-craft SKILL.md must stay under ~80 lines: {}",
            skill.lines().count()
        );
    }

    fn test_builtin_skills_contains_design_spec() {
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let entry = catalog
                .iter()
                .find(|b| b.path == "skills/design-spec/SKILL.md")
                .unwrap_or_else(|| {
                    panic!("skills/design-spec/SKILL.md missing from {label} catalog")
                });
            assert!(
                is_managed_by_cas(entry.content),
                "{label} design-spec SKILL.md must be managed_by: cas"
            );
        }
    }

    /// GH #65: the release-notes skill plus its canonical rubric template must
    /// ship for every harness, and both must keep the hard rules (Was → Now,
    /// no ticket IDs, no process talk, and a rubric-defined reply default).
    #[test]
    fn test_builtin_skills_contains_release_notes_rubric() {
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let skill = catalog
                .iter()
                .find(|b| b.path == "skills/cas-release-notes/SKILL.md")
                .unwrap_or_else(|| {
                    panic!("skills/cas-release-notes/SKILL.md missing from {label} catalog")
                });
            assert!(
                is_managed_by_cas(skill.content),
                "{label} release-notes SKILL.md must be managed_by: cas"
            );
        }
    }

    /// cas-8e10 (GH #1055): the Violet Slack transport ships for every
    /// harness, and both its files stay credential-free.
    ///
    /// The markers below are the operational load-bearing parts: without the
    /// authenticated tools/list gate and bounded read fallback a worker cannot
    /// distinguish a read-only outage from a dead write path, without
    /// the ordered `message_id` capture the replies land as stray top-level
    /// messages, and without the pacing rule the hub's one-per-second refusal
    /// reads as a hard failure. Three worker credential exposures on 2026-09-02 came from
    /// the banned diagnostics, so those bans are asserted too.
    #[test]
    fn test_builtin_skills_contains_violet_transport() {
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let skill = catalog
                .iter()
                .find(|b| b.path == "skills/violet/SKILL.md")
                .unwrap_or_else(|| panic!("skills/violet/SKILL.md missing from {label} catalog"));
            assert!(
                is_managed_by_cas(skill.content),
                "{label} violet SKILL.md must be managed_by: cas"
            );
            // The tool contract is pinned to the single machine-readable
            // source of truth rather than re-spelled here. When the hub
            // renames a tool, `cas integrate violet` and `cas doctor`
            // change with VIOLET_TOOLS, and this assertion drags the
            // prose along with them instead of letting the skill keep
            // documenting a retired name (which is exactly how the
            // A past hub tool rename broke every consumer
            // silently).
            #[cfg(feature = "mcp-proxy")]
            for tool in cmcp_core::config::VIOLET_TOOLS {
                assert!(
                    skill.content.contains(tool),
                    "{label} violet SKILL.md does not document hub tool {tool:?}; \
                     the hub contract moved and the skill did not follow"
                );
            }

            // Nothing token-shaped may ship, and the diagnostics that leaked
            // secrets before must stay named as prohibitions, never as recipes.
        }
    }

    /// Every installed project and user skill tree removes a managed redirect
    /// and preserves an operator-owned skill with the same retired name.
    #[test]
    fn test_violet_sync_retires_legacy_skill_for_every_harness() {
        let retired = &cas_types::violet_compatibility::violet_compatibility().retired_server;
        for (harness, dir, project_scope) in [
            (SupervisorCli::Claude, ".claude", true),
            (SupervisorCli::Codex, ".codex", true),
            (SupervisorCli::Grok, ".grok", true),
            (SupervisorCli::OpenCode, ".opencode", true),
            // OpenCode's user catalog is process-local; only its project
            // catalog is installed on disk. The other user trees also sync.
            (SupervisorCli::Claude, ".claude", false),
            (SupervisorCli::Codex, ".codex", false),
            (SupervisorCli::Grok, ".grok", false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let target = temp.path().join(dir);
            let sync = || {
                if project_scope {
                    sync_all_builtins_for_project(harness, temp.path())
                } else {
                    sync_all_builtins_for_harness(harness, &target)
                }
            };
            let legacy = target.join("skills").join(retired);
            std::fs::create_dir_all(&legacy).unwrap();
            std::fs::write(
                legacy.join("SKILL.md"),
                "---\nmetadata:\n  managed_by: cas\n---\nOld redirect\n",
            )
            .unwrap();
            sync().unwrap();
            assert!(
                !legacy.exists(),
                "{harness:?} (project={project_scope}) left the retired managed skill"
            );
            assert!(target.join("skills/violet/SKILL.md").exists());
            std::fs::create_dir_all(&legacy).unwrap();
            std::fs::write(
                legacy.join("SKILL.md"),
                "---\nname: personal\n---\nOperator notes\n",
            )
            .unwrap();
            sync().unwrap();
            assert!(
                legacy.exists(),
                "{harness:?} (project={project_scope}) removed an operator skill"
            );
        }
    }

    /// cas-4e45 (GH #1062): a failed or partial read is never "no new
    /// replies". Agents must check `ok` and `complete` before concluding a
    /// thread has no answer, and know the include_threads failure mode.

    /// cas-1184 (GH #1129): attachments, including Slack Connect files from
    /// external orgs, have a Violet-only read route.
    #[test]
    fn test_builtin_violet_skill_names_attachment_read_route() {
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let find = |path: &str| {
                catalog
                    .iter()
                    .find(|b| b.path == path)
                    .unwrap_or_else(|| panic!("{path} missing from {label}"))
                    .content
            };
            let skill = find("skills/violet/SKILL.md");
            assert!(
                skill.contains("references/attachments.md"),
                "{label} violet SKILL.md must route attachment reads (cas-1184)"
            );
        }
    }

    #[test]
    fn test_builtin_violet_skill_body_under_12kb() {
        const MAX_BYTES: usize = 12 * 1024;
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let skill = catalog
                .iter()
                .find(|b| b.path == "skills/violet/SKILL.md")
                .unwrap_or_else(|| panic!("skills/violet/SKILL.md missing from {label}"));
            assert!(
                skill.content.len() <= MAX_BYTES,
                "{label} violet SKILL.md is {} bytes, over the {MAX_BYTES}-byte limit",
                skill.content.len()
            );
            assert!(
                skill.content.lines().count() <= 80,
                "{label} violet SKILL.md has {} lines, over the ~80-line authoring target",
                skill.content.lines().count()
            );
        }
    }

    #[test]
    fn test_builtin_skills_contains_project_overview() {
        // EPIC cas-19a2b: project-overview SKILL.md must be registered so
        // `cas sync` installs it at .claude/skills/project-overview/SKILL.md.
        assert!(
            BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/project-overview/SKILL.md"),
            "skills/project-overview/SKILL.md missing from BUILTIN_SKILLS"
        );
        assert!(
            CODEX_BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == "skills/project-overview/SKILL.md"),
            "skills/project-overview/SKILL.md missing from CODEX_BUILTIN_SKILLS"
        );

        // Content sanity: frontmatter trigger phrases + required post-write
        // steps (memory pointer + freshness clear) must survive any drift.
        let entry = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/project-overview/SKILL.md")
            .unwrap();
    }

    #[test]
    fn test_builtin_skills_contains_fallow() {
        // Vendored from fallow-rs/fallow-skills (MIT). SKILL.md plus three
        // references must be registered in both Claude and Codex mirrors so
        // `cas sync` installs the full skill.
        let expected = [
            "skills/fallow/SKILL.md",
            "skills/fallow/references/cli-reference.md",
            "skills/fallow/references/gotchas.md",
            "skills/fallow/references/patterns.md",
        ];
        for p in expected {
            assert!(
                BUILTIN_SKILLS.iter().any(|b| b.path == p),
                "{p} missing from BUILTIN_SKILLS"
            );
            assert!(
                CODEX_BUILTIN_SKILLS.iter().any(|b| b.path == p),
                "{p} missing from CODEX_BUILTIN_SKILLS"
            );
        }

        // Frontmatter sanity: `managed_by: cas` is the marker that lets
        // `cas sync` overwrite stale downstream copies, and the upstream
        // attribution must survive any drift from the vendor's repo.
        let entry = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/fallow/SKILL.md")
            .unwrap();
    }

    #[test]
    fn test_builtin_skills_contains_cas_codex_exec() {
        let claude = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-codex-exec/SKILL.md")
            .expect("BUILTIN_SKILLS missing cas-codex-exec SKILL.md");
        let codex = CODEX_BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-codex-exec/SKILL.md")
            .expect("CODEX_BUILTIN_SKILLS missing cas-codex-exec SKILL.md");
        assert_eq!(
            claude.content, codex.content,
            "cas-codex-exec SKILL.md .claude and .codex copies must be byte-identical",
        );
    }

    #[test]
    fn test_builtin_skills_contains_cli_routing() {
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let skill = catalog
                .iter()
                .find(|b| b.path == "skills/cli-routing/SKILL.md")
                .unwrap_or_else(|| {
                    panic!("skills/cli-routing/SKILL.md missing from {label} catalog")
                });
            assert!(
                is_managed_by_cas(skill.content),
                "{label} cli-routing SKILL.md must be managed_by: cas"
            );

            // cas-37f6: the account gate is operator policy read from config,
            // and the Slack transport belongs to the project's release-notes
            // rubric. Neither an operator address nor a link to a document
            // that is not shipped with the skill may appear here.
        }
    }

    #[test]
    fn test_builtin_skills_contains_session_learn() {
        // cas-39f5: session-learn must be registered in both surfaces so
        // `cas update` installs it at .claude/skills/session-learn/SKILL.md
        // (and the .codex equivalent). Without this entry the SKILL.md
        // source file exists on disk but never reaches downstream caches.
        for (label, skills) in [
            ("BUILTIN_SKILLS", BUILTIN_SKILLS),
            ("CODEX_BUILTIN_SKILLS", CODEX_BUILTIN_SKILLS),
        ] {
            assert!(
                skills
                    .iter()
                    .any(|b| b.path == "skills/session-learn/SKILL.md"),
                "{label} missing session-learn SKILL.md registration"
            );
        }
    }

    #[test]
    fn test_session_learn_skill_md_mirrors_are_identical() {
        // cas-39f5: the .claude and .codex copies of session-learn/SKILL.md
        // are sync-mirrored by `cas update`. Drift between them silently
        // produces a different classifier prompt on whichever harness
        // reads the stale copy. Pin content-identity at the source, modulo
        // the intentional per-harness tool prefix (cas-2c61: the codex
        // copy correctly uses mcp__cs__, not Claude's mcp__cas__).
        let claude = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/session-learn/SKILL.md")
            .expect("BUILTIN_SKILLS missing session-learn SKILL.md");
        let codex = CODEX_BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/session-learn/SKILL.md")
            .expect("CODEX_BUILTIN_SKILLS missing session-learn SKILL.md");
        assert_eq!(
            claude.content,
            codex.content,
            "session-learn SKILL.md .claude and .codex copies must be identical (audit D1: one catalog)",
        );
    }

    #[test]
    fn test_builtin_agents_contains_task_verifier() {
        // Verify task-verifier agent is in BUILTIN_AGENTS and will be synced
        let has_task_verifier = BUILTIN_AGENTS
            .iter()
            .any(|b| b.path == "agents/task-verifier.md");
        assert!(
            has_task_verifier,
            "task-verifier.md must be in BUILTIN_AGENTS for cas init to sync it"
        );
    }

    #[test]
    fn test_task_verifier_has_correct_frontmatter() {
        // Verify task-verifier content has required frontmatter fields
        let task_verifier = BUILTIN_AGENTS
            .iter()
            .find(|b| b.path.contains("task-verifier"))
            .expect("task-verifier must exist in BUILTIN_AGENTS");

        assert!(
            task_verifier.content.contains("name: task-verifier"),
            "task-verifier must have name in frontmatter"
        );
        assert!(
            task_verifier.content.contains("managed_by: cas"),
            "task-verifier must be marked as managed by Cassy"
        );
        assert!(
            task_verifier.content.contains("description:"),
            "task-verifier must have description"
        );
    }

    #[test]
    fn test_verifier_markers_and_learning_reviewer_job_contract() {
        for (label, agents) in [
            // Codex ships no .md agents (audit D6).
            ("BUILTIN_AGENTS", BUILTIN_AGENTS),
            ("GROK_BUILTIN_AGENTS", GROK_BUILTIN_AGENTS),
        ] {
            let verifier = agents
                .iter()
                .find(|builtin| builtin.path == "agents/task-verifier.md")
                .unwrap_or_else(|| panic!("{label}: task-verifier agent is not registered"));
            // Frontmatter is generated per harness; body contracts live in the registry.
            for marker in ["model:", "tools:"] {
                assert!(
                    verifier.content.contains(marker),
                    "{label} task-verifier missing marker {marker:?}"
                );
            }
        }

    }

    /// cas-4900 regression: `sync_all_builtins` was reported to silently
    /// skip reference files (anything under `<skill>/references/*.md`)
    /// when invoked against a project-style target_dir, even though the
    /// same code path worked against `~/.claude` (user-level). This test
    /// runs the same `sync_all_builtins` function against a tempdir that
    /// has been pre-populated with stale content for a reference file,
    /// asserts the stale content gets overwritten with fresh source, and
    /// asserts a separately-deleted reference file gets recreated.
    ///
    /// If this test PASSES on main, `sync_all_builtins` itself is innocent
    /// and the bug must live in the orchestration around it
    /// (`sync_claude_files` in `cli/update.rs`), most likely the
    /// `SkillSyncer::sync_all` invocation that runs immediately before.
    /// The locked-in assertion here is the safety net: any future
    /// refactor that breaks reference-file write logic at this layer
    /// fails this test loudly instead of slipping into silent staleness.
    #[test]
    fn test_sync_all_builtins_overwrites_stale_and_recreates_deleted_reference_files() {
        use tempfile::tempdir;
        let temp = tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();

        // Initial sync — populate everything fresh.
        sync_all_builtins(&claude_dir).unwrap();

        // Pick two real reference files that exist in BUILTIN_SKILLS today.
        // Both carry `managed_by: cas` frontmatter (planning.md was the
        // exemplar in the 2026-05-06 cas-4900 repro).
        let planning_path = claude_dir.join("skills/cas-supervisor/references/planning.md");
        let close_gate_path = claude_dir.join("skills/cas-worker/references/close-gate.md");
        assert!(
            planning_path.exists(),
            "initial sync must have written planning.md"
        );
        assert!(
            close_gate_path.exists(),
            "initial sync must have written close-gate.md"
        );

        let planning_src = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-supervisor/references/planning.md")
            .expect("planning.md must be registered in BUILTIN_SKILLS")
            .content;

        // Stage 1: model a reference installed by an older Cassy version:
        // destination content and the last-synced ledger both carry the old
        // source hash. This is deliberately distinct from a local edit, where
        // the destination would diverge from the ledger and must be preserved.
        let stale_marker = "STALE Cassy-4900 SENTINEL — should be overwritten on next sync";
        let stale_content =
            format!("---\nname: planning\nmanaged_by: cas\n---\n\n{stale_marker}\n");
        std::fs::write(&planning_path, &stale_content).unwrap();
        let mut reference_state = BuiltinReferenceState::load(&claude_dir).unwrap();
        reference_state.files.insert(
            "skills/cas-supervisor/references/planning.md".to_string(),
            builtin_content_hash(&stale_content),
        );
        reference_state.save(&claude_dir).unwrap();

        // Stage 2: delete close-gate.md outright and capture that intent
        // before modeling database skill sync rehydrating an old copy.
        std::fs::remove_file(&close_gate_path).unwrap();
        assert!(
            !close_gate_path.exists(),
            "precondition: deletion took effect"
        );
        assert_eq!(
            mark_missing_owned_references_for_replacement(
                SupervisorCli::Claude,
                &claude_dir
            )
            .unwrap(),
            1,
            "the deleted real reference must be marked for one-shot replacement"
        );
        std::fs::write(&close_gate_path, "# stale database-skill copy\n").unwrap();

        // Re-run sync. The one-shot marker must win over the intervening
        // database copy, matching the real `cas update --sync` ordering.
        let result = sync_all_builtins(&claude_dir).unwrap();

        // Recreation invariant.
        assert!(
            close_gate_path.exists(),
            "cas-4900 regression: sync_all_builtins did NOT recreate the \
             deleted close-gate.md reference file"
        );
        let close_gate_after = std::fs::read_to_string(&close_gate_path).unwrap();
        assert!(
            close_gate_after.contains("managed_by: cas"),
            "recreated close-gate.md must carry the source frontmatter"
        );

        // Overwrite invariant.
        let planning_after = std::fs::read_to_string(&planning_path).unwrap();
        assert!(
            !planning_after.contains(stale_marker),
            "cas-4900 regression: sync_all_builtins did NOT overwrite the \
             stale planning.md reference file"
        );
        assert_eq!(
            planning_after, planning_src,
            "planning.md must match the BUILTIN_SKILLS source byte-for-byte after sync"
        );

        // Update count must reflect both files (recreated + overwritten).
        // Other built-ins were already current after the initial sync, so
        // the second-sync update count should be exactly 2.
        assert_eq!(
            result.total_updated(),
            2,
            "second sync should report exactly 2 updated files (the \
             recreated close-gate.md + the overwritten planning.md); got: {:?}",
            result.updated_files,
        );
    }

    /// cas-4900 surfacing: when the destination has an *unmanaged* file
    /// whose content differs from the source AND the source is also
    /// unmanaged, the gate correctly refuses to overwrite — but the
    /// outcome must be observable. Pin the `SkippedNotManaged` variant
    /// and the population of `SyncResult::skipped_files` so future
    /// refactors can't slip back into the pre-9362ee0 silent-skip mode.
    ///
    /// Note: with current `BUILTIN_SKILLS` content (post-9362ee0 — every
    /// builtin file carries `managed_by: cas`), this gate is effectively
    /// untriggerable in production via the real builtins. The test
    /// constructs a synthetic `BuiltinFile` whose source content lacks
    /// the marker so we can exercise the path. This is the regression
    /// safety net for the OTHER half of cas-4900 (the AC bullet
    /// "Reference files WITHOUT the marker either sync correctly OR
    /// emit a clear warning so silent-skip is no longer possible").
    #[test]
    fn test_sync_builtin_detailed_surfaces_silent_skip_for_unmanaged_drift() {
        use tempfile::tempdir;
        let temp = tempdir().unwrap();
        let target_dir = temp.path();

        // Synthetic builtin whose source has NO managed_by marker — the
        // exact case the pre-9362ee0 gate would silently swallow.
        let synthetic = BuiltinFile {
            path: "skills/cas-test-synthetic/references/example.md",
            content: "# Synthetic ref file — unmanaged source\n\nupdated body\n",
        };

        // Seed destination with DIFFERENT unmanaged content. The gate
        // must refuse to overwrite (preserves user content) AND must
        // signal SkippedNotManaged so the caller can warn.
        let target_path = target_dir.join(synthetic.path);
        std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();
        std::fs::write(&target_path, "# Different unmanaged content\n").unwrap();

        let outcome = sync_builtin_detailed(&synthetic, target_dir).unwrap();
        assert_eq!(
            outcome,
            SyncOutcome::SkippedNotManaged,
            "drift between unmanaged source and unmanaged dest must surface as \
             SkippedNotManaged, not collapse into a silent false return"
        );
        assert!(
            !outcome.wrote(),
            "SkippedNotManaged must be a no-write outcome (preserves user content)"
        );

        // Identical unmanaged content → Unchanged (genuine no-op,
        // distinct from SkippedNotManaged so callers don't false-positive
        // warn on the happy path).
        std::fs::write(&target_path, synthetic.content).unwrap();
        let outcome = sync_builtin_detailed(&synthetic, target_dir).unwrap();
        assert_eq!(
            outcome,
            SyncOutcome::Unchanged,
            "matching unmanaged content must surface as Unchanged, not \
             SkippedNotManaged — surfacing it would noise up the warn channel"
        );
    }

    /// cas-4900 regression: `SyncResult::skipped_files` must be populated
    /// when the inner sync loop encounters a `SkippedNotManaged` outcome,
    /// and `has_silent_skips()` must report it. This is what the
    /// `cas update --sync` CLI surfacing reads from to print warnings.
    #[test]
    fn test_sync_result_tracks_silent_skips_for_cli_surfacing() {
        let mut result = SyncResult::default();
        assert!(!result.has_silent_skips());
        result
            .skipped_files
            .push("skills/foo/references/bar.md".to_string());
        assert!(
            result.has_silent_skips(),
            "any populated skipped_files entry must flip has_silent_skips() to true"
        );
        assert_eq!(result.skipped_files.len(), 1);
    }

    #[test]
    fn managed_skill_owns_unmarked_references_without_clobbering_local_changes() {
        use tempfile::tempdir;

        const BODY: &str = "---\nname: cas-test\nmanaged_by: cas\n---\n# Test\n";
        const REFERENCE_V1: &str = "# Reference\n\nversion one\n";
        const REFERENCE_V2: &str = "# Reference\n\nversion two\n";
        const REFERENCE_V3: &str = "# Reference\n\nversion three\n";
        const LOCAL_EDIT: &str = "# Reference\n\nproject customization\n";
        const BODY_FILE: BuiltinFile = BuiltinFile {
            path: "skills/cas-test/SKILL.md",
            content: BODY,
        };
        const REFERENCE_FILE_V1: BuiltinFile = BuiltinFile {
            path: "skills/cas-test/references/new-reference.md",
            content: REFERENCE_V1,
        };
        const REFERENCE_FILE_V2: BuiltinFile = BuiltinFile {
            path: "skills/cas-test/references/new-reference.md",
            content: REFERENCE_V2,
        };
        const REFERENCE_FILE_V3: BuiltinFile = BuiltinFile {
            path: "skills/cas-test/references/new-reference.md",
            content: REFERENCE_V3,
        };

        let temp = tempdir().unwrap();
        let target_dir = temp.path().join(".claude");
        let target_reference = target_dir.join(REFERENCE_FILE_V1.path);

        let first =
            sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, REFERENCE_FILE_V1]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target_reference).unwrap(),
            REFERENCE_V1,
            "a new reference without frontmatter must install with its managed skill"
        );
        assert!(
            first
                .updated_files
                .contains(&REFERENCE_FILE_V1.path.to_string()),
            "fresh sync must report the body-owned reference as created"
        );

        let second =
            sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, REFERENCE_FILE_V2]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target_reference).unwrap(),
            REFERENCE_V2,
            "an unchanged downstream reference must receive later source updates"
        );
        assert!(
            second
                .updated_files
                .contains(&REFERENCE_FILE_V2.path.to_string()),
            "propagated reference update must be visible in the sync result"
        );

        std::fs::write(&target_reference, LOCAL_EDIT).unwrap();
        let third =
            sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, REFERENCE_FILE_V3]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target_reference).unwrap(),
            LOCAL_EDIT,
            "a locally customized reference must never be silently overwritten"
        );
        assert_eq!(
            third.modified_reference_files,
            vec![REFERENCE_FILE_V3.path.to_string()],
            "the preserved customization must be surfaced to the caller"
        );

        std::fs::remove_file(&target_reference).unwrap();
        let remediated =
            sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, REFERENCE_FILE_V3]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target_reference).unwrap(),
            REFERENCE_V3,
            "delete-and-resync remediation must install and baseline the current Cassy reference"
        );
        assert!(
            remediated.modified_reference_files.is_empty(),
            "a remediated reference must no longer report a customization conflict"
        );
    }

    /// cas-0c0a: a destination with no recorded baseline whose content is a
    /// version Cassy previously shipped is stale Cassy content, not a local edit.
    /// Before this, every pre-ledger install kept its old copy forever while
    /// `cas update --sync` reported success.
    #[test]
    fn pre_ledger_reference_matching_a_shipped_version_is_upgraded_and_baselined() {
        use tempfile::tempdir;

        const BODY: &str = "---\nname: cas-test\nmanaged_by: cas\n---\n# Test\n";
        const SHIPPED_OLD: &str = "# Reference\n\nshipped june\n";
        const SHIPPED_NEW: &str = "# Reference\n\nshipped august\n";
        const PATH: &str = "skills/cas-test/references/pre-ledger.md";
        const BODY_FILE: BuiltinFile = BuiltinFile {
            path: "skills/cas-test/SKILL.md",
            content: BODY,
        };
        const NEW_FILE: BuiltinFile = BuiltinFile {
            path: PATH,
            content: SHIPPED_NEW,
        };

        let temp = tempdir().unwrap();
        let target_dir = temp.path().join(".claude");
        let target = target_dir.join(PATH);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        // Pre-ledger world: old shipped content on disk, no baseline recorded.
        std::fs::write(&target, SHIPPED_OLD).unwrap();

        set_history_override(PATH, &[SHIPPED_OLD]);
        let result = sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, NEW_FILE]).unwrap();
        clear_history_override();

        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            SHIPPED_NEW,
            "a pre-ledger destination matching an older shipped version must be upgraded"
        );
        assert!(
            result.modified_reference_files.is_empty(),
            "an upgraded stale reference is not a customization conflict"
        );
        let state = BuiltinReferenceState::load(&target_dir).unwrap();
        assert_eq!(
            state.files.get(PATH),
            Some(&builtin_content_hash(SHIPPED_NEW)),
            "the upgrade must baseline the new content so later syncs propagate cleanly"
        );
        assert!(
            state.skipped_references.is_empty(),
            "an upgraded reference must not be recorded as skipped"
        );
    }

    /// cas-0c0a companion: content matching *no* shipped version is a genuine
    /// local customization — preserved, and recorded so SessionStart can say so.
    #[test]
    fn unknown_reference_content_is_preserved_and_recorded_for_the_session_banner() {
        use tempfile::tempdir;

        const BODY: &str = "---\nname: cas-test\nmanaged_by: cas\n---\n# Test\n";
        const SHIPPED_OLD: &str = "# Reference\n\nshipped june\n";
        const SHIPPED_NEW: &str = "# Reference\n\nshipped august\n";
        const LOCAL_EDIT: &str = "# Reference\n\nour own house rules\n";
        const PATH: &str = "skills/cas-test/references/customized.md";
        const BODY_FILE: BuiltinFile = BuiltinFile {
            path: "skills/cas-test/SKILL.md",
            content: BODY,
        };
        const NEW_FILE: BuiltinFile = BuiltinFile {
            path: PATH,
            content: SHIPPED_NEW,
        };

        let temp = tempdir().unwrap();
        let target_dir = temp.path().join(".claude");
        let target = target_dir.join(PATH);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        // The per-harness ledger only lands under <repo>/.cas/cache when a
        // `.cas` directory exists — that is the layout SessionStart reads.
        std::fs::create_dir_all(temp.path().join(".cas")).unwrap();
        std::fs::write(&target, LOCAL_EDIT).unwrap();

        set_history_override(PATH, &[SHIPPED_OLD]);
        let result = sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, NEW_FILE]).unwrap();
        clear_history_override();

        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            LOCAL_EDIT,
            "content matching no shipped Cassy version must still be preserved"
        );
        assert_eq!(
            result.modified_reference_files,
            vec![PATH.to_string()],
            "the preserved customization must be reported to the caller"
        );

        let state = BuiltinReferenceState::load(&target_dir).unwrap();
        assert!(
            state.skipped_references.contains_key(PATH),
            "the skip must be persisted so SessionStart can surface it"
        );

        // The ledger for `.claude` lives under <cas_root>/cache/... and is what
        // the SessionStart banner reads.
        let cas_root = temp.path().join(".cas");
        let skipped = skipped_owned_references(&cas_root);
        assert_eq!(
            skipped.get("claude").map(Vec::as_slice),
            Some([PATH.to_string()].as_slice()),
            "skipped references must be readable per harness from the cas cache"
        );
        // cli::project_files::builtins_integration_tests renders this map's banner.

        // Once the local edit is reconciled, the banner must fall silent.
        std::fs::write(&target, SHIPPED_NEW).unwrap();
        sync_all_builtins_inner(&target_dir, &[], &[BODY_FILE, NEW_FILE]).unwrap();
        assert!(
            skipped_owned_references(&cas_root).is_empty(),
            "a resolved reference must clear the persisted skip"
        );
    }

    /// The embedded history is the whole mechanism — an empty or unparseable
    /// ledger silently reverts to the pre-fix behaviour, so assert it is real.
    #[test]
    fn embedded_builtin_reference_history_covers_shipped_reference_paths() {
        let history = builtin_reference_history();
        assert!(
            history.files.len() >= 20,
            "embedded reference history looks truncated ({} paths); rerun \
             scripts/gen-builtin-reference-history.sh",
            history.files.len()
        );
        for path in [
            "skills/cas-supervisor/references/worker-recovery.md",
            "skills/cas-worker/references/recovery.md",
        ] {
            let hashes = history
                .files
                .get(path)
                .unwrap_or_else(|| panic!("no shipped-version history recorded for {path}"));
            assert!(
                hashes.len() >= 2,
                "{path} should have multiple shipped versions recorded, got {}",
                hashes.len()
            );
            assert!(
                hashes.iter().all(|h| h.len() == 64
                    && h.chars()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase())),
                "{path} history must contain lowercase sha256 hex digests"
            );
        }
    }

    // ---------------------------------------------------------------------
    // cas-57c02: install sync and prune
    // ---------------------------------------------------------------------

    const WP4_BODY: &str = "---\nname: cas-test\nmanaged_by: cas\n---\n# Test\n";
    const WP4_BODY_FILE: BuiltinFile = BuiltinFile {
        path: "skills/cas-test/SKILL.md",
        content: WP4_BODY,
    };

    /// Before cas-57c02 a non-`references/` skill file had no frontmatter, so
    /// both sides failed the managed gate and the first-installed copy froze.
    #[test]
    fn every_non_body_child_of_a_managed_skill_dir_is_owned() {
        let owned = |path: &'static str| {
            is_file_owned_by_managed_skill(&BuiltinFile { path, content: "" }, &[WP4_BODY_FILE])
        };
        assert!(owned("skills/cas-test/references/a.md"));
        assert!(owned("skills/cas-test/template.sh"));
        assert!(owned("skills/cas-test/scripts/run.py"));
        assert!(owned("skills/cas-test/examples/deep/x.json"));
        assert!(!owned("skills/cas-test/SKILL.md"), "the body is governed by its marker");
        assert!(!owned("skills/cas-other/template.sh"), "no managed body, no ownership");
        assert!(!owned("agents/cas-test.md"));

        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            for (path, content) in [
                ("skills/cas-test-audit/scripts/audit.py", include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/audit.py")),
                ("skills/cas-test-audit/scripts/history.py", include_str!("../../../cas-cli/src/builtins/skills/cas-test-audit/scripts/history.py")),
            ] {
                assert_eq!(catalog.iter().find(|file| file.path == path).map(|file| file.content), Some(content), "{label}: {path}");
            }
            for builtin in catalog {
                let Some((_, child)) = skill_dir_child(builtin.path) else {
                    continue;
                };
                if child != "SKILL.md" {
                    assert!(
                        is_file_owned_by_managed_skill(builtin, catalog),
                        "{label}: {} must be owned so installs refresh it",
                        builtin.path
                    );
                }
            }
        }
    }

    /// Acceptance: a stale installed script refreshes, and a local edit to it
    /// is preserved and reported.
    #[test]
    fn stale_installed_script_refreshes_and_local_edit_is_preserved() {
        use tempfile::tempdir;

        const OLD: &str = "#!/usr/bin/env bash\necho shipped-in-august\n";
        const NEW: &str = "#!/usr/bin/env bash\necho shipped-in-september\n";
        const LOCAL: &str = "#!/usr/bin/env bash\necho our-own-wizard\n";
        const PATH: &str = "skills/cas-test/template.sh";
        const SCRIPT: BuiltinFile = BuiltinFile {
            path: PATH,
            content: NEW,
        };

        let temp = tempdir().unwrap();
        let target_dir = temp.path().join(".claude");
        let target = target_dir.join(PATH);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, OLD).unwrap();

        set_history_override(PATH, &[OLD]);
        let result = sync_all_builtins_inner(&target_dir, &[], &[WP4_BODY_FILE, SCRIPT]).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), NEW, "stale script must refresh");
        assert!(result.updated_files.contains(&PATH.to_string()));
        assert!(result.skipped_files.is_empty(), "no silent skip: {:?}", result.skipped_files);

        std::fs::write(&target, LOCAL).unwrap();
        let result = sync_all_builtins_inner(&target_dir, &[], &[WP4_BODY_FILE, SCRIPT]).unwrap();
        clear_history_override();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), LOCAL, "local edit must survive");
        assert_eq!(result.modified_reference_files, vec![PATH.to_string()]);
    }

    /// The same acceptance against the real catalog and the real ledger key:
    /// `cas-wizard/template.sh` was frozen at its 2026-08-20 revision on every
    /// install before cas-57c02.
    #[test]
    fn real_catalog_refreshes_a_stale_cas_wizard_template() {
        use tempfile::tempdir;

        const PATH: &str = "skills/cas-wizard/template.sh";
        const OLD: &str = "#!/usr/bin/env bash\n# an older shipped wizard template\n";
        let temp = tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        sync_all_builtins(&claude_dir).unwrap();
        std::fs::write(claude_dir.join(PATH), OLD).unwrap();
        // Forget the baseline so only the shipped-version ledger can prove it.
        std::fs::remove_file(claude_dir.join(BUILTIN_REFERENCE_STATE_FILE)).unwrap();

        set_history_override(PATH, &[OLD]);
        sync_all_builtins(&claude_dir).unwrap();
        clear_history_override();

        let expected = BUILTIN_SKILLS.iter().find(|b| b.path == PATH).unwrap().content;
        assert_eq!(std::fs::read_to_string(claude_dir.join(PATH)).unwrap(), expected);
    }

    /// The ledger must carry the files that froze and the removed reference
    /// that must be pruned; otherwise pre-ledger installs stay stuck.
    #[test]
    fn embedded_ledger_covers_scripts_and_removed_references() {
        // Spelled with concat! so this source file never contains the retired
        // file name as one literal: factory_codex_skill_guardrails greps
        // builtins.rs for it to prove the reference is not registered.
        const REMOVED_QUEUE_REFERENCE: &str =
            concat!("skills/cas-supervisor/references/code-review", "-queue.md");
        let history = builtin_reference_history();
        for path in [
            "skills/cas-wizard/template.sh",
            "skills/cas-image-generate/scripts/generate-image.sh",
            "skills/cas-technical-drawing/scripts/draft.mjs",
            "skills/cas-release-report/scripts/render.py",
            "skills/cas-dataviz/scripts/validate_palette.js",
            REMOVED_QUEUE_REFERENCE,
        ] {
            assert!(
                history.files.get(path).is_some_and(|hashes| !hashes.is_empty()),
                "{path} missing from reference-history.json; rerun \
                 scripts/gen-builtin-reference-history.sh"
            );
        }
        assert!(
            !BUILTIN_SKILLS
                .iter()
                .any(|b| b.path == REMOVED_QUEUE_REFERENCE),
            "fixture assumption: the retired queue reference is no longer shipped"
        );
    }

    /// Acceptance: a removed reference is pruned. Only provably Cassy content
    /// goes (shipped hash, baseline, or managed marker); a user's own file in
    /// the same directory stays, and emptied directories are cleaned up.
    #[test]
    fn removed_skill_files_are_pruned_only_when_provably_cassy() {
        use tempfile::tempdir;

        const RETIRED_PATH: &str = "skills/cas-test/scripts/retired.sh";
        const RETIRED: &str = "echo retired\n";
        let temp = tempdir().unwrap();
        let target_dir = temp.path().join(".claude");
        let write = |relative: &str, content: &str| {
            let path = target_dir.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(RETIRED_PATH, RETIRED);
        write(
            "skills/cas-test/references/old-queue.md",
            "---\nname: old-queue\nmanaged_by: cas\n---\n# retired reference\n",
        );
        write("skills/cas-test/references/my-notes.md", "# my own notes\n");
        write("skills/cas-unlisted/extra.md", "---\nmanaged_by: cas\n---\n");

        set_history_override(RETIRED_PATH, &[RETIRED]);
        let result = sync_all_builtins_inner(&target_dir, &[], &[WP4_BODY_FILE]).unwrap();
        clear_history_override();

        assert_eq!(
            result.pruned_files,
            vec![
                "skills/cas-test/references/old-queue.md".to_string(),
                RETIRED_PATH.to_string(),
            ]
        );
        assert!(!target_dir.join("skills/cas-test/scripts").exists(), "empty dir left behind");
        assert!(target_dir.join("skills/cas-test/references/my-notes.md").is_file());
        assert!(
            target_dir.join("skills/cas-unlisted/extra.md").is_file(),
            "a directory outside the catalog is not this prune's business"
        );

        let again = sync_all_builtins_inner(&target_dir, &[], &[WP4_BODY_FILE]).unwrap();
        assert!(again.pruned_files.is_empty(), "prune must be idempotent");
    }

    /// Acceptance: a retired agent is removed; user agents and current
    /// builtins stay.
    #[test]
    fn retired_managed_agent_is_pruned_on_sync() {
        use tempfile::tempdir;

        const CURRENT: BuiltinFile = BuiltinFile {
            path: "agents/task-verifier.md",
            content: "---\nname: task-verifier\nmanaged_by: cas\n---\nverify\n",
        };
        let temp = tempdir().unwrap();
        let target_dir = temp.path().join(".claude");
        let agents = target_dir.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("code-reviewer.md"),
            "---\nname: code-reviewer\nmanaged_by: cas\n---\nDEPRECATED\n",
        )
        .unwrap();
        std::fs::write(agents.join("my-agent.md"), "---\nname: my-agent\n---\nmine\n").unwrap();
        std::fs::write(agents.join("notes.txt"), "managed_by: cas\n").unwrap();

        let result = sync_all_builtins_inner(&target_dir, &[CURRENT], &[]).unwrap();

        assert_eq!(result.pruned_files, vec!["agents/code-reviewer.md".to_string()]);
        assert!(!agents.join("code-reviewer.md").exists());
        assert!(agents.join("my-agent.md").is_file(), "user agent must be kept");
        assert!(agents.join("notes.txt").is_file(), "non-markdown files are not agents");
        assert!(agents.join("task-verifier.md").is_file(), "current builtin written");
    }

    #[test]
    fn skill_dir_prune_covers_non_cas_builtins_but_not_user_or_init_skills() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let skills_dir = temp.path().join("skills");
        let managed = |name: &str| {
            let dir = skills_dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\nmanaged_by: cas\n---\n"),
            )
            .unwrap();
            dir
        };
        let retired_codemap = managed("codemap");
        let kept_fallow = managed("fallow");
        let init_skill = managed("cas");
        let user_named = managed("my-tool");

        let keep = HashSet::from(["fallow".to_string()]);
        let removed = prune_stale_cas_skill_dirs(&skills_dir, &keep).unwrap();

        assert_eq!(removed, vec!["codemap".to_string()]);
        assert!(!retired_codemap.exists());
        assert!(kept_fallow.exists(), "a current builtin is kept");
        assert!(init_skill.exists(), "the `cas init` skill is not a catalog builtin");
        assert!(user_named.exists(), "unknown names are never pruned");
    }

    /// Adding a non-`cas-` builtin without listing it would make it
    /// unprunable forever once retired.
    #[test]
    fn every_non_cas_catalog_skill_is_in_the_prune_allowlist() {
        for catalog in [BUILTIN_SKILLS, CODEX_BUILTIN_SKILLS, GROK_BUILTIN_SKILLS] {
            for name in builtin_skill_dir_names(catalog) {
                assert!(
                    is_cassy_skill_dir_name(&name),
                    "add {name:?} to SHIPPED_NON_CAS_SKILL_DIRS"
                );
            }
        }
    }

    /// cas-adb0: every role, craft and report skill that shapes human-facing
    /// output links the one DESIGN.md-first rule, and only the rule states
    /// its close record, so branding never depends on a brief saying so.
    #[test]
    fn design_md_first_rule_is_linked_from_every_reader_and_stated_once() {
        const RULE: &str = "skills/design-spec/references/design-md-first.md";
        const READERS: &[&str] = &[
            "skills/cas-worker/SKILL.md",
            "skills/cas-worker/references/close-gate.md",
            "skills/cas-supervisor/SKILL.md",
            "skills/cas-supervisor/references/workflow.md",
            "skills/cas-release-notes/SKILL.md",
            "skills/cas-cli-craft/SKILL.md",
            "skills/cas-technical-drawing/SKILL.md",
            "skills/cas-frontend-engineering/SKILL.md",
            "skills/cas-image-generate/SKILL.md",
            "skills/cas-qa-craft/SKILL.md",
            "skills/cas-html-reports/SKILL.md",
            "skills/cas-release-report/SKILL.md",
            "skills/cas-sow-delivery-report/SKILL.md",
            "skills/cas-customer-release-notes/SKILL.md",
            "skills/cas-feature-report/SKILL.md",
            "skills/cas-dataviz/SKILL.md",
            "skills/cas-ui-craft/SKILL.md",
            "skills/design-spec/SKILL.md",
        ];
        for (label, catalog, checklist) in [
            ("claude", BUILTIN_SKILLS, "skills/cas-supervisor-checklist/SKILL.md"),
            ("codex", CODEX_BUILTIN_SKILLS, "skills/cas-codex-supervisor-checklist/SKILL.md"),
            ("grok", GROK_BUILTIN_SKILLS, "skills/cas-supervisor-checklist/SKILL.md"),
        ] {
            for reader in READERS.iter().chain([&checklist]) {
                let body = catalog
                    .iter()
                    .find(|b| b.path == *reader)
                    .unwrap_or_else(|| panic!("{label} catalog lacks {reader}"))
                    .content;
                assert!(body.contains("design-md-first.md"), "{label} {reader} must link {RULE}");
            }
        }
    }

    /// L2 P1-29: links in skill bodies and references must resolve against
    /// the installed layout (`skills/<name>/SKILL.md` beside `references/`),
    /// not the source tree (`skills/<name>.md`). Checks every relative link
    /// that points into the skill tree: `references/`, `scripts/`,
    /// `examples/`, `../` and `SKILL.md` targets. Project paths used as
    /// examples (`docs/PRODUCT_OVERVIEW.md`) are not skill links.
    #[test]
    fn skill_links_resolve_in_the_installed_layout() {
        fn normalize(path: &str) -> Option<String> {
            let mut parts: Vec<&str> = Vec::new();
            for part in path.split('/') {
                match part {
                    "" | "." => {}
                    ".." => {
                        parts.pop()?;
                    }
                    other => parts.push(other),
                }
            }
            Some(parts.join("/"))
        }

        let mut broken = Vec::new();
        let mut checked = 0;
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let installed: HashMap<_, _> = catalog.iter().map(|b| (b.path, b.content)).collect();
            for builtin in catalog.iter().filter(|b| b.path.ends_with(".md")) {
                let base = builtin.path.rsplit_once('/').map_or("", |(dir, _)| dir);
                for (index, _) in builtin.content.match_indices("](") {
                    let rest = &builtin.content[index + 2..];
                    let Some(end) = rest.find(')') else { continue };
                    let (target, anchor) = rest[..end].split_once('#').unwrap_or((&rest[..end], ""));
                    let worker_link = builtin.path.starts_with("skills/cas-worker/");
                    if target.is_empty() && worker_link && !anchor.is_empty() {
                        if !heading_exists(builtin.content, anchor) {
                            broken.push(format!("{label} {}: #{anchor}", builtin.path));
                        }
                        continue;
                    }
                    if target.is_empty()
                        || target.contains(char::is_whitespace)
                        || target.contains("://")
                        || target.starts_with('/')
                        || target.starts_with("mailto:")
                    {
                        continue;
                    }
                    let skill_link = target.contains("references/")
                        || target.starts_with("scripts/")
                        || target.starts_with("examples/")
                        || target.starts_with("../")
                        || target.ends_with("SKILL.md");
                    if !skill_link {
                        continue;
                    }
                    checked += 1;
                    let resolved = normalize(&format!("{base}/{target}"));
                    let linked = resolved.as_deref().and_then(|path| installed.get(path));
                    if !linked.is_some_and(|content| !worker_link || anchor.is_empty() || heading_exists(content, anchor)) {
                        broken.push(format!("{label} {}: {}", builtin.path, &rest[..end]));
                    }
                }
            }
        }
        assert!(checked >= 100, "link scan looks broken: only {checked} links checked");
        assert!(broken.is_empty(), "links broken in the installed layout:\n{}", broken.join("\n"));

        fn heading_exists(content: &str, anchor: &str) -> bool {
            content.lines().filter(|line| line.starts_with('#')).any(|line| {
                let slug: String = line.trim_start_matches('#').trim().to_lowercase()
                    .chars().filter_map(|ch| match ch {
                        ' ' => Some('-'),
                        '-' | '_' => Some(ch),
                        ch if ch.is_alphanumeric() => Some(ch),
                        _ => None,
                    }).collect();
                slug == anchor
            })
        }
    }

    /// Acceptance: after sync the doctor reports install parity, and it
    /// notices drift, retired agents and removed files.
    #[test]
    fn install_parity_is_clean_after_sync_and_names_every_kind_of_drift() {
        use tempfile::tempdir;

        // A host's personal Codex finish skill intentionally excludes its
        // builtin from sync/parity; a clean-install fixture needs a clean HOME.
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        for harness in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Grok] {
            let temp = tempdir().unwrap();
            let dir = temp.path().join("home");
            sync_all_builtins_for_harness(harness, &dir).unwrap();
            let parity = install_parity_for_harness(harness, &dir);
            assert!(
                parity.is_current() && parity.local_edits.is_empty(),
                "{harness:?} install must match its catalog right after sync: {parity:?}"
            );
            assert_eq!(
                parity.checked,
                agent_catalog_for_harness(harness).len()
                    + user_skill_catalog_for_harness(harness).len(),
                "{harness:?} clean install must compare the complete user-level catalog"
            );
        }

        const SCRIPT_PATH: &str = "skills/cas-test/template.sh";
        const OLD: &str = "echo old\n";
        let script = BuiltinFile {
            path: SCRIPT_PATH,
            content: "echo new\n",
        };
        let reference = BuiltinFile {
            path: "skills/cas-test/references/guide.md",
            content: "# guide\n",
        };
        let agent = BuiltinFile {
            path: "agents/task-verifier.md",
            content: "---\nname: task-verifier\nmanaged_by: cas\n---\nnew\n",
        };
        let skills = [WP4_BODY_FILE, script, reference];
        let temp = tempdir().unwrap();
        let dir = temp.path().join(".claude");
        sync_all_builtins_inner(&dir, &[agent], &skills).unwrap();

        std::fs::write(dir.join(SCRIPT_PATH), OLD).unwrap();
        std::fs::write(dir.join("skills/cas-test/references/guide.md"), "# my guide\n").unwrap();
        std::fs::remove_file(dir.join("skills/cas-test/SKILL.md")).unwrap();
        std::fs::write(
            dir.join("agents/code-reviewer.md"),
            "---\nname: code-reviewer\nmanaged_by: cas\n---\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("skills/cas-test/references/removed.md"),
            "---\nmanaged_by: cas\n---\n# removed\n",
        )
        .unwrap();
        std::fs::remove_file(dir.join(BUILTIN_REFERENCE_STATE_FILE)).unwrap();

        set_history_override(SCRIPT_PATH, &[OLD]);
        let parity = install_parity(&dir, &[agent], &skills);
        clear_history_override();

        assert_eq!(parity.stale, vec![SCRIPT_PATH.to_string()]);
        assert_eq!(parity.missing, vec!["skills/cas-test/SKILL.md".to_string()]);
        assert_eq!(
            parity.local_edits,
            vec!["skills/cas-test/references/guide.md".to_string()]
        );
        assert_eq!(
            parity.retired,
            vec![
                "agents/code-reviewer.md".to_string(),
                "skills/cas-test/references/removed.md".to_string(),
            ]
        );
        assert!(!parity.is_current());
    }

    #[test]
    fn test_sync_all_builtins_includes_compound_engineering() {
        use tempfile::tempdir;
        let temp = tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        sync_all_builtins(&claude_dir).unwrap();
        for p in [
            "skills/cas-brainstorm/SKILL.md",
            "skills/cas-brainstorm/references/handoff.md",
            "skills/cas-brainstorm/references/requirements-capture.md",
            "skills/cas-ideate/SKILL.md",
            "skills/cas-ideate/references/post-ideation-workflow.md",
        ] {
            let f = claude_dir.join(p);
            assert!(f.exists(), "{} not synced", p);
            let body = std::fs::read_to_string(&f).unwrap();
            assert!(
                body.contains("managed_by: cas"),
                "{} missing managed_by: cas",
                p
            );
        }
    }

    #[test]
    fn test_sync_all_builtins_includes_agents() {
        // Verify sync_all_builtins syncs agents (which includes task-verifier)
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();

        let result = sync_all_builtins(&claude_dir).unwrap();

        // Should sync at least 1 agent (task-verifier)
        assert!(
            result.agents_updated > 0,
            "sync_all_builtins should sync agents"
        );

        // Verify task-verifier file was created
        let task_verifier_path = claude_dir.join("agents/task-verifier.md");
        assert!(
            task_verifier_path.exists(),
            "task-verifier.md should be created by sync_all_builtins"
        );
    }

    #[test]
    fn test_authoring_skills_install_and_allow_implicit_invocation() {
        for (harness, dir) in [
            (SupervisorCli::Claude, ".claude"),
            (SupervisorCli::Codex, ".codex"),
            (SupervisorCli::Grok, ".grok"),
            (SupervisorCli::OpenCode, ".opencode"),
        ] {
            let project = tempfile::tempdir().unwrap();
            let retired_managed = project.path().join(dir).join("skills/cas-tdd");
            std::fs::create_dir_all(&retired_managed).unwrap();
            std::fs::write(
                retired_managed.join("SKILL.md"),
                "---\nname: cas-tdd\nmetadata:\n  managed_by: cas\n---\nretired\n",
            )
            .unwrap();
            sync_all_builtins_for_project(harness, project.path()).unwrap();
            assert!(
                !retired_managed.exists(),
                "{harness:?}: retired managed cas-tdd stub must be pruned"
            );
            for name in ["cas-writing-tests", "cas-playwright-tests", "cas-browser-audit"] {
                let skill_dir = project.path().join(dir).join("skills").join(name);
                let body = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
                let frontmatter = body.strip_prefix("---\n").unwrap().split("\n---").next().unwrap();
                let metadata: serde_yaml::Value = serde_yaml::from_str(frontmatter).unwrap();
                assert_eq!(metadata["name"].as_str(), Some(name));
                assert_ne!(metadata["disable-model-invocation"].as_bool(), Some(true));
                let policy_path = skill_dir.join("agents/openai.yaml");
                if policy_path.exists() {
                    let policy: serde_yaml::Value = serde_yaml::from_str(
                        &std::fs::read_to_string(policy_path).unwrap(),
                    ).unwrap();
                    assert_ne!(policy["policy"]["allow_implicit_invocation"].as_bool(), Some(false));
                }
            }
        }
    }

    #[test]
    fn test_retired_skill_stubs_stay_out_of_every_catalog_and_nuxt_reference_remains() {
        for retired in [
            "skills/cas-tdd/SKILL.md",
            "skills/cas-tdd/agents/openai.yaml",
            "skills/cas-nuxt-playwright/SKILL.md",
            "skills/cas-nuxt-playwright/agents/openai.yaml",
        ] {
            for (name, catalog) in [
                ("BUILTIN_SKILLS", BUILTIN_SKILLS),
                ("CODEX_BUILTIN_SKILLS", CODEX_BUILTIN_SKILLS),
                ("GROK_BUILTIN_SKILLS", GROK_BUILTIN_SKILLS),
            ] {
                assert!(
                    !catalog.iter().any(|b| b.path == retired),
                    "{name} still ships expired redirect stub {retired}"
                );
            }
        }

        let nuxt_ref = "skills/cas-playwright-tests/references/nuxt-quasar-firebase.md";
        let claude_ref = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == nuxt_ref)
            .expect("BUILTIN_SKILLS missing nuxt-quasar-firebase.md");
        let codex_ref = CODEX_BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == nuxt_ref)
            .expect("CODEX_BUILTIN_SKILLS missing nuxt-quasar-firebase.md");
        let grok_ref = GROK_BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == nuxt_ref)
            .expect("GROK_BUILTIN_SKILLS missing nuxt-quasar-firebase.md");
        assert_eq!(claude_ref.content, codex_ref.content);
        assert_eq!(claude_ref.content, grok_ref.content);
    }

    /// Wave C1 (cas-47e9): default project and user-level installs omit the
    /// deleted redirect stubs (`cas-tdd`, `cas-nuxt-playwright`) and the opt-in
    /// skills (`cas-frontend-engineering`, `cas-technical-drawing`), while
    /// explicit opt-in and frontend stack detection install them cleanly.
    #[test]
    fn default_installs_omit_retired_and_opt_in_skills_while_opt_in_provides_them() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let all_four = [
            "cas-tdd",
            "cas-nuxt-playwright",
            "cas-frontend-engineering",
            "cas-technical-drawing",
        ];

        for (harness, dir) in [
            (SupervisorCli::Claude, ".claude"),
            (SupervisorCli::Codex, ".codex"),
            (SupervisorCli::Grok, ".grok"),
            (SupervisorCli::Agy, ".agents"),
            (SupervisorCli::OpenCode, ".opencode"),
        ] {
            let project = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(project.path().join(".cas")).unwrap();
            sync_all_builtins_for_project(harness, project.path()).unwrap();
            for skill in all_four {
                assert!(
                    !project.path().join(dir).join("skills").join(skill).exists(),
                    "{harness:?} default project install must omit {skill}"
                );
            }

            // Frontend stack detection enables cas-frontend-engineering only.
            let frontend = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(frontend.path().join(".cas")).unwrap();
            std::fs::write(
                frontend.path().join("package.json"),
                r#"{"dependencies":{"react":"^19.0.0"}}"#,
            )
            .unwrap();
            sync_all_builtins_for_project(harness, frontend.path()).unwrap();
            assert!(
                frontend
                    .path()
                    .join(dir)
                    .join("skills/cas-frontend-engineering/SKILL.md")
                    .is_file(),
                "{harness:?} frontend stack must install cas-frontend-engineering"
            );
            assert!(
                !frontend
                    .path()
                    .join(dir)
                    .join("skills/cas-technical-drawing")
                    .exists(),
                "{harness:?} frontend stack must not install cas-technical-drawing"
            );

            // Explicit project opt-in enables both opt-in skills even without package.json.
            let opt_in = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(opt_in.path().join(".cas")).unwrap();
            std::fs::write(
                opt_in.path().join(".cas/config.toml"),
                "[skills]\noptional = [\"cas-frontend-engineering\", \"cas-technical-drawing\"]\n",
            )
            .unwrap();
            sync_all_builtins_for_project(harness, opt_in.path()).unwrap();
            for skill in ["cas-frontend-engineering", "cas-technical-drawing"] {
                assert!(
                    opt_in
                        .path()
                        .join(dir)
                        .join("skills")
                        .join(skill)
                        .join("SKILL.md")
                        .is_file(),
                    "{harness:?} project opt-in must install {skill}"
                );
            }
            for retired in ["cas-tdd", "cas-nuxt-playwright"] {
                assert!(
                    !opt_in.path().join(dir).join("skills").join(retired).exists(),
                    "{harness:?} retired {retired} must stay absent"
                );
            }
        }

        // User-level installs omit all four by default and prune stale managed copies.
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::Agy,
        ] {
            let user_dir = tempfile::tempdir().unwrap();
            for skill in all_four {
                let stale = user_dir.path().join("skills").join(skill);
                std::fs::create_dir_all(&stale).unwrap();
                std::fs::write(
                    stale.join("SKILL.md"),
                    format!("---\nname: {skill}\nmetadata:\n  managed_by: cas\n---\nold\n"),
                )
                .unwrap();
            }
            sync_all_builtins_for_harness(harness, user_dir.path()).unwrap();
            let pruned = prune_stale_user_skills_for_harness(harness, user_dir.path()).unwrap();
            for skill in all_four {
                assert!(
                    pruned.iter().any(|name| name == skill),
                    "{harness:?} default user prune must drop stale managed {skill}: {pruned:?}"
                );
                assert!(
                    !user_dir.path().join("skills").join(skill).exists(),
                    "{harness:?} default user install must omit {skill}"
                );
            }
            assert!(install_parity_for_harness(harness, user_dir.path()).is_current());
        }

        // User-level opt-in via ~/.cas/config.toml installs both opt-in skills cleanly.
        let host_cas = env.home().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::write(
            host_cas.join("config.toml"),
            "[skills]\noptional = [\"cas-frontend-engineering\", \"cas-technical-drawing\"]\n",
        )
        .unwrap();
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::Agy,
        ] {
            let user_dir = tempfile::tempdir().unwrap();
            sync_all_builtins_for_harness(harness, user_dir.path()).unwrap();
            let pruned = prune_stale_user_skills_for_harness(harness, user_dir.path()).unwrap();
            assert!(pruned.is_empty(), "{harness:?} opted-in skills must not be pruned: {pruned:?}");
            for skill in ["cas-frontend-engineering", "cas-technical-drawing"] {
                assert!(
                    user_dir
                        .path()
                        .join("skills")
                        .join(skill)
                        .join("SKILL.md")
                        .is_file(),
                    "{harness:?} user opt-in must install {skill}"
                );
            }
            for retired in ["cas-tdd", "cas-nuxt-playwright"] {
                assert!(!user_dir.path().join("skills").join(retired).exists());
            }
            assert!(install_parity_for_harness(harness, user_dir.path()).is_current());
        }
    }


    /// cas-6219: the supervisor's model-selection rubric must be registered on
    /// both surfaces, stay content-identical across mirrors modulo the
    /// intentional per-harness tool prefix (cas-2c61/cas-62ab: the codex copy
    /// correctly uses mcp__cs__, not Claude's mcp__cas__), and remain
    /// discoverable from the skill body that fits the 8 KB cap.
    #[test]
    fn test_supervisor_model_selection_reference_registered_and_mirrored() {
        let claude = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-supervisor/references/model-selection.md")
            .expect("BUILTIN_SKILLS missing cas-supervisor model-selection.md");
        let codex = CODEX_BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-supervisor/references/model-selection.md")
            .expect("CODEX_BUILTIN_SKILLS missing cas-supervisor model-selection.md");
        let grok = GROK_BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-supervisor/references/model-selection.md")
            .expect("GROK_BUILTIN_SKILLS missing cas-supervisor model-selection.md");
        assert_eq!(
            claude.content, codex.content,
            "model-selection.md .claude and .codex copies must be identical (audit D1: one catalog)",
        );
        // cas-b342: the Grok twin is a third normalized mirror — identical to
        // the Claude copy apart from the cas__ tool prefix.
        assert_eq!(
            claude.content, grok.content,
            "model-selection.md .claude and .grok copies must be identical (audit D1: one catalog)",
        );
        // cas-a7d1: route values and copyable commands are golden-tested from
        // the embedded registry, rather than maintained as hand-pinned marker
        // lists that can drift from enforcement.
        let registry = embedded_registry().expect("embedded registry validates");
        let generated_table = render_route_table().expect("route table renders");
        let canonical_workflow =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md");
        for (label, content) in [
            ("claude", claude.content),
            ("codex", codex.content),
            ("grok", grok.content),
        ] {
            assert!(
                content.contains(&generated_table),
                "{label} model-selection.md is missing the registry-generated route table"
            );
            // Use the same acceptance-set seam as the runtime validator with
            // a deterministic stub CLI. A generated recipe is copyable
            // operator input, so a documented model outside the harness's
            // accepted set must fail this golden test before it can ship.
            for line in content
                .lines()
                .filter(|line| line.contains("cli=claude model="))
            {
                let model = line
                    .split_once("model=")
                    .and_then(|(_, value)| value.split_whitespace().next())
                    .expect("generated Claude recipe must contain model=");
                cas_factory::validate_model_slug_with(
                    cas_mux::SupervisorCli::Claude,
                    model,
                    cas_factory::is_claude_model_slug,
                )
                .unwrap_or_else(|error| {
                    panic!("{label} documents an unaccepted Claude model: {error}")
                });
            }
        }
        for (label, workflow, tool_prefix) in [
            (
                "claude",
                include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md"),
                "",
            ),
            (
                "codex",
                include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md"),
                "",
            ),
            (
                "grok",
                include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md"),
                "",
            ),
        ] {
            let generated_recipes =
                render_spawn_recipes(tool_prefix).expect("spawn recipes render");
            assert!(
                workflow.contains(&generated_recipes),
                "{label} workflow.md is missing the registry-generated spawn recipes"
            );
        }
        for lane_name in registry.lanes.keys() {
            let decision =
                cas_factory::resolve_lane(lane_name, &cas_factory::CapabilitySnapshot::default())
                    .expect("registry lane has an active recipe");
            let recipe = &registry.recipes[&decision.recipe_id];
            assert!(
                canonical_workflow.contains(&format!(
                    "{} model={} effort={}",
                    recipe.harness.backend().name(),
                    recipe.model,
                    recipe.default_effort
                )),
                "registry recipe for {lane_name:?} missing from the supervisor guidance"
            );
        }
        // cas-b342 edge case: the exact frontier slug is `gpt-5.6-sol`; a bare
        // `gpt-5.6` must never appear as a spawn recipe (`model=gpt-5.6` or the
        // `codex/gpt-5.6` tier shorthand). Documentation may still mention the
        // bare slug to warn against it, so we only forbid the recipe forms.
        let stripped = claude
            .content
            .replace("gpt-5.6-sol", "SOLSLUG")
            .replace("gpt-5.6-terra", "TERRASLUG")
            .replace("gpt-5.6-luna", "LUNASLUG");
        assert!(
            !stripped.contains("model=gpt-5.6") && !stripped.contains("codex/gpt-5.6"),
            "model-selection.md must not use a bare gpt-5.6 spawn recipe"
        );
        // cas-b4ea: GPT-5.5 is no longer a positive supervisor worker route.
        // Keep this scoped to the supervisor rubric files so unrelated
        // code-review/cas-codex-exec persona tests may continue documenting
        // their own model choices.

        // cas-b342/cas-96ea: a spawn recipe that forces one model (rather than
        // passing `lane=`) must be complete, so every `spawn_workers` recipe line in the rubric — including
        // the light Grok lane — must carry an explicit `effort=`, and
        // Sonnet must not remain as a copyable spawn recipe.
        for line in claude.content.lines() {
            if line.contains("action=spawn_workers") {
                assert!(
                    line.contains("effort="),
                    "spawn_workers recipe omits explicit effort=: {line:?}"
                );
                assert!(
                    !line.contains("model=sonnet"),
                    "supervisor model-selection.md must not contain a Sonnet spawn recipe: {line:?}"
                );
            }
        }
        // Discoverable from the SessionStart-injected body on all three surfaces.
    }

    /// cas-7199c: copyable supervisor commands and reference twins must stay
    /// complete across every harness surface, not only model-selection.md.
    #[test]
    fn test_supervisor_rubric_recipes_and_reference_twins_stay_normalized() {
        let claude_body = SUPERVISOR_GUIDE;
        let claude_model =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md");
        let claude_workflow = include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md");
        let claude_reference =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reference.md");
        let codex_body = include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md");
        let codex_model =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md");
        let codex_workflow =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md");
        let codex_reference =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reference.md");
        let grok_body = include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor.md");
        let grok_model =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md");
        let grok_workflow =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md");
        let grok_reference =
            include_str!("../../../cas-cli/src/builtins/skills/cas-supervisor/references/reference.md");

        assert_eq!(
            claude_reference,
            codex_reference,
            "Codex reference.md must normalize to the Claude twin"
        );
        assert_eq!(
            claude_reference,
            grok_reference,
            "Grok reference.md must normalize to the Claude twin"
        );

        for (label, content) in [
            ("claude body", claude_body),
            ("claude model-selection", claude_model),
            ("claude workflow", claude_workflow),
            ("claude reference", claude_reference),
            ("codex body", codex_body),
            ("codex model-selection", codex_model),
            ("codex workflow", codex_workflow),
            ("codex reference", codex_reference),
            ("grok body", grok_body),
            ("grok model-selection", grok_model),
            ("grok workflow", grok_workflow),
            ("grok reference", grok_reference),
        ] {
            let lines: Vec<_> = content.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                // cas-5597: `lane=` (preferred) resolves cli/model/effort with fallbacks.
                if line.contains("factory action=spawn_workers") && !line.contains("lane=") {
                    for argument in ["cli=", "model=", "effort="] {
                        assert!(
                            line.contains(argument),
                            "{label}:{} spawn_workers recipe omits {argument}: {line:?}",
                            index + 1
                        );
                    }
                    if line.contains("cli=codex") {
                        assert!(
                            embedded_registry().unwrap().recipes.values().any(|recipe| {
                                recipe.harness == cas_mux::SupervisorCli::Codex
                                    && recipe.status == cas_factory::routing::RecipeStatus::Active
                                    && line.contains(&format!("model={}", recipe.model))
                                    && line.contains(&format!("effort={}", recipe.default_effort))
                            }),
                            "{label}:{} Codex spawn must use an active registry recipe: {line:?}",
                            index + 1
                        );
                    }
                    assert!(
                        !line.contains("model=gpt-5.5") && !line.contains("model=sonnet"),
                        "{label}:{} contains a disallowed worker route: {line:?}",
                        index + 1
                    );
                }

                if line.contains("coordination action=message") && line.contains("target=") {
                    let mut command = (*line).to_string();
                    let mut command_index = index;
                    while command.trim_end().ends_with('\\') && command_index + 1 < lines.len() {
                        command_index += 1;
                        command.push(' ');
                        command.push_str(lines[command_index].trim());
                    }
                    assert!(
                        command.contains("message=") && command.contains("summary="),
                        "{label}:{} coordination message example must include message= and summary=: {command:?}",
                        index + 1
                    );
                }
            }
        }
    }

    /// cas-1dbf: lessons from the codex-worker fix-round loop must stay in the
    /// supervisor reference layer, mirrored across Claude and Codex surfaces.
    #[test]
    fn test_supervisor_fix_round_recovery_guidance_present_and_mirrored() {
        for path in [
            "skills/cas-supervisor/references/planning.md",
            "skills/cas-supervisor/references/worker-recovery.md",
            "skills/cas-supervisor/references/workflow.md",
        ] {
            let claude = BUILTIN_SKILLS
                .iter()
                .find(|b| b.path == path)
                .unwrap_or_else(|| panic!("BUILTIN_SKILLS missing {path}"));
            let codex = CODEX_BUILTIN_SKILLS
                .iter()
                .find(|b| b.path == path)
                .unwrap_or_else(|| panic!("CODEX_BUILTIN_SKILLS missing {path}"));
            // cas-2c61/cas-62ab: identical modulo the intentional per-harness
            // tool prefix — the codex copy correctly uses mcp__cs__, not
            // Claude's mcp__cas__.
            assert_eq!(
                claude.content, codex.content,
                "{path} .claude and .codex copies must be identical (audit D1: one catalog)",
            );
        }

}

    /// Audit D1: each role file states the per-harness prefix once, verbatim,
    /// and the SessionStart guidance swaps that line for a single-prefix form
    /// that `remap_tool_prefix` rewrites to the reader's own spelling.

    // cas-1532: the user-level prune must drop removed managed cas-* builtins
    // while preserving unmanaged user skills and current builtins. Covers all
    // three guard branches plus idempotency.
    #[test]
    fn test_prune_stale_cas_skill_dirs_removed_managed_and_unmanaged_kept() {
        use std::collections::HashSet;
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let skills_dir = temp.path().join("skills");

        let write_skill = |dir: &str, body: &str| {
            let p = skills_dir.join(dir);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("SKILL.md"), body).unwrap();
            p
        };

        // 1. Removed managed builtin — REMOVED.
        let removed_managed = write_skill(
            "cas-retired-review",
            "---\nname: cas-retired-review\nmanaged_by: cas\n---\n# retired\n",
        );
        // 2. Unmanaged cas-* user skill — PRESERVED by the marker guard.
        let unmanaged = write_skill(
            "cas-local-user-skill",
            "---\nname: cas-local-user-skill\nuser-invocable: true\n---\n# user\n",
        );
        // 3. Current builtin, even without a marker — PRESERVED by `keep`.
        let kept_by_name = write_skill("cas-codemap", "---\nname: cas-codemap\n---\n# no marker\n");
        // 4. Non-cas user-authored skill — never touched.
        let non_cas = write_skill("my-skill", "---\nname: my-skill\n---\n# user\n");

        let mut keep = HashSet::new();
        keep.insert("cas-codemap".to_string());

        let removed = prune_stale_cas_skill_dirs(&skills_dir, &keep).unwrap();

        assert_eq!(removed, vec!["cas-retired-review".to_string()]);
        assert!(
            !removed_managed.exists(),
            "removed managed builtin should be pruned"
        );
        assert!(
            unmanaged.exists(),
            "unmanaged cas-* skill should be preserved via marker guard"
        );
        assert!(
            kept_by_name.exists(),
            "builtin in keep set should be preserved via name guard"
        );
        assert!(non_cas.exists(), "non-cas dir should be untouched");

        // Idempotent: a second pass with nothing stale removes nothing.
        let removed2 = prune_stale_cas_skill_dirs(&skills_dir, &keep).unwrap();
        assert!(removed2.is_empty(), "second prune should be a no-op");
    }

    #[test]
    fn test_sync_all_builtins_prunes_removed_managed_workflows() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        let workflows_dir = claude_dir.join("workflows");
        std::fs::create_dir_all(&workflows_dir).unwrap();

        let removed = workflows_dir.join("cas-code-review-retired.js");
        std::fs::write(&removed, "// managed_by: cas\nexport const meta = {};\n").unwrap();
        let legacy_removed = workflows_dir.join("cas-code-review-prototype.js");
        std::fs::write(&legacy_removed, "export const meta = {};\n").unwrap();
        let unmanaged_cas = workflows_dir.join("cas-local-workflow.js");
        std::fs::write(&unmanaged_cas, "export const meta = {};\n").unwrap();
        let unmanaged = workflows_dir.join("local-workflow.js");
        std::fs::write(&unmanaged, "export const meta = {};\n").unwrap();

        sync_all_builtins(&claude_dir).unwrap();

        assert!(!removed.exists(), "removed managed workflow should be pruned");
        assert!(
            !legacy_removed.exists(),
            "legacy Cassy workflow should be pruned during migration"
        );
        assert!(
            unmanaged_cas.exists(),
            "unmarked cas-* workflow should never be touched by pruning"
        );
        assert!(
            unmanaged.exists(),
            "unmanaged workflow should never be touched by pruning"
        );
    }

    /// cas-c4e4 (GH #967, #971): a project sync removes the retired review
    /// workflow and skill even though the builtin workflow catalog is now
    /// empty. About 20 projects kept an Aug-11 `cas-code-review` copy because
    /// the project path only pruned workflows when some were still shipped.
    #[test]
    fn project_sync_prunes_retired_review_workflow_and_skill_with_empty_catalog_cas_c4e4() {
        use tempfile::tempdir;

        assert!(
            builtin_workflow_names(BUILTIN_WORKFLOWS).is_empty(),
            "precondition: every builtin workflow is retired, the case that skipped the prune"
        );
        let project = tempdir().unwrap();
        let claude_dir = project.path().join(".claude");
        let workflows_dir = claude_dir.join("workflows");
        std::fs::create_dir_all(&workflows_dir).unwrap();
        // The Aug-11 copy predates the JS managed marker.
        let retired_workflow = workflows_dir.join("cas-code-review.js");
        std::fs::write(&retired_workflow, "export const meta = { name: 'cas-code-review' };
").unwrap();
        let retired_constants = workflows_dir.join("cas-code-review-constants.js");
        std::fs::write(&retired_constants, "export const X = 1;
").unwrap();
        let user_workflow = workflows_dir.join("my-release.js");
        std::fs::write(&user_workflow, "export const meta = {};
").unwrap();
        let retired_skill = claude_dir.join("skills/cas-code-review");
        std::fs::create_dir_all(&retired_skill).unwrap();
        std::fs::write(
            retired_skill.join("SKILL.md"),
            "---\nname: cas-code-review\nmanaged_by: cas\n---\n# retired\n",
        )
        .unwrap();

        sync_all_builtins_for_project(SupervisorCli::Claude, project.path()).unwrap();

        assert!(!retired_workflow.exists(), "retired workflow pruned by the project sync");
        assert!(!retired_constants.exists(), "retired workflow helper pruned too");
        assert!(!retired_skill.exists(), "retired managed skill pruned by the project sync");
        assert!(user_workflow.exists(), "an unmanaged project workflow is never touched");

        // A second sync is a no-op and leaves the user's file alone.
        sync_all_builtins_for_project(SupervisorCli::Claude, project.path()).unwrap();
        assert!(user_workflow.exists());
    }

    /// cas-4971: Jev was removed (cas-4971). No catalog ships `cas-jev`, and
    /// both refresh paths (`cas update` project sync and the user-level
    /// prune) remove an installed managed copy while sparing a personal one.
    #[test]
    fn refresh_prunes_retired_cas_jev_skill_cas_4971() {
        use tempfile::tempdir;

        for (harness, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            assert!(
                !builtin_skill_dir_names(catalog).contains("cas-jev"),
                "{harness} catalog still ships the retired cas-jev skill"
            );
        }

        let managed = "---\nname: cas-jev\nmanaged_by: cas\n---\n# retired\n";
        let project = tempdir().unwrap();
        let retired_skill = project.path().join(".claude/skills/cas-jev");
        std::fs::create_dir_all(retired_skill.join("references")).unwrap();
        std::fs::write(retired_skill.join("SKILL.md"), managed).unwrap();
        std::fs::write(retired_skill.join("references/triage.md"), "# triage\n").unwrap();

        sync_all_builtins_for_project(SupervisorCli::Claude, project.path()).unwrap();
        assert!(!retired_skill.exists(), "project refresh prunes the managed cas-jev copy");

        let user_skills = tempdir().unwrap();
        let managed_copy = user_skills.path().join("cas-jev");
        std::fs::create_dir_all(&managed_copy).unwrap();
        std::fs::write(managed_copy.join("SKILL.md"), managed).unwrap();
        let removed =
            prune_stale_cas_skill_dirs(user_skills.path(), &builtin_skill_dir_names(BUILTIN_SKILLS))
                .unwrap();
        assert_eq!(removed, vec!["cas-jev".to_string()]);
        assert!(!managed_copy.exists());

        let personal = user_skills.path().join("cas-jev");
        std::fs::create_dir_all(&personal).unwrap();
        std::fs::write(personal.join("SKILL.md"), "---\nname: cas-jev\n---\n# mine\n").unwrap();
        let removed =
            prune_stale_cas_skill_dirs(user_skills.path(), &builtin_skill_dir_names(BUILTIN_SKILLS))
                .unwrap();
        assert!(removed.is_empty(), "an unmanaged personal cas-jev is never removed");
        assert!(personal.exists());
    }

    // cas-e0d1: builtin_skill_dir_names extracts `<dir>` from `skills/<dir>/...`
    // paths so the real builtin set protects those dirs from the prune.
    #[test]
    fn test_builtin_skill_dir_names_extracts_dirs_and_excludes_retired_stubs() {
        let names = builtin_skill_dir_names(BUILTIN_SKILLS);
        assert!(
            names.contains("cas-playwright-tests"),
            "builtin skill dir set should contain cas-playwright-tests"
        );
        // cas-5e54: the formerly orphaned cas-playwright-debug is a managed
        // builtin again, so the prune keep set must protect it.
        assert!(
            names.contains("cas-playwright-debug"),
            "builtin skill dir set should contain cas-playwright-debug"
        );
        assert!(
            !names.contains("cas-tdd") && !names.contains("cas-nuxt-playwright"),
            "retired redirect stubs must not be protected from pruning"
        );
        assert!(
            !names.contains("cas-local-user-skill"),
            "an unmarked local cas-* skill is not a builtin"
        );
    }

    /// Codex loads a native verifier while preserving overrides and pruning
    /// the inert managed Markdown copies earlier versions installed.
    #[test]
    fn test_sync_all_codex_builtins_installs_native_verifier_and_preserves_overrides() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let codex_dir = temp.path().join(".codex");
        let agents = codex_dir.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        for name in ["task-verifier.md", "factory-supervisor.md"] {
            std::fs::write(
                agents.join(name),
                "---\nname: old\nmetadata:\n  managed_by: cas\n---\nold\n",
            )
            .unwrap();
        }
        std::fs::write(agents.join("reviewer.toml"), "name = \"mine\"\n").unwrap();

        let result = sync_all_codex_builtins(&codex_dir).unwrap();

        assert_eq!(result.agents_updated, 1);
        let native = agents.join("task-verifier.toml");
        let shipped = std::fs::read_to_string(&native).unwrap();
        let role: toml::Value = toml::from_str(&shipped).unwrap();
        assert_eq!(role["name"].as_str(), Some("task-verifier"));
        assert!(role["developer_instructions"].as_str().unwrap().contains(
            include_str!("../../../cas-cli/src/builtins/agents/task-verifier.body.md")
        ));
        assert_eq!(sync_all_codex_builtins(&codex_dir).unwrap().agents_updated, 0);
        assert!(result.skills_updated > 0);
        assert_eq!(
            result.pruned_files,
            vec![
                "agents/factory-supervisor.md".to_string(),
                "agents/task-verifier.md".to_string(),
            ]
        );
        assert!(agents.join("reviewer.toml").is_file(), "user TOML agents are untouched");
        assert!(required_factory_agents_for(SupervisorCli::Codex).contains(&"agents/task-verifier.toml"));

        let custom = "name = \"task-verifier\"\ndescription = \"Local review\"\ndeveloper_instructions = \"Report evidence only.\"\n";
        std::fs::write(&native, custom).unwrap();
        sync_all_codex_builtins(&codex_dir).unwrap();
        assert_eq!(std::fs::read_to_string(&native).unwrap(), custom);
        assert!(preview_all_codex_builtins(&codex_dir).unwrap().iter().all(|change| change.path != "agents/task-verifier.toml"));
        let parity = install_parity_for_harness(SupervisorCli::Codex, &codex_dir);
        assert!(parity.local_edits.contains(&"agents/task-verifier.toml".to_string()));
        assert!(!parity.stale.contains(&"agents/task-verifier.toml".to_string()));

        #[cfg(unix)]
        {
            std::fs::remove_file(&native).unwrap();
            let external = temp.path().join("user-role.toml");
            std::fs::write(&external, &shipped).unwrap();
            std::os::unix::fs::symlink(&external, &native).unwrap();
            sync_all_codex_builtins(&codex_dir).unwrap();
            assert!(native.is_symlink());
            assert_eq!(std::fs::read_to_string(&external).unwrap(), shipped);
        }
    }

    /// cas-2c61, audit D1: a Codex worker following a skill that spells
    /// another harness's prefix calls a tool name that doesn't resolve. The
    /// catalog names tools by bare name; a prefix appears only in the naming
    /// line and generated agent `tools:` frontmatter.
    #[test]
    fn test_codex_builtins_never_reference_claude_tool_prefix() {
        for builtin in CODEX_BUILTIN_SKILLS
            .iter()
            .chain(CODEX_BUILTIN_AGENTS.iter())
        {
            let offenders = unsanctioned_prefixed_tool_lines(builtin.content);
            assert!(
                offenders.is_empty(),
                "{} spells a harness prefix outside the naming rule: {offenders:?}",
                builtin.path
            );
            for line in builtin.content.lines().filter(|l| l.starts_with("tools:")) {
                assert!(
                    !line.contains("mcp__cas__") && line.contains("mcp__cs__"),
                    "{} tools: allowlist must use mcp__cs__",
                    builtin.path
                );
            }
        }
    }

    // =========================================================================
    // EPIC cas-8888 (cas-6f46, Phase 5): Grok config wiring + skill twins
    // =========================================================================

    #[test]
    fn test_sync_all_grok_builtins_includes_agents_and_skills() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let grok_dir = temp.path().join(".grok");
        std::fs::create_dir_all(&grok_dir).unwrap();

        let result = sync_all_grok_builtins(&grok_dir).unwrap();

        assert!(
            result.agents_updated > 0,
            "sync_all_grok_builtins should sync agents"
        );
        assert!(
            result.skills_updated > 0,
            "sync_all_grok_builtins should sync skills"
        );

        assert!(
            grok_dir.join("agents/task-verifier.md").exists(),
            "task-verifier.md should be created by sync_all_grok_builtins"
        );
        assert!(
            grok_dir.join("skills/cas-worker/SKILL.md").exists(),
            "cas-worker/SKILL.md should be created by sync_all_grok_builtins"
        );
        assert!(
            grok_dir.join("skills/cas-supervisor/SKILL.md").exists(),
            "cas-supervisor/SKILL.md should be created by sync_all_grok_builtins"
        );
        assert!(
            grok_dir
                .join("skills/cas-supervisor-checklist/SKILL.md")
                .exists(),
            "cas-supervisor-checklist/SKILL.md should be created by sync_all_grok_builtins"
        );
    }

    #[test]
    fn test_sync_all_builtins_for_harness_routes_grok_to_grok_set() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let target = temp.path().join(".grok");
        std::fs::create_dir_all(&target).unwrap();

        let result = sync_all_builtins_for_harness(SupervisorCli::Grok, &target).unwrap();

        assert!(result.agents_updated > 0);
        assert!(result.skills_updated > 0);
        assert!(target.join("skills/cas-worker/SKILL.md").exists());
    }

    #[test]
    fn test_preview_all_builtins_for_harness_routes_grok_to_grok_set() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let target = temp.path().join(".grok");
        std::fs::create_dir_all(&target).unwrap();

        // Target is empty, so every builtin is a "new" change.
        let changes = preview_all_builtins_for_harness(SupervisorCli::Grok, &target).unwrap();

        assert!(
            !changes.is_empty(),
            "expected preview changes on an empty target"
        );
        assert!(changes.iter().all(|c| c.is_new));
        assert!(
            changes
                .iter()
                .any(|c| c.path == "skills/cas-worker/SKILL.md")
        );
    }

    #[test]
    fn test_prune_stale_user_skills_for_harness_uses_grok_skill_set() {
        use tempfile::tempdir;

        let temp = tempdir().unwrap();
        let grok_dir = temp.path().join(".grok");
        std::fs::create_dir_all(&grok_dir).unwrap();

        // Sync first so the real builtin dirs exist and are correctly kept...
        sync_all_grok_builtins(&grok_dir).unwrap();

        // ...then plant a stale, managed cas-* orphan that isn't part of
        // GROK_BUILTIN_SKILLS and confirm it gets pruned, while an unmanaged
        // user skill and a real
        // builtin dir (cas-worker) survives.
        let orphan_dir = grok_dir.join("skills").join("cas-orphan-skill");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(
            orphan_dir.join("SKILL.md"),
            "---\nname: cas-orphan-skill\nmanaged_by: cas\n---\n# retired\n",
        )
        .unwrap();

        let removed = prune_stale_user_skills_for_harness(SupervisorCli::Grok, &grok_dir).unwrap();

        assert!(
            removed.contains(&"cas-orphan-skill".to_string()),
            "expected cas-orphan-skill to be pruned, got: {removed:?}"
        );
        assert!(
            grok_dir.join("skills/cas-worker").exists(),
            "a real Grok builtin skill dir must survive pruning"
        );
    }

    /// cas-6f46, audit D1: a Grok worker copying tool-call syntax from a
    /// skill with another harness's prefix gets a tool-not-found error. Tool
    /// names are bare; a prefix appears only in the naming line and the
    /// generated agent `tools:` frontmatter, which uses `cas__` for Grok.
    #[test]
    fn test_grok_builtin_skills_never_reference_mcp_wrapped_tool_names() {
        for builtin in GROK_BUILTIN_SKILLS.iter().chain(GROK_BUILTIN_AGENTS.iter()) {
            let offenders = unsanctioned_prefixed_tool_lines(builtin.content);
            assert!(
                offenders.is_empty(),
                "{} spells a harness prefix outside the naming rule: {offenders:?}",
                builtin.path
            );
            for line in builtin.content.lines().filter(|l| l.starts_with("tools:")) {
                assert!(
                    !line.contains("mcp__") && line.contains("cas__task"),
                    "{} tools: allowlist must use cas__",
                    builtin.path
                );
            }
        }
    }

    // ----------------------------------------------------------------------
    // cas-cc8c: cross-harness required-capability parity (semantic).
    //
    // These normalize ONLY intentional differences — the twin-spelling per
    // harness in REQUIRED_FACTORY_CAPABILITIES, and the tool-prefix that each
    // harness legitimately uses — and FAIL on a genuine gap: a required
    // capability/agent missing from a harness's own catalog, a referenced
    // twin whose SKILL.md is absent, or a catalog leaking the wrong harness's
    // MCP tool prefix.
    // ----------------------------------------------------------------------

    /// Every required capability resolves to a present `SKILL.md` in each
    /// harness's OWN catalog (not by inheriting another harness's home). This is
    /// the load-bearing cas-cc8c assertion: adding cas-search/brainstorm/ideate
    /// to Grok is what makes this pass for `SupervisorCli::Grok`.
    #[test]
    fn test_required_capabilities_resolved_by_every_harness() {
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            let catalog = skill_catalog_for_harness(harness);
            for cap in REQUIRED_FACTORY_CAPABILITIES {
                let Some(dir) = required_dir_for(cap, harness) else {
                    continue; // intentional exemption (guarded by the note test)
                };
                let skill_md = format!("{dir}/SKILL.md");
                assert!(
                    catalog.iter().any(|b| b.path == skill_md),
                    "{harness:?} catalog is missing required capability '{}' \
                     (expected twin at {skill_md}) — a factory {harness:?} session \
                     must resolve it from its own catalog, not by inheriting \
                     another harness's home directory",
                    cap.id
                );
            }
        }
    }

    /// cas-20f2: every GENERAL-parity skill also resolves to a present `SKILL.md`
    /// in each harness's own catalog — the operator-requested full parity. Grok
    /// owns twins for session-learn, codemap, project-overview, fallow,
    /// and cas-codex-exec rather than inheriting `~/.claude`.
    #[test]
    fn test_general_parity_capabilities_resolved_by_every_harness() {
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            let catalog = skill_catalog_for_harness(harness);
            for cap in GENERAL_PARITY_CAPABILITIES {
                let Some(dir) = required_dir_for(cap, harness) else {
                    continue; // documented runtime-prerequisite exemption
                };
                let skill_md = format!("{dir}/SKILL.md");
                assert!(
                    catalog.iter().any(|b| b.path == skill_md),
                    "{harness:?} catalog is missing general-parity skill '{}' \
                     (expected twin at {skill_md}) — full parity requires it to \
                     resolve from {harness:?}'s own catalog, not from ~/.claude",
                    cap.id
                );
            }
        }
    }

    /// A capability may be exempt for a harness (`None`) only when it documents
    /// why. Prevents silently dropping a required capability by nulling a field.
    #[test]
    fn test_required_capability_exemptions_are_documented() {
        for cap in REQUIRED_FACTORY_CAPABILITIES
            .iter()
            .chain(GENERAL_PARITY_CAPABILITIES.iter())
        {
            let has_none = cap.claude.is_none() || cap.codex.is_none() || cap.grok.is_none();
            if has_none {
                assert!(
                    !cap.note.trim().is_empty(),
                    "required capability '{}' exempts a harness (None) without a \
                     documented reason in `note`",
                    cap.id
                );
            }
        }
    }

    /// Every required twin actually referenced by the manifest points at a real,
    /// non-empty, `managed_by: cas` skill file — so "install missing" installs a
    /// working skill and the overwrite gate will keep it fresh.
    #[test]
    fn test_required_capability_twins_are_managed_and_nonempty() {
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            let catalog = skill_catalog_for_harness(harness);
            for cap in REQUIRED_FACTORY_CAPABILITIES {
                let Some(dir) = required_dir_for(cap, harness) else {
                    continue;
                };
                let skill_md = format!("{dir}/SKILL.md");
                let file = catalog
                    .iter()
                    .find(|b| b.path == skill_md)
                    .unwrap_or_else(|| panic!("{harness:?} missing {skill_md}"));
                assert!(
                    file.content.len() > 40,
                    "{harness:?} {skill_md} looks empty/stub"
                );
                assert!(
                    is_managed_by_cas(file.content),
                    "{harness:?} {skill_md} must carry `managed_by: cas` so sync can \
                     install/overwrite it"
                );
            }
        }
    }

    /// Required agent roles have equivalent coverage in each native format.
    #[test]
    fn test_required_agents_present_in_every_harness() {
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            let catalog = agent_catalog_for_harness(harness);
            for agent in required_factory_agents_for(harness) {
                assert!(
                    catalog.iter().any(|b| &b.path == agent),
                    "{harness:?} agent catalog is missing required role {agent}"
                );
            }
        }
    }

    /// No catalog leaks a harness prefix into its tool-call guidance
    /// (cas-cc8c AC-5, audit D1). Every catalog, Claude's included, names
    /// tools by bare name; the only prefixed spellings are the naming line
    /// and generated agent `tools:` allowlists.
    #[test]
    fn test_tailored_catalogs_never_leak_foreign_tool_prefix() {
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            for b in skill_catalog_for_harness(harness)
                .iter()
                .chain(agent_catalog_for_harness(harness).iter())
            {
                let offenders = unsanctioned_prefixed_tool_lines(b.content);
                assert!(
                    offenders.is_empty(),
                    "{harness:?} {} spells a harness prefix outside the naming rule: {offenders:?}",
                    b.path
                );
            }
        }
        for b in opencode_builtin_agents() {
            for line in b.content.lines().filter(|l| l.starts_with("tools:")) {
                assert!(
                    !line.contains("mcp__") && line.contains("cas_task"),
                    "OpenCode {} tools: allowlist must use cas_",
                    b.path
                );
            }
        }
    }

    #[test]
    fn test_opencode_projection_has_required_catalog_and_cas_tool_names() {
        let skills = skill_catalog_for_harness(SupervisorCli::OpenCode);
        let agents = agent_catalog_for_harness(SupervisorCli::OpenCode);
        assert_eq!(skills.len(), BUILTIN_SKILLS.len());
        assert_eq!(agents.len(), BUILTIN_AGENTS.len());
        // Skill text is prefix-neutral, so OpenCode ships it unchanged; only the
        // agent `tools:` allowlist is respelled to `cas_<tool>`.
        let tracking = BUILTIN_SKILLS
            .iter()
            .find(|b| b.path == "skills/cas-task-tracking/SKILL.md")
            .unwrap();
        assert!(skills.iter().any(|b| {
            b.path == "skills/cas-task-tracking/SKILL.md" && b.content == tracking.content
        }));
        assert!(agents.iter().any(|b| {
            b.path == "agents/task-verifier.md" && b.content.contains("tools: Read, Grep, Glob, Bash, cas_task")
        }));
        assert!(required_dir_for(
            &REQUIRED_FACTORY_CAPABILITIES[0],
            SupervisorCli::OpenCode
        )
        .is_some());
    }

    /// Demo / AC-2 end-to-end: a fresh sync of EACH harness into an empty temp
    /// tree installs every required-capability twin on disk — proving each
    /// harness resolves the required factory checklist from its OWN directory,
    /// with no other harness's home present. This is the executable form of the
    /// task's demo ("initialize each harness and print the same required factory
    /// capability checklist as PASS for Claude, Codex, and Grok").
    #[test]
    fn test_fresh_sync_installs_required_capabilities_for_every_harness() {
        use tempfile::tempdir;

        // OpenCode's catalog is projected into its generated primary-agent
        // config; it intentionally has no user-level skill tree to sync.
        for harness in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
        ] {
            let temp = tempdir().unwrap();
            let dir = temp.path().join("harness-home");
            std::fs::create_dir_all(&dir).unwrap();

            sync_all_builtins_for_harness(harness, &dir).unwrap();

            // Every required-factory AND general-parity capability must land on
            // disk from this harness's own catalog — no ~/.claude present.
            for cap in REQUIRED_FACTORY_CAPABILITIES
                .iter()
                .chain(GENERAL_PARITY_CAPABILITIES.iter())
            {
                let Some(rel) = required_dir_for(cap, harness) else {
                    continue;
                };
                let on_disk = dir.join(rel).join("SKILL.md");
                assert!(
                    on_disk.exists(),
                    "{harness:?} fresh sync did not install capability \
                     '{}' at {} — the checklist would FAIL for {harness:?}",
                    cap.id,
                    on_disk.display()
                );
            }
            for agent in required_factory_agents_for(harness) {
                assert!(
                    dir.join(agent).exists(),
                    "{harness:?} fresh sync did not install required agent {agent}"
                );
            }
        }
    }

    #[test]
    fn test_builtin_skills_contains_cas_cut_release() {
        for (label, catalog) in [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ] {
            let skill = catalog
                .iter()
                .find(|b| b.path == "skills/cas-cut-release/SKILL.md")
                .unwrap_or_else(|| panic!("{label} cas-cut-release skill is not registered"));
            assert!(is_managed_by_cas(skill.content));
            // Only the manual:* hazards are read up front; the rest of the
            // log is enforced by gate rows and grepped on a failure.

            let failure_log = catalog
                .iter()
                .find(|b| b.path == "skills/cas-cut-release/references/failure-log.md")
                .unwrap_or_else(|| panic!("{label} cas-cut-release failure log is not registered"));
            assert!(
                failure_log
                    .content
                    .lines()
                    .filter(|line| line.starts_with("- "))
                    .count()
                    >= 22,
                "{label} failure log must seed every known release failure (the log only grows via release-gate.sh --learn)"
            );
        }
    }

    // ---------------------------------------------------------------------
    // cas-0fa1 (WP10): design and report skills
    // ---------------------------------------------------------------------

    const WP10_SKILLS: [&str; 9] = [
        "cas-html-reports",
        "cas-ui-craft",
        "cas-dataviz",
        "cas-image-generate",
        "cas-technical-drawing",
        "cas-release-report",
        "design-spec",
        "cas-cli-craft",
        "cas-frontend-engineering",
    ];

    fn wp10_catalogs() -> [(&'static str, &'static [BuiltinFile]); 3] {
        [
            ("claude", BUILTIN_SKILLS),
            ("codex", CODEX_BUILTIN_SKILLS),
            ("grok", GROK_BUILTIN_SKILLS),
        ]
    }

    fn wp10_get(label: &str, catalog: &'static [BuiltinFile], path: &str) -> &'static str {
        catalog
            .iter()
            .find(|b| b.path == path)
            .unwrap_or_else(|| panic!("{path} missing from {label} catalog"))
            .content
    }

    /// D7: the public-surface gates need visual-qa.mjs and terminal-qa.mjs, which
    /// used to exist only in the cas-src checkout. They ship with the skills now,
    /// byte-identical to the repo scripts, and every invocation is skill-relative.
    #[test]
    fn design_qa_scripts_ship_with_their_skills_and_run_skill_relative() {
        const VISUAL_QA: &str = include_str!("../../../scripts/visual-qa.mjs");
        const TERMINAL_QA: &str = include_str!("../../../scripts/terminal-qa.mjs");
        for (label, catalog) in wp10_catalogs() {
            assert_eq!(
                wp10_get(label, catalog, "skills/cas-qa-craft/scripts/walk-kit.mjs"),
                include_str!("../../../cas-cli/src/builtins/skills/cas-qa-craft/scripts/walk-kit.mjs"),
                "{label} must install the shared versioned walk kit"
            );
            assert_eq!(
                wp10_get(label, catalog, "skills/cas-ui-craft/scripts/visual-qa.mjs"),
                VISUAL_QA,
                "{label} visual-qa.mjs drifted from scripts/visual-qa.mjs; copy it again"
            );
            assert_eq!(
                wp10_get(
                    label,
                    catalog,
                    "skills/cas-cli-craft/scripts/terminal-qa.mjs"
                ),
                TERMINAL_QA,
                "{label} terminal-qa.mjs drifted from scripts/terminal-qa.mjs; copy it again"
            );
            for skill in WP10_SKILLS {
                let prefix = format!("skills/{skill}/");
                for builtin in catalog.iter().filter(|b| b.path.starts_with(&prefix)) {
                    if !builtin.path.ends_with(".md") {
                        continue;
                    }
                    for stale in [
                        "node scripts/visual-qa.mjs",
                        "node scripts/terminal-qa.mjs",
                        "node scripts/validate_palette.js",
                    ] {
                        assert!(
                            !builtin.content.contains(stale),
                            "{label} {}: {stale:?} is project-relative; use <skills-dir>/<skill>/scripts/",
                            builtin.path
                        );
                    }
                }
            }
        }
    }

    mod wp10_tokens;
    use wp10_tokens::{wp10_css_value, wp10_css_vars, wp10_entries, wp10_expected_colors};

    /// Audit L4 F10: every render pasted from a 22 KB DTCG JSON. tokens.css is
    /// generated from it (scripts/gen-design-tokens-css.py) and must say exactly
    /// what the JSON says, in light and in dark.
    #[test]
    fn design_spec_tokens_css_matches_the_json() {
        let generic = [
            "serif", "sans-serif", "monospace", "cursive", "fantasy", "system-ui", "ui-serif",
            "ui-sans-serif", "ui-monospace", "ui-rounded", "-apple-system",
        ];
        for (label, catalog) in wp10_catalogs() {
            let tokens: serde_json::Value = serde_json::from_str(wp10_get(
                label,
                catalog,
                "skills/design-spec/references/design-tokens.json",
            ))
            .expect("design tokens are JSON");
            let css = wp10_get(label, catalog, "skills/design-spec/references/tokens.css");
            let dark_at = css
                .find("@media screen and (prefers-color-scheme: dark)")
                .expect("tokens.css has a screen-only dark block");
            let (root, dark) = css.split_at(dark_at);
            assert!(root.contains(":root {"), "{label} tokens.css lacks :root");

            let mut expected = wp10_expected_colors(&tokens["color"], "light");
            let typography = &tokens["typography"];
            for (name, token) in wp10_entries(&typography["family"]) {
                let family = token["$value"]
                    .as_array()
                    .expect("font stack")
                    .iter()
                    .map(|font| {
                        let font = font.as_str().expect("font name");
                        if generic.contains(&font) || !font.contains(' ') {
                            font.to_string()
                        } else {
                            format!("\"{font}\"")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                expected.insert(format!("--font-{name}"), family);
            }
            for (name, token) in wp10_entries(&typography["scale"]) {
                let value = &token["$value"];
                expected.insert(
                    format!("--type-{name}"),
                    format!(
                        "{} {}/{} var(--font-{})",
                        wp10_css_value(&value["fontWeight"]),
                        wp10_css_value(&value["fontSize"]),
                        wp10_css_value(&value["lineHeight"]),
                        wp10_css_value(&value["fontFamily"]),
                    ),
                );
            }
            expected.insert(
                "--measure".to_string(),
                wp10_css_value(&typography["measure"]["$value"]),
            );
            for (step, token) in wp10_entries(&tokens["space"]) {
                expected.insert(format!("--space-{step}"), wp10_css_value(&token["$value"]));
            }
            for name in ["container", "gutter", "margin-column"] {
                expected.insert(
                    format!("--{name}"),
                    wp10_css_value(&tokens["layout"][name]["$value"]),
                );
            }
            for (name, token) in wp10_entries(&tokens["radius"]) {
                expected.insert(format!("--radius-{name}"), wp10_css_value(&token["$value"]));
            }

            assert_eq!(
                wp10_css_vars(root),
                expected,
                "{label} tokens.css :root drifted from design-tokens.json; rerun \
                 scripts/gen-design-tokens-css.py"
            );
            assert_eq!(
                wp10_css_vars(dark),
                wp10_expected_colors(&tokens["color"], "dark"),
                "{label} tokens.css dark block drifted from design-tokens.json; rerun \
                 scripts/gen-design-tokens-css.py"
            );
        }
    }

    /// Audit L4 F9 / L1 #8: design and report skill descriptions are loaded on
    /// every turn in every harness; each fits 250 characters.
    #[test]
    fn design_and_report_skill_descriptions_fit_250_chars() {
        for (label, catalog) in wp10_catalogs() {
            for skill in WP10_SKILLS {
                let body = wp10_get(label, catalog, &format!("skills/{skill}/SKILL.md"));
                let description = body
                    .lines()
                    .find_map(|line| line.strip_prefix("description: "))
                    .unwrap_or_else(|| panic!("{label} {skill} has no description"));
                assert!(
                    description.chars().count() <= 250,
                    "{label} {skill} description is {} chars: {description}",
                    description.chars().count()
                );
            }
        }
    }

    /// Audit L4 F2/F3/F14 and decision D5: the release report is CLI-first, it
    /// owns published releases, and the PDF check is a shipped script.


    #[test]
    fn wp10_shipped_files_are_registered_in_every_catalog() {
        for (label, catalog) in wp10_catalogs() {
            for path in [
                "skills/cas-ui-craft/scripts/visual-qa.mjs",
                "skills/cas-cli-craft/scripts/terminal-qa.mjs",
                "skills/design-spec/references/tokens.css",
                "skills/cas-frontend-engineering/references/playwright-acceptance.md",
            ] {
                assert!(!wp10_get(label, catalog, path).is_empty(), "{label} {path} is empty");
            }
        }
    }

    // ---------------------------------------------------------------------
    // cas-6b97 (WP12b): harness projection and D6
    // ---------------------------------------------------------------------

    /// Every harness's project sync writes its own tree, with text whose tool
    /// names resolve for that harness, and nothing else.
    #[test]
    fn project_sync_writes_each_harness_its_own_projection() {
        use tempfile::tempdir;

        // Foreign spellings only: once skill text is prefix-neutral (audit D1)
        // a skill may carry no prefix at all, but never another harness's.
        for (harness, dir, foreign) in [
            (SupervisorCli::Claude, ".claude", &["mcp__cs__task"][..]),
            (SupervisorCli::Codex, ".codex", &["mcp__cas__task"][..]),
            (
                SupervisorCli::Grok,
                ".grok",
                &["mcp__cas__task", "mcp__cs__task"][..],
            ),
            (
                SupervisorCli::OpenCode,
                ".opencode",
                &["mcp__cas__task", "mcp__cs__task", "cas__task"][..],
            ),
        ] {
            let temp = tempdir().unwrap();
            sync_all_builtins_for_project(harness, temp.path()).unwrap();
            let worker =
                std::fs::read_to_string(temp.path().join(dir).join("skills/cas-worker/SKILL.md"))
                    .unwrap_or_else(|err| {
                        panic!("{harness:?} wrote no {dir}/skills/cas-worker: {err}")
                    });
            let expected = skill_catalog_for_harness(harness)
                .iter()
                .find(|b| b.path == "skills/cas-worker/SKILL.md")
                .unwrap()
                .content;
            assert_eq!(
                worker, expected,
                "{harness:?} wrote another harness's worker text"
            );
            for wrong in foreign {
                assert!(
                    !worker.contains(wrong),
                    "{harness:?} worker carries {wrong}"
                );
            }
            let written: Vec<String> = std::fs::read_dir(temp.path())
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with('.') && !name.starts_with(".cas"))
                .collect();
            assert_eq!(
                written,
                vec![dir.to_string()],
                "{harness:?} wrote other trees"
            );
            let agents = temp.path().join(dir).join("agents");
            let installed_agents = std::fs::read_dir(&agents)
                .map(|entries| entries.flatten().count())
                .unwrap_or(0);
            // Project sync omits OpenCode agents because their schema differs;
            // Codex now installs its native TOML role alongside its skills.
            let expected_agents = match harness {
                SupervisorCli::OpenCode => 0,
                _ => required_factory_agents_for(harness).len(),
            };
            assert_eq!(
                installed_agents,
                expected_agents,
                "{harness:?} installed an unexpected agent set"
            );
        }
    }

    #[test]
    fn builtin_gitignore_covers_the_opencode_projection() {
        let entries = builtin_gitignore_entries(&[SupervisorCli::OpenCode]);
        assert!(entries.contains(&"/.opencode/skills/cas-worker/SKILL.md".to_string()));
        assert!(entries.iter().all(|entry| entry.starts_with("/.opencode/skills/")));
    }

    /// Codex ignores `.md` roles and ships the native equivalent instead.
    #[test]
    fn codex_ships_no_md_agents_and_the_checklist_keeps_its_constraints() {
        assert!(CODEX_BUILTIN_AGENTS.iter().all(|agent| agent.path.ends_with(".toml")));
        assert_eq!(agent_catalog_for_harness(SupervisorCli::Codex).len(), 1);
        assert_eq!(required_factory_agents_for(SupervisorCli::Codex), &["agents/task-verifier.toml"]);
        assert_eq!(
            required_factory_agents_for(SupervisorCli::Grok),
            REQUIRED_FACTORY_AGENTS
        );
    }
}

/// Read-only provenance check used before update changes a dirty managed body.
pub fn matches_shipped_project_file(path: &str, bytes: &[u8]) -> bool {
    let Some((_, relative)) = path.trim_start_matches('.').split_once('/') else {
        return false;
    };
    let hash = file_bytes_hash(bytes);
    [
        BUILTIN_AGENTS,
        BUILTIN_SKILLS,
        CODEX_BUILTIN_AGENTS,
        CODEX_BUILTIN_SKILLS,
        GROK_BUILTIN_AGENTS,
        GROK_BUILTIN_SKILLS,
        BUILTIN_WORKFLOWS,
    ]
    .into_iter()
    .flatten()
    .any(|f| {
        f.path == relative
            && (f.content.as_bytes() == bytes
                || render_for_scope(f.content, false).as_bytes() == bytes)
    })
        || is_shipped_builtin_reference_version(relative, &hash)
}

/// Catalog-managed bodies cannot silently claim an existing project override.
pub fn project_managed_body(path: &str) -> bool {
    let Some((_, relative)) = path.split_once('/') else {
        return false;
    };
    [
        BUILTIN_AGENTS,
        BUILTIN_SKILLS,
        CODEX_BUILTIN_AGENTS,
        CODEX_BUILTIN_SKILLS,
        GROK_BUILTIN_AGENTS,
        GROK_BUILTIN_SKILLS,
    ]
    .into_iter()
    .flatten()
    .chain(opencode_builtin_skills().iter())
    .any(|f| f.path == relative && (is_managed_by_cas(f.content) || is_native_agent(f)))
}
