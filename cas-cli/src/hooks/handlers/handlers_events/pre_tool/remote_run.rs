//! Remote runs over ssh that outlive their caller (cas-1cc5c). On Dec 4 a
//! subagent ran `ssh prowl 'python3 -I - x' < extract_stdout.py` with a script
//! that used `multiprocessing.Pool`. On macOS (spawn start method) every
//! child re-runs `<stdin>`, which is not a file, dies, and the Pool replaces
//! it forever. Killing the local ssh left the remote parent running for four
//! days. Two refusals: a stdin script that spawns worker processes, and a long
//! remote interpreter or job with no remote `timeout`.
use super::super::supervisor_foreground::{expected_long, long_command, ssh_remote_command};
use super::*;

const STDIN_POOL: &str = "🚫 STDIN SCRIPT WITH WORKER PROCESSES OVER SSH: `python3 -` reads its script from stdin, and each child that `multiprocessing` (or `ProcessPoolExecutor`) spawns re-runs `<stdin>` on a spawn-method host such as macOS, dies, and is replaced forever; the parent never exits and survives a dropped ssh. \
     Copy the script to a real file on the remote (`scp script.py <host>:/tmp/script.py`), then run it there bounded: `ssh <host> 'timeout 300 python3 /tmp/script.py'`.";

const UNBOUNDED: &str = "🚫 UNBOUNDED REMOTE RUN: this ssh call is long (background, a tool timeout above 60 seconds, or a known long job) and its remote command starts an interpreter or long job with no `timeout` in front. Killing the local ssh does not stop the remote process; it keeps running orphaned. \
     Bound it on the remote side: `ssh <host> 'timeout <seconds> <command>'` (`gtimeout` on macOS with coreutils).";

/// Largest stdin script file the guard reads.
const MAX_SCRIPT_BYTES: u64 = 4 << 20;

// gate[H-57 pre-tool]: Remote ssh run that can outlive its caller
pub(super) fn denial(input: &HookInput) -> Option<String> {
    if input.tool_name.as_deref() != Some("Bash") {
        return None;
    }
    let tool_input = input.tool_input.as_ref()?;
    let command = tool_input.get("command").and_then(|value| value.as_str())?;
    if !command.contains("ssh") {
        return None;
    }
    let cwd = Path::new(&input.cwd);
    let invocations = shell_command_invocations(command);
    let remotes: Vec<String> = invocations
        .iter()
        .filter(|(name, _)| name == "ssh")
        .filter_map(|(_, args)| ssh_remote_command(args))
        .collect();
    if remotes.is_empty() {
        return None;
    }
    if remotes.iter().any(|remote| runs_stdin_python(remote))
        && stdin_script_spawns_workers(command, cwd)
    {
        return Some(crate::gates::tag("H-57", STDIN_POOL));
    }
    let long = tool_input
        .get("run_in_background")
        .and_then(|value| value.as_bool())
        == Some(true)
        || expected_long(tool_input, command, cwd).is_some();
    (long && remotes.iter().any(|remote| unbounded(remote, cwd)))
        .then(|| crate::gates::tag("H-57", UNBOUNDED))
}

/// `python3 -`, `python3 -I - x` or a bare `python3`: no script file, `-c` or
/// `-m`, so the interpreter reads its program from stdin.
fn runs_stdin_python(remote: &str) -> bool {
    shell_command_invocations(remote)
        .iter()
        .any(|(name, args)| {
            name.starts_with("python")
                && args
                    .iter()
                    .find_map(|arg| match arg.as_str() {
                        "-" => Some(true),
                        arg if !arg.starts_with('-') => Some(false),
                        arg if !arg.starts_with("--") && arg.contains(['c', 'm']) => Some(false),
                        _ => None,
                    })
                    .unwrap_or(true)
        })
}

/// What the remote interpreter reads from stdin: the ssh statements (also
/// inside `bash -c '...'`, which hands its own stdin to the ssh), the pipeline
/// stages and heredocs that feed them, and any other statement or heredoc that
/// names a `.py` file they read (the generator that writes it). Local code the
/// remote never reads is not judged. Every `.py` file that text names is read
/// from the current directory or a `cd` target; a file that does not exist yet
/// or cannot be read is not judged.
fn stdin_script_spawns_workers(command: &str, cwd: &Path) -> bool {
    let (statements, piped) = shell_statement_arguments_and_redirects_with_pipes(command);
    let feeding = feeding_statements(&statements, &piped);
    let texts: Vec<String> = statements.iter().map(|words| words.join(" ")).collect();
    let read: Vec<&str> = texts
        .iter()
        .zip(&feeding)
        .filter(|(_, feeding)| **feeding)
        .flat_map(|(text, _)| script_names(text))
        .collect();
    let linked = |text: &str| read.iter().any(|name| text.contains(*name));
    let mut units: Vec<&str> = texts
        .iter()
        .zip(&feeding)
        .filter(|(text, feeding)| **feeding || linked(text.as_str()))
        .map(|(text, _)| text.as_str())
        .collect();
    // A heredoc belongs to the statement its `<<` is in, not to its line.
    for heredoc in shell_heredocs(command) {
        let at = heredoc.delimiter.operator_start;
        let marked = format!(
            "{} < {CONSUMER} {}",
            &heredoc.header[..at],
            &heredoc.header[at..]
        );
        let (line, line_piped) = shell_statement_arguments_and_redirects_with_pipes(&marked);
        let line_feeding = feeding_statements(&line, &line_piped);
        let consumer = line
            .iter()
            .position(|words| words.iter().any(|word| word == CONSUMER));
        if consumer
            .is_none_or(|index| line_feeding[index] || linked(line[index].join(" ").as_str()))
            || linked(heredoc.text)
        {
            units.push(heredoc.text);
        }
    }
    let mut directories = vec![cwd.to_path_buf()];
    for words in &statements {
        if words.first().is_some_and(|word| word == "cd")
            && let Some(directory) = words.get(1)
        {
            directories.push(cwd.join(directory));
        }
    }
    units.iter().any(|text| {
        spawns_workers(text)
            || script_names(text).any(|name| {
                directories.iter().any(|directory| {
                    read_script(&directory.join(name)).is_some_and(|source| spawns_workers(&source))
                })
            })
    })
}

/// A redirect operand put in front of a heredoc's `<<` to find the statement
/// that reads it. It is not a command word, so `<<'EOF' ssh ...` stays ssh.
const CONSUMER: &str = "__heredoc_consumer__";

/// The statements that run ssh, and the pipeline stages feeding them.
fn feeding_statements(statements: &[Vec<String>], piped: &[bool]) -> Vec<bool> {
    let mut feeding = vec![false; statements.len()];
    for (index, words) in statements.iter().enumerate() {
        if runs_ssh(words, 0) {
            let mut stage = index;
            feeding[stage] = true;
            while stage > 0 && piped[stage] {
                stage -= 1;
                feeding[stage] = true;
            }
        }
    }
    feeding
}

/// `ssh ...`, or a shell whose `-c` payload runs one: it passes its own stdin on.
fn runs_ssh(words: &[String], depth: usize) -> bool {
    let Some(index) = unwrapped_command_index(words) else {
        return false;
    };
    let name = shell_word_basename(&words[index]);
    name == "ssh"
        || (depth < 3
            && matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
            && shell_command_payload(&words[index + 1..]).is_some_and(|payload| {
                shell_statement_arguments(payload)
                    .iter()
                    .any(|words| runs_ssh(words, depth + 1))
            }))
}

fn script_names(text: &str) -> impl Iterator<Item = &str> {
    static SCRIPT_NAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    SCRIPT_NAME
        .get_or_init(|| {
            regex::Regex::new(r#"[^\s'"=;|&<>()]+\.py\b"#).expect("valid script name pattern")
        })
        .find_iter(text)
        .map(|name| name.as_str())
}

fn read_script(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_SCRIPT_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Imports of `multiprocessing`, or a `ProcessPoolExecutor` from
/// `concurrent.futures`. Threads run fine from stdin.
fn spawns_workers(text: &str) -> bool {
    static IMPORT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    IMPORT
        .get_or_init(|| {
            regex::Regex::new(
                r"\b(?:import\s+(?:[\w.]+\s*,\s*)*multiprocessing|from\s+multiprocessing)\b",
            )
            .expect("valid multiprocessing import pattern")
        })
        .is_match(text)
        || text.contains("ProcessPoolExecutor")
}

/// A remote command that starts an interpreter or a long job with no `timeout`
/// or `gtimeout` in front of it. Each interpreter statement is judged on its
/// own: a `timeout` on one statement does not bound the next.
fn unbounded(remote: &str, cwd: &Path) -> bool {
    let mut statements = Vec::new();
    remote_statements(remote, false, 0, &mut statements);
    statements
        .iter()
        .any(|&(interpreter, bounded)| interpreter && !bounded)
        || (!statements.iter().any(|&(_, bounded)| bounded)
            && long_command(remote, cwd, 0).is_some())
}

/// Per statement of `remote`, including those in a `bash -lc '...'` payload:
/// (starts an interpreter, a `timeout` bounds it). A payload inherits the
/// bound of the `timeout bash -c '...'` that runs it.
fn remote_statements(remote: &str, bounded: bool, depth: usize, found: &mut Vec<(bool, bool)>) {
    for words in shell_statement_words(remote) {
        let Some(index) = unwrapped_command_index(&words) else {
            continue;
        };
        let bounded = bounded
            || words[..=index]
                .iter()
                .any(|word| matches!(shell_word_basename(word), "timeout" | "gtimeout"));
        let name = shell_word_basename(&words[index]);
        found.push((
            name.starts_with("python") || matches!(name, "node" | "nodejs" | "ruby" | "perl"),
            bounded,
        ));
        if depth < 3
            && matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
            && let Some(payload) = shell_command_payload(&words[index + 1..])
        {
            remote_statements(payload, bounded, depth + 1, found);
        }
    }
}
