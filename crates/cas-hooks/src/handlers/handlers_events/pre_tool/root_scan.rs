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
    let scan = root_scan(command, false).or_else(|| {
        // `cd / && find .` names no root: judge each statement where it runs.
        shell_read_contexts(command, Path::new(&input.cwd))?
            .iter()
            .filter(|context| {
                !context.directories.is_empty()
                    && context.directories.iter().all(|directory| directory.as_deref() == Some(Path::new("/")))
            })
            .find_map(|context| root_scan(&context.command, true))
    })?;
    Some(crate::gates::tag(
        "H-60",
        format!(
            "🚫 ROOT FILESYSTEM SCAN: `{scan}` walks all of `/` and can run for minutes. \
             Compiled output: `find \"$CARGO_TARGET_DIR\" -name <binary>` (`cas factory worker-check` builds there, not in `./target`). \
             Workspace files: `rg --files -g '<glob>'` or `find . -name <file>`. \
             Elsewhere: name a directory below `/`, or pass `-maxdepth {SMALL_DEPTH}` or less to `find`."
        ),
    ))
}

/// The first command in `command` that walks `/` without a small depth bound.
fn root_scan(command: &str, at_root: bool) -> Option<String> {
    shell_command_invocations(command).into_iter().find_map(|(name, args)| {
        walks_root(&name, &args, at_root).then(|| shell_words_as_command(&[vec![name], args].concat()))
    })
}

fn walks_root(name: &str, args: &[String], at_root: bool) -> bool {
    // Options whose value is the next word, and the ones that bound the walk.
    // `du -d` is no bound: it limits what `du` prints, not what it reads.
    let (valued, depth): (&[&str], &[&str]) = match name {
        "find" | "bfs" => return find_walks_root(args, at_root),
        "fd" | "fdfind" => (
            &["-t", "--type", "-e", "--extension", "-E", "--exclude", "-S", "--size", "-j", "--threads", "-c", "--color",
              "-o", "--owner", "--min-depth", "--changed-within", "--changed-before", "--max-results", "--ignore-file",
              "--format", "--and"],
            &["-d", "--max-depth", "--exact-depth"],
        ),
        "rg" => (
            &["-g", "--glob", "--iglob", "-t", "--type", "-T", "--type-not", "--sort", "--sortr", "--color", "-j",
              "--threads", "--ignore-file"],
            &["-d", "--max-depth"],
        ),
        "ls" => (&["-I", "--ignore", "-w", "--width", "-T", "--tabsize"], &[]),
        "du" => (&["-d", "--max-depth", "-B", "--block-size", "-t", "--threshold", "--exclude", "-X", "--exclude-from"], &[]),
        _ => return false,
    };
    let mut paths = Vec::new();
    let mut searched = Vec::new();
    let (mut recursive, mut files, mut literal) = (false, false, false);
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if literal || !word.starts_with('-') {
            paths.push(word);
        } else if word == "--" {
            literal = true;
        } else if depth.contains(&word) {
            if words.next().is_some_and(small_depth) {
                return false;
            }
        } else if depth.iter().any(|option| word.strip_prefix(option).is_some_and(|value| small_depth(value.trim_start_matches('=')))) {
            return false;
        } else if valued.contains(&word) {
            words.next();
        } else if name.starts_with("fd") && matches!(word, "-x" | "--exec" | "-X" | "--exec-batch") {
            break; // The rest is the command fd runs on each match.
        } else if name.starts_with("fd") && matches!(word, "--search-path" | "-C" | "--base-directory") {
            searched.extend(words.next());
        } else if let Some(path) = word.strip_prefix("--search-path=").or_else(|| word.strip_prefix("--base-directory=")) {
            searched.push(path);
        } else {
            recursive |= word == "--recursive" || (!word.starts_with("--") && word.contains('R'));
            files |= word == "--files";
        }
    }
    match name {
        "ls" if !recursive => return false,
        "rg" if !files => return false,
        // fd's first operand is its pattern.
        "fd" | "fdfind" => {
            paths = paths.split_off(paths.len().min(1));
            paths.extend(searched);
        }
        _ => {}
    }
    any_root(&paths, at_root)
}

/// `find` and `bfs` take their start paths before the first test or action.
fn find_walks_root(args: &[String], at_root: bool) -> bool {
    let bounded = args.windows(2).any(|pair| pair[0] == "-maxdepth" && small_depth(&pair[1]));
    let options = args.iter().take_while(|arg| matches!(arg.as_str(), "-H" | "-L" | "-P") || arg.starts_with("-O")).count();
    let paths: Vec<&str> = args[options..]
        .iter()
        .map(String::as_str)
        .take_while(|arg| !arg.starts_with('-') && !matches!(*arg, "!" | "("))
        .collect();
    !bounded && any_root(&paths, at_root)
}

fn small_depth(value: &str) -> bool {
    value.parse::<u32>().is_ok_and(|depth| depth <= SMALL_DEPTH)
}

/// Whether a walk of `paths`, or of the current directory when none is named,
/// starts at `/`. `/*` names every directory in it.
fn any_root(paths: &[&str], at_root: bool) -> bool {
    if paths.is_empty() {
        return at_root;
    }
    paths.iter().any(|path| {
        (at_root || path.starts_with('/')) && path.split('/').all(|part| matches!(part, "" | "." | "*"))
    })
}
