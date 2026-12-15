//! Rust build and workspace-formatter detection for worker shell commands.

use super::*;

/// The Rust build a worker command would start, if any (cas-4cbb): a cargo
/// subcommand that compiles, `cargo-nextest`, `rustc`/`rustdoc`, the scoped
/// test wrapper, or a `make test*` target. Read-only cargo (fmt checks,
/// metadata, tree, version) is not a build. Commands passed to `sh -c` /
/// `bash -c` are inspected too; quoted text in other commands (a commit
/// message, an echo) is not.
pub(in super::super) fn worker_command_rust_build(command: &str, cwd: &Path) -> Option<String> {
    worker_command_rust_build_at_depth(command, cwd, 0)
}

pub(super) fn worker_command_rust_build_at_depth(command: &str, cwd: &Path, depth: usize) -> Option<String> {
    // The shared scan also reaches substitution bodies, `eval` and `env -S`
    // payloads (cas-cfd6, cas-cd6b). A payload nested too deep to read could
    // be a build, so it is refused as one.
    let scan = scan_shell_invocations(command);
    if !scan.unread.is_empty() {
        return Some(NESTED_TOO_DEEP.to_string());
    }
    for words in scan.statements {
        if let Some(found) = rust_build_invocation(&words, cwd) {
            return Some(found);
        }
        if depth < 2 {
            // `sh -c '<script>'`, `bash -lc "<script>"`
            for (index, word) in words.iter().enumerate() {
                let shell = matches!(shell_word_basename(word), "sh" | "bash" | "zsh" | "dash");
                if !shell {
                    continue;
                }
                let script = words[index + 1..]
                    .iter()
                    .position(|arg| {
                        arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c')
                    })
                    .and_then(|flag| words.get(index + 1 + flag + 1));
                if let Some(found) =
                    script.and_then(|script| worker_command_rust_build_at_depth(script, cwd, depth + 1))
                {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Cargo subcommands that compile the workspace or run compiled tests.
pub(super) const CARGO_BUILD_SUBCOMMANDS: &[&str] = &[
    "build",
    "b",
    "check",
    "c",
    "test",
    "t",
    "nextest",
    "run",
    "r",
    "clippy",
    "bench",
    "doc",
    "d",
    "install",
    "rustc",
    "rustdoc",
    "fix",
    "miri",
    "llvm-cov",
    "tarpaulin",
    "udeps",
    "expand",
    "insta",
    "mutants",
    "hack",
];

pub(super) fn rust_build_invocation(words: &[String], cwd: &Path) -> Option<String> {
    let mut index = executable_word_index(words)?;
    // Wrappers that run their argument as a command.
    loop {
        let word = shell_word_basename(&words[index]);
        let skip = match word {
            "timeout" => {
                // timeout [opts] DURATION cmd…; `-s SIG` / `-k DUR` take a value.
                let mut next = index + 1;
                while next < words.len() && words[next].starts_with('-') {
                    if matches!(
                        words[next].as_str(),
                        "-s" | "-k" | "--signal" | "--kill-after"
                    ) {
                        next += 1;
                    }
                    next += 1;
                }
                next + 1
            }
            "nice" | "ionice" | "stdbuf" | "chrt" | "taskset" => {
                let mut next = index + 1;
                while next < words.len() && words[next].starts_with('-') {
                    next += 1;
                    // `-n 10`, `-c 2` style values
                    if next < words.len()
                        && !words[next].starts_with('-')
                        && words[next].parse::<i64>().is_ok()
                    {
                        next += 1;
                    }
                }
                next
            }
            "nohup" | "setsid" | "time" | "exec" | "xargs" => index + 1,
            // `bash scripts/run-scoped-tests.sh …` runs the script itself;
            // `bash -c '…'` is inspected by the caller instead.
            "sh" | "bash" | "zsh" | "dash"
                if words
                    .get(index + 1)
                    .is_some_and(|arg| !arg.starts_with('-')) =>
            {
                index + 1
            }
            _ => break,
        };
        if skip >= words.len() {
            return None;
        }
        index = skip;
        index += executable_word_index(&words[index..])?;
    }
    let command = shell_word_basename(&words[index]);
    let args = &words[index + 1..];
    match command {
        "cargo" => {
            // Skip `+toolchain` and global options, including those that take
            // a value (`-C dir`, `--config k=v`, `-Z flag`, `--color always`).
            let mut rest = args.iter();
            let subcommand = loop {
                let arg = rest.next()?;
                if matches!(
                    arg.as_str(),
                    "-C" | "--config" | "-Z" | "--color" | "--manifest-path" | "--target-dir"
                ) {
                    rest.next();
                    continue;
                }
                if arg.starts_with('-') || arg.starts_with('+') {
                    continue;
                }
                break arg;
            };
            CARGO_BUILD_SUBCOMMANDS
                .contains(&subcommand.as_str())
                .then(|| format!("cargo {subcommand}"))
        }
        "cargo-nextest" => Some("cargo-nextest".to_string()),
        "rustc" | "rustdoc" => {
            let informational = args.iter().any(|arg| {
                matches!(arg.as_str(), "--version" | "-V" | "--help" | "-h" | "-vV")
                    || arg.starts_with("--print")
            });
            (!informational).then(|| command.to_string())
        }
        "run-scoped-tests.sh" | "run-verified-tests.sh" | "refresh-worker-build-cache.sh" => {
            Some(command.to_string())
        }
        "make" | "gmake" => {
            let mut dir = cwd.to_path_buf();
            let mut makefile = None;
            let mut targets = Vec::new();
            let mut rest = args.iter();
            while let Some(arg) = rest.next() {
                if arg == "-C" {
                    dir = dir.join(rest.next()?);
                    continue;
                }
                if arg == "-f" {
                    makefile = rest.next().cloned();
                    continue;
                }
                if arg == "-j" {
                    rest.next();
                    continue;
                }
                if arg.starts_with('-') || arg.contains('=') {
                    continue;
                }
                if arg.starts_with("test") || arg == "build" || arg == "check" {
                    targets.push(arg.clone());
                }
            }
            // cas-cf70: a test target whose rule, read from the Makefile
            // itself, runs only scripts (no Cargo, no sub-make, no variable
            // that could expand to either) is not a Rust build. Anything the
            // Makefile cannot prove stays refused.
            targets
                .into_iter()
                .find(|target| !make_target_is_script_only(&dir, makefile.as_deref(), target))
                .map(|target| format!("make {target}"))
        }
        _ => None,
    }
}

/// cas-cf70: whether `target`'s rule in the Makefile under `dir` (or `-f`
/// `makefile`) runs only scripts. Every recipe line of the target and of its
/// prerequisite rules must be free of Rust builds and sub-makes and expand no
/// variable; a prerequisite without a rule must be an existing file. A missing
/// Makefile, an unknown target, or a cycle beyond four levels is not proof.
pub(super) fn make_target_is_script_only(dir: &Path, makefile: Option<&str>, target: &str) -> bool {
    let path = match makefile {
        Some(makefile) => dir.join(makefile),
        None => ["GNUmakefile", "makefile", "Makefile"]
            .iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
            .unwrap_or_else(|| dir.join("Makefile")),
    };
    let Ok(source) = std::fs::read_to_string(&path) else {
        return false;
    };
    let rules = makefile_rules(&source);
    let mut seen = Vec::new();
    make_rule_is_script_only(dir, &rules, target, &mut seen)
}

/// Explicit rules as (targets, prerequisites, recipe lines), with `\`
/// continuations joined. Assignments, conditionals, includes and
/// target-specific variables are not rules.
pub(super) fn makefile_rules(source: &str) -> Vec<(Vec<String>, Vec<String>, Vec<String>)> {
    let mut lines = Vec::new();
    let mut pending = String::new();
    for line in source.lines() {
        if let Some(head) = line.strip_suffix('\\') {
            pending.push_str(head);
            pending.push(' ');
            continue;
        }
        pending.push_str(line);
        lines.push(std::mem::take(&mut pending));
    }
    let mut rules: Vec<(Vec<String>, Vec<String>, Vec<String>)> = Vec::new();
    let mut in_recipe = false;
    for line in lines {
        if let Some(recipe) = line.strip_prefix('\t') {
            if in_recipe && let Some(rule) = rules.last_mut() {
                rule.2.push(recipe.trim().to_string());
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        in_recipe = false;
        let Some((head, tail)) = line.split_once(':') else {
            continue;
        };
        let tail = tail.trim_start_matches(':');
        if head.contains('=') || tail.trim_start().starts_with('=') || tail.contains('=') {
            continue;
        }
        let targets: Vec<String> = head.split_whitespace().map(str::to_string).collect();
        if targets.is_empty() || targets.iter().any(|target| target.contains('$')) {
            continue;
        }
        let (prerequisites, inline) = match tail.split_once(';') {
            Some((prerequisites, inline)) => (prerequisites, Some(inline.trim().to_string())),
            None => (tail, None),
        };
        let prerequisites = prerequisites
            .split_whitespace()
            .filter(|word| *word != "|")
            .map(str::to_string)
            .collect();
        rules.push((targets, prerequisites, inline.into_iter().collect()));
        in_recipe = true;
    }
    rules
}

pub(super) fn make_rule_is_script_only(
    dir: &Path,
    rules: &[(Vec<String>, Vec<String>, Vec<String>)],
    target: &str,
    seen: &mut Vec<String>,
) -> bool {
    if seen.iter().any(|known| known == target) {
        return true;
    }
    if seen.len() >= 4 {
        return false;
    }
    seen.push(target.to_string());
    let matching: Vec<_> = rules
        .iter()
        .filter(|(targets, _, _)| targets.iter().any(|known| known == target))
        .collect();
    if matching.is_empty() {
        // A plain file prerequisite has no recipe to run.
        return seen.len() > 1 && dir.join(target).is_file();
    }
    matching.into_iter().all(|(_, prerequisites, recipe)| {
        recipe.iter().all(|line| {
            let line = line.trim_start_matches(['@', '-', '+']);
            // Sub-makes are refused before classification so a recipe that
            // re-invokes make cannot recurse through this check.
            !line.contains('$')
                && !line.contains('`')
                && !shell_statement_words(line).iter().any(|words| {
                    words.iter().any(|word| matches!(shell_word_basename(word), "make" | "gmake"))
                })
                && worker_command_rust_build_at_depth(line, dir, 0).is_none()
        }) && prerequisites
            .iter()
            .all(|prerequisite| make_rule_is_script_only(dir, rules, prerequisite, seen))
    })
}

/// Detect formatter invocations that can mutate files outside a worker's scope.
///
/// `cargo fmt` always selects Cargo targets rather than individual source files,
/// while direct `rustfmt` follows `mod` declarations unless `skip_children` is
/// enabled. Checks and stdout-only runs are non-mutating and remain available.
pub(super) fn worker_command_runs_dangerous_formatter(command: &str) -> bool {
    shell_statement_words(command)
        .iter()
        .any(|words| formatter_invocation_can_spill(words))
}

pub(super) fn formatter_invocation_can_spill(words: &[String]) -> bool {
    let Some(command_index) = executable_word_index(words) else {
        return false;
    };
    let command = shell_word_basename(&words[command_index]);
    if command == "cargo" {
        let mut cargo_args = &words[command_index + 1..];
        if cargo_args.first().is_some_and(|arg| arg.starts_with('+')) {
            cargo_args = &cargo_args[1..];
        }
        if cargo_args.first().is_some_and(|arg| arg == "fmt") {
            let is_read_only = cargo_args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--check" | "--help" | "-h" | "--version" | "-V"
                )
            });
            return !is_read_only;
        }
    }

    if command != "rustfmt" {
        return false;
    }
    let rustfmt_args = &words[command_index + 1..];
    let is_read_only = rustfmt_args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--check" | "--help" | "-h" | "--version" | "-V" | "--print-config"
        ) || arg == "--emit=stdout"
    }) || rustfmt_args
        .windows(2)
        .any(|pair| pair[0] == "--emit" && pair[1] == "stdout");
    if is_read_only {
        return false;
    }

    let skips_children = rustfmt_args
        .iter()
        .any(|arg| arg == "--config=skip_children=true" || arg.contains("skip_children=true"));
    !skips_children
}
