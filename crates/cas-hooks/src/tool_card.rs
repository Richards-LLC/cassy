//! The per-role tool card at session start.
//!
//! One short block per role, built from the shared tool contract, that names
//! the real tools the reader can call and omits every line it cannot back.

use std::ffi::OsStr;
use std::path::Path;

use cas_types::tool_contract::{SUPERVISOR_TOOLS, WORKER_TOOLS};

use crate::db_branch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardRole {
    Supervisor,
    Worker,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CardFacts {
    pub(crate) claude: bool,
    pub(crate) exa: bool,
    pub(crate) neon_project: Option<String>,
}

const WEB_LINE: &str = "Web: `exa-search \"query\"` in the shell.";

fn exa_installed(path: Option<&OsStr>) -> bool {
    path.is_some_and(|path| {
        std::env::split_paths(path).any(|dir| dir.join("exa-search").is_file())
    })
}

/// The one source of the card's facts; `.cas/tools.toml` replaces this body.
fn card_facts(cas_root: &Path) -> CardFacts {
    CardFacts {
        claude: crate::harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Claude,
        exa: crate::config::local_tools::web_allowed(cas_root) && exa_installed(std::env::var_os("PATH").as_deref()),
        neon_project: cas_root
            .parent()
            .and_then(|root| db_branch::project_binding(root).ok())
            .map(|binding| binding.project_id),
    }
}

pub(crate) fn render(role: CardRole, prefix: &str, facts: &CardFacts) -> String {
    let (label, tools) = match role {
        CardRole::Supervisor => ("supervisor", SUPERVISOR_TOOLS),
        CardRole::Worker => ("worker", WORKER_TOOLS),
    };
    let mut lines = vec![
        format!("Your tools ({label}):"),
        format!("- Cassy `{prefix}<tool>`: {}.", tools.join(", ")),
    ];
    if facts.claude {
        lines.push(
            "- Shell: `Bash`, capital B; search file contents with rg in it. Loaded schemas stay loaded: don't re-run ToolSearch."
                .to_string(),
        );
    }
    if facts.exa {
        lines.push(format!("- {WEB_LINE}"));
    }
    if let (CardRole::Supervisor, Some(project)) = (role, &facts.neon_project) {
        lines.push(format!(
            "- DB: Neon {project}; workers get copies via `{prefix}factory action=db_branch_create`."
        ));
    }
    lines.join("\n")
}

fn card_role(role: Option<&str>) -> Option<CardRole> {
    match role {
        Some("supervisor") => Some(CardRole::Supervisor),
        Some("worker") => Some(CardRole::Worker),
        _ => None,
    }
}

/// The card for this session's role and harness; none for any other role.
pub fn session_start_card(role: Option<&str>, cas_root: &Path) -> Option<String> {
    Some(render(
        card_role(role)?,
        crate::harness_policy::own_tool_prefix(),
        &card_facts(cas_root),
    ))
}

/// What a native subagent of a supervisor or worker gets in place of the card:
/// it never fires SessionStart, so without this its web lookups go to whatever
/// built-in it finds first.
pub(crate) fn subagent_card(role: Option<&str>, path: Option<&OsStr>) -> Option<String> {
    card_role(role)?;
    exa_installed(path).then(|| WEB_LINE.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FactoryConfig;
    use cas_core::hooks::types::{HookInput, HookSpecificOutput};

    const TOOL_CARD_MAX_CHARS: usize = 600;

    #[test]
    fn each_role_card_names_its_tools_and_nothing_it_cannot_call() {
        let denied = FactoryConfig::default().worker_denied_clis;
        let full = CardFacts {
            claude: true,
            exa: true,
            neon_project: Some("representative-project-12345678".to_string()),
        };
        for prefix in ["mcp__cas__", "mcp__cs__", "cas__", "cas_"] {
            for facts in [&full, &CardFacts::default()] {
                let worker = render(CardRole::Worker, prefix, facts);
                let supervisor = render(CardRole::Supervisor, prefix, facts);
                assert_ne!(worker, supervisor);
                for (card, tools) in [(&worker, WORKER_TOOLS), (&supervisor, SUPERVISOR_TOOLS)] {
                    assert!(card.chars().count() <= TOOL_CARD_MAX_CHARS, "{card}");
                    let listed = card
                        .lines()
                        .find(|line| line.starts_with("- Cassy"))
                        .and_then(|line| line.rsplit_once(": "))
                        .map(|(_, list)| {
                            list.trim_end_matches('.').split(", ").collect::<Vec<_>>()
                        });
                    assert_eq!(listed.as_deref(), Some(tools), "{card}");
                }
                for supervisor_only in &SUPERVISOR_TOOLS[WORKER_TOOLS.len()..] {
                    assert!(!worker.contains(*supervisor_only), "{worker}");
                }
                assert!(!worker.contains("db_branch_create"), "{worker}");
                for cli in &denied {
                    assert!(!worker.contains(cli.as_str()), "{worker}");
                    assert!(!supervisor.contains(cli.as_str()), "{supervisor}");
                }
            }
        }
    }

    /// A native subagent never fires SessionStart, so SubagentStart is where a
    /// worker's or supervisor's subagent is told how to search the web.
    #[test]
    fn subagents_of_workers_and_supervisors_get_the_cards_web_line() {
        let with_exa = tempfile::tempdir().unwrap();
        std::fs::write(with_exa.path().join("exa-search"), "").unwrap();
        let without_exa = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let handler_context = |role: Option<&str>, agent_type: &str| {
            let input = HookInput {
                session_id: "parent".into(),
                agent_id: Some("child".into()),
                agent_type: Some(agent_type.into()),
                agent_role: role.map(str::to_string),
                hook_event_name: "SubagentStart".into(),
                ..HookInput::default()
            };
            match crate::handlers::handle_subagent_start(&input, Some(root.path()))
                .unwrap()
                .hook_specific_output
            {
                Some(HookSpecificOutput::SubagentStart { additional_context }) => {
                    Some(additional_context)
                }
                _ => None,
            }
        };

        let exa = CardFacts { exa: true, ..CardFacts::default() };
        for (role, card_role) in [
            ("worker", CardRole::Worker),
            ("supervisor", CardRole::Supervisor),
        ] {
            let line = subagent_card(Some(role), Some(with_exa.path().as_os_str()))
                .unwrap_or_else(|| panic!("{role}'s subagent got no context"));
            assert!(render(card_role, "mcp__cas__", &exa).contains(&line), "{line}");
        }
        assert_eq!(subagent_card(None, Some(with_exa.path().as_os_str())), None);
        assert_eq!(subagent_card(Some("worker"), Some(without_exa.path().as_os_str())), None);
        assert_eq!(subagent_card(Some("worker"), None), None);

        let host_path = std::env::var_os("PATH");
        assert_eq!(
            handler_context(Some("worker"), "general-purpose"),
            subagent_card(Some("worker"), host_path.as_deref())
        );
        assert_eq!(handler_context(Some("worker"), "task-verifier"), None);
    }
}
