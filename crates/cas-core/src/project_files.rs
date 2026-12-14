//! Classification of managed files from checkout and catalog data.

use std::collections::BTreeSet;

pub const MANAGED_INSTRUCTIONS_BEGIN: &str =
    "<!-- CAS:BEGIN - This section is managed by CAS. Do not edit manually. -->";
pub const MANAGED_INSTRUCTIONS_END: &str = "<!-- CAS:END -->";
pub const BUILTIN_GITIGNORE_BEGIN: &str = "# >>> Cassy-managed builtin files >>>";
pub const BUILTIN_GITIGNORE_END: &str = "# <<< Cassy-managed builtin files <<<";

/// Recognize the Cassy source checkout using a caller-supplied file lookup:
/// the runtime crate's builtin catalog, or cas-cli's before the crate split.
pub fn authoring(mut is_file: impl FnMut(&str) -> bool) -> bool {
    is_file("Cargo.toml")
        && (is_file("crates/cas-runtime/src/builtins.rs") || is_file("cas-cli/src/builtins.rs"))
}

fn generated_agents(content: &str) -> bool {
    content.contains("<!-- Auto-generated from CLAUDE.md by `cas sync agents-md`.")
        || content
            .trim()
            .strip_prefix(MANAGED_INSTRUCTIONS_BEGIN)
            .and_then(|body| body.strip_suffix(MANAGED_INSTRUCTIONS_END))
            .is_some_and(|body| {
                !body.contains(MANAGED_INSTRUCTIONS_BEGIN)
                    && !body.contains(MANAGED_INSTRUCTIONS_END)
            })
}

/// Build the sorted ignore inventory, keeping catalog and database skill paths exact.
/// Preserve AGENTS.md if either the working or committed copy contains project text.
pub fn ignored_paths(
    builtin_paths: impl IntoIterator<Item = String>,
    claude_enabled: bool,
    working_agents: Option<&str>,
    committed_agents: Option<&str>,
    skill_dirs: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut paths: BTreeSet<_> = builtin_paths.into_iter().collect();
    paths.extend(
        [
            "/.cas/",
            "/.env.worktree",
            "/.fallow/",
            "/.claude/rules/cas/",
        ]
        .map(str::to_owned),
    );
    if claude_enabled {
        paths.insert("/.claude/skills/cas/SKILL.md".into());
    }
    if working_agents.is_none_or(generated_agents) && committed_agents.is_none_or(generated_agents)
    {
        paths.insert("/AGENTS.md".into());
    }
    paths.extend(
        skill_dirs
            .into_iter()
            .map(|dir| format!("/.claude/skills/{dir}/SKILL.md")),
    );
    paths.into_iter().collect()
}

/// Match a repository-relative path against the managed inventory.
pub fn ignored(path: &str, paths: &[String]) -> bool {
    paths.iter().any(|entry| {
        let entry = entry.trim_start_matches('/');
        if entry.ends_with('/') {
            path.starts_with(entry)
        } else {
            path == entry
        }
    })
}

pub fn render_builtin_gitignore_block(entries: &[String]) -> String {
    let mut block = String::new();
    block.push_str(BUILTIN_GITIGNORE_BEGIN);
    block.push('\n');
    for entry in entries {
        block.push_str(entry);
        block.push('\n');
    }
    block.push_str("# Worktree-specific files (generated per worktree)\n# fallow incremental analysis cache (used by the fallow skill)\n");
    block.push_str(BUILTIN_GITIGNORE_END);
    block.push('\n');
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_authoring_markers_and_managed_paths() {
        for catalog in ["crates/cas-runtime/src/builtins.rs", "cas-cli/src/builtins.rs"] {
            let markers = ["Cargo.toml", catalog];
            assert!(authoring(|path| markers.contains(&path)));
            for marker in markers {
                assert!(!authoring(|path| path == marker));
            }
        }

        let generated =
            format!(" {MANAGED_INSTRUCTIONS_BEGIN}\nCassy\n{MANAGED_INSTRUCTIONS_END}\n");
        let mixed = format!("Project instructions\n{generated}");
        let duplicate = format!("{generated}{generated}");
        let builtin = "/.claude/skills/cas-builtin/SKILL.md";
        for (working, committed, claude, agents_ignored) in [
            (None, None, false, true),
            (Some(generated.as_str()), None, true, true),
            (None, Some(crate::sync::GENERATED_HEADER), true, true),
            (Some(mixed.as_str()), None, true, false),
            (Some(generated.as_str()), Some(mixed.as_str()), true, false),
            (None, Some(duplicate.as_str()), true, false),
        ] {
            let paths = ignored_paths(
                [builtin.to_owned()],
                claude,
                working,
                committed,
                ["cas-stored".to_owned()],
            );
            assert_eq!(ignored("AGENTS.md", &paths), agents_ignored);
            assert_eq!(ignored(".claude/skills/cas/SKILL.md", &paths), claude);
            assert!(ignored(".claude/skills/cas-builtin/SKILL.md", &paths));
            assert!(ignored(".claude/skills/cas-stored/SKILL.md", &paths));
            assert!(!ignored(".claude/skills/cas-stored/notes.md", &paths));
            assert!(ignored(".claude/rules/cas/rule.md", &paths));
        }
    }
}
