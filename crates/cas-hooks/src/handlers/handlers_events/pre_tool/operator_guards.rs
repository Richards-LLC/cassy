//! Operator-only guards: Cassy config file writes, operator-policy `cas` commands
//! and Cassy role environment tampering.

use super::*;
use crate::config::operator_policy::InvocationClass;
use crate::integration;

/// Heading of every agent-config write refusal; tests name the guard by it.
pub const CASSY_CONFIG_DENIAL: &str = "🚫 CASSY CONFIG";

/// cas-0d4f0: refusal for an agent tool call that writes, edits, moves over
/// or deletes a Cassy config file (`.cas/config.toml` or `config.yaml`, or
/// the global `~/.config/cas/` one) directly. Agents change ordinary keys with
/// `cas config set`; security-relevant keys are the operator's.
pub(super) fn cas_config_file_write_denial(input: &HookInput) -> Option<String> {
    let tool = input.tool_name.as_deref()?;
    let tool_input = input.tool_input.as_ref()?;
    let raw_targets: Vec<String> = match tool {
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => tool_input
            .get("file_path")
            .or_else(|| tool_input.get("path"))
            .and_then(|value| value.as_str())
            .map(|path| vec![path.to_string()])
            .unwrap_or_default(),
        "Bash" => {
            let command = tool_input.get("command").and_then(|value| value.as_str())?;
            let resolved = shell_effects::resolved_writes(command, Path::new(&input.cwd));
            bash_write_targets(command)
                .into_iter()
                .chain(resolved.writes.into_iter().map(|(path, _)| path))
                .chain(resolved.edits)
                .chain(resolved.deletes.into_iter().map(|(path, _)| path))
                .chain(resolved.links.into_iter().map(|(link, base)| base.join(link.link).display().to_string()))
                .chain(bash_in_place_edit_targets(command))
                .chain(bash_delete_targets(command).into_iter().map(|(path, _)| path))
                // cas-7d68: `ln -sf forged.toml .cas/config.toml` replaces it.
                .chain(
                    bash_link_creations(command, Path::new(&input.cwd))
                        .into_iter()
                        .map(|link| link.link),
                )
                .collect()
        }
        "apply_patch" => tool_input
            .get("command")
            .or_else(|| tool_input.get("patch"))
            .or_else(|| tool_input.get("input"))
            .and_then(|value| value.as_str())
            .map(|patch| {
                apply_patch_write_targets_with_modes(patch)
                    .into_iter()
                    .map(|(path, _)| path)
                    .collect()
            })
            .unwrap_or_default(),
        _ => return None,
    };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let global = crate::config::global_cas_dir();
    let target = raw_targets.into_iter().find(|raw| {
        let expanded = match (raw.strip_prefix("~/"), home.as_ref()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => std::path::PathBuf::from(raw),
        };
        let path = lexically_normalize_path(if expanded.is_absolute() {
            expanded
        } else {
            std::path::PathBuf::from(&input.cwd).join(expanded)
        });
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let is_config = matches!(name, "config.toml" | "config.yaml" | "config.yml");
        let parent = path.parent();
        let in_cas = parent.and_then(|dir| dir.file_name()).is_some_and(|dir| dir == ".cas");
        (is_config || (name == "proxy.toml" && in_cas))
            && (in_cas || parent.is_some_and(|dir| global.as_deref() == Some(dir)))
    })?;
    if target.ends_with("proxy.toml") {
        return Some(format!(
            "🚫 CASSY PROXY CONFIG (cas-0d4f0): agents do not write {target} directly. Manage MCP servers with `system action=proxy_add|proxy_remove` (or `cas mcp add|remove`); servers on factory.supervisor_only_mcp are operator-only."
        ));
    }
    Some(format!(
        "{CASSY_CONFIG_DENIAL} (cas-0d4f0): agents do not write {target} directly. Change an ordinary key with `cas config set <key> <value>`; keys that relax a Cassy guard are operator-only, so ask the supervisor to request the operator's approval."
    ))
}

/// The arguments of every `cas` invocation in a shell command, in order.
/// Shared by the operator-only command checks (cas-3147, cas-0d4f0,
/// cas-1b94, cas-3c26, GH #1182). Every statement is unwrapped through
/// command wrappers (`timeout`, `nice`, `nohup`, `env`, `command`, `exec`,
/// `stdbuf`, `setsid`, `xargs`, `time`, `chrt`, `ionice`, `sudo`, `flock`,
/// leading `VAR=val`; see [`unwrapped_command_index`]), `$(which cas)` style
/// substitutions count as `cas`, and `sh -c` / `eval` payloads are inspected
/// recursively.
pub(super) fn cas_invocations(command: &str) -> Vec<Vec<String>> {
    shell_invocations(&normalize_cas_substitutions(command))
        .into_iter()
        .filter(|(name, _)| name == "cas")
        .map(|(_, args)| args)
        .collect()
}

/// The refusal for an agent shell command that would change write roots or
/// grants (cas-3147, GH #1182).
pub const OPERATOR_POLICY_COMMAND_DENIAL: &str = "🚫 OPERATOR-ONLY (cas-3147, GH #1182): write roots and per-task write grants can only be changed by the operator, never by an agent. Ask the supervisor to request the operator's approval; the operator runs `cas config set factory.write_roots …` (from their terminal or as `! cas …` in a pane) or `cas config grant-write …` themselves.";

/// cas-3147, cas-0d4f0, cas-3c26, GH #1182: refusal for an agent shell
/// command that runs an operator-only `cas` action or changes an
/// operator-only setting. Setting write roots no longer refuses agent
/// environment in the CLI, so this hook is the gate for them. Two layers:
///
/// 1. Structural: every `cas` invocation [`cas_invocations`] finds, however
///    wrapped, is judged by the CLI parser for operator-only actions
///    (cas-3c26), for setting or resetting a guard-relaxing key (cas-0d4f0),
///    and for setting write roots or changing grants (cas-3147).
/// 2. Textual catch-all, for write roots and grants: a command whose text
///    names `factory.write_roots` together with a standalone `set` word, or
///    `grant-write` / `revoke-write`, is refused unless every statement is a
///    read-only command (grep, cat, git log, `cas config get`, …). This
///    covers interpreters (`python -c`, `perl -e`, heredocs) the structural
///    pass cannot read.
///
/// Guardrail-grade: a command hidden in a script file the agent runs, or
/// assembled at run time, is out of reach of a tool-call hook.
pub fn operator_policy_command_denial(command: &str) -> Option<String> {
    let scan = scan_shell_invocations(&normalize_cas_substitutions(command));
    if scan.unresolved_ansi_c {
        return Some("🚫 OPERATOR-ONLY: Cannot inspect an unsupported ANSI-C shell word.".into());
    }
    if scan.unresolved_heredoc {
        return Some("🚫 Cannot inspect an unresolved command substitution in an expanding heredoc.".into());
    }
    for (_, args) in scan.commands.into_iter().filter(|(name, _)| name == "cas") {
        // cas-3c26, cas-b181: operator-only actions and config writes, judged
        // by the CLI parser, so options and their values (`set --store here
        // <key>`) cannot hide the key.
        match classify_cas_invocation(&args) {
            InvocationClass::OperatorAction(action) => {
                return Some(format!(
                    "🚫 OPERATOR-ONLY (cas-3c26): {action} is the operator's to do, from their own terminal, never an agent's. Ask the supervisor to request it from the operator."
                ));
            }
            InvocationClass::PolicyWrite => return Some(OPERATOR_POLICY_COMMAND_DENIAL.to_string()),
            InvocationClass::GuardedConfigWrite(key) => {
                return Some(format!(
                    "🚫 OPERATOR-ONLY (cas-0d4f0): {key} relaxes a Cassy guard, so only the operator changes it, from their own terminal, never an agent. Ask the supervisor to request the operator's approval; the operator runs `cas config set {key} …` themselves."
                ));
            }
            // Clap stops at help/version before dispatching a command. Keep the
            // fallback word-position checks from treating that output path as a
            // policy mutation.
            InvocationClass::HelpOrVersion => continue,
            // The word-position checks below remain for argv the parser rejects.
            InvocationClass::Ordinary | InvocationClass::Unparsed => {}
        }
        let config = args.iter().position(|arg| arg == "config");
        let refused = config.is_some_and(|at| {
            let rest = &args[at + 1..];
            rest.first()
                .is_some_and(|sub| sub == "grant-write" || sub == "revoke-write")
                || (rest.first().is_some_and(|sub| sub == "set")
                    && rest.get(1).is_some_and(|key| key == "factory.write_roots"))
        });
        // cas-0d4f0: security-relevant keys, set or reset.
        let guarded_key = config.and_then(|at| {
            let rest = &args[at + 1..];
            rest.first()
                .filter(|sub| *sub == "set" || *sub == "reset")
                .and_then(|_| rest.get(1))
                .filter(|key| {
                    key.as_str() != "factory.write_roots"
                        && crate::config::operator_policy::is_operator_only_config_key(key)
                })
        });
        if let Some(key) = guarded_key {
            return Some(format!(
                "🚫 OPERATOR-ONLY (cas-0d4f0): {key} relaxes a Cassy guard, so only the operator changes it, from their own terminal, never an agent. Ask the supervisor to request the operator's approval; the operator runs `cas config set {key} …` themselves."
            ));
        }
        if refused {
            return Some(OPERATOR_POLICY_COMMAND_DENIAL.to_string());
        }
    }
    operator_policy_command_textual(command).then(|| OPERATOR_POLICY_COMMAND_DENIAL.to_string())
}

/// The CLI parser's reading of one `cas` invocation (the words after `cas`).
pub(super) fn classify_cas_invocation(args: &[String]) -> InvocationClass {
    integration::classify_invocation(args)
}

/// Replace command substitutions that resolve the `cas` binary
/// (`$(which cas)`, `$(command -v cas)`, `$(type -P cas)`, backticks) with
/// `cas`, so the structural pass sees `cas` as the executable.
pub(super) fn normalize_cas_substitutions(command: &str) -> String {
    static SUBSTITUTION: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    SUBSTITUTION
        .get_or_init(|| {
            regex::Regex::new(
                r#"\$\(\s*(?:which|command\s+-[vV]|type\s+-[pP])\s+cas\s*\)|`\s*(?:which|command\s+-[vV]|type\s+-[pP])\s+cas\s*`"#,
            )
            .expect("valid cas substitution pattern")
        })
        .replace_all(command, "cas")
        .into_owned()
}

/// Options taking a separate value, for each wrapper the structural pass
/// unwraps. Duration words belong only to timeout; positional values are
/// consumed only by wrappers that define one.
pub(super) fn wrapper_value_options(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "timeout" => &["-s", "--signal", "-k", "--kill-after"],
        "nice" => &["-n", "--adjustment"],
        // cas-b7b2: GNU `--eof`, `--max-lines` and `--replace` take an
        // optional value that can only be attached (`--replace=X`); as bare
        // words they are flags, and the next word is the command.
        "xargs" => &[
            "-I", "-n", "-P", "-L", "-s", "-d", "-E", "-a", "--max-args", "--max-procs",
            "--delimiter", "--arg-file", "--max-chars", "--process-slot-var",
        ],
        "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
        "ionice" => &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"],
        "exec" => &["-a"],
        "time" => &["-f", "--format", "-o", "--output"],
        "flock" => &["-w", "--timeout", "-E", "--conflict-exit-code"],
        "doas" => &["-u", "-C"],
        _ => &[],
    }
}

pub(super) const COMMAND_WRAPPERS: &[&str] = &[
    "timeout", "nice", "nohup", "setsid", "time", "exec", "xargs", "stdbuf", "ionice", "chrt",
    "flock", "doas", "builtin", "unbuffer",
];

/// The index of the command a wrapper chain runs, or `None` when the
/// statement has no command word.
pub(in super::super) fn unwrapped_command_index(words: &[String]) -> Option<usize> {
    unwrapped_command_index_with_alternatives(words, &mut |_| {})
}

pub(super) fn unwrapped_command_index_with_alternatives(
    words: &[String],
    alternative: &mut dyn FnMut(usize),
) -> Option<usize> {
    let mut index = executable_word_index_with_alternatives(words, alternative)?;
    for _ in 0..16 {
        let name = shell_word_basename(&words[index]);
        if !COMMAND_WRAPPERS.contains(&name) {
            return Some(index);
        }
        let value_options = wrapper_value_options(name);
        let mut next = index + 1;
        // File/FD, duration and scheduling priority, respectively.
        let mut positional = matches!(name, "flock" | "timeout" | "chrt");
        while next < words.len() {
            let word = words[next].as_str();
            if word == "--" {
                next += 1;
                break;
            }
            if value_options.contains(&word) {
                next += 2;
            } else if name == "xargs" && xargs_short_option_needs_value(word, value_options) {
                next += 2;
            } else if word.starts_with('-') || (name == "timeout" && is_duration_word(word)) {
                if name == "timeout" && is_duration_word(word) && !word.starts_with('-') {
                    positional = false;
                }
                next += 1;
            } else if positional {
                positional = false;
                next += 1;
            } else {
                break;
            }
        }
        let rest = words.get(next..)?;
        index = next + executable_word_index_with_alternatives(
            rest, &mut |offset| alternative(next + offset),
        )?;
    }
    Some(index)
}

/// A required short-option value is either attached or the next word. Stop
/// at the first value-taking option; the remaining letters are its value.
pub(super) fn xargs_short_option_needs_value(word: &str, options: &[&str]) -> bool {
    if !word.starts_with('-') || word.starts_with("--") || word.len() <= 2 {
        return false;
    }
    let mut flags = word[1..].chars().peekable();
    while let Some(flag) = flags.next() {
        // These GNU short options take only an optional attached value.
        if matches!(flag, 'i' | 'e' | 'l') {
            return false;
        }
        if options.iter().any(|option| *option == format!("-{flag}")) {
            return flags.peek().is_none();
        }
    }
    false
}

/// `30`, `1.5`, `30s`, `2m`: a number or `timeout` duration.
pub(super) fn is_duration_word(word: &str) -> bool {
    let digits = word.trim_end_matches(['s', 'm', 'h', 'd']);
    !digits.is_empty() && digits.parse::<f64>().is_ok()
}

/// The textual catch-all: the command names the write-roots key with a
/// standalone `set` word, or a grant command, and runs anything that is not
/// a read-only command. Any separator counts, so option values, escapes and
/// a key held in a variable are still caught. Only `set` written as a call,
/// such as Python's `set(text.split())`, is not a config verb (cas-b181).
pub(super) fn operator_policy_command_textual(command: &str) -> bool {
    static SET_WORD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let set_word = SET_WORD.get_or_init(|| {
        regex::Regex::new(r"(?:^|[^A-Za-z0-9_.\-])set(?:[^A-Za-z0-9_.\-]|$)")
            .expect("valid set pattern")
    });
    let set_verb = set_word.find_iter(command).any(|found| {
        let after = &command[found.start()..];
        let after = &after[after.find("set").map_or(0, |at| at + 3)..];
        !after.trim_start().starts_with('(')
    });
    let names_policy = (command.contains("factory.write_roots") && set_verb)
        || command.contains("grant-write")
        || command.contains("revoke-write");
    if !names_policy {
        return false;
    }
    let shell_command = shell_command_without_heredoc_bodies(command);
    // An unquoted heredoc expands command substitutions before its reader
    // receives the data. Only complete quoted bodies are provably literal.
    // Use the existing delimiter/body ordering, failing closed if incomplete.
    let expanding_policy = shell_heredocs(command).into_iter().any(|body| {
        !body.terminated || (!body.delimiter.literal_body && runs_substitution(&[body.text.to_owned()]))
    });
    let statements = shell_statement_words(command);
    // Keep literal single-quoted text as data. Statement words alone have
    // already lost the distinction between '$()' and executable "$()".
    let (tokens, literals) = factory_shell_tokens_with_literals(&shell_command);
    let executable_substitution = tokens.iter().zip(literals).any(|(token, literal)| {
        !literal
            && matches!(token, ShellToken::Word(word)
                if word == "$" || runs_substitution(std::slice::from_ref(word)))
    });
    let clipboard = statements.iter().any(|words| {
        matches!(
            words.first().map(String::as_str),
            Some("pbcopy" | "wl-copy" | "xclip")
        )
    });
    // A literal clipboard sink handles data, but never sanctions surrounding
    // output redirections, substitutions or shell groups. Expanding heredoc
    // scopes were checked above; never exempt the whole pipeline.
    let clipboard_effects = clipboard
        && factory_shell_tokens(&shell_command)
            .iter()
            .any(|token| matches!(token, ShellToken::Operator('>' | '(' | ')')));
    expanding_policy
        || clipboard_effects
        || executable_substitution
        || statements.is_empty()
        || !statements
            .iter()
            .all(|words| read_only_statement(words))
}

/// cas-b7b2: substitution markers in expanding text. Shell-word callers must
/// retain quote provenance; heredoc bodies expand markers regardless of quotes.
pub(super) fn runs_substitution(words: &[String]) -> bool {
    words
        .iter()
        .any(|word| word.contains("$(") || word.contains('`') || word.contains("<(") || word.contains(">("))
}

/// A statement that only reads or prints (including literal clipboard data):
/// it cannot change the policy by itself. A printed command piped into a
/// shell has the shell as another, non-read-only statement.
pub(super) fn read_only_statement(words: &[String]) -> bool {
    let Some(index) = unwrapped_command_index(words) else {
        return words.is_empty();
    };
    let args = &words[index + 1..];
    if words.first().is_some_and(|word| word == "xargs") {
        return policy_xargs_search(words);
    }
    // Eligibility is for bare command names, never a path's basename.
    match words[index].as_str() {
        name @ ("grep" | "egrep" | "fgrep" | "rg" | "cat" | "head" | "tail" | "wc" | "sort"
        | "uniq" | "cut" | "ls" | "echo" | "printf" | "cd" | "pwd" | "true" | "false"
        | "test" | "[" | "pbcopy" | "wl-copy" | "xclip") => {
            index == 0 && policy_reader_flags(name, args)
        }
        "set" => index == 0 && policy_set_flags(args),
        "git" => index == 0 && policy_git_flags(args),
        "cas" => {
            index == 0
                && (classify_cas_invocation(args) == InvocationClass::HelpOrVersion
                    || matches!(
                        args,
                        [verb, action, key]
                            if verb == "config"
                                && action == "get"
                                && !key.is_empty()
                                && !key.starts_with('-')
                    ))
        }
        // cas-b7b2: searches that cas-1768 QA found refused, judged by
        // POSITIVE allowlists that fail closed. No environment assignment or
        // env/sudo-style prefix may precede them: awk and find read
        // environment that can load programs. gh is never admitted here: a
        // configured pager, browser or alias can run a command from what
        // looks like `gh <noun> view`, and that cannot be proved from the
        // statement text.
        // Security round 2: only as a direct invocation. Under xargs the
        // hook cannot see the arguments stdin supplies (a find expression,
        // or the awk program in replace mode).
        "awk" | "gawk" | "mawk" | "nawk" => index == 0 && read_only_awk(args),
        "find" => index == 0 && read_only_find(args),
        "jq" => index == 0 && read_only_jq(args),
        _ => false,
    }
}

/// Positive flag sets only. Operands are data, including words after `--`.
/// Short clusters contain only listed switches; value options stay separate
/// (or use `=`). The legacy numeric count is limited to tools that define it.
pub(super) fn policy_output_flags(
    args: &[String],
    switches: &[&str],
    values: &[&str],
    numeric_count: bool,
) -> bool {
    let mut index = 0;
    while let Some(word) = args.get(index) {
        let word = word.as_str();
        if word == "--" {
            return true;
        }
        if switches.contains(&word) {
            index += 1;
            continue;
        }
        if values.contains(&word) {
            if args.get(index + 1).is_none() {
                return false;
            }
            index += 2;
            continue;
        }
        if word
            .split_once('=')
            .is_some_and(|(flag, _)| values.contains(&flag))
        {
            index += 1;
            continue;
        }
        if word.starts_with('-') && word != "-" {
            let short = &word[1..];
            let count = numeric_count
                && !short.is_empty()
                && short.bytes().all(|byte| byte.is_ascii_digit());
            let cluster = !short.is_empty()
                && short
                    .chars()
                    .all(|flag| switches.contains(&format!("-{flag}").as_str()));
            if !count && !cluster {
                return false;
            }
        }
        index += 1;
    }
    true
}

/// Keep a small output-only set per reader. Pagers and configurable search
/// frontends are intentionally absent rather than treated as generic reads.
pub(super) fn policy_reader_flags(name: &str, args: &[String]) -> bool {
    let (switches, values, count): (&[&str], &[&str], bool) = match name {
        "grep" | "egrep" | "fgrep" => (
            &[
                "-n",
                "-i",
                "-r",
                "-R",
                "-l",
                "-c",
                "-E",
                "-F",
                "-w",
                "-v",
                "-h",
                "-H",
                "-q",
                "-s",
                "--line-number",
                "--ignore-case",
                "--recursive",
                "--files-with-matches",
                "--count",
                "--extended-regexp",
                "--fixed-strings",
                "--word-regexp",
                "--invert-match",
                "--color",
            ],
            &["-e", "--regexp", "--color"],
            false,
        ),
        "rg" => (
            &[
                "-n",
                "-i",
                "-l",
                "-c",
                "-F",
                "-w",
                "-v",
                "-H",
                "-s",
                "-S",
                "--line-number",
                "--ignore-case",
                "--files-with-matches",
                "--count",
                "--fixed-strings",
                "--word-regexp",
                "--invert-match",
                "--hidden",
                "--files",
                "--no-heading",
                "--heading",
                "--json",
            ],
            &[
                "-e",
                "--regexp",
                "-g",
                "--glob",
                "-t",
                "--type",
                "-T",
                "--type-not",
                "--color",
            ],
            false,
        ),
        "cat" => (
            &[
                "-n",
                "-b",
                "-s",
                "-E",
                "-T",
                "-A",
                "-v",
                "--number",
                "--number-nonblank",
                "--squeeze-blank",
                "--show-ends",
                "--show-tabs",
                "--show-all",
            ],
            &[],
            false,
        ),
        "head" | "tail" => (
            &["-q", "-v", "--quiet", "--verbose"],
            &["-n", "--lines", "-c", "--bytes"],
            true,
        ),
        "wc" => (
            &[
                "-l",
                "-w",
                "-c",
                "-m",
                "-L",
                "--lines",
                "--words",
                "--bytes",
                "--chars",
                "--max-line-length",
            ],
            &[],
            false,
        ),
        "sort" => (
            &[
                "-n",
                "-r",
                "-u",
                "-f",
                "-b",
                "-h",
                "-V",
                "--numeric-sort",
                "--reverse",
                "--unique",
                "--ignore-case",
                "--ignore-leading-blanks",
                "--human-numeric-sort",
                "--version-sort",
            ],
            &["-k", "--key", "-t", "--field-separator"],
            false,
        ),
        "uniq" => (
            &[
                "-c",
                "-d",
                "-u",
                "-i",
                "--count",
                "--repeated",
                "--unique",
                "--ignore-case",
            ],
            &[
                "-f",
                "--skip-fields",
                "-s",
                "--skip-chars",
                "-w",
                "--check-chars",
            ],
            false,
        ),
        "cut" => (
            &["-s", "--only-delimited", "--complement"],
            &[
                "-b",
                "--bytes",
                "-c",
                "--characters",
                "-f",
                "--fields",
                "-d",
                "--delimiter",
            ],
            false,
        ),
        "ls" => (
            &[
                "-l",
                "-a",
                "-A",
                "-h",
                "-R",
                "-d",
                "-1",
                "--all",
                "--almost-all",
                "--human-readable",
                "--recursive",
                "--directory",
            ],
            &[],
            false,
        ),
        "echo" => (&["-n", "-e", "-E"], &[], false),
        "printf" | "true" | "false" => (&[], &[], false),
        // Bare output-only clipboard programs, with known data/format flags.
        // Wrappers and executable paths remain outside this exception.
        "pbcopy" => (&[], &["-pboard"], false),
        "wl-copy" => (&["-n", "--trim-newline"], &["-t", "--type"], false),
        "xclip" => (&["-i", "-in"], &["-selection"], false),
        "cd" | "pwd" => (&["-L", "-P"], &[], false),
        "test" | "[" => (
            &[
                "-n", "-z", "-e", "-f", "-d", "-r", "-w", "-x", "-s", "-L", "-h", "-a", "-o",
                "-eq", "-ne", "-lt", "-le", "-gt", "-ge",
            ],
            &[],
            false,
        ),
        _ => return false,
    };
    policy_output_flags(args, switches, values, count)
}

pub(super) fn policy_set_flags(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(word) = args.get(index) {
        let Some(short) = word.strip_prefix('-').filter(|short| !short.is_empty()) else {
            return false;
        };
        let mut flags = short.chars().peekable();
        while let Some(flag) = flags.next() {
            if flag == 'o'
                && flags.peek().is_none()
                && args.get(index + 1).is_some_and(|value| value == "pipefail")
            {
                index += 1;
            } else if !"eufxC".contains(flag) {
                return false;
            }
        }
        index += 1;
    }
    true
}

/// The one wrapper exception: direct xargs, known separate-word options,
/// then bare grep whose own flags pass. No generic wrapper unwrapping here.
pub(super) fn policy_xargs_search(words: &[String]) -> bool {
    let mut index = 1;
    while let Some(word) = words.get(index) {
        match word.as_str() {
            "-0" | "--null" | "-r" | "--no-run-if-empty" => index += 1,
            "-n" | "-P" => {
                if !words
                    .get(index + 1)
                    .is_some_and(|number| number.parse::<u32>().is_ok())
                {
                    return false;
                }
                index += 2;
            }
            flag if flag.starts_with('-') => return false,
            _ => break,
        }
    }
    words
        .get(index)
        .is_some_and(|word| word == "grep" && policy_reader_flags("grep", &words[index + 1..]))
}

pub(super) fn policy_git_flags(args: &[String]) -> bool {
    let Some((sub, rest)) = args.split_first() else {
        return false;
    };
    let (switches, values, count): (&[&str], &[&str], bool) = match sub.as_str() {
        "log" => (
            &[
                "--oneline",
                "--stat",
                "--name-only",
                "--name-status",
                "--graph",
                "--all",
                "--reverse",
                "--no-merges",
                "--no-color",
            ],
            &[
                "-n",
                "--max-count",
                "--grep",
                "--author",
                "--since",
                "--until",
            ],
            true,
        ),
        "show" => (
            &[
                "--oneline",
                "--stat",
                "--name-only",
                "--name-status",
                "--summary",
                "--no-patch",
                "-s",
                "--no-color",
            ],
            &[],
            false,
        ),
        "diff" => (
            &[
                "--stat",
                "--name-only",
                "--name-status",
                "--numstat",
                "--shortstat",
                "--summary",
                "--no-patch",
                "--cached",
                "--staged",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
            ],
            &[],
            false,
        ),
        "status" => (
            &["-s", "-b", "--short", "--branch", "--porcelain"],
            &[],
            false,
        ),
        "grep" => return policy_reader_flags("grep", rest),
        "commit" => return policy_git_commit_message(rest),
        _ => return false,
    };
    policy_output_flags(rest, switches, values, count)
}

/// Approved message-data exception, without wrappers or global git options.
pub(super) fn policy_git_commit_message(args: &[String]) -> bool {
    let mut index = 0;
    let mut message = false;
    while let Some(word) = args.get(index) {
        match word.as_str() {
            "-q" | "--quiet" | "-s" | "--signoff" | "--allow-empty" => index += 1,
            "-m" | "--message" => {
                if args.get(index + 1).is_none() {
                    return false;
                }
                message = true;
                index += 2;
            }
            value if value.starts_with("--message=") || value.starts_with("-m=") => {
                message = true;
                index += 1;
            }
            _ => return false,
        }
    }
    message
}

/// cas-b7b2: a jq run with only known flags (security round 2, L1). Module
/// search paths, program and data files, and positional-argument modes fail
/// closed. jq has no way to run a command or write a file itself.
pub(super) fn read_only_jq(args: &[String]) -> bool {
    const FLAGS: &[&str] = &[
        "-r", "-j", "-c", "-n", "-s", "-e", "-S", "-C", "-M", "-a", "-R", "--raw-output",
        "--join-output", "--compact-output", "--null-input", "--slurp", "--exit-status",
        "--sort-keys", "--color-output", "--monochrome-output", "--ascii-output",
        "--raw-input", "--tab", "--stream", "--seq",
    ];
    let mut index = 0;
    while let Some(word) = args.get(index) {
        let word = word.as_str();
        index += match word {
            "--indent" => 2,
            "--arg" | "--argjson" => 3,
            "--" => break,
            _ if FLAGS.contains(&word) => 1,
            // Combined short flags such as `-rc`.
            _ if word.len() > 2
                && word.starts_with('-')
                && !word.starts_with("--")
                && word[1..].chars().all(|flag| "rjcnseSCMaR".contains(flag)) =>
            {
                1
            }
            _ if word.starts_with('-') => return false,
            _ => 1,
        };
    }
    true
}

/// cas-b7b2: an awk run that only reads and prints, by a POSITIVE
/// allowlist. Options: only `-F SEP` and `-v NAME=VALUE` (or their attached
/// forms) before the program; any other option, long option or dialect flag
/// (program files, includes, `-W`, `-e`, in-place) fails closed. Exactly one
/// program, given inline, with no construct that can run a command, read or
/// write outside the input, or load code: `system`, `|`, `<`, `>`,
/// `getline`, `@` directives. Operands after it are input files; a dash
/// operand other than `-` (stdin) fails closed.
pub(super) fn read_only_awk(args: &[String]) -> bool {
    let mut index = 0;
    let program = loop {
        let Some(word) = args.get(index) else {
            return false;
        };
        match word.as_str() {
            "-F" | "-v" => index += 2,
            "--" => {
                index += 1;
                break args.get(index);
            }
            option if (option.starts_with("-F") || option.starts_with("-v")) && option.len() > 2 => {
                index += 1
            }
            option if option.starts_with('-') => return false,
            _ => break Some(word),
        }
    };
    let Some(program) = program else {
        return false;
    };
    const IO_CONSTRUCTS: &[&str] = &["system", "|", "<", ">", "getline", "@"];
    !IO_CONSTRUCTS.iter().any(|construct| program.contains(construct))
        && args[index + 1..]
            .iter()
            .all(|operand| operand == "-" || !operand.starts_with('-'))
}

/// cas-b7b2: a find that only lists, by a POSITIVE allowlist of options,
/// tests and output actions. Start paths come first; every later word must
/// be a recognised expression token or the value of one. Anything else
/// (actions that run, delete or write files, debug or file-list options)
/// fails closed.
pub(super) fn read_only_find(args: &[String]) -> bool {
    const LEADING_OPTIONS: &[&str] = &["-L", "-H", "-P"];
    const BARE: &[&str] = &[
        "!", "(", ")", ",", "-not", "-o", "-or", "-a", "-and", "-print", "-print0", "-prune",
        "-depth", "-xdev", "-mount", "-empty", "-readable", "-writable", "-executable",
        "-nouser", "-nogroup", "-true", "-false", "-quit", "-ls", "-follow", "-daystart",
        "-noleaf", "-ignore_readdir_race", "-noignore_readdir_race",
    ];
    const WITH_VALUE: &[&str] = &[
        "-name", "-iname", "-path", "-ipath", "-wholename", "-iwholename", "-lname",
        "-ilname", "-regex", "-iregex", "-regextype", "-type", "-xtype", "-maxdepth",
        "-mindepth", "-size", "-mtime", "-mmin", "-atime", "-amin", "-ctime", "-cmin",
        "-newer", "-anewer", "-cnewer", "-user", "-group", "-uid", "-gid", "-perm",
        "-links", "-inum", "-samefile", "-used", "-printf", "-fstype",
    ];
    let mut words = args.iter().peekable();
    while let Some(word) = words.peek() {
        if LEADING_OPTIONS.contains(&word.as_str()) {
            words.next();
        } else {
            break;
        }
    }
    // Start paths: plain words before the first expression token.
    while words
        .peek()
        .is_some_and(|word| !word.starts_with('-') && !BARE.contains(&word.as_str()))
    {
        words.next();
    }
    while let Some(word) = words.next() {
        let word = word.as_str();
        if BARE.contains(&word) {
            continue;
        }
        if WITH_VALUE.contains(&word) {
            if words.next().is_none() {
                return false;
            }
            continue;
        }
        return false;
    }
    true
}


/// cas-3c26: the variables Cassy's role gates read. An agent that sets,
/// unsets or clears them for a command it runs is impersonating another role.
pub(super) const ROLE_ENV_NAMES: &[&str] = &["CAS_AGENT_ROLE", "CAS_FACTORY_MODE"];

// gate-audit[forward]: H-12 Returned denial is tagged by the environment-role spoof guard.
pub(super) fn role_env_denial(what: &str) -> String {
    format!(
        "🚫 ROLE SPOOF REFUSED (cas-3c26): {what}. {} tell Cassy which role this agent has. Run the command as you are. Operator-only actions are the operator's to run from their own terminal.",
        ROLE_ENV_NAMES.join(" and ")
    )
}

/// cas-3c26: refuse an agent shell command that changes its own Cassy role
/// environment: an assignment prefix, `env NAME=`, `env -u NAME`, `env -i`
/// before `cas`, `export`/`declare -x NAME=` or `unset NAME`. Every statement
/// the shared scan reaches is judged, so the same change inside a quoted
/// `$(…)`, backticks, `eval`, `sh -c` or `env -S` payload is refused too
/// (cas-cd6b).
pub(super) fn role_env_tampering_denial(command: &str) -> Option<String> {
    let role_name = |name: &str| ROLE_ENV_NAMES.contains(&name);
    let assigned_role = |word: &str| {
        word.split_once('=')
            .filter(|(name, _)| is_shell_variable_name(name) && role_name(name))
            .map(|(name, _)| name.to_string())
    };
    let scan = scan_shell_invocations(command);
    // An unread payload is refused when it names a role variable or `env`,
    // the forms that could change the role; other unread payloads are left
    // to the guard they could trip (a nested build is H-03's).
    let touches_role = |payload: &String| {
        ROLE_ENV_NAMES.iter().any(|name| payload.contains(name))
            || payload.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|word| word == "env")
    };
    if scan.unread.iter().any(touches_role) {
        return Some(role_env_denial(&format!("this command runs {NESTED_TOO_DEEP}")));
    }
    for words in scan.statements {
        // Assignment prefixes: `CAS_AGENT_ROLE=supervisor cas …`.
        let mut index = 0;
        while let Some(word) = words.get(index) {
            let Some((name, _)) = word.split_once('=') else {
                break;
            };
            if !is_shell_variable_name(name) {
                break;
            }
            if role_name(name) {
                return Some(role_env_denial(&format!("this command assigns {name}")));
            }
            index += 1;
        }
        let Some(program) = words.get(index) else {
            continue;
        };
        let args = &words[index + 1..];
        match shell_word_basename(program) {
            "env" => {
                let mut clears_all = false;
                let mut position = 0;
                while let Some(arg) = args.get(position) {
                    let unset = if arg == "-u" || arg == "--unset" {
                        position += 1;
                        args.get(position).map(String::as_str)
                    } else if let Some(name) = arg.strip_prefix("--unset=") {
                        Some(name)
                    } else if let Some(name) =
                        arg.strip_prefix("-u").filter(|name| !name.is_empty())
                    {
                        Some(name)
                    } else {
                        None
                    };
                    if let Some(name) = unset {
                        if role_name(name) {
                            return Some(role_env_denial(&format!("this command unsets {name}")));
                        }
                        position += 1;
                        continue;
                    }
                    if arg == "-i" || arg == "--ignore-environment" || arg == "-" {
                        clears_all = true;
                    } else if ENV_VALUE_OPTIONS.contains(&arg.as_str()) {
                        position += 1;
                    } else if let Some(name) = assigned_role(arg) {
                        return Some(role_env_denial(&format!("this command assigns {name}")));
                    } else if !arg.starts_with('-') && !arg.contains('=')
                        // `env env NAME=`: the inner `env` has operands too.
                        && shell_word_basename(arg) != "env"
                    {
                        if clears_all && shell_word_basename(arg) == "cas" {
                            return Some(role_env_denial(
                                "`env -i` runs cas without this agent's role environment",
                            ));
                        }
                        break;
                    }
                    position += 1;
                }
            }
            "export" | "declare" | "typeset" | "local" | "readonly" => {
                if let Some(name) = args.iter().find_map(|arg| assigned_role(arg)) {
                    return Some(role_env_denial(&format!("this command assigns {name}")));
                }
            }
            "unset" => {
                if let Some(name) = args.iter().find(|arg| role_name(arg)) {
                    return Some(role_env_denial(&format!("this command unsets {name}")));
                }
            }
            _ => {}
        }
    }
    None
}
