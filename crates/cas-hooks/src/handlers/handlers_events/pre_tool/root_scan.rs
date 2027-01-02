//! H-60: a worker does not walk the whole filesystem (GH #3009). A worker that
//! missed its binary in `./target` ran `find / -name <binary> | head`; the walk
//! kept the CPU busy, so stall detection read the worker as working. Only a
//! definite walk of `/` is refused: an operand this cannot read passes.
use super::*;

/// Deepest `find`, `fd` or `rg --files` walk of `/` that still ends quickly.
const SMALL_DEPTH: u32 = 3;

// gate[H-60 pre-tool]: Worker root filesystem scan
pub(super) fn denial(input: &HookInput) -> Option<String> {
    if input.tool_name.as_deref() != Some("Bash")
        || !crate::harness_policy::is_factory_agent(input)
        || !crate::harness_policy::is_worker(input)
    {
        return None;
    }
    let command = input.tool_input.as_ref()?.get("command")?.as_str()?;
    let scan = root_scan(command, Path::new(&input.cwd))?;
    Some(crate::gates::tag(
        "H-60",
        format!(
            "🚫 ROOT FILESYSTEM SCAN: `{scan}` walks all of `/` and can run for minutes. \
             Compiled output, from the workspace root: `find \"${{CARGO_TARGET_DIR:-target}}\" -name <binary>`. \
             Workspace files: `rg --files -g '<glob>'` or `find . -name <file>`. \
             Elsewhere: name a directory below `/`, or pass `-maxdepth {SMALL_DEPTH}` or less to `find`."
        ),
    ))
}

/// The first command in `command` that walks `/` without a small depth bound.
/// An operand that names the root counts wherever it runs; the current
/// directory counts only for a statement known to run in `/`.
fn root_scan(command: &str, cwd: &Path) -> Option<String> {
    let named = shell_command_invocations(command).into_iter().find(|(name, args)| walks_root(name, args, false));
    let (name, args) = named.or_else(|| {
        shell_read_contexts(command, cwd)?.into_iter().find_map(|context| {
            shell_statement_arguments(&context.command).into_iter().find_map(|words| {
                let index = unwrapped_command_index(&words)?;
                let (name, args) = (shell_word_basename(&words[index]), &words[index + 1..]);
                let at_root = !context.directories.is_empty()
                    && context.directories.iter().all(|directory| {
                        directory.as_deref().is_some_and(|directory| {
                            super::super::operator_credentials::wrapper_cwd(&words[..index], directory) == Path::new("/")
                        })
                    });
                (at_root && walks_root(name, args, true)).then(|| (name.to_string(), args.to_vec()))
            })
        })
    })?;
    Some(shell_words_as_command(&[vec![name], args].concat()))
}

fn walks_root(name: &str, args: &[String], at_root: bool) -> bool {
    let walk = match name {
        "find" | "bfs" => find_walk(args),
        "fd" | "fdfind" | "rg" | "ls" | "du" => option_walk(name, args),
        _ => None,
    };
    let Some(paths) = walk else { return false };
    if paths.is_empty() {
        return at_root;
    }
    // `/*` names every directory in `/`.
    paths.iter().any(|path| {
        (at_root || path.starts_with('/')) && path.split('/').all(|part| matches!(part, "" | "." | "*"))
    })
}

fn small_depth(value: Option<&str>) -> bool {
    value.and_then(|value| value.parse::<u32>().ok()).is_some_and(|depth| depth <= SMALL_DEPTH)
}

/// The start paths of a `find` or `bfs` walk, or `None` when its depth is
/// small. `bfs` takes flags, paths and tests in any order, so every word that
/// no option consumes is a path.
fn find_walk(args: &[String]) -> Option<Vec<&str>> {
    const VALUED: &[&str] = &[
        "-D", "-S", "-j", "-name", "-iname", "-path", "-ipath", "-wholename", "-iwholename", "-lname", "-ilname",
        "-regex", "-iregex", "-regextype", "-type", "-xtype", "-mindepth", "-size", "-mtime", "-mmin", "-atime", "-amin",
        "-ctime", "-cmin", "-Btime", "-Bmin", "-since", "-asince", "-csince", "-Bsince", "-used", "-perm", "-user",
        "-group", "-uid", "-gid", "-links", "-inum", "-samefile", "-anewer", "-cnewer", "-Bnewer", "-fstype", "-flags",
        "-context", "-xattrname", "-limit", "-printf", "-fprint", "-fprint0", "-fls",
    ];
    let mut paths = Vec::new();
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "-maxdepth" => {
                if small_depth(words.next()) {
                    return None;
                }
            }
            "-f" | "-files0-from" => paths.extend(words.next()),
            "-exec" | "-execdir" | "-ok" | "-okdir" => _ = words.find(|word| matches!(*word, ";" | "+")),
            "-fprintf" => _ = words.nth(1),
            "!" | "(" | ")" | "," => {}
            _ if VALUED.contains(&word) || word.starts_with("-newer") => _ = words.next(),
            _ if word.starts_with('-') => {}
            _ => paths.push(word),
        }
    }
    Some(paths)
}

/// The paths an `fd`, `rg --files`, `ls -R` or `du` call walks, or `None` when
/// it lists no tree or its depth is small. Short options may share one word,
/// where a value is the rest of that word or the next one.
fn option_walk<'a>(name: &str, args: &'a [String]) -> Option<Vec<&'a str>> {
    // `du -d` is no bound: it limits what `du` prints, not what it reads.
    let bounds_depth = !matches!(name, "ls" | "du");
    let is_fd = name.starts_with("fd");
    // Options that take a value as the next word.
    let (short, long): (&str, &[&str]) = match name {
        "rg" => ("ABCEMTdefgjmrt", &[
            "glob", "iglob", "type", "type-not", "type-add", "type-clear", "sort", "sortr", "color", "colors", "threads",
            "ignore-file", "max-filesize", "path-separator", "regexp", "file", "engine", "encoding", "max-count",
        ]),
        "ls" => ("ITw", &["ignore", "hide", "width", "tabsize", "block-size", "format", "sort", "time", "time-style"]),
        "du" => ("BXdt", &["block-size", "exclude-from", "max-depth", "threshold", "exclude", "files0-from"]),
        _ => ("CESXcdejotx", &[
            "and", "min-depth", "exclude", "type", "extension", "size", "changed-within", "change-newer-than", "newer",
            "changed-after", "changed-before", "change-older-than", "older", "owner", "format", "exec", "exec-batch",
            "batch-size", "ignore-file", "color", "threads", "max-results", "path-separator", "base-directory", "search-path",
        ]),
    };
    let (mut paths, mut searched) = (Vec::new(), Vec::new());
    let mut walks = !matches!(name, "ls" | "rg");
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == "--" {
            paths.extend(words.by_ref());
            break;
        }
        let (option, value) = if let Some(word) = word.strip_prefix("--") {
            let (option, attached) = word.split_once('=').map_or((word, None), |(option, value)| (option, Some(value)));
            walks |= matches!((name, option), ("ls", "recursive") | ("rg", "files"));
            let depth = bounds_depth && matches!(option, "max-depth" | "maxdepth" | "exact-depth");
            let takes_next = attached.is_none() && (depth || long.contains(&option));
            (if depth { "d" } else { option }, if takes_next { words.next() } else { attached })
        } else if let Some(group) = word.strip_prefix('-').filter(|group| !group.is_empty()) {
            let valued = group.find(|flag| short.contains(flag));
            walks |= name == "ls" && group[..valued.unwrap_or(group.len())].contains('R');
            let Some(at) = valued else { continue };
            let attached = group[at + 1..].trim_start_matches('=');
            (&group[at..at + 1], if attached.is_empty() { words.next() } else { Some(attached) })
        } else {
            paths.push(word);
            continue;
        };
        match option {
            "d" if bounds_depth && small_depth(value) => return None,
            // The rest is the command fd runs on each match.
            "x" | "X" | "exec" | "exec-batch" if is_fd => break,
            "C" | "base-directory" | "search-path" if is_fd => searched.extend(value),
            _ => {}
        }
    }
    if is_fd {
        // fd's first operand is its pattern.
        paths = paths.split_off(paths.len().min(1));
        paths.extend(searched);
    }
    walks.then_some(paths)
}
