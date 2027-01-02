//! The CLI's [`InvocationClassifier`]: the real Clap parser judges each `cas`
//! invocation the PreToolUse hook finds, so reordered flags and option values
//! cannot hide an operator-only action or key (cas-3c26, cas-0d4f0, cas-b181).

use clap::Parser;
use clap::error::ErrorKind;

use crate::cli::factory::hold::HoldCommand;
use crate::cli::factory::{FactoryArgs, FactoryCommands};
use crate::cli::guide_cmd::GuideCommands;
use crate::cli::hub::HubCommands;
use crate::cli::qa::QaCommand;
use crate::cli::qa_rapid_response::RapidResponseCommand;
use crate::cli::task_cmd::TaskCommands;
use crate::cli::{Cli, Commands, ConfigCommands};
use crate::config::operator_policy::{
    InvocationClass, InvocationClassifier, is_operator_only_config_key,
};

/// Classifies with `Cli::try_parse_from`, one parse per invocation.
#[derive(Debug, Clone, Copy)]
pub struct CliInvocationClassifier;

impl InvocationClassifier for CliInvocationClassifier {
    fn classify(&self, args: &[String]) -> InvocationClass {
        let argv = std::iter::once("cas".to_string()).chain(args.iter().cloned());
        match Cli::try_parse_from(argv) {
            Ok(Cli {
                command: Some(command),
                ..
            }) => operator_only_cas_invocation(&command)
                .map(InvocationClass::OperatorAction)
                .or_else(|| operator_config_write(command))
                .unwrap_or(InvocationClass::Ordinary),
            Ok(_) => InvocationClass::Ordinary,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
                ) =>
            {
                InvocationClass::HelpOrVersion
            }
            Err(_) => InvocationClass::Unparsed,
        }
    }
}

fn operator_only_cas_invocation(command: &Commands) -> Option<&'static str> {
    match command {
        Commands::Hub(hub) => match hub.command.as_ref()? {
            HubCommands::Pair(_) => Some("Pairing a Commander device (`cas hub pair`)"),
            HubCommands::Preview(_) => Some("Pairing a Commander preview (`cas hub preview`)"),
            HubCommands::Authorize(_) => {
                Some("Authorizing a Commander pairing (`cas hub authorize`)")
            }
            _ => None,
        },
        Commands::Factory(FactoryArgs {
            command: Some(FactoryCommands::DesignReviewLift { .. }),
            ..
        }) => Some("Lifting an epic design review pause (`cas factory design-review-lift`)"),
        Commands::Factory(FactoryArgs {
            command: Some(FactoryCommands::Hold { command }),
            ..
        }) if !matches!(command, HoldCommand::Status) => {
            Some("Setting or lifting a project hold (`cas factory hold`)")
        }
        Commands::Factory(factory) if factory.command.is_none() => {
            Some("Launching a factory (`cas factory`)")
        }
        Commands::Guide(GuideCommands::Secret(_)) => {
            Some("Revealing or changing a project secret (`cas guide secret`)")
        }
        Commands::Qa(QaCommand::RapidResponse(args)) => match args.command {
            RapidResponseCommand::Status => None,
            _ => Some("Opening or closing a rapid-response window (`cas qa rapid-response`)"),
        },
        Commands::Qa(QaCommand::OutcomeOverride { .. }) => {
            Some("Overriding a measured phase outcome (`cas qa outcome-override`)")
        }
        Commands::Qa(QaCommand::AuthorOverride { .. }) => {
            Some("Overriding the independent QA author rule (`cas qa author-override`)")
        }
        Commands::Task(TaskCommands::RecoveryDecision { .. }) => Some(
            "Authorizing recovery of contained historical deliveries (`cas task recovery-decision`)",
        ),
        Commands::Task(TaskCommands::QaWalk { .. }) => {
            Some("Setting an epic's QA walk cadence (`cas task qa-walk`)")
        }
        _ => None,
    }
}

fn operator_config_write(command: Commands) -> Option<InvocationClass> {
    let Commands::Config(command) = command else {
        return None;
    };
    let key = match command {
        ConfigCommands::GrantWrite(_) | ConfigCommands::RevokeWrite(_) => {
            return Some(InvocationClass::PolicyWrite);
        }
        ConfigCommands::Set(set) => set.key,
        ConfigCommands::Reset(reset) => reset.key,
        _ => return None,
    };
    let key = key.trim().to_string();
    if key == "factory.write_roots" {
        Some(InvocationClass::PolicyWrite)
    } else if is_operator_only_config_key(&key) {
        Some(InvocationClass::GuardedConfigWrite(key))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn operator_action(line: &str) -> Option<&'static str> {
        match CliInvocationClassifier.classify(&words(line)) {
            InvocationClass::OperatorAction(action) => Some(action),
            _ => None,
        }
    }

    #[test]
    fn cas_3c26_operator_only_cas_invocations_are_classified_by_the_cli_parser() {
        for line in [
            "hub pair --origin https://commander.example",
            "hub pair --origin https://x --scopes machine:read,pane:input,message:send",
            "hub authorize K7MW-4H2Q --yes",
            "factory",
            "factory --workers 3",
            "--verbose factory -w 2",
            "qa rapid-response enable cas-ep1c --for 2h --reason outage --rollback revert",
            "qa rapid-response disable cas-ep1c",
            "qa rapid-response review-migration cas-de11 --note checked",
            "qa author-override cas-de11 --note accepted",
            "factory design-review-lift epic-risk --reason reviewed",
            "factory hold set --reason review",
            "factory hold lift --reason approved",
            "qa outcome-override cas-phase --reason accepted",
            "task recovery-decision --scope cas-ep1c --note contained",
            "task qa-walk cas-ep1c final_only",
            "guide secret reveal api API_KEY --vault dev",
        ] {
            assert!(operator_action(line).is_some(), "{line}");
        }
        for line in [
            "hub status",
            "factory status",
            "factory hold status",
            "task list",
            "hub",
            "config get factory.write_roots",
            "qa rapid-response status",
            "guide token status",
        ] {
            assert_eq!(operator_action(line), None, "{line}");
        }
    }

    /// One parse yields what the hook's three former parses did: options
    /// before or between words, help and version, policy and guarded config
    /// writes, operator actions and rejected argv each keep their class.
    #[test]
    fn cli_classifier_keeps_the_parsed_classes_the_hook_relied_on() {
        use InvocationClass::*;
        let guarded = |key: &str| GuardedConfigWrite(key.to_string());
        for (line, expected) in [
            (
                "--verbose factory -w 2",
                OperatorAction("Launching a factory (`cas factory`)"),
            ),
            (
                "hub preview --dist /tmp/d",
                OperatorAction("Pairing a Commander preview (`cas hub preview`)"),
            ),
            ("--help", HelpOrVersion),
            ("--version", HelpOrVersion),
            ("config grant-write --help", HelpOrVersion),
            ("hub pair -h", HelpOrVersion),
            (
                "config set --store here verification.enabled false",
                guarded("verification.enabled"),
            ),
            (
                "--json config reset slack.transport",
                guarded("slack.transport"),
            ),
            ("config set factory.write_roots /tmp", PolicyWrite),
            (
                "config grant-write --task cas-1 --path /tmp --reason r",
                PolicyWrite,
            ),
            ("config revoke-write --task cas-1", PolicyWrite),
            ("config set issues.repo a/b", Ordinary),
            ("hub status", Ordinary),
            ("", Ordinary),
            ("config set verification.enabled", Unparsed),
            ("hub pair --no-such-flag", Unparsed),
            ("no-such-command", Unparsed),
        ] {
            assert_eq!(
                CliInvocationClassifier.classify(&words(line)),
                expected,
                "{line}"
            );
        }
    }
}
