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

/// The command's own text covers a heredoc or a script it writes first. Every
/// `.py` file it names (`< file.py`, `cat file.py |`, or the source a
/// generator command reads) is read from the current directory or a `cd`
/// target; a file that does not exist yet or cannot be read is not judged.
fn stdin_script_spawns_workers(command: &str, cwd: &Path) -> bool {
    if spawns_workers(command) {
        return true;
    }
    let mut directories = vec![cwd.to_path_buf()];
    for words in shell_statement_words(command) {
        if words.first().is_some_and(|word| word == "cd")
            && let Some(directory) = words.get(1)
        {
            directories.push(cwd.join(directory));
        }
    }
    static SCRIPT_NAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let script_name = SCRIPT_NAME.get_or_init(|| {
        regex::Regex::new(r#"[^\s'"=;|&<>()]+\.py\b"#).expect("valid script name pattern")
    });
    script_name.find_iter(command).any(|name| {
        directories.iter().any(|directory| {
            read_script(&directory.join(name.as_str())).is_some_and(|text| spawns_workers(&text))
        })
    })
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

/// A remote command that starts an interpreter or a long job and has no
/// `timeout` or `gtimeout` in front of any statement.
fn unbounded(remote: &str, cwd: &Path) -> bool {
    let statements = shell_statement_words(remote);
    let bounded = statements.iter().any(|words| {
        let end = unwrapped_command_index(words).map_or(words.len(), |index| index + 1);
        words[..end]
            .iter()
            .any(|word| matches!(shell_word_basename(word), "timeout" | "gtimeout"))
    });
    let starts_interpreter = statements.iter().any(|words| {
        unwrapped_command_index(words).is_some_and(|index| {
            let name = shell_word_basename(&words[index]);
            name.starts_with("python") || matches!(name, "node" | "nodejs" | "ruby" | "perl")
        })
    });
    !bounded && (starts_interpreter || long_command(remote, cwd, 0).is_some())
}
