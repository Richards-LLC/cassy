//! Factory workspace contract: the paths a tool call writes, deletes or links, and
//! whether the worker workspace and configured write roots admit them.

use super::*;
use crate::integration;

/// The command position a `)` returns to. A `$(…)` substitution closes back into the position its
/// `$` word started in: inside an argument (`echo $(cat f) touch x`) the following words are still
/// arguments, while at command position (`$(true) touch x`, which runs `touch` when the
/// substitution expands to nothing) they may be the command. A bare group or subshell, and an
/// unmatched `)` such as a `case` pattern, return to command position as before.
#[derive(Default)]
pub(super) struct ParenPositions {
    pub(super) open: Vec<bool>,
    /// Command position in effect when the previous word token began.
    pub(super) word_entry: Option<bool>,
}

impl ParenPositions {
    pub(super) fn word(&mut self, command_position: bool) {
        self.word_entry = Some(command_position);
    }

    pub(super) fn open(&mut self, tokens: &[ShellToken], index: usize) {
        let substitution = index
            .checked_sub(1)
            .and_then(|previous| tokens.get(previous))
            .is_some_and(|token| matches!(token, ShellToken::Word(word) if word.ends_with('$')));
        let resume = match self.word_entry {
            Some(entry) if substitution => entry,
            _ => true,
        };
        self.open.push(resume);
        self.word_entry = None;
    }

    pub(super) fn close(&mut self) -> bool {
        self.word_entry = None;
        self.open.pop().unwrap_or(true)
    }

    pub(super) fn operator(&mut self) {
        self.word_entry = None;
    }
}

/// A redirect's filename is not the command: `>out touch /x` runs touch. Leaves
/// command position as it was.
pub(super) fn skip_redirect(tokens: &[ShellToken], index: &mut usize, parens: &mut ParenPositions) {
    while let Some(ShellToken::Operator('<' | '>' | '&' | '|')) = tokens.get(*index) {
        parens.operator();
        *index += 1;
    }
    if matches!(tokens.get(*index), Some(ShellToken::Word(_))) {
        parens.word(false);
        *index += 1;
    }
}

/// The descriptor in `2>out touch /x` or `{fd}>out touch /x`, which is not the
/// command either.
pub(super) fn is_redirect_descriptor(word: &str, next: Option<&ShellToken>) -> bool {
    let numbered = !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit());
    let named = word
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .is_some_and(is_shell_variable_name);
    (numbered || named) && matches!(next, Some(ShellToken::Operator('<' | '>')))
}

/// Identify shell words that are actual output targets, without treating every
/// path-shaped argument as a write. This deliberately handles only the small
/// set of write forms guarded by the factory workspace contract; unrecognised
/// shell syntax is left to the shell rather than guessed at.
pub(super) fn bash_write_targets(command: &str) -> Vec<String> {
    write_targets(command, true)
}

/// The targets as spelled, expanding no assignment word in `command` : the effect collector
/// substitutes literal bindings itself.
pub(super) fn bash_write_target_words(command: &str) -> Vec<String> {
    write_targets(command, false)
}

fn write_targets(command: &str, expand: bool) -> Vec<String> {
    let shell_command = shell_command_without_heredoc_bodies(command);
    let tokens = factory_shell_tokens(&shell_command);
    let variable_values = if expand { factory_shell_variable_values(&tokens) } else { Default::default() };
    let mut targets = Vec::new();

    let mut add_target = |target: &str| {
        targets.extend(expand_factory_shell_word(target, &variable_values));
    };

    // A `>` outside quotes always names its destination in the next shell
    // word. Repeated `>` tokens cover append redirections, while the numeric
    // descriptor in `2>/tmp/log` remains an unrelated word.
    for (index, token) in tokens.iter().enumerate() {
        if token == &ShellToken::Operator('>') {
            if let Some(ShellToken::Word(target)) = tokens.get(index + 1) {
                add_target(target);
            }
            // `>|file` and `>&file` write too; `>&2` and `>&-` name a descriptor.
            if let (Some(ShellToken::Operator('|' | '&')), Some(ShellToken::Word(target))) =
                (tokens.get(index + 1), tokens.get(index + 2))
                && target != "-"
                && !target.bytes().all(|byte| byte.is_ascii_digit())
            {
                add_target(target);
            }
        }
    }
    for target in script_write_targets_from_command(command) {
        add_target(&target);
    }

    // Cover the explicit file-creation commands guarded by the original
    // workspace contract. Only a command-position word is considered; prose
    // passed to `git commit -m` or `git merge -m` is never reinterpreted as a
    // command. This is intentionally a small recognizer, not a shell parser.
    let mut index = 0;
    let mut command_position = true;
    let mut parens = ParenPositions::default();
    while index < tokens.len() {
        match &tokens[index] {
            ShellToken::Operator('(') => {
                parens.open(&tokens, index);
                command_position = true;
                index += 1;
            }
            ShellToken::Operator(')') => {
                command_position = parens.close();
                index += 1;
            }
            ShellToken::Operator(';') | ShellToken::Operator('|') | ShellToken::Operator('&') => {
                parens.operator();
                command_position = true;
                index += 1;
            }
            ShellToken::Operator('<' | '>') => skip_redirect(&tokens, &mut index, &mut parens),
            ShellToken::Operator(_) => {
                parens.operator();
                index += 1;
            }
            ShellToken::Word(word) if command_position && is_redirect_descriptor(word, tokens.get(index + 1)) => {
                parens.word(false);
                index += 1;
            }
            ShellToken::Word(command) if command_position => {
                parens.word(true);
                // `do`/`then` introduce a new command position without an
                // operator token. Recognising them lets the small parser see
                // commands inside `for` loops and shell conditionals.
                if matches!(command.as_str(), "do" | "then" | "else" | "elif") {
                    command_position = true;
                    index += 1;
                    continue;
                }
                // Shell prefixes do not occupy command position: `env X=1
                // touch /tmp/x`, `sudo touch /tmp/x`, and `command touch
                // /tmp/x` still execute the creation command that follows.
                if command.starts_with('-')
                    || command.contains('=')
                    || matches!(command.as_str(), "command" | "env" | "sudo")
                {
                    index += 1;
                    continue;
                }
                command_position = false;
                let command = std::path::Path::new(command)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(command);
                if !matches!(
                    command,
                    "touch" | "mkdir" | "tee" | "cp" | "mv" | "install"
                ) {
                    index += 1;
                    continue;
                }

                let mut operands = Vec::new();
                let mut cursor = index + 1;
                while cursor < tokens.len() {
                    match &tokens[cursor] {
                        ShellToken::Operator(';')
                        | ShellToken::Operator('|')
                        | ShellToken::Operator('&')
                        | ShellToken::Operator('(')
                        | ShellToken::Operator(')') => break,
                        ShellToken::Operator(_) => {}
                        ShellToken::Word(word) if !word.starts_with('-') => {
                            operands.push(word.clone())
                        }
                        ShellToken::Word(_) => {}
                    }
                    cursor += 1;
                }
                if matches!(command, "cp" | "mv" | "install") {
                    if let Some(destination) = operands.pop() {
                        add_target(&destination);
                    }
                } else {
                    for operand in operands {
                        add_target(&operand);
                    }
                }
                // The operands were consumed here; a `$(` among them resumes
                // at command position, as before (conservative).
                parens.operator();
                index = cursor;
            }
            ShellToken::Word(_) => {
                parens.word(false);
                command_position = false;
                index += 1;
            }
        }
    }
    targets
}

/// The UID and project components are placeholders; the session component is
/// always literal.
fn harness_session_scratchpad_pattern(session_id: &str) -> [&str; 5] {
    ["tmp", "claude-<uid>", "<project-slug>", session_id, "scratchpad"]
}

/// Claude Code's per-session ephemeral root, including its macOS canonical
/// spelling `/private/tmp/...`. Allow creating the root as well as its files.
/// Bind the exemption to the hook's own session ID and reject traversal so it
/// cannot become a general `/tmp` escape hatch.
pub(crate) fn is_harness_session_scratchpad(path: &std::path::Path, session_id: &str) -> bool {
    use std::path::Component;

    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) {
        return false;
    }
    if components.peek() == Some(&Component::Normal(std::ffi::OsStr::new("private"))) {
        components.next();
    }
    for (index, expected) in harness_session_scratchpad_pattern(session_id).iter().enumerate() {
        let Some(Component::Normal(actual)) = components.next() else {
            return false;
        };
        let matches = match index {
            1 => actual.to_str().and_then(|value| value.strip_prefix("claude-"))
                .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|byte| byte.is_ascii_digit())),
            2 => true,
            _ => actual == std::ffi::OsStr::new(expected),
        };
        if !matches {
            return false;
        }
    }

    components.all(|component| matches!(component, Component::Normal(_)))
}

fn hook_harness_is(name: &str) -> bool {
    cas_core::env_overlay::var("CAS_HOOK_HARNESS").is_ok_and(|harness| harness.eq_ignore_ascii_case(name))
}

/// Codex's private scratch tree under the Cassy home, one directory per session. Never a Cassy
/// runtime leftover.
const CODEX_SCRATCH_DIR: &str = "codex-scratch";

/// The per-session scratch a hook call may use, chosen once for both its grant and the refusal
/// guidance.
enum SessionScratch {
    /// Claude Code and harnesses without their own scratch: Claude's pattern.
    ClaudePattern,
    /// A Codex or agy session's own directory, validated.
    Native(std::path::PathBuf),
    /// A Codex or agy session whose directory is missing or unsafe: none.
    Unavailable,
}

fn session_scratch(input: &HookInput) -> SessionScratch {
    let native = if hook_harness_is("codex") {
        codex_session_scratch(&input.session_id, false)
    } else if hook_harness_is("agy") {
        agy_session_scratch(input)
    } else {
        return SessionScratch::ClaudePattern;
    };
    native.map_or(SessionScratch::Unavailable, SessionScratch::Native)
}

/// The literal scratch directory [`session_scratch`] admits for this call. Claude names its project
/// component after the transcript's project folder; admission accepts any.
fn literal_session_scratch(input: &HookInput, worktree: &std::path::Path) -> Option<std::path::PathBuf> {
    match session_scratch(input) {
        SessionScratch::Native(root) => Some(root),
        SessionScratch::Unavailable => None,
        SessionScratch::ClaudePattern => {
            let slug = input.transcript_path.as_deref().map(std::path::Path::new)
                .filter(|path| path.file_stem().is_some_and(|stem| stem == input.session_id.as_str()))
                .and_then(|path| path.parent()?.file_name()?.to_str().map(str::to_owned))
                .unwrap_or_else(|| crate::factory_context_reset::claude_project_slug(&worktree.to_string_lossy()));
            // SAFETY: geteuid has no preconditions.
            let uid = unsafe { libc::geteuid() };
            let root = std::path::PathBuf::from(format!("/tmp/claude-{uid}/{slug}/{}/scratchpad", input.session_id));
            is_harness_session_scratchpad(&root, &input.session_id).then_some(root)
        }
    }
}

/// `path` is a real directory (never followed through a link) owned by this user, whose permission
/// bits pass `mode_ok`.
fn owned_directory(path: &std::path::Path, mode_ok: fn(u32) -> bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.file_type().is_dir() && metadata.uid() == uid && mode_ok(metadata.mode() & 0o7777)
    })
}

/// `path` as one plain path component.
fn single_component(path: &std::path::Path) -> Option<&std::ffi::OsStr> {
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => Some(name),
        _ => None,
    }
}

/// Agy's own `brain/<conversation>/scratch`, the conversation named by the hook's transcript path.
/// The brain directory is canonicalized; the conversation and scratch levels must each be an owned
/// directory with owner read, write and search.
fn agy_session_scratch(input: &HookInput) -> Option<std::path::PathBuf> {
    let brain = cas_pty::agy_state_dir()?.join("brain");
    let mut root = brain.canonicalize().ok()?;
    let transcript = std::path::Path::new(input.transcript_path.as_deref()?);
    // Over ACP agy reaches the same brain through a link in its private folder.
    let relative = transcript.strip_prefix(&brain).ok().or_else(|| {
        transcript.ancestors().find(|path| path.canonicalize().is_ok_and(|path| path == root))
            .and_then(|linked| transcript.strip_prefix(linked).ok())
    })?;
    let conversation = single_component(std::path::Path::new(relative.iter().next()?))?;
    for level in [conversation, std::ffi::OsStr::new("scratch")] {
        root.push(level);
        if !owned_directory(&root, |mode| mode & 0o700 == 0o700) {
            return None;
        }
    }
    Some(root)
}

/// A Codex session's private scratch, `~/.cas/codex-scratch/<session>` under the canonical Cassy
/// home. Each level must be an owned directory with mode exactly 0700. `create` (SessionStart
/// only) first makes each missing level on its own, so nothing is ever created through a link.
fn codex_session_scratch(session_id: &str, create: bool) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let session = single_component(std::path::Path::new(session_id))?;
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    let mut root = std::path::Path::new(&home).join(".cas").canonicalize().ok()?;
    for level in [std::ffi::OsStr::new(CODEX_SCRATCH_DIR), session] {
        root.push(level);
        if create
            && let Err(error) = std::fs::DirBuilder::new().mode(0o700).create(&root)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return None;
        }
        if !owned_directory(&root, |mode| mode == 0o700) {
            return None;
        }
    }
    Some(root)
}

/// Provision a Codex session's private scratch at SessionStart, so its first direct write there
/// needs no `mkdir`. Agy creates its own.
pub(crate) fn ensure_codex_session_scratch(input: &HookInput) {
    if hook_harness_is("codex") && codex_session_scratch(&input.session_id, true).is_none() {
        tracing::warn!(session = %input.session_id, "no private Codex session scratch: provisioning or validation failed");
    }
}

#[cfg(test)]
pub(super) fn factory_unsanctioned_write_path(
    input: &HookInput,
    configured_artifacts_root: &Option<String>,
    configured_scratch_root: Option<&str>,
    is_supervisor: bool,
) -> Option<std::path::PathBuf> {
    factory_write_violation(
        input,
        configured_artifacts_root,
        configured_scratch_root,
        is_supervisor,
        None,
    )
    .map(|violation| violation.resolved_path)
}

/// The operands of `rm`, `rmdir` and `unlink` in command position, each with whether its command
/// was recursive (`-r`, `-R`, `--recursive`). Mirrors the small command recognizer in
/// [`bash_write_targets`].
pub(super) fn bash_delete_targets(command: &str) -> Vec<(String, bool)> {
    delete_targets(command, true)
}

/// The operands as spelled, as [`bash_write_target_words`].
pub(super) fn bash_delete_target_words(command: &str) -> Vec<(String, bool)> {
    delete_targets(command, false)
}

fn delete_targets(command: &str, expand: bool) -> Vec<(String, bool)> {
    let shell_command = shell_command_without_heredoc_bodies(command);
    let tokens = factory_shell_tokens(&shell_command);
    let variable_values = if expand { factory_shell_variable_values(&tokens) } else { Default::default() };
    let mut targets = Vec::new();
    let mut index = 0;
    let mut command_position = true;
    let mut parens = ParenPositions::default();
    while index < tokens.len() {
        match &tokens[index] {
            ShellToken::Operator('(') => {
                parens.open(&tokens, index);
                command_position = true;
                index += 1;
            }
            ShellToken::Operator(')') => {
                command_position = parens.close();
                index += 1;
            }
            ShellToken::Operator(';') | ShellToken::Operator('|') | ShellToken::Operator('&') => {
                parens.operator();
                command_position = true;
                index += 1;
            }
            ShellToken::Operator('<' | '>') => skip_redirect(&tokens, &mut index, &mut parens),
            ShellToken::Operator(_) => {
                parens.operator();
                index += 1;
            }
            ShellToken::Word(word) if command_position && is_redirect_descriptor(word, tokens.get(index + 1)) => {
                parens.word(false);
                index += 1;
            }
            ShellToken::Word(word) if command_position => {
                parens.word(true);
                if matches!(word.as_str(), "do" | "then" | "else" | "elif")
                    || word.starts_with('-')
                    || word.contains('=')
                    || matches!(word.as_str(), "command" | "env" | "sudo")
                {
                    index += 1;
                    continue;
                }
                command_position = false;
                let name = std::path::Path::new(word)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(word);
                if !matches!(name, "rm" | "rmdir" | "unlink") {
                    index += 1;
                    continue;
                }
                let mut recursive = false;
                let mut operands = Vec::new();
                let mut cursor = index + 1;
                while cursor < tokens.len() {
                    match &tokens[cursor] {
                        ShellToken::Operator(';')
                        | ShellToken::Operator('|')
                        | ShellToken::Operator('&')
                        | ShellToken::Operator('(')
                        | ShellToken::Operator(')') => break,
                        ShellToken::Operator(_) => {}
                        ShellToken::Word(flag) if flag == "--recursive" => recursive = true,
                        ShellToken::Word(flag) if flag.starts_with("--") => {}
                        ShellToken::Word(flag) if flag.starts_with('-') => {
                            recursive |= flag.contains('r') || flag.contains('R');
                        }
                        ShellToken::Word(operand) => operands.push(operand.clone()),
                    }
                    cursor += 1;
                }
                for operand in operands {
                    for expanded in expand_factory_shell_word(&operand, &variable_values) {
                        targets.push((expanded, recursive));
                    }
                }
                parens.operator();
                index = cursor;
            }
            ShellToken::Word(_) => {
                parens.word(false);
                command_position = false;
                index += 1;
            }
        }
    }
    targets
}

/// One link a shell command creates, with its operands as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ShellLink {
    /// Where the link is created.
    pub(super) link: String,
    /// What it points at (symbolic) or the file it shares (hard).
    pub(super) destination: String,
    pub(super) symbolic: bool,
    /// `ln -r`: a symbolic destination is read relative to the cwd, not to
    /// the link's directory.
    pub(super) destination_from_cwd: bool,
}

/// Every link `ln`, `link` (and `cp -s`/`cp -l`) creates in a shell command, however wrapped (see
/// [`shell_invocations`]). A link does not exist when the hook runs, so the caller judges its
/// destination and the writes made through it, instead of resolving the link on disk.
pub(super) fn bash_link_creations(command: &str, cwd: &Path) -> Vec<ShellLink> {
    let mut links = Vec::new();
    for (name, args) in shell_invocations(command) {
        if !matches!(name.as_str(), "ln" | "link" | "cp") {
            continue;
        }
        let mut symbolic = false;
        let mut hard = name != "cp";
        let mut relative = false;
        let mut no_target_directory = false;
        let mut target_directory: Option<String> = None;
        let mut operands = Vec::new();
        let mut index = 0;
        let mut options_done = false;
        while index < args.len() {
            let arg = &args[index];
            index += 1;
            if options_done || arg == "-" || !arg.starts_with('-') {
                operands.push(arg.clone());
                continue;
            }
            if arg == "--" {
                options_done = true;
                continue;
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (key, value) = match long.split_once('=') {
                    Some((key, value)) => (key, Some(value.to_string())),
                    None => (long, None),
                };
                match key {
                    "symbolic" | "symbolic-link" => symbolic = true,
                    "link" => hard = true,
                    "relative" => relative = true,
                    "no-target-directory" => no_target_directory = true,
                    "target-directory" => {
                        target_directory = value.or_else(|| {
                            index += 1;
                            args.get(index - 1).cloned()
                        });
                    }
                    "suffix" if value.is_none() => index += 1,
                    _ => {}
                }
                continue;
            }
            for (position, flag) in arg.char_indices().skip(1) {
                match flag {
                    's' => symbolic = true,
                    'l' if name == "cp" => hard = true,
                    'r' if name == "ln" => relative = true,
                    'T' => no_target_directory = true,
                    't' | 'S' => {
                        let attached = &arg[position + 1..];
                        let value = if attached.is_empty() {
                            index += 1;
                            args.get(index - 1).cloned()
                        } else {
                            Some(attached.to_string())
                        };
                        if flag == 't' {
                            target_directory = value;
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
        if !symbolic && !hard {
            continue;
        }
        let basename = |destination: &str| {
            Path::new(destination)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(destination)
                .to_string()
        };
        let into = |directory: &str, destination: &str| {
            Path::new(directory).join(basename(destination)).display().to_string()
        };
        let pairs: Vec<(String, String)> = if let Some(directory) = target_directory {
            operands.iter().map(|destination| (into(&directory, destination), destination.clone())).collect()
        } else if operands.len() == 1 {
            vec![(basename(&operands[0]), operands[0].clone())]
        } else if let Some(last) = operands.pop() {
            if operands.len() > 1 || (!no_target_directory && cwd.join(&last).is_dir()) {
                operands.iter().map(|destination| (into(&last, destination), destination.clone())).collect()
            } else {
                operands.into_iter().map(|destination| (last.clone(), destination)).collect()
            }
        } else {
            Vec::new()
        };
        links.extend(pairs.into_iter().map(|(link, destination)| ShellLink {
            link,
            destination,
            symbolic,
            destination_from_cwd: relative || !symbolic,
        }));
    }
    links
}

/// `path` (absolute, not yet normalized) as the filesystem will resolve it, given the links
/// `aliases` that the same command creates first (link path, already-resolved destination). A `..`
/// after a symlink leaves the symlink's real destination, not its lexical parent, so an existing
/// symlink is resolved before `..` pops it. `None` when such a symlink cannot be resolved
/// (dangling): the write is not attributable to any root.
pub(super) fn resolve_through_links(path: &Path, aliases: &[(std::path::PathBuf, std::path::PathBuf)]) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if std::fs::symlink_metadata(&current)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
                {
                    current = current.canonicalize().ok()?;
                }
                current.pop();
            }
            Component::Normal(name) => {
                current.push(name);
                if let Some((_, destination)) = aliases.iter().rev().find(|(link, _)| *link == current) {
                    current = destination.clone();
                }
            }
        }
    }
    Some(current)
}

/// A Cassy runtime file under `~/.cas` (a socket, lock or pid file, or a session record under
/// `~/.cas/sessions`) left behind by a throwaway factory. Files only. Any agent may delete one
/// once it is stale; a live one is refused with the reason. What a delete target under `~/.cas`
/// is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RuntimeLeftover {
    /// Not a Cassy runtime file (other path, a directory, another name).
    NotLeftover,
    /// A runtime file nothing is using: deletable.
    Stale,
    /// A runtime file still in use, with the reason it is live.
    Live(&'static str),
}

/// Classify a `~/.cas` socket, lock, pid file or session record by whether something still uses
/// it. Unknown state counts as live: a delete can always wait, a deleted live socket or lock
/// cannot be undone.
pub(super) fn cas_runtime_leftover(path: &std::path::Path, home: Option<&std::path::Path>) -> RuntimeLeftover {
    let Some(cas_home) = home.and_then(|home| canonicalize_for_containment(&home.join(".cas")))
    else {
        return RuntimeLeftover::NotLeftover;
    };
    if !path.starts_with(&cas_home)
        || path == cas_home
        || path.starts_with(cas_home.join(CODEX_SCRATCH_DIR))
        || path.is_dir()
    {
        return RuntimeLeftover::NotLeftover;
    }
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let session_record = path.parent() == Some(cas_home.join("sessions").as_path());
    if name.ends_with(".sock") {
        socket_staleness(path)
    } else if name.ends_with(".lock") {
        lock_staleness(path)
    } else if name.ends_with(".pid") || session_record {
        match recorded_pid(path) {
            Some(pid) if integration::pid_alive(pid) => {
                RuntimeLeftover::Live("its recorded pid is alive")
            }
            _ => RuntimeLeftover::Stale,
        }
    } else {
        RuntimeLeftover::NotLeftover
    }
}

/// A socket is stale only when nothing accepts on it.
#[cfg(unix)]
pub(super) fn socket_staleness(path: &std::path::Path) -> RuntimeLeftover {
    use std::os::unix::fs::FileTypeExt;
    // A regular file named *.sock (a 0-byte leftover) has no listener.
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_socket() => return RuntimeLeftover::Stale,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return RuntimeLeftover::Stale,
        _ => {}
    }
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => RuntimeLeftover::Live("the socket has a listener"),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) =>
        {
            RuntimeLeftover::Stale
        }
        Err(_) => RuntimeLeftover::Live("the socket state could not be determined"),
    }
}

#[cfg(not(unix))]
pub(super) fn socket_staleness(_path: &std::path::Path) -> RuntimeLeftover {
    RuntimeLeftover::Live("the socket state could not be determined")
}

/// A lock is stale when no process holds it and no pid it records is alive.
pub(super) fn lock_staleness(path: &std::path::Path) -> RuntimeLeftover {
    use fs2::FileExt;
    let Ok(file) = std::fs::File::open(path) else {
        return if path.exists() {
            RuntimeLeftover::Live("the lock could not be opened")
        } else {
            RuntimeLeftover::Stale
        };
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
        }
        Err(_) => return RuntimeLeftover::Live("the lock is held"),
    }
    match recorded_pid(path) {
        Some(pid) if integration::pid_alive(pid) => {
            RuntimeLeftover::Live("the lock's recorded pid is alive")
        }
        _ => RuntimeLeftover::Stale,
    }
}

/// The pid a runtime file records: the whole file as a number, a `pid=` or
/// `pid:` line, or a JSON `pid`/`daemon_pid` field. Only plausible user pids
/// (2..=i32::MAX) count; anything else is no recorded pid.
pub(super) fn recorded_pid(path: &std::path::Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    let plausible = |pid: u64| (2..=i32::MAX as u64).contains(&pid).then_some(pid as u32);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        if let Some(pid) = ["daemon_pid", "pid"]
            .iter()
            .find_map(|key| value.get(key).and_then(serde_json::Value::as_u64))
        {
            return plausible(pid);
        }
        if let Some(pid) = value.as_u64() {
            return plausible(pid);
        }
    }
    text.lines().find_map(|line| {
        let line = line.trim();
        let value = line
            .strip_prefix("pid=")
            .or_else(|| line.strip_prefix("pid:"))
            .unwrap_or(line)
            .trim();
        value.parse::<u64>().ok().and_then(plausible)
    })
}

/// Judge one deletion target. Never `/`, `$HOME` or an ancestor of it, `/tmp` itself, or the
/// worktree root or any ancestor of it (which includes the main checkout). Otherwise allowed
/// inside the sanctioned write roots, for stale Cassy runtime files under `~/.cas`, and, for the
/// supervisor, below `/tmp` (cache cleanup).
pub(super) fn factory_delete_violation(
    input: &HookInput,
    configured_artifacts_root: &Option<String>,
    configured_scratch_root: Option<&str>,
    is_supervisor: bool,
    registered_worktree_root: Option<&std::path::Path>,
    raw_path: &str,
) -> Option<FactoryWriteViolation> {
    let violation = |resolved_path: std::path::PathBuf, matched_rule: &'static str| FactoryWriteViolation {
        evaluated_path: raw_path.to_string(),
        resolved_path,
        matched_rule,
    };
    if raw_path.contains('$') {
        return Some(violation(
            std::path::PathBuf::from(raw_path),
            "deletion with an unresolved shell variable",
        ));
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let expanded = if raw_path == "~" {
        home.clone()?
    } else if let Some(suffix) = raw_path.strip_prefix("~/") {
        home.as_ref()?.join(suffix)
    } else {
        std::path::PathBuf::from(raw_path)
    };
    let path = if expanded.is_absolute() {
        lexically_normalize_path(expanded)
    } else {
        lexically_normalize_path(std::path::PathBuf::from(&input.cwd).join(expanded))
    };
    // Removing a symlink unlinks its directory entry and leaves the target alone; a trailing slash
    // names the target instead.
    let link_parent = (!raw_path.ends_with('/') && !raw_path.ends_with("/."))
        .then(|| path.symlink_metadata().ok().filter(|meta| meta.file_type().is_symlink()))
        .flatten()
        .and_then(|_| path.parent().and_then(canonicalize_for_containment).zip(path.file_name()));
    let resolved = match &link_parent {
        Some((parent, name)) => Some(parent.join(name)),
        None => canonicalize_for_containment(&path),
    };
    let Some(resolved) = resolved else {
        return Some(violation(path, "deletion outside sanctioned roots (unresolvable path)"));
    };
    let canonical = |path: &std::path::Path| canonicalize_for_containment(path);
    let worktree_root = registered_worktree_root
        .map(std::path::Path::to_path_buf)
        .or_else(|| std::env::var_os("CAS_CLONE_PATH").filter(|v| !v.is_empty()).map(std::path::PathBuf::from))
        .unwrap_or_else(|| std::path::PathBuf::from(&input.cwd));
    let own_worktree_root = worktree_root.clone();
    let is_root_or_ancestor_of = |protected: Option<std::path::PathBuf>| {
        protected
            .and_then(|protected| canonical(&protected))
            .is_some_and(|protected| protected.starts_with(&resolved))
    };
    if resolved.parent().is_none()
        || is_root_or_ancestor_of(home.clone())
        || is_root_or_ancestor_of(Some(worktree_root))
        || ["/tmp", "/private/tmp"]
            .iter()
            .any(|tmp| canonical(std::path::Path::new(tmp)).is_some_and(|tmp| tmp == resolved))
    {
        return Some(violation(resolved, "deletion of a protected root ($HOME, /, /tmp, the repository or the worktree)"));
    }
    let checked = link_parent.as_ref().map(|(parent, _)| parent.display().to_string());
    if unsanctioned_factory_path_with_worktree(
        input,
        configured_artifacts_root,
        configured_scratch_root,
        is_supervisor,
        checked.as_deref().unwrap_or(raw_path),
        registered_worktree_root,
    )
    .is_none()
    {
        return None;
    }
    // A worker's own gitdir index.lock, when a killed git left it empty and nothing holds it open.
    match own_gitdir_index_lock(&resolved, &own_worktree_root) {
        OwnGitdirLock::Stale => return None,
        OwnGitdirLock::Live(rule) => return Some(violation(resolved, rule)),
        OwnGitdirLock::NotOwnLock => {}
    }
    match cas_runtime_leftover(&resolved, home.as_deref()) {
        RuntimeLeftover::Stale => return None,
        RuntimeLeftover::Live(reason) => {
            return Some(violation(resolved, live_runtime_rule(reason)));
        }
        RuntimeLeftover::NotLeftover => {}
    }
    if is_supervisor
        && ["/tmp", "/private/tmp"].iter().any(|tmp| {
            canonical(std::path::Path::new(tmp)).is_some_and(|tmp| resolved.starts_with(tmp))
        })
    {
        return None;
    }
    Some(violation(resolved, "deletion outside sanctioned roots"))
}

/// Classification of a deletion target against the caller's own linked-worktree gitdir
/// (`<repo>/.git/worktrees/<name>/`).
pub(super) enum OwnGitdirLock {
    /// Not `index.lock` in the caller's own gitdir: other rules decide.
    NotOwnLock,
    /// Zero bytes and not open in any process: a killed git's leftover.
    Stale,
    /// The caller's own lock, but possibly in use; the refusal rule.
    Live(&'static str),
}

pub(super) fn own_gitdir_index_lock(resolved: &Path, worktree_root: &Path) -> OwnGitdirLock {
    if resolved.file_name().is_none_or(|name| name != "index.lock") {
        return OwnGitdirLock::NotOwnLock;
    }
    // A linked worktree's `.git` is a file naming its private gitdir.
    let Ok(dot_git) = std::fs::read_to_string(worktree_root.join(".git")) else {
        return OwnGitdirLock::NotOwnLock;
    };
    let Some(gitdir) = dot_git
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))
        .map(|gitdir| std::path::PathBuf::from(gitdir.trim()))
    else {
        return OwnGitdirLock::NotOwnLock;
    };
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        worktree_root.join(gitdir)
    };
    let Ok(gitdir) = gitdir.canonicalize() else {
        return OwnGitdirLock::NotOwnLock;
    };
    if gitdir
        .parent()
        .and_then(Path::file_name)
        .is_none_or(|name| name != "worktrees")
        || resolved != gitdir.join("index.lock")
    {
        return OwnGitdirLock::NotOwnLock;
    }
    let Ok(metadata) = std::fs::symlink_metadata(resolved) else {
        return OwnGitdirLock::NotOwnLock;
    };
    if !metadata.file_type().is_file() {
        return OwnGitdirLock::Live("deletion of a git index.lock: not a regular file");
    }
    if metadata.len() != 0 {
        return OwnGitdirLock::Live("deletion of a git index.lock: the lock has content");
    }
    if git_lock_open_by_a_process(resolved, &metadata) {
        return OwnGitdirLock::Live("deletion of a git index.lock: the lock is held open by a process");
    }
    OwnGitdirLock::Stale
}

/// Whether any process holds `lock` open. git keeps its lockfile open from
/// creation until commit or rollback, so an open descriptor means a live
/// writer. Linux scans `/proc/*/fd`; elsewhere a lock modified in the last
/// minute is treated as held.
pub(super) fn git_lock_open_by_a_process(lock: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "linux")]
    {
        let _ = metadata;
        let Ok(processes) = std::fs::read_dir("/proc") else {
            return true;
        };
        for process in processes.flatten() {
            let Ok(fds) = std::fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if std::fs::read_link(fd.path()).is_ok_and(|target| target == lock) {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = lock;
        metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_none_or(|age| age < std::time::Duration::from_secs(60))
    }
}

/// The static refusal rule for a live runtime file's reason.
pub(super) fn live_runtime_rule(reason: &'static str) -> &'static str {
    match reason {
        "the socket has a listener" => "deletion of a live Cassy runtime file: the socket has a listener",
        "the socket state could not be determined" => {
            "deletion of a live Cassy runtime file: the socket state could not be determined"
        }
        "the lock could not be opened" => "deletion of a live Cassy runtime file: the lock could not be opened",
        "the lock is held" => "deletion of a live Cassy runtime file: the lock is held",
        "the lock's recorded pid is alive" => {
            "deletion of a live Cassy runtime file: the lock's recorded pid is alive"
        }
        _ => "deletion of a live Cassy runtime file: its recorded pid is alive",
    }
}

/// One out-of-tree change admitted by an operator write root or task grant. Every one is audited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WriteRootUse {
    pub(super) path: std::path::PathBuf,
    pub(super) mode: super::super::write_roots::WriteMode,
    pub(super) root: std::path::PathBuf,
    pub(super) task_id: Option<String>,
}

/// The workspace contract's verdict for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FactoryWriteDecision {
    /// Every target is inside the default sanctioned set.
    Allowed,
    /// Some targets are outside it but admitted by operator write roots.
    AllowedByRoot(Vec<WriteRootUse>),
    Denied(FactoryWriteViolation),
}

/// [`factory_write_violation`] with the operator's write roots and the current agent's task
/// grants. An empty policy decides exactly as the default contract does.
pub(super) fn factory_write_decision(
    input: &HookInput,
    configured_artifacts_root: &Option<String>,
    configured_scratch_root: Option<&str>,
    is_supervisor: bool,
    registered_worktree_root: Option<&std::path::Path>,
    policy: &super::super::write_roots::WritePolicy,
    task_ids: &std::collections::HashSet<String>,
) -> FactoryWriteDecision {
    use super::super::write_roots::WriteMode;
    let Some(tool) = input.tool_name.as_deref() else {
        return FactoryWriteDecision::Allowed;
    };
    let protected_violation = |raw_path: &str, ancestors_too: bool| -> Option<FactoryWriteViolation> {
        if policy.protected.is_empty() {
            return None;
        }
        let expanded = match raw_path.strip_prefix("~/") {
            Some(rest) => std::path::PathBuf::from(std::env::var_os("HOME")?).join(rest),
            None => std::path::PathBuf::from(raw_path),
        };
        let path = if expanded.is_absolute() {
            lexically_normalize_path(expanded)
        } else {
            lexically_normalize_path(std::path::PathBuf::from(&input.cwd).join(expanded))
        };
        let lexical_policy = super::super::write_roots::is_cas_policy_path(&path);
        let resolved = canonicalize_for_containment(&path).unwrap_or(path);
        (lexical_policy
            || super::super::write_roots::is_cas_policy_path(&resolved)
            || policy
                .protected
                .iter()
                .filter_map(|dir| canonicalize_for_containment(dir))
                .any(|dir| resolved.starts_with(&dir) || (ancestors_too && dir.starts_with(&resolved))))
            .then(|| FactoryWriteViolation {
                evaluated_path: raw_path.to_string(),
                resolved_path: resolved,
                matched_rule: "the operator write policy and project config are operator-only",
            })
    };
    let Some(tool_input) = input.tool_input.as_ref() else {
        return FactoryWriteDecision::Allowed;
    };
    let codex_missing_workdir = tool == "Bash"
        && cas_core::env_overlay::var("CAS_HOOK_HARNESS")
            .is_ok_and(|harness| harness.eq_ignore_ascii_case("codex"))
        && !tool_input.get("workdir").and_then(|value| value.as_str()).is_some_and(|path| !path.is_empty());
    let cwd = std::path::PathBuf::from(&input.cwd);
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let absolute = |raw: &str, base: &std::path::Path| -> Option<std::path::PathBuf> {
        let expanded = if raw == "~" {
            home.clone()?
        } else if let Some(rest) = raw.strip_prefix("~/") {
            home.as_ref()?.join(rest)
        } else {
            std::path::PathBuf::from(raw)
        };
        Some(if expanded.is_absolute() { expanded } else { base.join(expanded) })
    };
    let unresolved_word = |raw: &str| raw.contains('$') || raw.contains('`');
    let link_violation = |evaluated: String, resolved: std::path::PathBuf, matched_rule: &'static str| {
        FactoryWriteDecision::Denied(FactoryWriteViolation {
            evaluated_path: evaluated,
            resolved_path: resolved,
            matched_rule,
        })
    };
    let protected_dirs: Vec<std::path::PathBuf> = policy
        .protected
        .iter()
        .filter_map(|dir| canonicalize_for_containment(dir))
        .collect();
    let shell_effects = if tool == "Bash" {
        match shell_effects::collect(tool_input.get("command").and_then(|value| value.as_str()).unwrap_or(""), &cwd) {
            Ok(effects) => effects,
            Err(rule) => return link_violation(input.cwd.clone(), cwd.clone(), rule),
        }
    } else {
        shell_effects::ShellEffects::default()
    };
    let mut aliases: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    let mut link_targets: Vec<(String, Option<WriteMode>)> = Vec::new();
    if tool == "Bash" {
        for (link, link_cwd) in &shell_effects.links {
            let evaluated = format!("{} -> {}", link.link, link.destination);
            if unresolved_word(&link.link) || unresolved_word(&link.destination) {
                return link_violation(evaluated, std::path::PathBuf::from(&link.link), "link with an unresolved shell variable");
            }
            let Some(link_path) = absolute(&link.link, link_cwd).and_then(|path| resolve_through_links(&path, &aliases)) else {
                return link_violation(evaluated, std::path::PathBuf::from(&link.link), "link through a symlink that cannot be resolved");
            };
            let base = if link.destination_from_cwd {
                link_cwd.clone()
            } else {
                link_path.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| link_cwd.clone())
            };
            let Some(destination) = absolute(&link.destination, &base).and_then(|path| resolve_through_links(&path, &aliases)) else {
                return link_violation(evaluated, link_path, "link through a symlink that cannot be resolved");
            };
            let destination = canonicalize_for_containment(&destination).unwrap_or(destination);
            let reaches_policy = super::super::write_roots::is_cas_policy_path(&destination)
                || destination.file_name().is_some_and(|name| name == ".cas")
                || protected_dirs
                    .iter()
                    .any(|dir| dir.starts_with(&destination) || destination.starts_with(dir));
            if reaches_policy {
                return link_violation(evaluated, destination, "link to, into or above a Cassy policy path");
            }
            link_targets.push((link_path.display().to_string(), None));
            if !link.symbolic {
                link_targets.push((destination.display().to_string(), Some(WriteMode::Edit)));
            }
            aliases.push((link_path, destination));
        }
    }
    // The path a raw target names once the command's links exist and any
    // existing symlink before a `..` is followed. Unchanged when neither
    // applies; a target with a shell variable is judged as before.
    let physical = |raw: &str| -> Result<String, FactoryWriteViolation> {
        if unresolved_word(raw) {
            return Ok(raw.to_string());
        }
        let Some(path) = absolute(raw, &cwd) else {
            return Ok(raw.to_string());
        };
        match resolve_through_links(&path, &aliases) {
            Some(resolved) if resolved == lexically_normalize_path(path.clone()) => Ok(raw.to_string()),
            Some(resolved) => Ok(resolved.display().to_string()),
            None => Err(FactoryWriteViolation {
                evaluated_path: raw.to_string(),
                resolved_path: path,
                matched_rule: "a path through a symlink that cannot be resolved",
            }),
        }
    };
    // Every refused deletion, by `rm` or by patch, carries a `deletion` rule.
    let unresolvable_deletion = |violation: FactoryWriteViolation| FactoryWriteViolation {
        matched_rule: "deletion outside sanctioned roots (unresolvable path)",
        ..violation
    };
    let directory_sinks: std::collections::HashSet<_> = shell_effects.directory_sinks.iter()
        .filter_map(|raw| absolute(raw, &cwd).and_then(|path| resolve_through_links(&path, &aliases)))
        .filter_map(|path| canonicalize_for_containment(&path)).collect();
    let mut uses = Vec::new();
    let admit = |resolved: std::path::PathBuf, mode: WriteMode, uses: &mut Vec<WriteRootUse>| {
        policy.matching(&resolved, mode, task_ids).map(|root| {
            uses.push(WriteRootUse {
                path: resolved.clone(),
                mode,
                root: root.path.clone(),
                task_id: root.task_id.clone(),
            });
        })
    };
    if tool == "Bash" {
        for (raw_path, _recursive) in &shell_effects.deletes {
            let raw_path = match physical(&raw_path) {
                Ok(path) => path,
                Err(violation) => return FactoryWriteDecision::Denied(unresolvable_deletion(violation)),
            };
            if let Some(violation) = protected_violation(&raw_path, true) {
                return FactoryWriteDecision::Denied(violation);
            }
            let Some(violation) = factory_delete_violation(
                input,
                configured_artifacts_root,
                configured_scratch_root,
                is_supervisor,
                registered_worktree_root,
                &raw_path,
            ) else {
                continue;
            };
            // Only an ordinary out-of-root delete can be admitted; protected
            // roots and live runtime files stay refused whatever the policy.
            let admitted = violation.matched_rule == "deletion outside sanctioned roots"
                && admit(violation.resolved_path.clone(), WriteMode::Delete, &mut uses).is_some();
            if !admitted {
                return FactoryWriteDecision::Denied(violation);
            }
        }
    }
    // NotebookEdit names its file `notebook_path`; the protected policy files are refused for it
    // too. (The default contract judges only `file_path`/`path`, unchanged here.)
    if tool == "NotebookEdit"
        && let Some(path) = tool_input.get("notebook_path").and_then(|value| value.as_str())
    {
        let path = match physical(path) {
            Ok(path) => path,
            Err(violation) => return FactoryWriteDecision::Denied(violation),
        };
        if let Some(violation) = protected_violation(&path, false) {
            return FactoryWriteDecision::Denied(violation);
        }
    }
    let targets: Vec<(String, Option<WriteMode>, Option<String>)> = match tool {
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => tool_input
            .get("file_path")
            .or_else(|| tool_input.get("path"))
            .and_then(|value| value.as_str())
            .map(|path| vec![(path.to_string(), None, None)])
            .unwrap_or_default(),
        "Bash" => {
            let mut in_place = Vec::new();
            for raw_path in &shell_effects.edits {
                match physical(raw_path) {
                    Ok(path) => in_place.push(path),
                    Err(violation) => return FactoryWriteDecision::Denied(violation),
                }
            }
            for raw_path in &in_place {
                if let Some(violation) = protected_violation(raw_path, false) {
                    return FactoryWriteDecision::Denied(violation);
                }
            }
            if !policy.configured {
                in_place.clear();
            }
            shell_effects.writes
                .into_iter()
                .map(|(path, redirection)| (path, None, if codex_missing_workdir { redirection } else { None }))
                .chain(in_place.into_iter().map(|path| (path, Some(WriteMode::Edit), None)))
                .collect()
        }
        // Codex file edits arrive as `apply_patch`, with the patch text in `tool_input.command`.
        "apply_patch" => {
            let Some(patch) = tool_input.get("command").and_then(|value| value.as_str()) else {
                return FactoryWriteDecision::Allowed;
            };
            apply_patch_write_targets_with_modes(patch)
                .into_iter()
                .map(|(path, mode)| (path, Some(mode), None))
                .collect()
        }
        _ => return FactoryWriteDecision::Allowed,
    };
    let mut resolved_targets = Vec::with_capacity(targets.len() + link_targets.len());
    for (raw_path, mode, relative_redirection) in targets {
        match physical(&raw_path) {
            Ok(path) => resolved_targets.push((path, mode, relative_redirection)),
            Err(violation) if mode == Some(WriteMode::Delete) => {
                return FactoryWriteDecision::Denied(unresolvable_deletion(violation));
            }
            Err(violation) => return FactoryWriteDecision::Denied(violation),
        }
    }
    // Link paths are already resolved; never alias a link to itself.
    resolved_targets.extend(link_targets.into_iter().map(|(path, mode)| (path, mode, None)));
    for (raw_path, mode, relative_redirection) in resolved_targets {
        if let Some(violation) = protected_violation(&raw_path, false) {
            return FactoryWriteDecision::Denied(violation);
        }
        if raw_path.contains('$') {
            let prefix = raw_path.split('$').next().unwrap_or_default();
            let parent = prefix.rsplit_once('/').map(|(parent, _)| {
                if parent.is_empty() { "/" } else { parent }
            }).unwrap_or(".");
            let traverses_parent = std::path::Path::new(&raw_path).components()
                .any(|component| component == std::path::Component::ParentDir);
            if !prefix.is_empty() && !traverses_parent && [prefix, parent].iter().all(|path| {
                unsanctioned_factory_path_with_worktree(input, configured_artifacts_root,
                    configured_scratch_root, is_supervisor, path, registered_worktree_root).is_none()
            }) {
                continue;
            }
            return FactoryWriteDecision::Denied(FactoryWriteViolation {
                evaluated_path: raw_path.clone(),
                resolved_path: std::path::PathBuf::from(&raw_path),
                matched_rule: if mode == Some(WriteMode::Delete) {
                    "deletion with an unresolved shell variable"
                } else {
                    "unresolved shell variable"
                },
            });
        }
        let Some(resolved) = unsanctioned_factory_path_with_worktree(
            input,
            configured_artifacts_root,
            configured_scratch_root,
            is_supervisor,
            &raw_path,
            registered_worktree_root,
        ) else {
            continue;
        };
        let mode = mode.unwrap_or(if directory_sinks.contains(&resolved) && resolved.is_dir() {
            // mv/cp/install into an existing directory creates a child; it
            // does not overwrite or rename the directory itself.
            WriteMode::Create
        } else if std::fs::symlink_metadata(&resolved).is_ok() {
            WriteMode::Edit
        } else {
            WriteMode::Create
        });
        if admit(resolved.clone(), mode, &mut uses).is_none() {
            // Preserve ordinary admission, including inside relative logs and
            // operator roots. Only an otherwise-refused relative redirection
            // has an uncertain destination when Codex omitted its workdir.
            let (evaluated_path, matched_rule) = match relative_redirection {
                Some(path) => (path, "Codex hook input omits workdir"),
                None if mode == WriteMode::Delete => (raw_path, "deletion outside sanctioned roots"),
                None => (raw_path, "none"),
            };
            return FactoryWriteDecision::Denied(FactoryWriteViolation {
                evaluated_path,
                resolved_path: resolved,
                matched_rule,
            });
        }
    }
    if uses.is_empty() {
        FactoryWriteDecision::Allowed
    } else {
        FactoryWriteDecision::AllowedByRoot(uses)
    }
}

/// Heading of every factory workspace contract refusal; tests name the
/// guard by it.
pub const WORKSPACE_CONTRACT_DENIAL: &str = "🚫 FACTORY WORKSPACE CONTRACT";

/// Files a Bash command edits in place without naming them as a write destination: `sed -i` /
/// `perl -i` operands and `mv` sources (a rename changes the source's directory entry).
pub(super) fn bash_in_place_edit_targets(command: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for words in shell_statement_words(command) {
        let Some(index) = executable_word_index(&words) else {
            continue;
        };
        let name = shell_word_basename(&words[index]);
        let args = &words[index + 1..];
        match name {
            "sed" | "perl" => {
                let in_place = args.iter().any(|arg| {
                    arg == "--in-place"
                        || arg.starts_with("--in-place=")
                        || (arg.starts_with('-')
                            && !arg.starts_with("--")
                            && arg[1..].contains('i'))
                });
                if !in_place {
                    continue;
                }
                // The program is `-e`/`-f` values or, without them, the
                // first operand; every other operand is a file.
                let mut operands = Vec::new();
                let mut explicit_program = false;
                let mut iter = args.iter();
                while let Some(arg) = iter.next() {
                    if matches!(arg.as_str(), "-e" | "-f" | "--expression" | "--file") {
                        explicit_program = true;
                        iter.next();
                    } else if arg.starts_with("--expression=") || arg.starts_with("--file=") {
                        explicit_program = true;
                    } else if name == "perl"
                        && arg.starts_with('-')
                        && !arg.starts_with("--")
                        && arg.ends_with('e')
                    {
                        // `perl -pie 'code' file`: the bundle ends in -e.
                        explicit_program = true;
                        iter.next();
                    } else if !arg.starts_with('-') {
                        operands.push(arg.clone());
                    }
                }
                if !explicit_program && !operands.is_empty() {
                    operands.remove(0);
                }
                targets.extend(operands);
            }
            "mv" => {
                let mut operands: Vec<String> = args
                    .iter()
                    .filter(|arg| !arg.starts_with('-'))
                    .cloned()
                    .collect();
                operands.pop();
                targets.extend(operands);
            }
            _ => {}
        }
    }
    targets
}

/// [`apply_patch_write_targets`] with the change each header makes. Codex and OpenCode trim a
/// header line, except inside an `Update File` body, where a leading space marks context.
pub(super) fn apply_patch_write_targets_with_modes(
    patch: &str,
) -> Vec<(String, super::super::write_roots::WriteMode)> {
    use super::super::write_roots::WriteMode;
    const HEADERS: [(&str, WriteMode); 4] = [
        ("*** Add File: ", WriteMode::Create),
        ("*** Update File: ", WriteMode::Edit),
        ("*** Delete File: ", WriteMode::Delete),
        ("*** Move to: ", WriteMode::Create),
    ];
    // JavaScript's trim also drops a byte-order mark.
    let blank = |c: char| c.is_whitespace() || c == '\u{feff}';
    let mut in_update = false;
    patch
        .lines()
        .filter_map(|line| {
            let line = if in_update && line.starts_with(' ') { line } else { line.trim_start_matches(blank) };
            let (path, mode) = HEADERS.iter().find_map(|(header, mode)| {
                line.strip_prefix(header).map(|path| (path.trim_matches(blank), *mode))
            })?;
            in_update = mode == WriteMode::Edit || (in_update && line.starts_with("*** Move to: "));
            (!path.is_empty()).then(|| (path.to_string(), mode))
        })
        .collect()
}

/// The operator write policy in effect for this hook call, and the task IDs whose grants apply.
/// Project roots come from the project's `.cas/config.toml` `[factory] write_roots` (this
/// `cas_root` is the owning project's, also for a worker in an isolated worktree), unioned with
/// the user-level `~/.cas/config.toml` roots, the built-in Downloads folder and roots still left
/// in the operator policy file. A grant applies while its task is open: to the worker holding the
/// task's lease, and to the supervisor. An unreadable policy file fails closed to "no legacy roots
/// or grants". The project's config files and the policy directory stay protected whatever is
/// configured.
pub(super) fn operator_write_policy_for(
    cas_root: &Path,
    stores: &mut ToolHookStores<'_>,
    input: &HookInput,
    is_supervisor: bool,
) -> (super::super::write_roots::WritePolicy, std::collections::HashSet<String>) {
    use super::super::write_roots::{WriteMode, WritePolicy, WriteRoot};
    use crate::config::operator_policy::{OperatorWriteMode, load_operator_policy};
    let modes = |modes: &std::collections::BTreeSet<OperatorWriteMode>| {
        modes
            .iter()
            .map(|mode| match mode {
                OperatorWriteMode::Create => WriteMode::Create,
                OperatorWriteMode::Edit => WriteMode::Edit,
                OperatorWriteMode::Delete => WriteMode::Delete,
            })
            .collect()
    };
    let configured_roots = stores.config().factory().write_roots;
    let user_roots = crate::config::operator_policy::user_write_roots();
    let memory_roots = crate::config::operator_policy::project_claude_memory_roots(cas_root);
    let mut policy = WritePolicy {
        roots: crate::config::operator_policy::effective_write_roots(&configured_roots, &user_roots, cas_root)
            .into_iter()
            .map(|path| WriteRoot {
                creatable: memory_roots.contains(&path),
                path,
                modes: [WriteMode::Create, WriteMode::Edit, WriteMode::Delete].into_iter().collect(),
                task_id: None,
            })
            .collect(),
        protected: super::super::write_roots::protected_policy_paths(cas_root),
        // The built-in Downloads root alone leaves the default contract as it was.
        configured: !configured_roots.is_empty()
            || !user_roots.is_empty()
            || crate::config::operator_policy::operator_policy_path(cas_root).exists(),
    };
    let mut task_ids = std::collections::HashSet::new();
    let operator = match load_operator_policy(cas_root) {
        Ok(operator) => operator,
        Err(error) => {
            tracing::warn!(%error, "operator write policy unreadable; no legacy roots or grants apply");
            return (policy, task_ids);
        }
    };
    for root in &operator.roots {
        if !policy.roots.iter().any(|existing| existing.path == root.path) {
            policy.roots.push(WriteRoot {
                path: root.path.clone(),
                modes: modes(&root.modes),
                task_id: None,
                creatable: false,
            });
        }
    }
    if operator.grants.is_empty() {
        return (policy, task_ids);
    }
    let leased: std::collections::HashSet<String> = stores
        .agents()
        .and_then(|store| store.list_agent_leases(&current_agent_id(input)).ok())
        .map(|leases| leases.into_iter().map(|lease| lease.task_id).collect())
        .unwrap_or_default();
    for grant in &operator.grants {
        let open = stores
            .tasks()
            .and_then(|store| store.get(&grant.task).ok())
            .is_some_and(|task| task.status != cas_types::TaskStatus::Closed);
        if !open {
            continue;
        }
        if is_supervisor || leased.contains(&grant.task) {
            task_ids.insert(grant.task.clone());
        }
        policy.roots.push(WriteRoot {
            path: grant.path.clone(),
            modes: modes(&grant.modes),
            task_id: Some(grant.task.clone()),
            creatable: false,
        });
    }
    (policy, task_ids)
}

/// An operator's exact-file edit grant for an existing environment template or disposable test
/// fixture. `.env`, `.env.local` and every other env name keep H-33 whatever a grant says.
pub(super) fn has_env_exact_edit_grant(
    cas_root: &Path,
    stores: &mut ToolHookStores<'_>,
    input: &HookInput,
    path: &str,
) -> bool {
    use crate::config::operator_policy::{OperatorWriteMode, load_operator_policy};

    let path = Path::new(&input.cwd).join(path);
    let name = path.file_name().and_then(|name| name.to_str());
    if !matches!(name, Some(".env.example" | ".env.sample" | ".env.template" | ".env.test" | ".env.test.local"))
        || !path.symlink_metadata().is_ok_and(|metadata| metadata.is_file())
    {
        return false;
    }
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    let Ok(policy) = load_operator_policy(cas_root) else {
        return false;
    };
    let tasks = agent_active_tasks(stores, input);
    let agent_id = current_agent_id(input);
    policy.grants.iter().any(|grant| {
        grant.path == path
            && grant.modes.contains(&OperatorWriteMode::Edit)
            && tasks.iter().any(|task| task.id == grant.task)
            && stores.agents().and_then(|agents| agents.get_lease(&grant.task).ok().flatten())
                .is_some_and(|lease| lease.agent_id == agent_id && lease.is_valid())
    })
}

/// Audit every out-of-tree change a write root or grant admitted.
pub(super) fn log_write_root_uses(cas_root: &Path, input: &HookInput, uses: &[WriteRootUse]) {
    let tool = input.tool_name.as_deref().unwrap_or("unknown");
    let agent = current_agent_id(input);
    for used in uses {
        let path = used.path.display().to_string();
        let root = used.root.display().to_string();
        let _ = crate::handlers::session_hygiene::append_factory_session_event(
            cas_root,
            "workspace_write_root_used",
            &[
                ("tool", tool),
                ("path", path.as_str()),
                ("mode", used.mode.as_str()),
                ("root", root.as_str()),
                ("task", used.task_id.as_deref().unwrap_or("")),
                ("agent", agent.as_str()),
            ],
        );
    }
}

/// Leave room for the caller's literal artifact assignment and gate code.
/// The rejection event retains the full paths.
pub(super) fn factory_workspace_contract_denial_with_roots(
    input: &HookInput,
    violation: &FactoryWriteViolation,
    configured_artifacts_root: Option<&str>,
    configured_scratch_root: Option<&str>,
    worktree_root: Option<&std::path::Path>,
    policy: &super::super::write_roots::WritePolicy,
    task_ids: &std::collections::HashSet<String>,
) -> String {
    use super::super::write_roots::WriteMode;
    let worktree = worktree_root
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from(&input.cwd));
    let (evaluated, resolved, rule) =
        (&violation.evaluated_path, violation.resolved_path.display(), violation.matched_rule);
    let refused = match rule {
        "Codex hook input omits workdir" => format!(
            "relative redirection `{evaluated}` (the Codex hook input omits workdir; use an absolute in-worktree path)"
        ),
        "an unresolved shell payload" => "a shell command whose filesystem effects cannot be resolved (an unresolved shell payload; for gh issue or PR text, pass a literal `--body-file <path>`)".to_string(),
        "a write with an unresolved effective working directory"
        | "a link with an unresolved effective working directory" => format!(
            "{rule}. Use a literal absolute directory for `cd` and an absolute target under an allowed root"
        ),
        "an unresolved shell executable" => format!(
            "{rule}. Name the program directly instead of using a variable"
        ),
        "an unresolved shell write target"
        | "an unresolved arithmetic operand"
        | "a shell command without a resolvable payload"
        | "a shell payload beyond the resolution limit"
        | "an unmatched shell scope" => format!(
            "a shell command whose filesystem effects cannot be resolved ({rule}; use literal directory operands and a literal, bounded payload)"
        ),
        "unresolved shell variable" => {
            let suffix = evaluated.split_once('$').map(|(_, rest)| rest).unwrap_or("");
            let variable = if suffix.starts_with('$') {
                "$$".to_string()
            } else {
                let name: String = suffix.trim_start_matches('{').chars()
                    .take_while(|ch| *ch == '_' || ch.is_ascii_alphanumeric()).collect();
                format!("${name}")
            };
            format!("unexpanded `{variable}`. Use a literal absolute path or assign the literal directory before the command that uses it (`{evaluated}`)")
        }
        _ if rule.starts_with("link") || rule.starts_with("a path through") => format!(
            "`{evaluated}` -> `{resolved}` ({rule}; a write is judged where it lands, and a link may not point at, into or above a Cassy policy path)"
        ),
        _ if rule.starts_with("deletion") => format!("deleting `{resolved}` ({rule})"),
        "none" => format!("`{resolved}`"),
        _ => format!("`{resolved}` ({rule})"),
    };
    let mut refused = refused.replace(['\n', '\r'], " ");
    if refused.len() > 320 {
        refused.truncate(refused.floor_char_boundary(317));
        refused.push('…');
    }
    let mut reason = format!("{WORKSPACE_CONTRACT_DENIAL}: refused {refused}.");
    let unresolved = rule.contains("unresolved");
    let mut scratch = literal_session_scratch(input, &worktree)
        .map(|root| root.display().to_string())
        .filter(|root| !root.contains(['\n', '\r']));
    if unresolved && let Some(root) = scratch.take() {
        reason.push_str(&format!(" Use literal scratch path: `{root}`."));
    }
    reason.push('\n');
    let artifacts = crate::config::resolved_factory_artifacts_root(configured_artifacts_root);
    let mut roots = vec![
        format!("worktree `{}`", worktree.display()),
        format!("`{}/<task-id>/`", artifacts.display()),
    ];
    roots.extend(
        configured_scratch_root
            .filter(|root| !root.trim().is_empty())
            .map(|root| format!("scratch `{root}/`")),
    );
    roots.extend(scratch.map(|root| format!("session scratch `{root}/`")));
    const DETAILS: &str = "Run `cas config get factory.write_roots`. Task grants are in `.cas/operator/write-policy.toml`.";
    // A deletion refusal lists only roots that permit deletion and counts the
    // rest, leaving out any whose contents the refusing tool may delete anyway.
    let deletion = rule.starts_with("deletion");
    let base_count = roots.len();
    let (listable, others): (Vec<_>, Vec<_>) = policy.effective_roots(task_ids).into_iter()
        .partition(|root| !deletion || root.modes.contains(&WriteMode::Delete));
    roots.extend(listable.iter().map(|root| format!("operator root {root}")));
    let artifacts_root = configured_artifacts_root.map(str::to_owned);
    let without_delete = others.iter().filter(|root| {
        let child = root.path.join(".cas-delete-probe");
        let command = if input.tool_name.as_deref() == Some("Bash") {
            format!("rm {}", super::shell_quote_path(&child))
        } else {
            format!("*** Begin Patch\n*** Delete File: {}\n*** End Patch", child.display())
        };
        let probe = HookInput { tool_input: Some(serde_json::json!({ "command": command })), ..input.clone() };
        matches!(
            factory_write_decision(&probe, &artifacts_root, configured_scratch_root,
                crate::harness_policy::is_supervisor(input), worktree_root, policy, task_ids),
            FactoryWriteDecision::Denied(_)
        )
    }).count();
    let heading = if deletion { "Allowed delete roots: " } else { "Allowed write roots: " };
    let mut listed = 0;
    for root in &roots {
        let prefix = if listed == 0 { heading } else { ", " };
        if (listed == base_count && unresolved)
            || reason.len() + prefix.len() + root.len() + 2 + DETAILS.len() > 700
            || root.contains(['\n', '\r'])
        {
            break;
        }
        reason.push_str(prefix);
        reason.push_str(root);
        listed += 1;
    }
    if listed > 0 {
        reason.push_str(". ");
    }
    let omitted = roots.len() - listed;
    if deletion && omitted > 0 {
        reason.push_str(&format!("+{omitted} additional delete roots. "));
    }
    if without_delete > 0 {
        reason.push_str(&format!("+{without_delete} additional create/edit roots (no delete). "));
    }
    if omitted > 0 || without_delete > 0 {
        reason.push_str(DETAILS);
    }
    reason.truncate(reason.trim_end().len());
    reason
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FactoryWriteViolation {
    pub(super) evaluated_path: String,
    pub(super) resolved_path: std::path::PathBuf,
    pub(super) matched_rule: &'static str,
}

pub(super) fn factory_write_violation(
    input: &HookInput,
    configured_artifacts_root: &Option<String>,
    configured_scratch_root: Option<&str>,
    is_supervisor: bool,
    registered_worktree_root: Option<&std::path::Path>,
) -> Option<FactoryWriteViolation> {
    match factory_write_decision(
        input,
        configured_artifacts_root,
        configured_scratch_root,
        is_supervisor,
        registered_worktree_root,
        &super::super::write_roots::WritePolicy::default(),
        &std::collections::HashSet::new(),
    ) {
        FactoryWriteDecision::Denied(violation) => Some(violation),
        FactoryWriteDecision::Allowed | FactoryWriteDecision::AllowedByRoot(_) => None,
    }
}

/// Every file a Codex `apply_patch` call adds, updates, deletes or moves to, in patch order.
pub(super) fn apply_patch_write_targets(patch: &str) -> Vec<String> {
    apply_patch_write_targets_with_modes(patch).into_iter().map(|(path, _)| path).collect()
}

#[cfg(test)]
pub(super) fn unsanctioned_factory_path(
    input: &HookInput,
    configured_artifacts_root: &Option<String>,
    configured_scratch_root: Option<&str>,
    is_supervisor: bool,
    raw_path: &str,
) -> Option<std::path::PathBuf> {
    unsanctioned_factory_path_with_worktree(
        input,
        configured_artifacts_root,
        configured_scratch_root,
        is_supervisor,
        raw_path,
        None,
    )
}

pub(super) fn unsanctioned_factory_path_with_worktree(
    input: &HookInput,
    configured_artifacts_root: &Option<String>,
    configured_scratch_root: Option<&str>,
    is_supervisor: bool,
    raw_path: &str,
    registered_worktree_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let env_worktree_root = std::env::var_os("CAS_CLONE_PATH")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    let worktree_root = registered_worktree_root
        .map(std::path::Path::to_path_buf)
        .or(env_worktree_root);
    // Once a durable clone binding exists, cwd is only a tool location and
    // must not widen the contract. Keep cwd as the standalone-worker fallback
    // for sessions that have no registered or environment-provided root.
    let project_root = worktree_root.unwrap_or_else(|| std::path::PathBuf::from(&input.cwd));
    let mut sanctioned = vec![project_root.clone()];
    sanctioned.push(crate::config::resolved_factory_artifacts_root(
        configured_artifacts_root.as_deref(),
    ));
    if let Some(scratch_root) = configured_scratch_root.filter(|root| !root.trim().is_empty()) {
        sanctioned.push(std::path::PathBuf::from(scratch_root));
    }
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        if let Some(value) = std::env::var_os(key) {
            sanctioned.push(std::path::PathBuf::from(value));
        }
    }

    let raw_path = if let Some(suffix) = raw_path.strip_prefix("~/") {
        home.as_ref()?.join(suffix)
    } else if let Some(suffix) = raw_path.strip_prefix("$HOME/") {
        home.as_ref()?.join(suffix)
    } else {
        std::path::PathBuf::from(raw_path)
    };
    let path = if raw_path.is_absolute() {
        lexically_normalize_path(raw_path)
    } else {
        lexically_normalize_path(std::path::PathBuf::from(&input.cwd).join(raw_path))
    };
    // A path whose symlink chain cannot be resolved is not safely attributable
    // to any sanctioned root. Fail closed rather than letting `None` mean
    // "allowed"; the narrow stream-device exception is handled first.
    if is_non_creation_stream_device(&path) {
        return None;
    }
    let Some(resolved_path) = canonicalize_for_containment(&path) else {
        return Some(path);
    };
    let is_explicitly_sanctioned = sanctioned.iter().any(|root| {
        canonicalize_for_containment(&lexically_normalize_path(root.clone()))
            .is_some_and(|root| resolved_path.starts_with(root))
    });
    let scratch_grant = match session_scratch(input) {
        SessionScratch::ClaudePattern => is_harness_session_scratchpad(&resolved_path, &input.session_id),
        SessionScratch::Native(root) => resolved_path.starts_with(root),
        SessionScratch::Unavailable => false,
    };
    if scratch_grant
        || (is_supervisor
            && is_harness_file_memory_path(&resolved_path, home.as_deref(), &project_root))
        || is_explicitly_sanctioned
    {
        return None;
    }
    Some(resolved_path)
}

/// Resolve the worker's registered checkout for each hook call.
///
/// SessionStart persists `CAS_CLONE_PATH` in the current agent's metadata.
/// Reading that row here makes a mid-session registration refresh visible to
/// PreToolUse immediately. The environment remains the bootstrap fallback for
/// the short interval before the first registration succeeds.
pub(super) fn registered_factory_worktree_root(
    stores: &mut ToolHookStores<'_>,
    input: &HookInput,
) -> Option<std::path::PathBuf> {
    let agent_id = current_agent_id(input);
    stores
        .agents()
        .and_then(|store| store.get(&agent_id).ok())
        .and_then(|agent| agent.metadata.get("clone_path").cloned())
        .filter(|path| !path.trim().is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("CAS_CLONE_PATH")
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from)
        })
}

/// Canonicalize a path for containment checks even when its final components
/// do not exist yet. The nearest existing ancestor carries symlink semantics;
/// the missing suffix is then appended. Dangling symlinks fail closed because
/// they are reported by `symlink_metadata` but cannot be canonicalized.
pub(super) fn canonicalize_for_containment(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let normalized = lexically_normalize_path(path.to_path_buf());
    let mut existing = normalized.clone();
    let mut missing = Vec::new();
    while !existing.exists() {
        if std::fs::symlink_metadata(&existing).is_ok() {
            break;
        }
        let name = existing.file_name()?.to_os_string();
        missing.push(name);
        existing.pop();
    }

    let mut canonical = existing.canonicalize().ok()?;
    for component in missing.into_iter().rev() {
        canonical.push(component);
    }
    Some(canonical)
}

pub(super) fn log_factory_workspace_rejection(
    cas_root: &Path,
    input: &HookInput,
    violation: &FactoryWriteViolation,
    enforced: bool,
) {
    let tool = input.tool_name.as_deref().unwrap_or("unknown");
    let payload_bytes = input
        .tool_input
        .as_ref()
        .and_then(|value| serde_json::to_vec(value).ok())
        .map(|payload| payload.len().to_string())
        .unwrap_or_else(|| "0".to_string());
    let resolved_path = violation.resolved_path.display().to_string();
    record_rejection(
        cas_root,
        input,
        "workspace_contract_rejection",
        &[
            ("tool", tool),
            ("evaluated_path", violation.evaluated_path.as_str()),
            ("resolved_path", resolved_path.as_str()),
            ("matched_rule", violation.matched_rule),
            ("payload_bytes", payload_bytes.as_str()),
            ("enforced", if enforced { "true" } else { "false" }),
        ],
    );
}

/// A supervisor restart moves surviving workers to its new session, so the
/// registry, not the inherited environment, names the worker's session.
fn record_rejection(cas_root: &Path, input: &HookInput, event: &str, fields: &[(&str, &str)]) {
    let agent_id = current_agent_id(input);
    let agent = crate::store::open_agent_store(cas_root).ok().and_then(|store| store.get(&agent_id).ok());
    let env = |key: &str| std::env::var(key).ok().filter(|value| !value.trim().is_empty());
    let Some(session) = agent.as_ref().and_then(|agent| agent.factory_session.clone()).or_else(|| env("CAS_FACTORY_SESSION")) else {
        return;
    };
    let name = agent.map(|agent| agent.name).or_else(|| env("CAS_AGENT_NAME"));
    let role = crate::harness_policy::role_name_from_env();
    let fields = [fields, &[("agent_id", agent_id.as_str())]].concat();
    let _ = crate::config::operator_policy::append_factory_session_event_with_context(
        cas_root, event, &session, name.as_deref(), role.as_deref(), &fields,
    );
    cas_notices::refusal_streak::notify(
        cas_root, &session, &agent_id, name.as_deref().unwrap_or(&agent_id), chrono::Utc::now(),
    );
}

pub(super) fn factory_workspace_contract_denial(
    input: &HookInput,
    violation: &FactoryWriteViolation,
    configured_artifacts_root: Option<&str>,
    configured_scratch_root: Option<&str>,
    worktree_root: Option<&std::path::Path>,
) -> String {
    factory_workspace_contract_denial_with_roots(
        input,
        violation,
        configured_artifacts_root,
        configured_scratch_root,
        worktree_root,
        &super::super::write_roots::WritePolicy::default(),
        &std::collections::HashSet::new(),
    )
}

/// Persist the Git guard's refusal under the rule that refused it. Keep the command itself out
/// of the event: Bash payloads may contain credentials or other secrets, but
/// the operation and evaluated path are enough to audit the refusal.
pub(super) fn log_factory_git_scope_rejection(
    cas_root: &Path,
    input: &HookInput,
    target: &GitCommandTarget,
    rule: &str,
    command: &str,
    enforced: bool,
) {
    let tool = input.tool_name.as_deref().unwrap_or("unknown");
    let payload_bytes = input
        .tool_input
        .as_ref()
        .and_then(|value| serde_json::to_vec(value).ok())
        .map(|payload| payload.len().to_string())
        .unwrap_or_else(|| "0".to_string());
    let operation_tokens = command
        .split_whitespace()
        .map(|word| word.trim_matches(|ch: char| "'\"`;&|".contains(ch)))
        .collect::<Vec<_>>();
    let operation_index = operation_tokens.iter().position(|word| {
        matches!(
            *word,
            "commit" | "merge" | "push" | "rebase" | "reset" | "checkout" | "switch" | "add"
        )
    });
    let operation = operation_index
        .map(|index| {
            let operation = operation_tokens[index];
            if matches!(operation, "reset" | "add") {
                operation_tokens
                    .get(index + 1)
                    .filter(|flag| {
                        (operation == "reset" && **flag == "--hard")
                            || (operation == "add" && **flag == "-A")
                    })
                    .map_or(operation, |_| {
                        if operation == "reset" {
                            "reset --hard"
                        } else {
                            "add -A"
                        }
                    })
            } else {
                operation
            }
        })
        .unwrap_or("unknown");
    let evaluated_path = target.path_for_scope().display().to_string();
    record_rejection(
        cas_root,
        input,
        "workspace_contract_git_rejection",
        &[
            ("tool", tool),
            ("evaluated_path", evaluated_path.as_str()),
            ("matched_rule", rule),
            ("git_operation", operation),
            ("payload_bytes", payload_bytes.as_str()),
            ("enforced", if enforced { "true" } else { "false" }),
        ],
    );
}

/// Normalize `.` and `..` without requiring the target to exist. Write
/// guardrails decide before creation, so `canonicalize` would both fail for
/// the common case and make a configured root vulnerable to `root/../escape`.
pub(super) fn lexically_normalize_path(path: std::path::PathBuf) -> std::path::PathBuf {
    use std::path::Component;

    let rooted = matches!(
        path.components().next(),
        Some(Component::RootDir | Component::Prefix(_))
    );
    let mut normalized = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                } else if !rooted {
                    normalized.push(component.as_os_str());
                }
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    normalized
}

/// Only the active Claude config root's current-project memory is a
/// supervisor workspace exception. Canonicalize the config root itself so
/// account symlinks work, but keep the project/memory suffix literal: a
/// symlink below it must not widen the sanctioned subtree.
pub(super) fn is_harness_file_memory_path(
    path: &std::path::Path,
    home: Option<&std::path::Path>,
    project_root: &std::path::Path,
) -> bool {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| home.map(|home| home.join(".claude")));
    let Some(config) = config.filter(|config| config.is_absolute()) else {
        return false;
    };
    let Ok(config) = config.canonicalize() else {
        return false;
    };
    let slug = crate::factory_context_reset::claude_project_slug(&project_root.to_string_lossy());
    path.starts_with(config.join("projects").join(slug).join("memory"))
}

/// Shell redirection to these character devices is a stream operation, not
/// file creation. Keep this exact allowlist narrow: other `/dev` paths remain
/// subject to the workspace contract.
pub(super) fn is_non_creation_stream_device(path: &std::path::Path) -> bool {
    matches!(
        path.to_str(),
        Some("/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty")
    )
}
